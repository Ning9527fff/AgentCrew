//! Path and file checks shared by materializing, archiving and restoring a
//! project's workflow tree. Every check reads `symlink_metadata`, so a link is
//! reported instead of followed.

use crate::storage::canonicalize_path;
use sha2::{Digest, Sha256};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

const AGENTCREW_DIR_NAME: &str = ".agentcrew";
const WORKFLOW_DIR_NAME: &str = "workflow";
/// Marks a workflow directory as the tree of one dev project.
pub(super) const MANIFEST_FILE: &str = "manifest.json";
pub(super) const MANIFEST_GENERATOR: &str = "agentcrew";
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
pub(super) const FOREIGN_WORKFLOW_DIR_ERROR: &str =
    "项目目录中的 .agentcrew/workflow 不属于当前开发项目，已中止。";

/// Upper bound on the files of one workflow tree. A tree this large was not
/// produced by AgentCrew, so it is left for the user to sort out.
const MAX_WALKED_FILES: usize = 5000;
/// Largest file stored in the mirror table. Workflow files are documents, so a
/// larger file is not something the mirror is meant to hold.
const MAX_MIRRORED_FILE_BYTES: u64 = 2 * 1024 * 1024;

const KIND_NORM: &str = "norm";
const KIND_ADR: &str = "adr";
pub(super) const KIND_CONTRACT: &str = "contract";
const KIND_REPORT: &str = "report";
const KIND_OTHER: &str = "other";

const DECISIONS_DIR: &str = ".agents/decisions/";
pub(super) const AGENT_RECORD_DIR: &str = ".agents/agentRecord/";
const INDEX_FILE_NAME: &str = "README.md";
const DECISION_TEMPLATE_FILE_NAME: &str = "_template.md";
const TEMPLATE_FILE_PREFIX: char = '_';
pub(super) const MARKDOWN_EXTENSION: &str = ".md";
const CONTRACT_NUMBER_PREFIX: &str = "-T";

pub(super) fn agentcrew_dir(root: &Path) -> PathBuf {
    root.join(AGENTCREW_DIR_NAME)
}

pub(super) fn workflow_dir(root: &Path) -> PathBuf {
    agentcrew_dir(root).join(WORKFLOW_DIR_NAME)
}

/// Lowercase hexadecimal SHA-256, the form stored in the mirror table.
pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Tells whether a task record file is a task contract: its name ends with
/// `-T<digits>.md`.
fn is_contract_file_name(file_name: &str) -> bool {
    let Some(stem) = file_name.strip_suffix(MARKDOWN_EXTENSION) else {
        return false;
    };
    let before_number = stem.trim_end_matches(|character: char| character.is_ascii_digit());
    before_number.len() < stem.len() && before_number.ends_with(CONTRACT_NUMBER_PREFIX)
}

/// The `kind` stored with a mirrored file. It depends on the path alone, so
/// materializing and archiving classify the same file the same way.
pub(super) fn artifact_kind(rel_path: &str) -> &'static str {
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);

    if rel_path == MANIFEST_FILE {
        KIND_OTHER
    } else if rel_path.starts_with(DECISIONS_DIR) {
        if matches!(file_name, INDEX_FILE_NAME | DECISION_TEMPLATE_FILE_NAME) {
            KIND_NORM
        } else {
            KIND_ADR
        }
    } else if rel_path.starts_with(AGENT_RECORD_DIR) {
        if is_contract_file_name(file_name) {
            KIND_CONTRACT
        } else if file_name == INDEX_FILE_NAME || file_name.starts_with(TEMPLATE_FILE_PREFIX) {
            KIND_NORM
        } else {
            KIND_REPORT
        }
    } else {
        KIND_NORM
    }
}

/// Checks a '/' separated path that is meant to stay below a base directory.
pub(super) fn safe_rel_path(rel: &str) -> Result<PathBuf, String> {
    let illegal = || "非法文件路径。".to_owned();
    if rel.is_empty() || rel.contains(['\\', '\0']) {
        return Err(illegal());
    }
    // `Path::components` drops a `.` in the middle of a path, so the text is
    // checked as well.
    if rel.split('/').any(|segment| matches!(segment, "." | "..")) {
        return Err(illegal());
    }

    let path = Path::new(rel);
    let has_only_names = path
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    if path.is_absolute() || !has_only_names {
        return Err(illegal());
    }
    Ok(path.to_path_buf())
}

/// Tells whether `path` exists as a directory that is not a link.
pub(super) fn ensure_real_dir(path: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        _ => Err(format!(
            "{} 不是普通目录，可能是链接，已中止。",
            path.display()
        )),
    }
}

