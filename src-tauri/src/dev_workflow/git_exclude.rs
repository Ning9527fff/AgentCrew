//! Maintains the marked block AgentCrew adds to the repository's own
//! `info/exclude`. The file is located and edited on the file system; no `git`
//! process is started, and the project's `.gitignore` is never touched.

use std::path::{Component, Path, PathBuf};

const START_MARKER: &str = "# >>> agentcrew workflow (managed by AgentCrew)";
const END_MARKER: &str = "# <<< agentcrew workflow";
const ROOT_IGNORE_PATTERN: &str = "/.agentcrew/";
const DIRECTORY_ENTRY: &str = ".git";

/// A repository is searched no deeper than this above the project root.
const MAX_PARENT_LEVELS: usize = 64;
/// A larger exclude file is left alone for the user to check.
const MAX_EXCLUDE_BYTES: u64 = 1024 * 1024;

const INCOMPLETE_MARKER_ERROR: &str = "info/exclude 中的 AgentCrew 标记不完整，请人工检查。";
const UNSAFE_EXCLUDE_ERROR: &str = "info/exclude 无法安全修改，请人工检查。";

struct GitExclude {
    repo_top: PathBuf,
    /// `<common dir>/info/exclude`, which may be shared by linked worktrees.
    exclude_path: PathBuf,
}

/// Finds the repository that holds `root`. A missing `.git`, a `.git` that is a
/// link, or a `.git` file that cannot be parsed means the project is not in a
/// Git repository, which is not an error.
fn locate_exclude(root: &Path) -> Option<GitExclude> {
    let mut current = Some(root);
    for _ in 0..MAX_PARENT_LEVELS {
        let directory = current?;

        // Git accepts a `.git` that is a link, but writing through the link
        // would leave the project; such a layout is treated as no repository.
        let dot_git = directory.join(DIRECTORY_ENTRY);
        match std::fs::symlink_metadata(&dot_git) {
            Ok(metadata) if metadata.is_dir() => {
                return Some(GitExclude {
                    repo_top: directory.to_path_buf(),
                    exclude_path: dot_git.join("info").join("exclude"),
                });
            }
            Ok(metadata) if metadata.is_file() => {
                return linked_worktree_exclude(directory, &dot_git);
            }
            Ok(_) => return None,
            Err(_) => current = directory.parent(),
        }
    }
    None
}

/// `.git` written as a file (a linked worktree) points to the git directory in
/// its first line. The common directory, when configured, holds the shared
/// `info/exclude`.
fn linked_worktree_exclude(repo_top: &Path, dot_git: &Path) -> Option<GitExclude> {
    let text = std::fs::read_to_string(dot_git).ok()?;
    let git_dir = text.lines().next()?.strip_prefix("gitdir:")?.trim();
    if git_dir.is_empty() {
        return None;
    }
    // A git directory that does not exist or is not a directory would make the
    // exclude path point into paths that may not exist; treat it as no Git
    // repository instead of creating directories outside the project.
    let git_dir = repo_top.join(git_dir);
    if !is_real_dir(&git_dir) {
        return None;
    }

    let common_dir = match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(text) => {
            let path = text.trim();
            if path.is_empty() {
                return None;
            }
            let common_dir = git_dir.join(path);
            if !is_real_dir(&common_dir) {
                return None;
            }
            common_dir
        }
        Err(_) => git_dir,
    };

    Some(GitExclude {
        repo_top: repo_top.to_path_buf(),
        exclude_path: common_dir.join("info").join("exclude"),
    })
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// The pattern of the managed block in a repository whose top is `repo_top`.
fn managed_pattern(root: &Path, repo_top: &Path) -> Result<String, String> {
    if root == repo_top {
        return Ok(ROOT_IGNORE_PATTERN.to_owned());
    }

    // `repo_top` was found by walking up from `root`, so it is a prefix of it.
    let unusable = || "项目路径无法写入 info/exclude，请人工检查。".to_owned();
    let relative = root.strip_prefix(repo_top).map_err(|_| unusable())?;
    let mut parts = Vec::new();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(unusable());
        };
        parts.push(name.to_str().ok_or_else(unusable)?);
    }
    Ok(format!("/{}/.agentcrew/", parts.join("/")))
}

/// A line without its line ending, as it is compared with the markers.
fn line_text(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// The exclude file's content, validated so that an edit cannot damage it.
/// `None` means the file does not exist yet.
fn read_exclude(path: &Path) -> Result<Option<String>, String> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("无法读取 info/exclude：{error}")),
    };
    if !metadata.is_file() || metadata.len() > MAX_EXCLUDE_BYTES {
        return Err(UNSAFE_EXCLUDE_ERROR.into());
    }

    let bytes = std::fs::read(path).map_err(|error| format!("无法读取 info/exclude：{error}"))?;
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| UNSAFE_EXCLUDE_ERROR.to_owned())
}

