use crate::process::BoundedOutput;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Subdirectories under the user's home directory commonly populated by `uv tool`, `pipx`, or `pip --user`.
const HOME_CLI_BIN_SUBDIRS: &[&str] = &[
    ".local/bin",
    ".local/share/uv/tools/trae-agent/bin",
    ".local/share/uv/tools/trae-agent/Scripts",
    ".local/pipx/venvs/trae-agent/bin",
    ".local/pipx/venvs/trae-agent/Scripts",
    "AppData/Local/pipx/pipx/venvs/trae-agent/Scripts",
];

/// Credential-like substrings rejected even if misplaced under a `model` field in `trae_config.yaml`.
const FORBIDDEN_MODEL_SUBSTRINGS: &[&str] = &[
    "sk-", "ak-", "ark-", "bearer ", "api_key", "secret", "token",
];

#[derive(Clone, Debug)]
pub(crate) enum TraeSurface {
    Cli {
        executable: PathBuf,
        version: String,
        config_models: Vec<Value>,
    },
    DesktopIde {
        edition: &'static str,
        app_path: PathBuf,
        launcher: Option<PathBuf>,
        version: String,
    },
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WindowsProgramRoots<'a> {
    pub local_app_data: Option<&'a Path>,
    pub program_files: Option<&'a Path>,
    pub program_files_x86: Option<&'a Path>,
}

fn trim_yaml_scalar(raw_value: &str) -> &str {
    raw_value.trim().trim_matches(['"', '\'']).trim()
}

fn is_safe_model_identifier(candidate: &str) -> bool {
    if candidate.is_empty() || candidate.len() > 96 {
        return false;
    }

    let lowered = candidate.to_ascii_lowercase();
    if FORBIDDEN_MODEL_SUBSTRINGS
        .iter()
        .any(|forbidden| lowered.contains(forbidden))
    {
        return false;
    }

    candidate
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-_./:[]".contains(&byte))
}

/// Extracts model names from `trae_config.yaml` via a strict `model` / `models` whitelist,
/// never reading or storing `api_key`, `token`, or any credential fields.
pub(crate) fn parse_trae_config_models(yaml_content: &str) -> Vec<Value> {
    let mut in_models_section = false;
    let mut in_models_list = false;
    let mut model_names: Vec<String> = Vec::new();

    for raw_line in yaml_content.lines() {
        let code_part = raw_line.split('#').next().unwrap_or("");
        let trimmed = code_part.trim();
        let indent = code_part.bytes().take_while(|byte| *byte == b' ').count();

        let candidate = match trimmed.split_once(':') {
            Some((raw_key, _)) if indent == 0 => {
                let section_key = trim_yaml_scalar(raw_key);
                in_models_section = section_key == "models" || section_key == "model_providers";
                in_models_list = section_key == "models";
                ""
            }
            Some((raw_key, raw_val))
                if in_models_section
                    && trim_yaml_scalar(raw_key.trim_start_matches("- ")) == "model" =>
            {
                trim_yaml_scalar(raw_val)
            }
            None if indent > 0 && in_models_list => {
                trim_yaml_scalar(trimmed.strip_prefix("- ").unwrap_or(""))
            }
            _ => "",
        };

        if is_safe_model_identifier(candidate)
            && !model_names.iter().any(|existing| existing == candidate)
        {
            model_names.push(candidate.to_owned());
        }
    }

    model_names
        .into_iter()
        .enumerate()
        .map(|(index, model_id)| {
            super::model_catalog_item(&model_id, &model_id, "来自 trae_config.yaml", index == 0)
        })
        .collect()
}

