//! Archiving a dev project mirrors every file of its workflow tree, then
//! deletes the tree and the exclude block. Restoring rebuilds the tree from the
//! mirror after checking every file's hash.
//!
//! Nothing here runs `git`, and deletion is limited to the paths found below
//! `.agentcrew/workflow/`, plus that directory and an empty `.agentcrew`.

use super::fs_guard;
use super::git_exclude;
use super::store::{self, ArtifactContent, DevProject};
use crate::storage::Store;
use rusqlite::TransactionBehavior;
use std::path::{Path, PathBuf};

const ARCHIVED_ERROR: &str = "开发项目已归档。";
const NOT_ARCHIVED_ERROR: &str = "开发项目未归档。";
/// Archive advice for a file the mirror cannot hold.
const ARCHIVE_ADVICE: &str = "请先人工处理后再归档。";

pub(super) fn archive_project(store: &Store, project_id: &str) -> Result<DevProject, String> {
    // Phase 1: checks that only read. A project left in the list may still be
    // archived, so its directory gets cleaned up.
    let project = store::get_project(store, project_id)?;
    if project.archived {
        return Err(ARCHIVED_ERROR.into());
    }
    ensure_sessions_idle(store, project_id)?;

    // Phase 2: locate the tree. Without a project directory or without a
    // workflow directory there is nothing to delete.
    let Some(root) = fs_guard::canonical_project_root(&project.primary_root) else {
        return store::set_project_archived(store, project_id, true);
    };
    let Some(workflow_dir) = fs_guard::workflow_dirs(&root)? else {
        git_exclude::remove_block(&root)?;
        return store::set_project_archived(store, project_id, true);
    };

    // Phase 3: validate the tree and read every file. Nothing is deleted when
    // any of this fails.
    let files = fs_guard::walk_files(&workflow_dir)?;
    // With files in place the manifest has to prove the tree is ours. Only
    // directories left means there is nothing to mirror; they are removed below.
    if !files.is_empty() {
        if !fs_guard::check_manifest(&workflow_dir, project_id)? {
            return Err(fs_guard::FOREIGN_WORKFLOW_DIR_ERROR.into());
        }
        let mut contents = Vec::with_capacity(files.len());
        for (rel_path, path) in &files {
            let content =
                fs_guard::read_for_mirror(path, rel_path)?.into_text(rel_path, ARCHIVE_ADVICE)?;
            contents.push((rel_path.as_str(), content));
        }

        // Phase 4: mirror everything in one transaction; the first deletion
        // follows its commit.
        mirror_files(store, project_id, &contents)?;
    }

    // Phase 5: delete the tree, then the exclude block, then mark the project
    // archived. A failure while deleting leaves the project unarchived and the
    // mirror committed, so archiving can be retried.
    delete_workflow_tree(&workflow_dir, &files)?;
    delete_agentcrew_dir_if_empty(&fs_guard::agentcrew_dir(&root))?;
    git_exclude::remove_block(&root)?;

    store::set_project_archived(store, project_id, true)
}

pub(super) fn restore_project(store: &Store, project_id: &str) -> Result<DevProject, String> {
    // Phase 1: checks that only read.
    let project = store::get_project(store, project_id)?;
    if store::is_project_missing_or_removed(store, project_id)? {
        return Err(store::PROJECT_MISSING_OR_REMOVED_ERROR.into());
    }
    if !project.archived {
        return Err(NOT_ARCHIVED_ERROR.into());
    }

    let rows = store::artifact_rows(store, project_id)?;
    if rows.is_empty() {
        return store::set_project_archived(store, project_id, false);
    }

    let root = fs_guard::canonical_project_root(&project.primary_root)
        .ok_or("项目目录不存在或不可读，无法恢复。")?;
    let workflow_dir = fs_guard::workflow_dir(&root);
    if fs_guard::ensure_real_dir(&fs_guard::agentcrew_dir(&root))?
        && fs_guard::ensure_real_dir(&workflow_dir)?
        && !fs_guard::walk_files(&workflow_dir)?.is_empty()
    {
        return Err("项目目录中已存在 .agentcrew/workflow，请先人工处理后再恢复。".into());
    }

    // Phase 2: check every row before writing any file.
    for (rel_path, content, sha256) in &rows {
        fs_guard::safe_rel_path(rel_path)
            .map_err(|_| format!("镜像数据校验失败：{rel_path}，未写入任何文件。"))?;
        if fs_guard::sha256_hex(content.as_bytes()) != *sha256 {
            return Err(format!("镜像数据校验失败：{rel_path}，未写入任何文件。"));
        }
    }

    // Phase 3: write the tree back and restore the exclude block.
    let workflow_dir = fs_guard::create_workflow_dir(&root)?;
    for (rel_path, content, _) in &rows {
        let is_executable = rel_path == EXECUTABLE_SCRIPT_PATH;
        fs_guard::write_file(&workflow_dir, rel_path, content, is_executable)?;
    }
    git_exclude::ensure_block(&root)?;

    store::set_project_archived(store, project_id, false)
}