fn write_exclude(path: &Path, content: &str) -> Result<(), String> {
    let unusable = || UNSAFE_EXCLUDE_ERROR.to_owned();
    let info_dir = path.parent().ok_or_else(unusable)?;
    // The directory above `info` belongs to the repository and has to exist;
    // only `info` itself may be created. Creating any other directory would put
    // paths outside the project.
    let common_dir = info_dir.parent().ok_or_else(unusable)?;
    if !is_real_dir(common_dir) {
        return Err(unusable());
    }
    if !is_real_dir(info_dir) {
        std::fs::create_dir(info_dir).map_err(|_| unusable())?;
    }
    std::fs::write(path, content).map_err(|_| unusable())
}

/// Line index of `marker` in `lines`, starting the search at `from`.
fn find_marker(lines: &[&str], marker: &str, from: usize) -> Option<usize> {
    lines
        .iter()
        .enumerate()
        .skip(from)
        .find(|(_, line)| line_text(line) == marker)
        .map(|(index, _)| index)
}

fn block_text(pattern: &str) -> String {
    format!("{START_MARKER}\n{pattern}\n{END_MARKER}\n")
}

/// Adds this project's pattern to the managed block, appending the block when it
/// is missing, in the exclude file of the repository that holds `root`. Returns
/// whether the project is in a Git repository, so the caller can record it in
/// the manifest.
pub(super) fn ensure_block(root: &Path) -> Result<bool, String> {
    let Some(git) = locate_exclude(root) else {
        return Ok(false);
    };
    let pattern = managed_pattern(root, &git.repo_top)?;
    let content = read_exclude(&git.exclude_path)?.unwrap_or_default();
    let lines: Vec<&str> = content.split_inclusive('\n').collect();

    let Some(start) = find_marker(&lines, START_MARKER, 0) else {
        let mut updated = content;
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(&block_text(&pattern));
        write_exclude(&git.exclude_path, &updated)?;
        return Ok(true);
    };

    let Some(end) = find_marker(&lines, END_MARKER, start + 1) else {
        return Err(INCOMPLETE_MARKER_ERROR.into());
    };

    let has_pattern = lines[start + 1..end]
        .iter()
        .any(|line| line_text(line) == pattern);
    if has_pattern {
        return Ok(true);
    }

    // Another project of this repository already added the block. This project
    // gets its own pattern line just before the end marker; the block's other
    // lines and the rest of the file stay as they are.
    let mut updated = String::with_capacity(content.len() + pattern.len() + 1);
    for line in &lines[..end] {
        updated.push_str(line);
    }
    updated.push_str(&pattern);
    updated.push('\n');
    for line in &lines[end..] {
        updated.push_str(line);
    }
    write_exclude(&git.exclude_path, &updated)?;
    Ok(true)
}

/// Removes this project's pattern from the managed block, and the block with its
/// last pattern line, in the exclude file of the repository that holds `root`.
/// Everything else in the file is kept as it is.
pub(super) fn remove_block(root: &Path) -> Result<(), String> {
    let Some(git) = locate_exclude(root) else {
        return Ok(());
    };
    let pattern = managed_pattern(root, &git.repo_top)?;
    let Some(content) = read_exclude(&git.exclude_path)? else {
        return Ok(());
    };
    let lines: Vec<&str> = content.split_inclusive('\n').collect();

    let Some(start) = find_marker(&lines, START_MARKER, 0) else {
        return Ok(());
    };
    let Some(end) = find_marker(&lines, END_MARKER, start + 1) else {
        return Err(INCOMPLETE_MARKER_ERROR.into());
    };

    let other_patterns: Vec<&str> = lines[start + 1..end]
        .iter()
        .copied()
        .filter(|line| line_text(line) != pattern)
        .collect();

    let mut updated = String::with_capacity(content.len());
    for line in &lines[..start] {
        updated.push_str(line);
    }
    if !other_patterns.is_empty() {
        // Other projects still use the block; keep it with their lines.
        updated.push_str(lines[start]);
        for line in other_patterns {
            updated.push_str(line);
        }
        updated.push_str(lines[end]);
    }
    for line in &lines[end + 1..] {
        updated.push_str(line);
    }
    write_exclude(&git.exclude_path, &updated)
}