/// Canonical form of a project's `primary_root`, or `None` when it cannot be
/// resolved or is not a directory.
pub(super) fn canonical_project_root(primary_root: &str) -> Option<PathBuf> {
    canonicalize_path(Path::new(primary_root))
        .ok()
        .filter(|root| root.is_dir())
}

/// Returns the workflow directory of the project at `root`, or `None` when it
/// or `.agentcrew` does not exist. `root` must already be canonical.
pub(super) fn workflow_dirs(root: &Path) -> Result<Option<PathBuf>, String> {
    let workflow_dir = workflow_dir(root);
    if !ensure_real_dir(&agentcrew_dir(root))? || !ensure_real_dir(&workflow_dir)? {
        return Ok(None);
    }

    let is_inside_root =
        canonicalize_path(&workflow_dir).is_ok_and(|canonical| canonical.starts_with(root));
    if !is_inside_root {
        return Err("规范目录不在项目目录内，已中止。".into());
    }
    Ok(Some(workflow_dir))
}

/// Creates `.agentcrew` and `.agentcrew/workflow` below `root` when they are
/// missing, and returns the workflow directory.
pub(super) fn create_workflow_dir(root: &Path) -> Result<PathBuf, String> {
    let workflow_dir = workflow_dir(root);
    for dir in [agentcrew_dir(root), workflow_dir.clone()] {
        if !ensure_real_dir(&dir)? {
            std::fs::create_dir(&dir)
                .map_err(|error| format!("无法创建 {}：{error}", dir.display()))?;
        }
    }
    Ok(workflow_dir)
}

/// Tells whether a parsed manifest names AgentCrew as the generator and
/// `project_id` as the owner.
pub(super) fn manifest_is_owned(manifest: &serde_json::Value, project_id: &str) -> bool {
    let field = |name: &str| manifest.get(name).and_then(serde_json::Value::as_str);
    field("generator") == Some(MANIFEST_GENERATOR) && field("project_id") == Some(project_id)
}

/// Checks the manifest of a workflow directory and tells whether there is one.
/// A manifest that exists must be a regular file of a limited size that names
/// AgentCrew as the generator and `project_id` as the owner; otherwise the
/// directory belongs to something else and must not be written to or deleted.
pub(super) fn check_manifest(workflow_dir: &Path, project_id: &str) -> Result<bool, String> {
    let foreign = || FOREIGN_WORKFLOW_DIR_ERROR.to_owned();
    let path = workflow_dir.join(MANIFEST_FILE);

    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(_) => return Err(foreign()),
    };
    if !metadata.is_file() || metadata.len() > MAX_MANIFEST_BYTES {
        return Err(foreign());
    }

    let text = std::fs::read_to_string(&path).map_err(|_| foreign())?;
    let manifest: serde_json::Value = serde_json::from_str(&text).map_err(|_| foreign())?;
    if !manifest_is_owned(&manifest, project_id) {
        return Err(foreign());
    }
    Ok(true)
}

/// Files and directories found below a workflow directory, each with its path
/// relative to that directory and its absolute path.
#[derive(Default)]
struct WalkedTree {
    files: Vec<(String, PathBuf)>,
    /// Every directory comes after the directories inside it.
    dirs: Vec<(String, PathBuf)>,
}

fn walk_tree(dir: &Path, rel_dir: &str, tree: &mut WalkedTree) -> Result<(), String> {
    let unreadable = |error: std::io::Error| format!("无法读取规范目录：{error}");

    for entry in std::fs::read_dir(dir).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        let rel_path = if rel_dir.is_empty() {
            name.to_string()
        } else {
            format!("{rel_dir}/{name}")
        };

        // A name that is not valid UTF-8 or holds a backslash cannot be stored
        // as a `rel_path` and written back under the same name, so it is
        // reported before anything is mirrored or deleted.
        if file_name.to_str().is_none() || safe_rel_path(&rel_path).is_err() {
            return Err(format!(
                "规范目录中的文件名无法镜像：{rel_path}，请先人工处理。"
            ));
        }

        let file_type = entry.file_type().map_err(unreadable)?;
        if file_type.is_dir() {
            walk_tree(&entry.path(), &rel_path, tree)?;
            tree.dirs.push((rel_path, entry.path()));
        } else if file_type.is_file() {
            if tree.files.len() >= MAX_WALKED_FILES {
                return Err("规范目录中的文件过多，请先人工清理。".into());
            }
            tree.files.push((rel_path, entry.path()));
        } else {
            return Err(format!(
                "规范目录中包含链接或特殊文件：{rel_path}，请先人工处理。"
            ));
        }
    }
    Ok(())
}