/// Collects trusted `trae_config.yaml` locations from an explicit local override and user home directories,
/// intentionally ignoring relative CWD files so untrusted project folders cannot inject model catalogs.
fn candidate_config_paths(
    explicit_config_file: Option<&Path>,
    home_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(explicit) = explicit_config_file {
        paths.push(explicit.to_path_buf());
    }
    if let Some(home) = home_dir {
        paths.push(home.join(".trae/trae_config.yaml"));
        paths.push(home.join(".trae-cn/trae_config.yaml"));
        paths.push(home.join(".config/trae/trae_config.yaml"));
    }
    paths
}

fn load_cli_models(explicit_config_file: Option<&Path>, home_dir: Option<&Path>) -> Vec<Value> {
    for config_path in candidate_config_paths(explicit_config_file, home_dir) {
        if !config_path.is_file() {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&config_path) else {
            continue;
        };
        let parsed = parse_trae_config_models(&content);
        if !parsed.is_empty() {
            return parsed;
        }
    }
    super::default_trae_models()
}

fn read_desktop_ide_version(app_path: &Path) -> String {
    let plist_content =
        std::fs::read_to_string(app_path.join("Contents/Info.plist")).unwrap_or_default();
    let plist_version = plist_content
        .split("<key>CFBundleShortVersionString</key>")
        .nth(1)
        .and_then(|after_key| {
            after_key
                .split("<string>")
                .nth(1)?
                .split("</string>")
                .next()
        })
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);

    if let Some(version) = plist_version {
        return version;
    }

    let package_content =
        std::fs::read_to_string(app_path.join("resources/app/package.json")).unwrap_or_default();
    let package_version = serde_json::from_str::<Value>(&package_content)
        .ok()
        .and_then(|doc| doc["version"].as_str().map(str::trim).map(str::to_owned))
        .filter(|value| !value.is_empty());

    package_version.unwrap_or_else(|| "desktop".into())
}

