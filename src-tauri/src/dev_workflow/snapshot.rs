//! Workspace tree snapshots, out-of-scope file detection and selective file
//! restoration for dev workflow turns (ADR 0005, 0008).
//!
//! Capturing a tree writes into a temporary `GIT_INDEX_FILE` and drops it on
//! return, so the repository's real staging area is never modified. No
//! destructive Git command (`reset --hard`, `clean -fd` or `checkout`) is run:
//! restoring a file reads its blob from the before-tree and writes it back only
//! after checking that the path stays below the canonical project root without
//! following links and that the file on disk still matches the after-tree.

use super::fs_guard;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

/// Reason stored on a contract when a coder turn changed paths outside the
/// contract's `allowed_paths`.
pub(super) const REASON_CODER_OUT_OF_SCOPE: &str = "coder_out_of_scope";
/// Reason stored on a contract when a reviewer turn changed any path.
pub(super) const REASON_REVIEWER_WRITE_VIOLATION: &str = "reviewer_write_violation";
/// Reason stored when an architect turn changed paths outside `.agentcrew/workflow/`.
pub(super) const REASON_ARCHITECT_WRITE_VIOLATION: &str = "architect_write_violation";
/// Note stored on a contract when the project directory is not inside a Git
/// repository, so stage-1 runtime blocking is skipped (ADR 0005 section 4).
pub(super) const NOTE_NON_GIT_UNBLOCKED: &str = "非 Git 项目：阶段 1 按无阻断运行。";

/// Prefix below which an architect is allowed to write (ADR 0005 section 2).
const ARCHITECT_ALLOWED_PATH: &str = ".agentcrew/workflow";

/// Result of restoring out-of-scope files from a before-tree back into the
/// project directory.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct RestoreReport {
    /// Files restored or removed to match `before_tree`, relative to the project root.
    pub restored: Vec<String>,
    /// Files skipped because their current content no longer matches `after_tree`.
    pub conflicted: Vec<String>,
}

struct TempIndexGuard(PathBuf);

impl Drop for TempIndexGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let lock = self.0.with_extension("lock");
        let _ = std::fs::remove_file(&lock);
    }
}

fn configure_git(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
}

fn run_git_bytes(root: &Path, index_path: Option<&Path>, args: &[&str]) -> Result<Vec<u8>, String> {
    let mut command = Command::new("git");
    configure_git(&mut command);
    if let Some(index) = index_path {
        command.env("GIT_INDEX_FILE", index);
    }
    let output = command
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotepath=false",
        ])
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|error| format!("无法执行 git：{error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(if detail.is_empty() {
            format!("git {} 执行失败。", args.first().copied().unwrap_or(""))
        } else {
            detail
        });
    }
    Ok(output.stdout)
}

fn run_git(root: &Path, index_path: Option<&Path>, args: &[&str]) -> Result<String, String> {
    let bytes = run_git_bytes(root, index_path, args)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn validate_tree_hash(hash: &str) -> Result<&str, String> {
    let trimmed = hash.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("无效的快照树哈希。".into());
    }
    Ok(trimmed)
}

/// Resolves the canonical project root and the canonical Git repository top
/// that holds it, together with the project's '/' separated prefix inside the
/// repository (empty when the project sits at the repository top).
fn resolve_project_repo(primary_root: &str) -> Result<(PathBuf, PathBuf, String), String> {
    let project_root = fs_guard::canonical_project_root(primary_root)
        .ok_or_else(|| "项目目录不存在或无法访问。".to_owned())?;
    let toplevel = run_git(&project_root, None, &["rev-parse", "--show-toplevel"])?;
    let trimmed = toplevel.trim();
    if trimmed.is_empty() {
        return Err("当前目录不是 Git 仓库。".into());
    }
    let repo_root =
        fs_guard::canonical_project_root(trimmed).unwrap_or_else(|| PathBuf::from(trimmed));

    let prefix = match project_root.strip_prefix(&repo_root) {
        Ok(rel) if rel.as_os_str().is_empty() => String::new(),
        Ok(rel) => {
            let mut segments = Vec::new();
            for component in rel.components() {
                let Component::Normal(segment) = component else {
                    return Err("项目路径不在 Git 仓库内。".into());
                };
                let segment = segment
                    .to_str()
                    .ok_or_else(|| "项目路径包含非 UTF-8 字符。".to_owned())?;
                segments.push(segment);
            }
            segments.join("/")
        }
        Err(_) => String::new(),
    };
    Ok((project_root, repo_root, prefix))
}