/// The only mirrored file that is written back executable.
const EXECUTABLE_SCRIPT_PATH: &str = ".agents/scripts/snapshot.sh";

/// Refuses to archive while any dev session of the project has a running task
/// or a contract the orchestrator still advances.
fn ensure_sessions_idle(store: &Store, project_id: &str) -> Result<(), String> {
    let sessions = store::list_sessions(store, project_id)?;
    if sessions.is_empty() {
        return Ok(());
    }

    // `session_busy` needs a transaction to read the session tables; it is a
    // read-only one, taken before the mirror transaction.
    let mut connection = store.connect()?;
    let tx = connection.transaction().map_err(|e| e.to_string())?;
    for session in &sessions {
        let session_busy = crate::project_sessions::session_busy(&tx, &session.id)?;
        if session_busy
            || crate::delegation::has_active(store, &session.id)?
            || super::contracts::has_pending_contract(store, &session.id)?
        {
            return Err(format!(
                "请先完成或停止开发会话“{}”的任务，再归档。",
                session.name
            ));
        }
    }
    Ok(())
}

/// Stores every file of the tree. Rows of files that are no longer there are
/// kept: after a deletion failed halfway, the files deleted so far are gone from
/// the tree but the rows are the only copy of their content left.
fn mirror_files(
    store: &Store,
    project_id: &str,
    contents: &[(&str, String)],
) -> Result<(), String> {
    let rows: Vec<ArtifactContent<'_>> = contents
        .iter()
        .map(|(rel_path, content)| ArtifactContent {
            rel_path,
            kind: fs_guard::artifact_kind(rel_path),
            content,
        })
        .collect();

    let mut connection = store.connect()?;
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    store::mirror_artifacts(&tx, project_id, &rows)?;
    tx.commit().map_err(|e| e.to_string())
}

/// Deletes the files of the tree (the manifest last), then the directories from
/// the bottom up, then the workflow directory itself. Every file is checked to
/// still be a regular file right before it is removed.
fn delete_workflow_tree(workflow_dir: &Path, files: &[(String, PathBuf)]) -> Result<(), String> {
    for (rel_path, path) in files
        .iter()
        .filter(|(rel_path, _)| rel_path != fs_guard::MANIFEST_FILE)
    {
        remove_file_checked(path, rel_path)?;
    }
    for (rel_path, path) in files
        .iter()
        .filter(|(rel_path, _)| rel_path == fs_guard::MANIFEST_FILE)
    {
        remove_file_checked(path, rel_path)?;
    }

    let directories = fs_guard::walk_dirs(workflow_dir).map_err(|reason| {
        format!(
            "归档中止：无法删除 .agentcrew/workflow：{reason}。已镜像的内容不受影响，可再次归档。"
        )
    })?;
    for (rel_path, path) in directories {
        remove_dir_checked(&path, &rel_path)?;
    }
    remove_dir_checked(workflow_dir, ".agentcrew/workflow")
}

/// Removes `.agentcrew` when the workflow directory was the only thing in it.
fn delete_agentcrew_dir_if_empty(agentcrew_dir: &Path) -> Result<(), String> {
    let is_empty = std::fs::read_dir(agentcrew_dir)
        .map_err(|error| {
            format!("归档中止：无法删除 .agentcrew：{error}。已镜像的内容不受影响，可再次归档。")
        })?
        .next()
        .is_none();
    if is_empty {
        remove_dir_checked(agentcrew_dir, ".agentcrew")?;
    }
    Ok(())
}

fn remove_file_checked(path: &Path, rel_path: &str) -> Result<(), String> {
    let abort = |reason: String| {
        format!("归档中止：无法删除 {rel_path}：{reason}。已镜像的内容不受影响，可再次归档。")
    };

    let metadata = std::fs::symlink_metadata(path).map_err(|error| abort(error.to_string()))?;
    if !metadata.is_file() {
        return Err(abort("它不再是普通文件".to_owned()));
    }
    std::fs::remove_file(path).map_err(|error| abort(error.to_string()))
}

fn remove_dir_checked(path: &Path, rel_path: &str) -> Result<(), String> {
    std::fs::remove_dir(path).map_err(|error| {
        format!("归档中止：无法删除 {rel_path}：{error}。已镜像的内容不受影响，可再次归档。")
    })
}
