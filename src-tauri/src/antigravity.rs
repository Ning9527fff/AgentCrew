use crate::gemini::{self, AcpFlavor, Installation, Launch};
use crate::{process::BoundedOutput, storage::Store};
use serde_json::Value;
use std::ops::Deref;
use std::path::{Path, PathBuf};

/// Collects candidate `agy` / `agy.exe` paths in priority order, covering macOS `.app` bundles,
/// Windows `[LOCALAPPDATA, ProgramFiles, ProgramW6432]`, and Unix GUI fallback bin directories.
pub(crate) fn candidate_agy_paths(
    explicit_bin: Option<&Path>,
    path_dirs: &[PathBuf],
    home_dir: Option<&Path>,
    macos_apps_dir: Option<&Path>,
    win_roots: [Option<&Path>; 3],
    is_windows: bool,
) -> Vec<PathBuf> {
    let bin = if is_windows { "agy.exe" } else { "agy" };
    let mut out = Vec::new();
    let mut push = |p: PathBuf| (!out.contains(&p)).then(|| out.push(p));
    if let Some(explicit) = explicit_bin {
        push(explicit.to_path_buf());
        push(explicit.join(bin));
    }
    for dir in path_dirs {
        push(dir.join(bin));
    }
    if let Some(home) = home_dir {
        for rel in [
            ".gemini/antigravity/bin",
            "Library/Application Support/Antigravity/bin",
            ".local/bin",
        ] {
            push(home.join(rel).join(bin));
        }
    }
    let app_bin = "Antigravity.app/Contents/Resources/app/bin";
    let home_apps = home_dir.map(|h| h.join("Applications"));
    for (base, rel) in [
        (macos_apps_dir, app_bin),
        (home_apps.as_deref(), app_bin),
        (win_roots[0], "Programs/Antigravity/bin"),
        (win_roots[1], "Antigravity/bin"),
        (win_roots[2], "Antigravity/bin"),
    ] {
        if let Some(root) = base {
            push(root.join(rel).join(bin));
        }
    }
    if !is_windows {
        for dir in ["/opt/homebrew/bin", "/usr/local/bin"] {
            push(Path::new(dir).join(bin));
        }
    }
    out
}

pub(crate) fn find_installation_from_candidates(list: &[PathBuf]) -> Result<Installation, String> {
    for item in list.iter().filter(|p| p.is_file()) {
        let executable = item.canonicalize().unwrap_or_else(|_| item.clone());
        let mut cmd = gemini::command(&executable);
        let Ok(out) = cmd.arg("--version").bounded_output() else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty()) else {
            continue;
        };
        let raw = line
            .strip_prefix("Antigravity ")
            .or_else(|| line.strip_prefix("antigravity "));
        let ver = raw.unwrap_or(line).trim().trim_start_matches('v');
        if !ver.is_empty() {
            return Ok(Installation {
                launch: Launch::Agy(executable.clone()),
                executable,
                version: ver.to_owned(),
            });
        }
    }
    Err("runtime_not_found：未发现 Antigravity CLI (agy)，请确认已安装 Antigravity。".into())
}

pub(crate) fn find_installation() -> Result<Installation, String> {
    let env_p = |k: &str| std::env::var_os(k).map(PathBuf::from);
    // Explicit local override only, never accepted from remote HTTP or relay payloads.
    let exp = env_p("AI_GENT_ANTIGRAVITY_BIN");
    let raw_path = std::env::var_os("PATH");
    let paths: Vec<_> = raw_path.iter().flat_map(std::env::split_paths).collect();
    let home = env_p("HOME").or_else(|| env_p("USERPROFILE"));
    let [l, pf, w64] = ["LOCALAPPDATA", "ProgramFiles", "ProgramW6432"].map(env_p);
    let win = [l.as_deref(), pf.as_deref(), w64.as_deref()];
    let apps = (!cfg!(windows)).then(|| Path::new("/Applications"));
    let (e, h) = (exp.as_deref(), home.as_deref());
    find_installation_from_candidates(&candidate_agy_paths(e, &paths, h, apps, win, cfg!(windows)))
}

pub struct Runtime(gemini::Runtime);

impl Default for Runtime {
    fn default() -> Self {
        Self(gemini::Runtime::new_antigravity())
    }
}