/// Converts a repository-relative path to a path relative to the project root,
/// or returns `None` when the file is outside a subdirectory project.
fn to_project_rel_path(repo_path: &str, project_prefix: &str) -> Option<String> {
    let trimmed = repo_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if project_prefix.is_empty() {
        return Some(trimmed.to_owned());
    }
    let with_slash = format!("{project_prefix}/");
    trimmed.strip_prefix(&with_slash).map(str::to_owned)
}

/// Joins a project-relative path with the project's prefix inside the repository.
fn to_repo_rel_path(project_rel_path: &str, project_prefix: &str) -> String {
    if project_prefix.is_empty() {
        project_rel_path.to_owned()
    } else {
        format!("{project_prefix}/{project_rel_path}")
    }
}

/// Captures a Git tree hash of the working directory at `primary_root` using a
/// temporary index file, leaving the repository's staging area untouched.
pub(super) fn get_tree(primary_root: &str) -> Result<String, String> {
    let (_, repo_root, _) = resolve_project_repo(primary_root)?;
    let temp_index =
        std::env::temp_dir().join(format!("agentcrew-dev-idx-{}", uuid::Uuid::new_v4()));
    let _guard = TempIndexGuard(temp_index.clone());

    // Seeding from HEAD keeps `git add -A` fast on committed repositories; an
    // unborn HEAD simply starts from an empty temporary index.
    let _ = run_git(&repo_root, Some(&temp_index), &["read-tree", "HEAD"]);
    run_git(&repo_root, Some(&temp_index), &["add", "-A"])?;
    let tree = run_git(&repo_root, Some(&temp_index), &["write-tree"])?;
    let trimmed = tree.trim().to_owned();
    if trimmed.is_empty() {
        return Err("无法生成工作区树快照。".into());
    }
    Ok(trimmed)
}

/// Lists the project-relative paths that changed between `before_tree` and
/// `after_tree`, sorted and deduplicated.
pub(super) fn changed_files(
    primary_root: &str,
    before_tree: &str,
    after_tree: &str,
) -> Result<Vec<String>, String> {
    let before = validate_tree_hash(before_tree)?;
    let after = validate_tree_hash(after_tree)?;
    if before == after {
        return Ok(Vec::new());
    }

    let (_, repo_root, prefix) = resolve_project_repo(primary_root)?;
    let output = run_git(
        &repo_root,
        None,
        &["diff", "--name-status", "--no-renames", before, after],
    )?;

    let mut files = Vec::new();
    for line in output.lines() {
        let Some((_, raw_path)) = line.split_once('\t') else {
            continue;
        };
        if let Some(rel_path) = to_project_rel_path(raw_path, &prefix) {
            files.push(rel_path);
        }
    }
    files.sort_unstable();
    files.dedup();
    Ok(files)
}

/// Normalizes a relative path into clean `'/'`-separated segments, rejecting
/// empty paths, backslashes, NUL bytes and `.` / `..` components.
fn normalize_rel_path(path: &str) -> Option<String> {
    let trimmed = path.trim().trim_matches('/');
    if trimmed.is_empty() || trimmed.contains(['\\', '\0']) {
        return None;
    }
    let mut segments = Vec::new();
    for segment in trimmed.split('/') {
        if segment.is_empty() {
            continue;
        }
        if matches!(segment, "." | "..") {
            return None;
        }
        segments.push(segment);
    }
    if segments.is_empty() {
        return None;
    }
    let normalized = segments.join("/");
    fs_guard::safe_rel_path(&normalized).ok()?;
    Some(normalized)
}

