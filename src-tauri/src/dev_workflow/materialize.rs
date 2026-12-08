//! Writes the rendered workflow tree into the project's `.agentcrew/workflow/`,
//! maintains the repository's `info/exclude`, and stores every file in the
//! mirror table. The mirror table is the authoritative copy restored from.

use super::config::{default_config, WorkflowConfig};
use super::fs_guard;
use super::git_exclude;
use super::render::{render_workflow, RenderedFile};
use super::scan::scan_project;
use super::store;
use crate::storage::Store;
use rusqlite::TransactionBehavior;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// Commit of the upstream templates the tree was rendered from.
const TEMPLATE_COMMIT: &str = "ff898b17e02440971ca811e7697e464798f91981";

const ARCHIVED_ERROR: &str = "开发项目已归档，请恢复后再操作。";
const PROJECT_DIR_ERROR: &str = "项目目录不存在或不可读。";

#[derive(Debug, Serialize)]
pub struct MaterializeReport {
    pub workflow_dir: String,
    /// `rel_path`s of the rendered files created or overwritten.
    pub written: Vec<String>,
    pub unchanged: u32,
    /// `rel_path`s left as they were because they were edited locally.
    pub kept_local: Vec<String>,
    pub git_exclude: bool,
}

/// The manifest that marks a workflow directory as this project's tree. The
/// field order is the order the file is written in.
#[derive(Serialize)]
struct WorkflowManifest<'a> {
    schema: u32,
    generator: &'static str,
    project_id: &'a str,
    tier: &'a str,
    template_commit: &'static str,
    git_exclude: bool,
    files: &'a [String],
    /// Content hash per `rel_path` of what this run rendered, which is the
    /// materialization's record of the content it owns.
    rendered: BTreeMap<&'a str, String>,
}

/// What is already on disk for one rendered file.
enum PlannedFile {
    Write,
    Unchanged,
    KeepLocal(String),
}

pub(super) fn materialize(
    store: &Store,
    project_id: &str,
    overwrite: bool,
) -> Result<MaterializeReport, String> {
    // Phase 1: checks that read only. Nothing is written before every check,
    // the render and the path references have passed.
    let project = store::get_project(store, project_id)?;
    if store::is_project_missing_or_removed(store, project_id)? {
        return Err(store::PROJECT_MISSING_OR_REMOVED_ERROR.into());
    }
    if project.archived {
        return Err(ARCHIVED_ERROR.into());
    }
    let root = fs_guard::canonical_project_root(&project.primary_root).ok_or(PROJECT_DIR_ERROR)?;

    let scan = scan_project(&root)?;
    let config = default_config(&project.name, &project.tier, &scan)?;
    let rendered = render_workflow(&config)?;

    fs_guard::ensure_real_dir(&fs_guard::agentcrew_dir(&root))?;
    fs_guard::ensure_real_dir(&fs_guard::workflow_dir(&root))?;
    fs_guard::check_manifest(&fs_guard::workflow_dir(&root), project_id)?;
    verify_referenced_files(&root, &config)?;

    // Phase 2: plan every file against the disk and the previous manifest
    // before writing.
    let plan = plan_files(project_id, &root, &rendered, overwrite)?;

    // Phase 3: write the files. Until the manifest is written below, the
    // previous manifest stays in place, so a failed run keeps that baseline.
    let workflow_dir = fs_guard::create_workflow_dir(&root)?;
    let mut report = MaterializeReport {
        workflow_dir: workflow_dir.to_string_lossy().into_owned(),
        written: Vec::new(),
        unchanged: 0,
        kept_local: Vec::new(),
        git_exclude: false,
    };
    let mut final_contents = Vec::with_capacity(rendered.len());
    for (file, planned) in rendered.iter().zip(plan) {
        let content = match planned {
            PlannedFile::Write => {
                fs_guard::write_file(
                    &workflow_dir,
                    &file.rel_path,
                    &file.content,
                    file.executable,
                )?;
                report.written.push(file.rel_path.clone());
                file.content.clone()
            }
            PlannedFile::Unchanged => {
                report.unchanged += 1;
                file.content.clone()
            }
            PlannedFile::KeepLocal(local_content) => {
                report.kept_local.push(file.rel_path.clone());
                local_content
            }
        };
        final_contents.push(content);
    }

    // Phase 4: the exclude block is part of the manifest, so it is written
    // first; then the manifest, then the mirror rows in one transaction.
    report.git_exclude = git_exclude::ensure_block(&root)?;
    let manifest_text = manifest_text(project_id, &project.tier, &rendered, &report);
    fs_guard::write_file(
        &workflow_dir,
        fs_guard::MANIFEST_FILE,
        &manifest_text,
        false,
    )?;

    let scan_json = serde_json::to_string(&scan).map_err(|e| e.to_string())?;
    let config_json = serde_json::to_string(&config).map_err(|e| e.to_string())?;

    let mut rows: Vec<store::ArtifactContent<'_>> = rendered
        .iter()
        .zip(&final_contents)
        .map(|(file, content)| store::ArtifactContent {
            rel_path: &file.rel_path,
            kind: fs_guard::artifact_kind(&file.rel_path),
            content,
        })
        .collect();
    rows.push(store::ArtifactContent {
        rel_path: fs_guard::MANIFEST_FILE,
        kind: fs_guard::artifact_kind(fs_guard::MANIFEST_FILE),
        content: &manifest_text,
    });

    let mut connection = store.connect()?;
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    store::write_artifacts(&tx, project_id, &rows)?;
    store::mark_project_workflow_ready(&tx, project_id, &scan_json, &config_json)?;
    tx.commit().map_err(|e| e.to_string())?;

    Ok(report)
}