impl Deref for Runtime {
    type Target = gemini::Runtime;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub fn session(store: &Store, conversation: &str) -> Result<Value, String> {
    gemini::session_for(store, conversation, AcpFlavor::Antigravity)
}

pub fn recover(store: &Store) -> Result<(), String> {
    gemini::recover_for(store, AcpFlavor::Antigravity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{agents, project_sessions, providers, storage::MIGRATIONS};

    #[test]
    fn migration_039_upgrades_v38_creates_tables_and_resets_hijacked_gemini_row() {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("upgrade_38.sqlite");
        let raw = rusqlite::Connection::open(&db).unwrap();
        for sql in &MIGRATIONS[..38] {
            raw.execute_batch(sql).unwrap();
        }
        let ins = "INSERT INTO agents(id,display_name,provider_kind,runtime_kind,registration_state,availability,enabled,source,runtime_version,executable_path) VALUES('gemini','Gemini','gemini','gemini-cli-acp','active','ready',1,'auto','1.2.0','/Applications/Antigravity.app/Contents/Resources/app/bin/agy')";
        raw.execute(ins, []).unwrap();
        drop(raw);

        let store = Store::open(db).unwrap();
        let conn = store.connect().unwrap();
        let q_ver = "PRAGMA user_version";
        let ver: u32 = conn.query_row(q_ver, [], |r| r.get(0)).unwrap();
        assert_eq!(ver, 39);
        let tbl_sql = "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1";
        for tbl in ["antigravity_sessions", "trae_sessions"] {
            let cnt: i64 = conn.query_row(tbl_sql, [tbl], |r| r.get(0)).unwrap();
            assert_eq!(cnt, 1);
        }
        let row_sql = "SELECT availability, executable_path FROM agents WHERE id='gemini'";
        let (av, ex): (String, Option<String>) = conn
            .query_row(row_sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((av.as_str(), ex), ("checking", None));
        let mut rd = std::fs::read_dir(temp.path()).unwrap();
        assert!(rd.any(|e| e.unwrap().file_name().to_string_lossy().contains("v38-")));
    }

    #[cfg(unix)]
    #[test]
    fn discovers_app_bundle_without_path_and_coexists_with_gemini_without_hijack() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let rel = "Antigravity.app/Contents/Resources/app/bin";
        let bin_dir = temp.path().join(rel);
        std::fs::create_dir_all(&bin_dir).unwrap();
        let agy = bin_dir.join("agy");
        std::fs::write(&agy, "#!/bin/sh\necho 'Antigravity v1.20.4'\n").unwrap();
        std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755)).unwrap();

        let list = candidate_agy_paths(None, &[], None, Some(temp.path()), [None; 3], false);
        assert!(list.contains(&PathBuf::from("/opt/homebrew/bin/agy")));
        assert!(list.contains(&PathBuf::from("/usr/local/bin/agy")));
        let install = find_installation_from_candidates(&list).unwrap();
        assert_eq!(install.version, "1.20.4");
        assert_eq!(install.executable, agy.canonicalize().unwrap());
        assert!(gemini::Installation::find_gemini_cli_in(&[bin_dir], None, None).is_err());
        assert!(providers::resolve("gemini").is_ok() && providers::resolve("antigravity").is_ok());

        let (p0, p1, p2) = (Path::new("C:/L"), Path::new("C:/PF"), Path::new("C:/W64"));
        let win = candidate_agy_paths(None, &[], None, None, [Some(p0), Some(p1), Some(p2)], true);
        assert!(win.contains(&PathBuf::from("C:/L/Programs/Antigravity/bin/agy.exe")));
        assert!(win.contains(&PathBuf::from("C:/PF/Antigravity/bin/agy.exe")));
        assert!(win.contains(&PathBuf::from("C:/W64/Antigravity/bin/agy.exe")));
    }

    #[test]
    fn mention_targets_include_chinese_alias_for_antigravity_members() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("mentions.sqlite")).unwrap();
        let ins = "INSERT INTO agents(id,display_name,provider_kind,runtime_kind,registration_state,availability,enabled,source) VALUES('antigravity','Antigravity','antigravity','antigravity-acp','active','ready',1,'auto')";
        store.connect().unwrap().execute(ins, []).unwrap();
        let members = ["antigravity".to_owned(), "codex".to_owned()];
        let targets = agents::mention_targets(&store, &members).unwrap();
        for alias in ["@antigravity", "@Antigravity", "@反重力"] {
            assert!(targets.contains(&(alias.to_owned(), "antigravity".to_owned())));
        }

        let proj_dir = temp.path().join("proj");
        std::fs::create_dir(&proj_dir).unwrap();
        let proj = store.add_project(proj_dir.to_str().unwrap()).unwrap();
        let sess = store.create_project_session(&proj.id, "ag").unwrap();
        let rt = agents::binding(&store, "antigravity", &sess.id).unwrap();
        let run_sql = "INSERT INTO antigravity_sessions(conversation_id,thread_id,status) VALUES(?1,'t1','running')";
        store.connect().unwrap().execute(run_sql, [&rt]).unwrap();
        let mut conn = store.connect().unwrap();
        assert!(project_sessions::session_busy(&conn.transaction().unwrap(), &sess.id).unwrap());
        drop(conn);
        let list = store.project_sessions(&proj.id).unwrap();
        let found = list.iter().find(|s| s.id == sess.id).unwrap();
        assert_eq!(found.status.as_deref(), Some("running"));
    }
}