pub(crate) fn discover_trae_in(
    explicit_cli_bin: Option<&Path>,
    explicit_config_file: Option<&Path>,
    path_dirs: &[PathBuf],
    home_dir: Option<&Path>,
    macos_apps_dir: Option<&Path>,
    windows_roots: WindowsProgramRoots<'_>,
    is_windows: bool,
) -> Result<TraeSurface, String> {
    // Phase 1: probe headless `trae-cli` candidates first.
    let mut cli_candidates: Vec<PathBuf> = Vec::new();
    let mut search_dirs: Vec<PathBuf> = Vec::new();

    if let Some(explicit) = explicit_cli_bin {
        cli_candidates.push(explicit.to_path_buf());
        search_dirs.push(explicit.to_path_buf());
    }
    search_dirs.extend_from_slice(path_dirs);

    if let Some(home) = home_dir {
        for relative_dir in HOME_CLI_BIN_SUBDIRS {
            search_dirs.push(home.join(relative_dir));
        }
    }
    if !is_windows {
        search_dirs.push(PathBuf::from("/opt/homebrew/bin"));
        search_dirs.push(PathBuf::from("/usr/local/bin"));
    }

    let binary_names: &[&str] = if is_windows {
        &["trae-cli.exe", "trae-cli.cmd"]
    } else {
        &["trae-cli"]
    };
    for directory in &search_dirs {
        for binary_name in binary_names {
            cli_candidates.push(directory.join(binary_name));
        }
    }

    for candidate_path in cli_candidates {
        if !candidate_path.is_file() {
            continue;
        }
        let executable = candidate_path.canonicalize().unwrap_or(candidate_path);
        let mut command = crate::gemini::command(&executable);
        let Ok(output) = command.arg("--version").bounded_output() else {
            continue;
        };
        if !output.status.success() {
            continue;
        }

        let stdout_text = String::from_utf8_lossy(&output.stdout);
        let first_line = stdout_text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("");
        let parsed_version = first_line
            .rsplit([' ', ','])
            .next()
            .unwrap_or(first_line)
            .trim_start_matches('v');

        if !parsed_version.is_empty() {
            let config_models = load_cli_models(explicit_config_file, home_dir);
            return Ok(TraeSurface::Cli {
                executable,
                version: parsed_version.to_owned(),
                config_models,
            });
        }
    }

    // Phase 2: fall back to installed `Trae CN` / `Trae` Desktop IDE bundles.
    let home_apps_dir = home_dir.map(|home| home.join("Applications"));
    let mut ide_candidates: Vec<(&'static str, PathBuf)> = Vec::new();

    for (root_opt, cn_subpath, intl_subpath) in [
        (macos_apps_dir, "Trae CN.app", "Trae.app"),
        (home_apps_dir.as_deref(), "Trae CN.app", "Trae.app"),
        (
            windows_roots.local_app_data,
            "Programs/Trae CN",
            "Programs/Trae",
        ),
        (windows_roots.program_files, "Trae CN", "Trae"),
        (windows_roots.program_files_x86, "Trae CN", "Trae"),
    ] {
        if let Some(base_dir) = root_opt {
            ide_candidates.push(("Trae CN", base_dir.join(cn_subpath)));
            ide_candidates.push(("Trae", base_dir.join(intl_subpath)));
        }
    }

    for program_root in [windows_roots.program_files, windows_roots.program_files_x86]
        .into_iter()
        .flatten()
    {
        let Ok(entries) = std::fs::read_dir(program_root) else {
            continue;
        };
        for entry in entries.flatten() {
            let entry_path = entry.path();
            if !entry_path.is_dir() {
                continue;
            }
            let folder_name = entry_path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if let Some(suffix) = folder_name.strip_prefix("Trae") {
                let edition = if suffix.starts_with(" CN") {
                    "Trae CN"
                } else {
                    "Trae"
                };
                ide_candidates.push((edition, entry_path));
            }
        }
    }

    for (edition, app_path) in ide_candidates {
        if !app_path.is_dir() {
            continue;
        }

        let launcher_candidates = [
            app_path.join("Contents/Resources/app/bin/trae"),
            app_path.join(format!("Contents/MacOS/{edition}")),
            app_path.join("bin/trae.cmd"),
            app_path.join(format!("{edition}.exe")),
        ];
        let launcher = launcher_candidates
            .into_iter()
            .find(|candidate| candidate.is_file());
        let version = read_desktop_ide_version(&app_path);

        return Ok(TraeSurface::DesktopIde {
            edition,
            app_path,
            launcher,
            version,
        });
    }

    Err("runtime_not_found：未在本机检测到 trae-cli 或 Trae 桌面版。".into())
}

pub(crate) fn discover_trae() -> Result<TraeSurface, String> {
    let env_path = |key: &str| std::env::var_os(key).map(PathBuf::from);

    // Explicit local overrides only, never accepted from remote HTTP or relay payloads.
    let explicit_cli_bin = env_path("AI_GENT_TRAE_CLI_BIN");
    let explicit_config_file = env_path("AI_GENT_TRAE_CONFIG_FILE");
    let home_dir = env_path("HOME").or_else(|| env_path("USERPROFILE"));

    let mut path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .collect();
    if let Some(pipx_bin) = env_path("PIPX_BIN_DIR") {
        path_dirs.push(pipx_bin);
    }

    let local_app_data = env_path("LOCALAPPDATA");
    let program_files = env_path("ProgramFiles");
    let program_files_x86 = env_path("ProgramW6432");
    let windows_roots = WindowsProgramRoots {
        local_app_data: local_app_data.as_deref(),
        program_files: program_files.as_deref(),
        program_files_x86: program_files_x86.as_deref(),
    };
    let macos_apps_dir = if cfg!(windows) {
        None
    } else {
        Some(Path::new("/Applications"))
    };

    discover_trae_in(
        explicit_cli_bin.as_deref(),
        explicit_config_file.as_deref(),
        &path_dirs,
        home_dir.as_deref(),
        macos_apps_dir,
        windows_roots,
        cfg!(windows),
    )
}
