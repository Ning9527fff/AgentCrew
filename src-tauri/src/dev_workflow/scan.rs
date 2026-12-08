//! Read-only scan of a project directory: languages, their commands, project
//! documents and existing collaboration files. Symlinks are never followed.

use serde::{Deserialize, Serialize};
use std::path::Path;

const ROOT_UNREADABLE_ERROR: &str = "项目目录不存在或不可读。";

/// Upper bound on the direct subdirectories inspected, so a directory with
/// thousands of entries cannot make the scan slow.
const MAX_SUBDIRS: usize = 200;
const MAX_DOCS: usize = 20;
/// Larger manifests are treated as having no scripts and no matching text.
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// Dependency, build output and cache directories that hold no project sources.
const SKIPPED_DIR_NAMES: [&str; 9] = [
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    "vendor",
    "venv",
    "coverage",
    "__pycache__",
];
/// Conventional source directories, in the order they are reported.
const SOURCE_DIR_NAMES: [&str; 9] = [
    "src",
    "tests",
    "test",
    "lib",
    "app",
    "cmd",
    "internal",
    "pkg",
    "migrations",
];
const COLLAB_FILES: [&str; 5] = [
    "AGENTS.md",
    "CLAUDE.md",
    "CONTRIBUTING.md",
    ".agents",
    ".cursor/rules",
];

const GIT_ENTRY: &str = ".git";
const DOCS_DIR: &str = "docs";
const DOC_EXTENSION: &str = ".md";
/// The characters a safe name may hold besides letters and digits.
const SAFE_NAME_PUNCTUATION: [char; 3] = ['.', '_', '-'];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScanLanguage {
    pub name: String,
    pub id: String,
    /// Project-relative, '/' separated.
    pub dirs: Vec<String>,
    pub build_cmd: Option<String>,
    pub test_cmd: Option<String>,
    pub format_cmd: Option<String>,
    pub lint_cmd: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScanSummary {
    /// `<root>/.git` exists, as a directory or as a file.
    pub is_git: bool,
    pub languages: Vec<ScanLanguage>,
    /// Project-relative paths of `docs/*.md`.
    pub docs: Vec<String>,
    /// Existing collaboration files found at the root.
    pub collab_files: Vec<String>,
}

/// A language found in one directory. Commands are written as they are run from
/// inside that directory.
struct DetectedLanguage {
    name: &'static str,
    id: &'static str,
    build: Option<String>,
    test: Option<String>,
    format: Option<String>,
    lint: Option<String>,
}

pub(super) fn scan_project(root: &Path) -> Result<ScanSummary, String> {
    let subdir_names = list_subdir_names(root)?;

    let mut languages = Vec::new();
    merge_languages(&mut languages, scan_dir(root, None));
    for name in &subdir_names {
        merge_languages(&mut languages, scan_dir(&root.join(name), Some(name)));
    }

    Ok(ScanSummary {
        is_git: exists_below(root, GIT_ENTRY),
        languages,
        docs: list_docs(root),
        collab_files: COLLAB_FILES
            .iter()
            .filter(|relative_path| exists_below(root, relative_path))
            .map(|relative_path| (*relative_path).to_owned())
            .collect(),
    })
}

fn is_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
}

fn is_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// Tells whether every component of `relative_path` exists below `root` and none
/// of them is a symlink.
fn exists_below(root: &Path, relative_path: &str) -> bool {
    let mut path = root.to_path_buf();
    relative_path.split('/').all(|component| {
        path.push(component);
        std::fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.file_type().is_symlink())
    })
}

/// Tells whether a directory or file name found in the scanned project can be
/// written into the specification as it is. These names are untrusted input
/// that ends up in Markdown and in commands agents are told to run, so a name
/// with any other character is skipped instead of escaped. A leading hyphen is
/// rejected because a command would read the name as an option.
fn is_safe_name(name: &str) -> bool {
    let has_only_safe_chars = name
        .chars()
        .all(|character| character.is_alphanumeric() || SAFE_NAME_PUNCTUATION.contains(&character));
    has_only_safe_chars && !name.starts_with('-')
}