/// Tells whether `path` equals `allowed` or lies inside the directory `allowed`.
pub(super) fn path_matches_allowed(path: &str, allowed: &str) -> bool {
    let (Some(clean_path), Some(clean_allowed)) =
        (normalize_rel_path(path), normalize_rel_path(allowed))
    else {
        return false;
    };
    if clean_path == clean_allowed {
        return true;
    }
    clean_path
        .strip_prefix(&clean_allowed)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Returns the changed paths that fall outside a coder contract's `allowed_paths`,
/// preserving sorted order. An empty `allowed_paths` allows no file changes.
pub(super) fn coder_violations(changed: &[String], allowed_paths: &[String]) -> Vec<String> {
    changed
        .iter()
        .filter(|path| {
            !allowed_paths
                .iter()
                .any(|allowed| path_matches_allowed(path, allowed))
        })
        .cloned()
        .collect()
}

/// Returns the changed paths that violate a reviewer turn's read-only boundary.
/// Any file change is a violation (ADR 0005 section 2).
pub(super) fn reviewer_violations(changed: &[String]) -> Vec<String> {
    changed.to_vec()
}

/// Returns the changed paths that fall outside the architect's `.agentcrew/workflow/**`
/// boundary (ADR 0005 section 2).
pub(super) fn architect_violations(changed: &[String]) -> Vec<String> {
    changed
        .iter()
        .filter(|path| !path_matches_allowed(path, ARCHITECT_ALLOWED_PATH))
        .cloned()
        .collect()
}

/// Reads a blob from a tree hash, returning `Ok(None)` when the path does not
/// exist in that tree.
fn tree_blob(repo_root: &Path, tree: &str, repo_rel_path: &str) -> Result<Option<Vec<u8>>, String> {
    let spec = format!("{tree}:{repo_rel_path}");
    if run_git(repo_root, None, &["cat-file", "-e", &spec]).is_err() {
        return Ok(None);
    }
    run_git_bytes(repo_root, None, &["show", &spec]).map(Some)
}

/// Checks that every existing parent component below `project_root` is a real
/// directory (not a symlink) and that the target itself is either missing or a
/// regular file.
fn validate_restore_target(project_root: &Path, rel_path: &str) -> Result<PathBuf, String> {
    let relative = fs_guard::safe_rel_path(rel_path)?;
    let mut parent = project_root.to_path_buf();
    if let Some(relative_parent) = relative.parent() {
        for component in relative_parent.components() {
            parent.push(component);
            if !fs_guard::ensure_real_dir(&parent)? {
                break;
            }
        }
    }

    let target = project_root.join(&relative);
    match std::fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.is_file() => Ok(target),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(target),
        Ok(_) => Err(format!("{rel_path} 不是普通文件，无法安全恢复。")),
        Err(error) => Err(format!("无法访问 {rel_path}：{error}")),
    }
}

/// Restores only the listed `files` in `primary_root` back to `before_tree`,
/// verifying first that each file's current disk state still matches
/// `after_tree` so user edits made after the turn are never overwritten
/// (ADR 0005 constraint 1, ADR 0008 constraint 2).
pub(super) fn restore_files(
    primary_root: &str,
    before_tree: &str,
    after_tree: &str,
    files: &[String],
) -> Result<RestoreReport, String> {
    let before = validate_tree_hash(before_tree)?;
    let after = validate_tree_hash(after_tree)?;
    let (project_root, repo_root, prefix) = resolve_project_repo(primary_root)?;

    let mut restored = Vec::new();
    let mut conflicted = Vec::new();

    for file in files {
        let Some(clean_rel) = normalize_rel_path(file) else {
            return Err("非法文件路径。".into());
        };
        let target = validate_restore_target(&project_root, &clean_rel)?;
        let repo_rel = to_repo_rel_path(&clean_rel, &prefix);

        let after_blob = tree_blob(&repo_root, after, &repo_rel)?;
        let disk_blob = match std::fs::symlink_metadata(&target) {
            Ok(metadata) if metadata.is_file() => Some(
                std::fs::read(&target).map_err(|error| format!("无法读取 {clean_rel}：{error}"))?,
            ),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            _ => return Err(format!("{clean_rel} 不是普通文件，无法安全恢复。")),
        };

        if disk_blob != after_blob {
            conflicted.push(clean_rel);
            continue;
        }

        let before_blob = tree_blob(&repo_root, before, &repo_rel)?;
        match before_blob {
            Some(bytes) => {
                let relative = fs_guard::safe_rel_path(&clean_rel)?;
                let mut parent = project_root.clone();
                if let Some(relative_parent) = relative.parent() {
                    for component in relative_parent.components() {
                        parent.push(component);
                        if !fs_guard::ensure_real_dir(&parent)? {
                            std::fs::create_dir(&parent)
                                .map_err(|error| format!("无法创建目录 {clean_rel}：{error}"))?;
                        }
                    }
                }
                let checked_target = validate_restore_target(&project_root, &clean_rel)?;
                std::fs::write(&checked_target, bytes)
                    .map_err(|error| format!("恢复文件 {clean_rel} 失败：{error}"))?;
                restored.push(clean_rel);
            }
            None => {
                if disk_blob.is_some() {
                    std::fs::remove_file(&target)
                        .map_err(|error| format!("删除新建文件 {clean_rel} 失败：{error}"))?;
                }
                restored.push(clean_rel);
            }
        }
    }

    Ok(RestoreReport {
        restored,
        conflicted,
    })
}