/// Decides what happens to each rendered file. A file that differs from the
/// render is written when its disk hash still matches the manifest record, which
/// is also how a template upgrade reaches untouched files; anything else is a
/// local edit and is kept unless `overwrite` is set.
fn plan_files(
    project_id: &str,
    root: &Path,
    rendered: &[RenderedFile],
    overwrite: bool,
) -> Result<Vec<PlannedFile>, String> {
    let workflow_dir = fs_guard::workflow_dir(root);
    let previous = previous_rendered(&workflow_dir, project_id);
    let mut plan = Vec::with_capacity(rendered.len());

    for file in rendered {
        let Some(path) = fs_guard::existing_write_target(&workflow_dir, &file.rel_path)? else {
            plan.push(PlannedFile::Write);
            continue;
        };
        let disk_text = read_disk_text(&path, &file.rel_path)?;
        if disk_text == file.content {
            plan.push(PlannedFile::Unchanged);
        } else if previous.get(&file.rel_path) == Some(&fs_guard::sha256_hex(disk_text.as_bytes()))
            || overwrite
        {
            plan.push(PlannedFile::Write);
        } else {
            plan.push(PlannedFile::KeepLocal(disk_text));
        }
    }
    Ok(plan)
}

/// The content hashes the previous run recorded in the manifest, per `rel_path`.
/// The record of what was rendered is what a template upgrade is detected
/// against; rendering the old configuration again would produce the new
/// templates' output instead. A missing manifest, one that is not this
/// project's or one without `rendered` gives no baseline.
fn previous_rendered(workflow_dir: &Path, project_id: &str) -> HashMap<String, String> {
    let Ok(text) = std::fs::read_to_string(workflow_dir.join(fs_guard::MANIFEST_FILE)) else {
        return HashMap::new();
    };
    let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&text) else {
        return HashMap::new();
    };
    if !fs_guard::manifest_is_owned(&manifest, project_id) {
        return HashMap::new();
    }

    manifest
        .get("rendered")
        .and_then(|rendered| rendered.as_object())
        .map(|rendered| {
            rendered
                .iter()
                .filter_map(|(rel_path, hash)| Some((rel_path.clone(), hash.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

/// The text of a file of the workflow tree. Content that is not valid UTF-8 is
/// refused: the mirror is written back to the project on restore, so a lossy
/// copy would corrupt the file.
fn read_disk_text(path: &Path, rel_path: &str) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("无法读取 {rel_path}：{error}"))?;
    String::from_utf8(bytes).map_err(|_| format!("{rel_path} 不是文本文件，请先人工处理后再落盘。"))
}

/// Checks that every project file the rendered specification refers to exists
/// inside the project. The renderer cannot check this: it never touches the
/// file system.
fn verify_referenced_files(root: &Path, config: &WorkflowConfig) -> Result<(), String> {
    let contract_docs = config.contract_docs.iter().map(|doc| doc.path.as_str());
    let plan_routes = config
        .languages
        .iter()
        .flat_map(|language| language.plan_routes.iter().map(|route| route.path.as_str()));

    for referenced in contract_docs.chain(plan_routes) {
        let missing = || format!("规范引用的文件不存在：{referenced}。");
        let relative = fs_guard::safe_rel_path(referenced).map_err(|_| missing())?;
        let canonical =
            crate::storage::canonicalize_path(&root.join(relative)).map_err(|_| missing())?;
        if !canonical.starts_with(root) || !canonical.is_file() {
            return Err(missing());
        }
    }
    Ok(())
}

fn manifest_text(
    project_id: &str,
    tier: &str,
    rendered: &[RenderedFile],
    report: &MaterializeReport,
) -> String {
    let mut files: Vec<String> = rendered.iter().map(|file| file.rel_path.clone()).collect();
    files.sort_unstable();

    // The hash of what this run rendered, not of what a kept local edit left on
    // disk: otherwise the next run would take the edit for untouched content and
    // overwrite it.
    let rendered_hashes: BTreeMap<&str, String> = rendered
        .iter()
        .map(|file| {
            (
                file.rel_path.as_str(),
                fs_guard::sha256_hex(file.content.as_bytes()),
            )
        })
        .collect();

    let manifest = WorkflowManifest {
        schema: 1,
        generator: fs_guard::MANIFEST_GENERATOR,
        project_id,
        tier,
        template_commit: TEMPLATE_COMMIT,
        git_exclude: report.git_exclude,
        files: &files,
        rendered: rendered_hashes,
    };
    let text = serde_json::to_string_pretty(&manifest).expect("manifest serialization cannot fail");
    format!("{text}\n")
}
