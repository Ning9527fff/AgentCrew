use super::mcp_bridge::{
    complete_bridge_task, enqueue_bridge_turn, is_mcp_bridge_installed, resolve_mcp_path,
    update_mcp_config, McpConnectionArgs, McpServerInstall,
};
use super::mcp_stdio::{
    bridge_runtime_file_path, handle_mcp_request, resolve_bridge_credentials,
    validate_loopback_endpoint, write_bridge_runtime_file, BridgeCredentials, McpBridgeTarget,
};
use super::{
    discover_trae_in, parse_trae_config_models, session, CliRunner, TraeSurface, TurnRequest,
    WindowsProgramRoots,
};
use crate::storage::Store;
use axum::serve::Listener;
use rusqlite::params;
use serde_json::{json, Value};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::mpsc;

struct MemoryListener {
    receiver: mpsc::Receiver<DuplexStream>,
}

impl Listener for MemoryListener {
    type Io = DuplexStream;
    type Addr = ();

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.receiver.recv().await {
            Some(stream) => (stream, ()),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> tokio::io::Result<Self::Addr> {
        Ok(())
    }
}

async fn send_raw_http(
    sender: &mpsc::Sender<DuplexStream>,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let (mut client_io, server_io) = tokio::io::duplex(64 * 1024);
    sender.send(server_io).await.unwrap();

    let mut request_head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:19876\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (header_name, header_value) in extra_headers {
        request_head.push_str(&format!("{header_name}: {header_value}\r\n"));
    }
    if !body.is_empty() {
        request_head.push_str("Content-Type: application/json\r\n");
    }
    request_head.push_str("\r\n");

    client_io.write_all(request_head.as_bytes()).await.unwrap();
    if !body.is_empty() {
        client_io.write_all(body.as_bytes()).await.unwrap();
    }
    client_io.flush().await.unwrap();

    let mut raw_response = Vec::new();
    client_io.read_to_end(&mut raw_response).await.unwrap();
    let response_text = String::from_utf8_lossy(&raw_response);
    let (headers_part, payload_part) = response_text.split_once("\r\n\r\n").unwrap();
    let status_code: u16 = headers_part
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();

    (status_code, payload_part.to_owned())
}

struct TestFixture {
    temp_dir: tempfile::TempDir,
    store: Store,
}

fn create_fixture() -> TestFixture {
    let temp_dir = tempfile::tempdir().unwrap();
    let workspace_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&workspace_dir).unwrap();

    let store = Store::open(temp_dir.path().join("test.sqlite")).unwrap();
    let workspace_str = workspace_dir
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let connection = store.connect().unwrap();
    let insert_sql = "INSERT INTO conversations(id,project_id,workspace_path) VALUES(?1,NULL,?2)";
    connection
        .execute(insert_sql, params!["conv-cli", workspace_str])
        .unwrap();
    connection
        .execute(insert_sql, params!["conv-cancel", workspace_str])
        .unwrap();
    connection
        .execute(insert_sql, params!["conv-ide", workspace_str])
        .unwrap();
    drop(connection);

    TestFixture { temp_dir, store }
}