/// Names of the direct subdirectories to inspect, sorted by name. Hidden
/// directories, directories without project sources, names that are not valid
/// UTF-8 and names that are not safe are left out before the limit is applied.
fn list_subdir_names(root: &Path) -> Result<Vec<String>, String> {
    let entries = std::fs::read_dir(root).map_err(|_| ROOT_UNREADABLE_ERROR.to_owned())?;

    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| ROOT_UNREADABLE_ERROR.to_owned())?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if name.starts_with('.') || SKIPPED_DIR_NAMES.contains(&name) || !is_safe_name(name) {
            continue;
        }
        if is_dir(&entry.path()) {
            names.push(name.to_owned());
        }
    }

    names.sort_unstable();
    names.truncate(MAX_SUBDIRS);
    Ok(names)
}

/// Languages found in `dir`. `relative_dir` is `None` for the project root and
/// the directory name for a direct subdirectory. The name goes into the commands
/// unquoted, which is only sound because `list_subdir_names` keeps safe names.
fn scan_dir(dir: &Path, relative_dir: Option<&str>) -> Vec<ScanLanguage> {
    let dirs = source_dirs(dir, relative_dir);
    let command_text = |command: Option<String>| {
        command.map(|command| match relative_dir {
            Some(relative_dir) => format!("`cd {relative_dir} && {command}`"),
            None => format!("`{command}`"),
        })
    };

    detect_languages(dir)
        .into_iter()
        .map(|language| ScanLanguage {
            name: language.name.to_owned(),
            id: language.id.to_owned(),
            dirs: dirs.clone(),
            build_cmd: command_text(language.build),
            test_cmd: command_text(language.test),
            format_cmd: command_text(language.format),
            lint_cmd: command_text(language.lint),
        })
        .collect()
}

fn source_dirs(dir: &Path, relative_dir: Option<&str>) -> Vec<String> {
    let found: Vec<String> = SOURCE_DIR_NAMES
        .iter()
        .filter(|name| is_dir(&dir.join(name)))
        .map(|name| match relative_dir {
            Some(relative_dir) => format!("{relative_dir}/{name}"),
            None => (*name).to_owned(),
        })
        .collect();

    if found.is_empty() {
        vec![relative_dir.unwrap_or(".").to_owned()]
    } else {
        found
    }
}

/// Adds `found` to `languages`. A language already known keeps its commands and
/// gains the directories it did not have yet.
fn merge_languages(languages: &mut Vec<ScanLanguage>, found: Vec<ScanLanguage>) {
    for language in found {
        match languages.iter_mut().find(|known| known.id == language.id) {
            Some(known) => {
                for dir in language.dirs {
                    if !known.dirs.contains(&dir) {
                        known.dirs.push(dir);
                    }
                }
            }
            None => languages.push(language),
        }
    }
}