/// Lists every regular file below `workflow_dir` without following links,
/// sorted by `rel_path`.
pub(super) fn walk_files(workflow_dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut tree = WalkedTree::default();
    walk_tree(workflow_dir, "", &mut tree)?;

    tree.files.sort_unstable();
    Ok(tree.files)
}

/// Lists every directory below `workflow_dir` with the same walk as
/// `walk_files`. A directory comes after the directories inside it, so removing
/// them in this order empties the tree from the bottom up.
pub(super) fn walk_dirs(workflow_dir: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut tree = WalkedTree::default();
    walk_tree(workflow_dir, "", &mut tree)?;
    Ok(tree.dirs)
}

/// Tells whether `path` exists as a regular file. Anything else found there, a
/// link included, is an error; `rel_path` names it in the message.
fn is_existing_regular_file(path: &Path, rel_path: &str) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Ok(_) => Err(format!("{rel_path} 不是普通文件，已中止。")),
        Err(error) => Err(format!("无法访问 {rel_path}：{error}")),
    }
}

/// A file read for the mirror table, which stores text of a limited size.
pub(super) enum MirrorRead {
    Text(String),
    TooLarge,
    NotText,
}

impl MirrorRead {
    /// The text of the file, or the message shown when the file cannot be
    /// mirrored. `advice` ends that message and tells the user what to do.
    pub(super) fn into_text(self, rel_path: &str, advice: &str) -> Result<String, String> {
        match self {
            Self::Text(text) => Ok(text),
            Self::TooLarge => Err(format!("{rel_path} 超过 2 MB，无法镜像，{advice}")),
            Self::NotText => Err(format!("{rel_path} 不是文本文件，无法镜像，{advice}")),
        }
    }
}

/// Reads the regular file at `path` for the mirror table.
pub(super) fn read_for_mirror(path: &Path, rel_path: &str) -> Result<MirrorRead, String> {
    let unreadable = |error: std::io::Error| format!("无法读取 {rel_path}：{error}");

    let metadata = std::fs::symlink_metadata(path).map_err(unreadable)?;
    if !metadata.is_file() {
        return Err(format!("{rel_path} 不是普通文件，已中止。"));
    }
    if metadata.len() > MAX_MIRRORED_FILE_BYTES {
        return Ok(MirrorRead::TooLarge);
    }

    let bytes = std::fs::read(path).map_err(unreadable)?;
    // The file may have grown since its size was read.
    if bytes.len() as u64 > MAX_MIRRORED_FILE_BYTES {
        return Ok(MirrorRead::TooLarge);
    }
    Ok(String::from_utf8(bytes).map_or(MirrorRead::NotText, MirrorRead::Text))
}

/// Checks that `rel_path` can be written below `base`: every parent directory
/// that exists is a real directory, and the target is a regular file or
/// missing. Returns the path of the target when it exists. Nothing is created.
pub(super) fn existing_write_target(
    base: &Path,
    rel_path: &str,
) -> Result<Option<PathBuf>, String> {
    let relative = safe_rel_path(rel_path)?;

    let mut parent = base.to_path_buf();
    if let Some(relative_parent) = relative.parent() {
        for component in relative_parent.components() {
            parent.push(component);
            if !ensure_real_dir(&parent)? {
                return Ok(None);
            }
        }
    }

    let path = base.join(relative);
    Ok(is_existing_regular_file(&path, rel_path)?.then_some(path))
}

/// Writes `content` to `rel_path` below `base`, creating the parent directories
/// that are missing. The checks of `existing_write_target` are repeated right
/// before each step, so a link put in place after planning is not followed.
pub(super) fn write_file(
    base: &Path,
    rel_path: &str,
    content: &str,
    is_executable: bool,
) -> Result<(), String> {
    let relative = safe_rel_path(rel_path)?;
    let unwritable = |error: std::io::Error| format!("无法写入 {rel_path}：{error}");

    let mut parent = base.to_path_buf();
    if let Some(relative_parent) = relative.parent() {
        for component in relative_parent.components() {
            parent.push(component);
            if !ensure_real_dir(&parent)? {
                std::fs::create_dir(&parent).map_err(unwritable)?;
            }
        }
    }

    let path = base.join(relative);
    is_existing_regular_file(&path, rel_path)?;
    std::fs::write(&path, content).map_err(unwritable)?;

    #[cfg(unix)]
    if is_executable {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .map_err(unwritable)?;
    }
    #[cfg(not(unix))]
    let _ = is_executable;

    Ok(())
}