#[cfg(unix)]
fn write_executable(script_path: &Path, script_body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(script_path, script_body).unwrap();
    std::fs::set_permissions(script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn trae_config_parser_extracts_models_and_ignores_api_keys_and_tokens() {
    let yaml = r#"
model_providers:
  doubao:
    api_key: "sk-secret-do-not-read-12345"
    token: "ark-private-token"
    model: "doubao-seed-1.6"
  poisoned:
    model: "sk-leaked-credential"
models:
  - deepseek-v3
  - claude-sonnet-4-20250514
"#;

    let models = parse_trae_config_models(yaml);
    let model_ids: Vec<&str> = models
        .iter()
        .filter_map(|item| item["model"].as_str())
        .collect();

    assert_eq!(
        model_ids,
        vec!["doubao-seed-1.6", "deepseek-v3", "claude-sonnet-4-20250514"]
    );
    assert_eq!(models[0]["isDefault"], json!(true));

    let dumped = serde_json::to_string(&models).unwrap();
    assert!(!dumped.contains("sk-secret"));
    assert!(!dumped.contains("ark-private"));
}

#[cfg(unix)]
#[test]
fn discover_trae_prefers_cli_reads_home_configs_and_falls_back_to_desktop_editions() {
    let temp_dir = tempfile::tempdir().unwrap();
    let home_dir = temp_dir.path().join("home");
    let apps_dir = temp_dir.path().join("Applications");

    let cn_contents = apps_dir.join("Trae CN.app/Contents");
    std::fs::create_dir_all(&cn_contents).unwrap();
    std::fs::create_dir_all(apps_dir.join("Trae.app/Contents")).unwrap();
    let plist_xml =
        "<plist><dict><key>CFBundleShortVersionString</key><string>1.4.2</string></dict></plist>";
    std::fs::write(cn_contents.join("Info.plist"), plist_xml).unwrap();

    let detected_cn = discover_trae_in(
        None,
        None,
        &[],
        Some(&home_dir),
        Some(&apps_dir),
        WindowsProgramRoots::default(),
        false,
    )
    .unwrap();
    match detected_cn {
        TraeSurface::DesktopIde {
            edition, version, ..
        } => assert_eq!((edition, version.as_str()), ("Trae CN", "1.4.2")),
        TraeSurface::Cli { .. } => panic!("expected DesktopIde"),
    }

    std::fs::remove_dir_all(apps_dir.join("Trae CN.app")).unwrap();
    let detected_intl = discover_trae_in(
        None,
        None,
        &[],
        Some(&home_dir),
        Some(&apps_dir),
        WindowsProgramRoots::default(),
        false,
    )
    .unwrap();
    assert!(matches!(
        detected_intl,
        TraeSurface::DesktopIde {
            edition: "Trae",
            ..
        }
    ));

    let local_bin = home_dir.join(".local/bin");
    std::fs::create_dir_all(&local_bin).unwrap();
    std::fs::create_dir_all(home_dir.join(".trae-cn")).unwrap();
    std::fs::write(
        home_dir.join(".trae-cn/trae_config.yaml"),
        "models:\n  - glm-4.6\n",
    )
    .unwrap();
    write_executable(
        &local_bin.join("trae-cli"),
        "#!/bin/sh\necho 'trae-cli 0.5.1'\n",
    );

    let detected_cli = discover_trae_in(
        None,
        None,
        &[],
        Some(&home_dir),
        Some(&apps_dir),
        WindowsProgramRoots::default(),
        false,
    )
    .unwrap();
    match detected_cli {
        TraeSurface::Cli {
            version,
            config_models,
            ..
        } => {
            assert_eq!(version, "0.5.1");
            assert_eq!(config_models[0]["model"], json!("glm-4.6"));
        }
        TraeSurface::DesktopIde { .. } => panic!("expected Cli priority"),
    }
}

#[cfg(unix)]
#[test]
fn cli_runner_streams_trajectory_and_separates_leading_dash_prompt_with_double_dash() {
    let fixture = create_fixture();
    let fake_cli = fixture.temp_dir.path().join("fake-trae-cli");
    let script = r#"#!/bin/sh
SAW_SEP=0
PROMPT=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--trajectory-file" ]; then
    TRAJ="$2"
    shift 2
  elif [ "$1" = "--" ]; then
    SAW_SEP=1
    PROMPT="$2"
    break
  else
    shift
  fi
done
if [ "$SAW_SEP" != "1" ] || [ "$PROMPT" != "--check-project" ]; then
  echo "missing -- separator before prompt" >&2
  exit 2
fi
cat > "$TRAJ" <<'EOF'
{"agent_steps":[{"thought":"先检查目录结构","tool_calls":[{"call_id":"c1","name":"bash","arguments":{"command":"ls"}}],"tool_results":[{"call_id":"c1","result":"Cargo.toml","success":true}],"llm_response":{"usage":{"input_tokens":12,"output_tokens":6}}}],"final_result":"CLI 任务已执行完成。","success":true}
EOF
exit 0
"#;
    write_executable(&fake_cli, script);

    let runner = CliRunner::default();
    let started = runner
        .send_cli(
            &fixture.store,
            fake_cli,
            TurnRequest {
                conversation_id: "conv-cli",
                model: "doubao-seed-1.6",
                runtime_version: "0.5.1",
                role: "user",
                text: "--check-project",
                extra_context: None,
            },
        )
        .unwrap();
    assert_eq!(started["status"], json!("starting"));

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if session(&fixture.store, "conv-cli").unwrap()["status"] == "completed" {
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert_eq!(
        session(&fixture.store, "conv-cli").unwrap()["status"],
        json!("completed")
    );

    let connection = fixture.store.connect().unwrap();
    let mut statement = connection
        .prepare(
            "SELECT role,text FROM codex_messages \
             WHERE conversation_id='conv-cli' AND agent='trae' ORDER BY rowid",
        )
        .unwrap();
    let rows: Vec<(String, String)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();

    assert!(rows
        .iter()
        .any(|(role, text)| role == "thinking" && text.contains("先检查目录结构")));
    assert!(rows
        .iter()
        .any(|(role, text)| role == "tool" && text.contains("Cargo.toml")));
    assert!(rows
        .iter()
        .any(|(role, text)| role == "assistant" && text == "CLI 任务已执行完成。"));
    assert!(rows
        .iter()
        .any(|(role, text)| role == "task_end" && text == "completed"));
}

#[cfg(unix)]
#[test]
fn cli_runner_cancel_and_immediate_resend_keeps_new_process_job_and_blocks_stale_output() {
    let fixture = create_fixture();
    let gate_dir = fixture.temp_dir.path().join("gates");
    std::fs::create_dir_all(&gate_dir).unwrap();
    let turn1_ready = gate_dir.join("turn1.ready");
    let turn1_trapped = gate_dir.join("turn1.trapped");
    let turn2_started = gate_dir.join("turn2.started");
    let allow_turn2_finish = gate_dir.join("turn2.allow_finish");

    let fake_cli = fixture.temp_dir.path().join("fake-trae-race-cli");
    let script = format!(
        r#"#!/bin/sh
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--trajectory-file" ]; then
    TRAJ="$2"
    shift 2
  elif [ "$1" = "--" ]; then
    PROMPT="$2"
    break
  else
    shift
  fi
done
if [ "$PROMPT" = "turn-one" ]; then
  on_term() {{
    printf '%s' '{{"final_result":"STALE_TURN_1","success":true}}' > "$TRAJ"
    touch "{t1_trapped}"
    sleep 0.15
    exit 0
  }}
  trap on_term TERM
  touch "{t1_ready}"
  i=0
  while [ "$i" -lt 100 ]; do
    sleep 0.05
    i=$((i + 1))
  done
  exit 0
fi
touch "{t2_started}"
i=0
while [ ! -f "{t2_finish}" ] && [ "$i" -lt 100 ]; do
  sleep 0.05
  i=$((i + 1))
done
printf '%s' '{{"final_result":"FRESH_TURN_2","success":true}}' > "$TRAJ"
exit 0
"#,
        t1_ready = turn1_ready.display(),
        t1_trapped = turn1_trapped.display(),
        t2_started = turn2_started.display(),
        t2_finish = allow_turn2_finish.display(),
    );
    write_executable(&fake_cli, &script);

    let runner = std::sync::Arc::new(CliRunner::default());
    let turn_one = runner
        .send_cli(
            &fixture.store,
            fake_cli.clone(),
            TurnRequest {
                conversation_id: "conv-cancel",
                model: "doubao-seed-1.6",
                runtime_version: "0.5.1",
                role: "user",
                text: "turn-one",
                extra_context: None,
            },
        )
        .unwrap();
    let turn_one_id = turn_one["turn_id"].as_str().unwrap().to_owned();

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if turn1_ready.exists()
            && session(&fixture.store, "conv-cancel").unwrap()["status"] == "running"
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(turn1_ready.exists());
    assert_eq!(
        runner.tracked_turn_id("conv-cancel").as_deref(),
        Some(turn_one_id.as_str())
    );

    // Run `cancel` concurrently so Turn 2 can immediately start as soon as SQLite status flips to `cancelled`,
    // overlapping with Turn 1's 150ms SIGTERM handler and worker-thread exit.
    let runner_for_cancel = std::sync::Arc::clone(&runner);
    let cancel_store = Store {
        path: fixture.store.path.clone(),
    };
    let cancel_handle = std::thread::spawn(move || {
        runner_for_cancel
            .cancel(&cancel_store, "conv-cancel")
            .unwrap();
    });

    let cancel_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < cancel_deadline {
        if session(&fixture.store, "conv-cancel").unwrap()["status"] == "cancelled" {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        session(&fixture.store, "conv-cancel").unwrap()["status"],
        json!("cancelled")
    );

    let turn_two = runner
        .send_cli(
            &fixture.store,
            fake_cli,
            TurnRequest {
                conversation_id: "conv-cancel",
                model: "doubao-seed-1.6",
                runtime_version: "0.5.1",
                role: "user",
                text: "turn-two",
                extra_context: None,
            },
        )
        .unwrap();
    let turn_two_id = turn_two["turn_id"].as_str().unwrap().to_owned();

    cancel_handle.join().unwrap();

    let race_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < race_deadline {
        if turn2_started.exists()
            && runner.tracked_turn_id("conv-cancel").as_deref() == Some(turn_two_id.as_str())
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(turn1_trapped.exists());
    assert!(turn2_started.exists());

    // Give Turn 1's worker thread time to finish `child.wait()` while Turn 2 remains gated.
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(
        runner.tracked_turn_id("conv-cancel").as_deref(),
        Some(turn_two_id.as_str())
    );

    std::fs::write(&allow_turn2_finish, b"ok").unwrap();

    let finish_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < finish_deadline {
        if session(&fixture.store, "conv-cancel").unwrap()["status"] == "completed" {
            break;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    assert_eq!(
        session(&fixture.store, "conv-cancel").unwrap()["status"],
        json!("completed")
    );

    let connection = fixture.store.connect().unwrap();
    let mut statement = connection
        .prepare(
            "SELECT text FROM codex_messages \
             WHERE conversation_id='conv-cancel' AND role='assistant' AND agent='trae'",
        )
        .unwrap();
    let assistant_replies: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(assistant_replies, vec!["FRESH_TURN_2".to_owned()]);
}

#[test]
fn validate_loopback_endpoint_rejects_userinfo_bypass_localhost_and_non_http_urls() {
    assert_eq!(
        validate_loopback_endpoint("http://127.0.0.1:19876"),
        Ok("http://127.0.0.1:19876".to_owned())
    );
    assert_eq!(
        validate_loopback_endpoint("http://127.0.0.1:19876/"),
        Ok("http://127.0.0.1:19876".to_owned())
    );

    for rejected_url in [
        "http://127.0.0.1:80@evil.example",
        "http://127.0.0.1:19876@evil.example:8080",
        "http://user:secret@127.0.0.1:19876",
        "http://localhost:19876",
        "https://127.0.0.1:19876",
        "http://127.0.0.1",
        "http://127.0.0.1:19876/extra",
        "http://127.0.0.1:19876?query=1",
        "http://127.0.0.1:19876#frag",
    ] {
        assert!(
            validate_loopback_endpoint(rejected_url).is_err(),
            "expected {rejected_url} to be rejected"
        );
    }
}

#[test]
fn mcp_config_runtime_file_survives_restart_rotation_and_preserves_other_servers() {
    let temp_dir = tempfile::tempdir().unwrap();
    let home_dir = temp_dir.path().join("home");
    let app_data_dir = temp_dir.path().join("app-data");
    std::fs::create_dir_all(home_dir.join(".trae-cn")).unwrap();

    let runtime_file = bridge_runtime_file_path(&app_data_dir);
    write_bridge_runtime_file(&runtime_file, "http://127.0.0.1:18888", "token-run-1").unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&runtime_file)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let config_path = resolve_mcp_path(Some("Trae CN"), Some(&home_dir), None).unwrap();
    let original_json = r#"{"mcpServers":{"github":{"command":"npx","args":["-y","server-github"]}},"theme":"dark"}"#;
    std::fs::write(&config_path, original_json).unwrap();

    let backup_dir = app_data_dir.join("trae-mcp-backups");
    let relay_binary = temp_dir.path().join("agentcrew-relay");
    let install_spec = McpServerInstall {
        relay_binary: &relay_binary,
        connection: McpConnectionArgs::RuntimeFile(&runtime_file),
    };
    let backup_file = update_mcp_config(&config_path, &backup_dir, Some(&install_spec))
        .unwrap()
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&backup_file).unwrap(),
        original_json
    );

    let installed_doc: Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert_eq!(
        installed_doc["mcpServers"]["github"]["command"],
        json!("npx")
    );
    assert_eq!(
        installed_doc["mcpServers"]["agentcrew"]["args"],
        json!([
            "--trae-mcp-stdio",
            "--runtime-file",
            runtime_file.to_str().unwrap()
        ])
    );
    assert_eq!(installed_doc["theme"], json!("dark"));
    assert!(is_mcp_bridge_installed(
        &installed_doc,
        Some(&runtime_file),
        Some("http://127.0.0.1:18888"),
    ));

    // Simulate AgentCrew restarting on a brand-new ephemeral port and bridge token.
    write_bridge_runtime_file(&runtime_file, "http://127.0.0.1:29999", "token-run-2").unwrap();
    assert!(is_mcp_bridge_installed(
        &installed_doc,
        Some(&runtime_file),
        Some("http://127.0.0.1:29999"),
    ));
    assert_eq!(
        resolve_bridge_credentials(&McpBridgeTarget::RuntimeFile(runtime_file.clone())).unwrap(),
        BridgeCredentials {
            endpoint: "http://127.0.0.1:29999".into(),
            token: "token-run-2".into(),
        }
    );

    // Legacy static `--endpoint` configs must report stale (`false`) after a port rotation.
    let stale_static_doc = json!({
        "mcpServers": {
            "agentcrew": {
                "command": relay_binary.to_str().unwrap(),
                "args": ["--trae-mcp-stdio", "--endpoint", "http://127.0.0.1:18888", "--token", "token-run-1"]
            }
        }
    });
    assert!(!is_mcp_bridge_installed(
        &stale_static_doc,
        Some(&runtime_file),
        Some("http://127.0.0.1:29999"),
    ));

    update_mcp_config(&config_path, &backup_dir, None).unwrap();
    let uninstalled_doc: Value =
        serde_json::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    assert!(uninstalled_doc["mcpServers"].get("agentcrew").is_none());
    assert_eq!(
        uninstalled_doc["mcpServers"]["github"]["command"],
        json!("npx")
    );
    assert_eq!(uninstalled_doc["theme"], json!("dark"));
}

#[tokio::test]
async fn local_bridge_enforces_auth_rejects_empty_completed_summary_and_completes_mcp_flow() {
    let fixture = create_fixture();
    let (sender, receiver) = mpsc::channel(16);
    let bridge_token = "bridge-secret-token";
    let router = crate::pairing::trae_bridge_router(
        Store {
            path: fixture.store.path.clone(),
        },
        "127.0.0.1:19876".into(),
        bridge_token.into(),
    );
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(MemoryListener { receiver }, router).await;
    });

    let queued = enqueue_bridge_turn(
        &fixture.store,
        "Trae CN",
        TurnRequest {
            conversation_id: "conv-ide",
            model: "doubao-seed-1.6",
            runtime_version: "1.4.2",
            role: "user",
            text: "修复桌面桥接用例",
            extra_context: None,
        },
    )
    .unwrap();
    assert_eq!(queued["status"], json!("running"));

    let duplicate_enqueue = enqueue_bridge_turn(
        &fixture.store,
        "Trae CN",
        TurnRequest {
            conversation_id: "conv-ide",
            model: "doubao-seed-1.6",
            runtime_version: "1.4.2",
            role: "user",
            text: "并发重复发送",
            extra_context: None,
        },
    );
    assert!(duplicate_enqueue.is_err());

    let (origin_code, _) = send_raw_http(
        &sender,
        "GET",
        "/local-bridge/trae/pending",
        &[
            ("Origin", "https://evil.example"),
            ("x-agentcrew-bridge-token", bridge_token),
        ],
        "",
    )
    .await;
    assert_eq!(origin_code, 403);

    let (unauth_code, _) = send_raw_http(
        &sender,
        "GET",
        "/local-bridge/trae/pending",
        &[("x-agentcrew-bridge-token", "wrong-token")],
        "",
    )
    .await;
    assert_eq!(unauth_code, 401);

    let (pending_code, pending_body) = send_raw_http(
        &sender,
        "GET",
        "/local-bridge/trae/pending",
        &[("x-agentcrew-bridge-token", bridge_token)],
        "",
    )
    .await;
    assert_eq!(pending_code, 200);
    let pending_json: Value = serde_json::from_str(&pending_body).unwrap();
    assert_eq!(
        pending_json["tasks"][0]["conversation_id"],
        json!("conv-ide")
    );
    assert_eq!(
        pending_json["tasks"][0]["prompt"],
        json!("修复桌面桥接用例")
    );

    // Completing with a blank summary must be rejected without consuming the pending task.
    assert!(complete_bridge_task(
        &fixture.store,
        &json!({
            "conversation_id": "conv-ide",
            "summary": "   ",
            "status": "completed",
        }),
    )
    .is_err());
    let empty_complete_body = json!({
        "conversation_id": "conv-ide",
        "summary": "",
        "status": "completed",
    })
    .to_string();
    let (empty_code, _) = send_raw_http(
        &sender,
        "POST",
        "/local-bridge/trae/complete",
        &[("x-agentcrew-bridge-token", bridge_token)],
        &empty_complete_body,
    )
    .await;
    assert_eq!(empty_code, 400);
    assert_eq!(
        session(&fixture.store, "conv-ide").unwrap()["status"],
        json!("running")
    );

    let valid_complete_body = json!({
        "conversation_id": "conv-ide",
        "summary": "桌面版 Trae 已完成修复。",
        "status": "completed",
    })
    .to_string();
    let (done_code, _) = send_raw_http(
        &sender,
        "POST",
        "/local-bridge/trae/complete",
        &[("x-agentcrew-bridge-token", bridge_token)],
        &valid_complete_body,
    )
    .await;
    assert_eq!(done_code, 200);
    assert_eq!(
        session(&fixture.store, "conv-ide").unwrap()["status"],
        json!("completed")
    );

    let connection = fixture.store.connect().unwrap();
    let assistant_reply: String = connection
        .query_row(
            "SELECT text FROM codex_messages \
             WHERE conversation_id='conv-ide' AND role='assistant' AND agent='trae'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(assistant_reply, "桌面版 Trae 已完成修复。");

    let http_client = reqwest::Client::builder().no_proxy().build().unwrap();
    let endpoint = "http://127.0.0.1:19876";
    assert!(handle_mcp_request(
        &http_client,
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        endpoint,
        bridge_token,
    )
    .await
    .is_none());

    let init_resp = handle_mcp_request(
        &http_client,
        &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        endpoint,
        bridge_token,
    )
    .await
    .unwrap();
    assert_eq!(
        init_resp["result"]["serverInfo"]["name"],
        json!("agentcrew-trae-bridge")
    );

    let list_resp = handle_mcp_request(
        &http_client,
        &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        endpoint,
        bridge_token,
    )
    .await
    .unwrap();
    let tool_names: Vec<&str> = list_resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert_eq!(
        tool_names,
        vec!["agentcrew_poll_tasks", "agentcrew_submit_result"]
    );

    server_task.abort();
}