/// Languages identified by the build files in `dir`, in a fixed order.
fn detect_languages(dir: &Path) -> Vec<DetectedLanguage> {
    let has_file = |name: &str| is_file(&dir.join(name));
    let mut detected = Vec::new();

    if has_file("Cargo.toml") {
        let has_rustfmt_config = has_file("rustfmt.toml") || has_file(".rustfmt.toml");
        let has_clippy_config = has_file("clippy.toml") || has_file(".clippy.toml");
        detected.push(DetectedLanguage {
            name: "Rust",
            id: "rust",
            build: Some("cargo check".to_owned()),
            test: Some("cargo test".to_owned()),
            format: has_rustfmt_config.then(|| "cargo fmt".to_owned()),
            lint: has_clippy_config.then(|| "cargo clippy".to_owned()),
        });
    }

    if has_file("package.json") {
        detected.push(detect_node_language(dir));
    }

    if has_file("go.mod") {
        detected.push(DetectedLanguage {
            name: "Go",
            id: "go",
            build: Some("go build ./...".to_owned()),
            test: Some("go test ./...".to_owned()),
            format: Some("gofmt -l .".to_owned()),
            lint: Some("go vet ./...".to_owned()),
        });
    }

    if has_file("pyproject.toml") || has_file("setup.py") || has_file("requirements.txt") {
        let pyproject = read_manifest(&dir.join("pyproject.toml")).unwrap_or_default();
        let uses_ruff = pyproject.contains("[tool.ruff");
        detected.push(DetectedLanguage {
            name: "Python",
            id: "python",
            build: None,
            test: pyproject.contains("pytest").then(|| "pytest".to_owned()),
            format: uses_ruff.then(|| "ruff format .".to_owned()),
            lint: uses_ruff.then(|| "ruff check .".to_owned()),
        });
    }

    if has_file("pom.xml") {
        detected.push(DetectedLanguage {
            name: "Java",
            id: "java",
            build: Some("mvn -q compile".to_owned()),
            test: Some("mvn -q test".to_owned()),
            format: None,
            lint: None,
        });
    } else if has_file("build.gradle") || has_file("build.gradle.kts") {
        detected.push(DetectedLanguage {
            name: "Java",
            id: "java",
            build: Some("./gradlew build".to_owned()),
            test: Some("./gradlew test".to_owned()),
            format: None,
            lint: None,
        });
    }

    detected
}

fn detect_node_language(dir: &Path) -> DetectedLanguage {
    let has_file = |name: &str| is_file(&dir.join(name));
    let (name, id) = if has_file("tsconfig.json") {
        ("TypeScript", "typescript")
    } else {
        ("JavaScript", "javascript")
    };
    let package_manager = if has_file("pnpm-lock.yaml") {
        "pnpm"
    } else if has_file("yarn.lock") {
        "yarn"
    } else {
        "npm"
    };

    let scripts = package_scripts(dir);
    let script_command =
        |script: &str, command: String| scripts.contains_key(script).then_some(command);

    DetectedLanguage {
        name,
        id,
        build: script_command("build", format!("{package_manager} run build")),
        test: script_command("test", format!("{package_manager} test")),
        format: script_command("format", format!("{package_manager} run format")),
        lint: script_command("lint", format!("{package_manager} run lint")),
    }
}

/// The `scripts` object of `package.json`; empty when the file is too large,
/// cannot be parsed or has no such object.
fn package_scripts(dir: &Path) -> serde_json::Map<String, serde_json::Value> {
    read_manifest(&dir.join("package.json"))
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|package| package.get("scripts")?.as_object().cloned())
        .unwrap_or_default()
}

/// Reads a manifest as text. Returns `None` when it is not a regular file, is
/// larger than `MAX_MANIFEST_BYTES`, cannot be read or is not valid UTF-8; the
/// caller then treats the manifest as having no scripts and no matching text.
fn read_manifest(path: &Path) -> Option<String> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// Project-relative paths of the Markdown files directly under `docs/`. A
/// `docs/` that is missing, unreadable or a symlink gives an empty list: the
/// documents only seed the default configuration, so their absence does not
/// fail the scan.
fn list_docs(root: &Path) -> Vec<String> {
    let docs_dir = root.join(DOCS_DIR);
    if !is_dir(&docs_dir) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(&docs_dir) else {
        return Vec::new();
    };

    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter(|name| is_listable_doc_name(name) && is_file(&docs_dir.join(name)))
        .collect();
    names.sort_unstable();
    names.truncate(MAX_DOCS);

    names
        .into_iter()
        .map(|name| format!("{DOCS_DIR}/{name}"))
        .collect()
}

fn is_listable_doc_name(name: &str) -> bool {
    // A file named just ".md" has no name to show for the document.
    let has_name = name
        .strip_suffix(DOC_EXTENSION)
        .is_some_and(|stem| !stem.is_empty());

    has_name && is_safe_name(name)
}
