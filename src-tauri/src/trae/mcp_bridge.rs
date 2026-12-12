use super::TurnRequest;
use crate::storage::Store;
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::Manager;

#[derive(Clone, Debug, Serialize)]
pub struct TraeBridgeStatus {
    pub surface: String,
    pub edition: Option<String>,
    pub installed: bool,
    pub config_path: Option<String>,
    pub backup_path: Option<String>,
    pub endpoint_ready: bool,
}

#[derive(Clone, Debug)]
struct LocalBridgeEndpoint {
    endpoint: String,
    token: String,
    runtime_file: Option<PathBuf>,
}

pub(crate) enum McpConnectionArgs<'a> {
    RuntimeFile(&'a Path),
    #[allow(dead_code)]
    StaticEndpoint {
        endpoint: &'a str,
        token: &'a str,
    },
}

pub(crate) struct McpServerInstall<'a> {
    pub relay_binary: &'a Path,
    pub connection: McpConnectionArgs<'a>,
}

struct ActiveTurnRow {
    turn_id: String,
    conversation_id: String,
    workspace_path: String,
}

static LOCAL_BRIDGE_ENDPOINT: OnceLock<Mutex<Option<LocalBridgeEndpoint>>> = OnceLock::new();
static PENDING_PROMPTS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();

fn local_bridge_endpoint() -> &'static Mutex<Option<LocalBridgeEndpoint>> {
    LOCAL_BRIDGE_ENDPOINT.get_or_init(Default::default)
}

fn pending_prompts() -> &'static Mutex<HashMap<String, String>> {
    PENDING_PROMPTS.get_or_init(Default::default)
}

pub fn set_local_bridge_endpoint(endpoint: String, token: String, runtime_file: Option<PathBuf>) {
    let mut guard = local_bridge_endpoint()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some(LocalBridgeEndpoint {
        endpoint,
        token,
        runtime_file,
    });
}

pub(super) fn enqueue_bridge_turn(
    store: &Store,
    edition: &str,
    request: TurnRequest<'_>,
) -> Result<Value, String> {
    let conversation_id = request.conversation_id;
    let prepared = super::begin_turn_prompt(store, request)?;

    crate::git::begin_turn_snapshot(conversation_id, "trae", &prepared.workspace_path);

    {
        let mut guard = pending_prompts().lock().map_err(|e| e.to_string())?;
        guard.insert(prepared.turn_id.clone(), prepared.prompt);
    }

    let update_result = store.connect().and_then(|connection| {
        connection
            .execute(
                "UPDATE trae_sessions SET status='running',updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') \
                 WHERE conversation_id=?1 AND turn_id=?2 AND status='starting'",
                params![conversation_id, prepared.turn_id],
            )
            .map_err(|e| e.to_string())
    });

    match update_result {
        Ok(updated_rows) if updated_rows > 0 => {}
        Ok(_) => {
            cancel_bridge_turn(&prepared.turn_id);
            return Err("当前 Trae 桥接任务在启动期间已被取消。".into());
        }
        Err(error) => {
            cancel_bridge_turn(&prepared.turn_id);
            super::set_status(
                store,
                conversation_id,
                &prepared.turn_id,
                "failed",
                Some(&error),
            );
            return Err(error);
        }
    }

    crate::events::emit_conversation_sync(&prepared.logical_conversation_id);

    Ok(json!({
        "turn_id": prepared.turn_id,
        "status": "running",
        "surface": "desktop_ide",
        "edition": edition,
    }))
}

pub(crate) fn cancel_bridge_turn(turn_id: &str) {
    let mut guard = pending_prompts().lock().unwrap_or_else(|e| e.into_inner());
    guard.remove(turn_id);
}

pub(crate) fn clear_bridge_tasks() {
    let mut guard = pending_prompts().lock().unwrap_or_else(|e| e.into_inner());
    guard.clear();
}

pub(crate) fn pending_bridge_tasks(store: &Store) -> Result<Value, String> {
    let prompt_snapshot = {
        let guard = pending_prompts().lock().map_err(|e| e.to_string())?;
        guard.clone()
    };

    let connection = store.connect()?;
    let mut statement = connection
        .prepare(
            "SELECT turn_id,conversation_id,workspace_path \
             FROM trae_sessions WHERE status='running'",
        )
        .map_err(|e| e.to_string())?;

    let rows = statement
        .query_map([], |row| {
            Ok(ActiveTurnRow {
                turn_id: row.get(0)?,
                conversation_id: row.get(1)?,
                workspace_path: row.get(2)?,
            })
        })
        .map_err(|e| e.to_string())?;

    let mut tasks = Vec::new();
    for row_result in rows {
        let active_row = row_result.map_err(|e| e.to_string())?;
        if let Some(prompt_text) = prompt_snapshot.get(&active_row.turn_id) {
            tasks.push(json!({
                "conversation_id": active_row.conversation_id,
                "turn_id": active_row.turn_id,
                "workspace_path": active_row.workspace_path,
                "prompt": prompt_text,
            }));
        }
    }

    Ok(json!({ "tasks": tasks }))
}

pub(crate) fn complete_bridge_task(store: &Store, payload: &Value) -> Result<Value, String> {
    // Phase 1: validate request fields and require a non-empty summary for completed tasks.
    let conversation_id = payload["conversation_id"].as_str().unwrap_or("").trim();
    if conversation_id.is_empty() {
        return Err("缺少会话标识。".into());
    }

    let summary = payload["summary"].as_str().unwrap_or("").trim();
    let status = match payload["status"]
        .as_str()
        .map(str::trim)
        .unwrap_or("completed")
    {
        "" | "completed" => "completed",
        "failed" => "failed",
        _ => return Err("任务状态无效，仅支持 completed 或 failed。".into()),
    };

    if status == "completed" && summary.is_empty() {
        return Err("完成 Trae 桥接任务时必须提供非空结果摘要。".into());
    }

    // Phase 2: resolve the active running turn and atomically claim it from `pending_prompts`.
    let not_found_msg = "未找到运行中的 Trae 桥接任务。";
    let connection = store.connect()?;
    let active_turn_id: Option<String> = connection
        .query_row(
            "SELECT turn_id FROM trae_sessions WHERE conversation_id=?1 AND status='running'",
            [conversation_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let turn_id = active_turn_id.ok_or(not_found_msg)?;

    let claimed_prompt = {
        let mut guard = pending_prompts().lock().map_err(|e| e.to_string())?;
        guard.remove(&turn_id)
    };
    if claimed_prompt.is_none() {
        return Err(not_found_msg.into());
    }

    // Phase 3: persist assistant reply and transition session into terminal status.
    if status == "completed" {
        let item_id = format!("trae:msg:{turn_id}");
        super::save_message(store, conversation_id, &item_id, "assistant", summary);
    }

    let failure_message = if status == "failed" {
        if summary.is_empty() {
            Some("Trae 桌面桥接任务执行失败。")
        } else {
            Some(summary)
        }
    } else {
        None
    };

    super::set_status(store, conversation_id, &turn_id, status, failure_message);

    Ok(json!({
        "ok": true,
        "conversation_id": conversation_id,
        "turn_id": turn_id,
        "status": status,
    }))
}

pub(crate) fn resolve_mcp_path(
    preferred_edition: Option<&str>,
    home_dir: Option<&Path>,
    app_data_env: Option<&Path>,
) -> Option<PathBuf> {
    let mut editions = [("Trae CN", ".trae-cn"), ("Trae", ".trae")];
    if preferred_edition == Some("Trae") {
        editions.swap(0, 1);
    }

    let mut candidates = Vec::new();
    for (edition_name, dot_folder) in editions {
        if let Some(home) = home_dir {
            candidates.push(home.join(format!(
                "Library/Application Support/{edition_name}/User/mcp.json"
            )));
            candidates.push(home.join(dot_folder).join("mcp.json"));
        }
        if let Some(appdata) = app_data_env {
            candidates.push(appdata.join(edition_name).join("User/mcp.json"));
        }
    }

    let existing_file = candidates.iter().find(|path| path.is_file()).cloned();
    if existing_file.is_some() {
        return existing_file;
    }

    let existing_parent = candidates
        .iter()
        .find(|path| path.parent().is_some_and(Path::is_dir))
        .cloned();
    if existing_parent.is_some() {
        return existing_parent;
    }

    let fallback_index = usize::from(
        home_dir.is_some_and(|home| !home.join("Library/Application Support").is_dir()),
    );
    candidates
        .get(fallback_index)
        .or_else(|| candidates.first())
        .cloned()
}

fn paths_equivalent(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left_canon), Ok(right_canon)) => left_canon == right_canon,
        _ => false,
    }
}

pub(crate) fn is_mcp_bridge_installed(
    config_doc: &Value,
    expected_runtime_file: Option<&Path>,
    active_endpoint: Option<&str>,
) -> bool {
    let entry = &config_doc["mcpServers"]["agentcrew"];
    if !entry.is_object() {
        return false;
    }

    let command = entry["command"].as_str().unwrap_or("").trim();
    if command.is_empty() {
        return false;
    }

    let Some(args) = entry["args"].as_array() else {
        return false;
    };
    let arg_strings: Vec<&str> = args.iter().filter_map(Value::as_str).collect();
    if !arg_strings.contains(&"--trae-mcp-stdio") {
        return false;
    }

    let mut configured_runtime_file: Option<&str> = None;
    let mut configured_endpoint: Option<&str> = None;
    let mut configured_token: Option<&str> = None;

    let mut index = 0;
    while index + 1 < arg_strings.len() {
        match arg_strings[index] {
            "--runtime-file" => {
                configured_runtime_file = Some(arg_strings[index + 1]);
                index += 2;
            }
            "--endpoint" => {
                configured_endpoint = Some(arg_strings[index + 1]);
                index += 2;
            }
            "--token" => {
                configured_token = Some(arg_strings[index + 1]);
                index += 2;
            }
            _ => {
                index += 1;
            }
        }
    }

    if let Some(raw_runtime_path) = configured_runtime_file {
        let Some(expected_path) = expected_runtime_file else {
            return false;
        };
        return paths_equivalent(Path::new(raw_runtime_path), expected_path);
    }

    if let (Some(raw_endpoint), Some(raw_token), Some(current_active)) =
        (configured_endpoint, configured_token, active_endpoint)
    {
        if raw_token.trim().is_empty() {
            return false;
        }
        let Ok(normalized_configured) = super::validate_loopback_endpoint(raw_endpoint) else {
            return false;
        };
        let Ok(normalized_active) = super::validate_loopback_endpoint(current_active) else {
            return false;
        };
        return normalized_configured == normalized_active;
    }

    false
}

/// Backs up an existing `mcp.json` into `backup_dir` before inserting or removing
/// `mcpServers.agentcrew`, preserving all user-configured MCP servers and top-level keys.
pub(crate) fn update_mcp_config(
    config_path: &Path,
    backup_dir: &Path,
    install_spec: Option<&McpServerInstall<'_>>,
) -> Result<Option<PathBuf>, String> {
    if install_spec.is_none() && !config_path.exists() {
        return Ok(None);
    }

    let invalid_format_msg = "现有 Trae mcp.json 格式无效，已放弃修改以保护原配置。";
    let mut root_doc = json!({});
    let mut created_backup = None;

    // Phase 1: read, validate, and back up any pre-existing `mcp.json`.
    if config_path.exists() {
        let raw_content =
            std::fs::read_to_string(config_path).map_err(|e| format!("读取 MCP 配置失败：{e}"))?;
        if !raw_content.trim().is_empty() {
            root_doc =
                serde_json::from_str(&raw_content).map_err(|_| invalid_format_msg.to_owned())?;
        }
        if !root_doc.is_object()
            || !(root_doc["mcpServers"].is_null() || root_doc["mcpServers"].is_object())
        {
            return Err(invalid_format_msg.into());
        }

        std::fs::create_dir_all(backup_dir).map_err(|e| format!("创建备份目录失败：{e}"))?;
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let backup_file = backup_dir.join(format!("mcp-{timestamp_ms}.json"));
        std::fs::write(&backup_file, raw_content.as_bytes())
            .map_err(|e| format!("备份 mcp.json 失败：{e}"))?;
        created_backup = Some(backup_file);
    } else if let Some(parent_dir) = config_path.parent() {
        std::fs::create_dir_all(parent_dir).map_err(|e| format!("创建配置目录失败：{e}"))?;
    }

    // Phase 2: mutate only the `mcpServers.agentcrew` entry.
    if root_doc["mcpServers"].is_null() {
        root_doc["mcpServers"] = json!({});
    }
    let servers = root_doc["mcpServers"]
        .as_object_mut()
        .ok_or("mcpServers 字段无效。")?;

    match install_spec {
        Some(spec) => {
            let command_str = spec.relay_binary.to_str().ok_or("桥接组件路径无效。")?;
            let args = match spec.connection {
                McpConnectionArgs::RuntimeFile(runtime_file) => {
                    let runtime_file_str = runtime_file.to_str().ok_or("桥接运行文件路径无效。")?;
                    json!(["--trae-mcp-stdio", "--runtime-file", runtime_file_str])
                }
                McpConnectionArgs::StaticEndpoint { endpoint, token } => {
                    json!(["--trae-mcp-stdio", "--endpoint", endpoint, "--token", token])
                }
            };
            servers.insert(
                "agentcrew".into(),
                json!({
                    "command": command_str,
                    "args": args,
                }),
            );
        }
        None => {
            servers.remove("agentcrew");
        }
    }

    // Phase 3: write formatted JSON back to disk.
    let serialized = serde_json::to_string_pretty(&root_doc).map_err(|e| e.to_string())?;
    std::fs::write(config_path, format!("{serialized}\n"))
        .map_err(|e| format!("写入 mcp.json 失败：{e}"))?;

    Ok(created_backup)
}

/// Resolves the executable path written into Trae's `mcp.json`: prefers a co-located
/// standalone `agentcrew-relay` binary when present, and otherwise falls back to the
/// running main executable (`current_exe()`), which handles `--trae-mcp-stdio` directly.
fn locate_relay_binary() -> Result<PathBuf, String> {
    let binary_name = if cfg!(windows) {
        "agentcrew-relay.exe"
    } else {
        "agentcrew-relay"
    };
    let current_exe =
        std::env::current_exe().map_err(|e| format!("无法获取当前程序路径：{e}"))?;
    let exe_dir = current_exe.parent().ok_or("无法定位程序目录。")?;

    let mut candidates = vec![exe_dir.join(binary_name)];
    if let Some(parent_dir) = exe_dir.parent() {
        candidates.push(parent_dir.join(binary_name));
    }

    if let Some(found) = candidates.into_iter().find(|path| path.is_file()) {
        return Ok(found);
    }

    if current_exe.is_file() {
        return Ok(current_exe);
    }

    Err("未找到可用的 Trae MCP 桥接可执行组件。".into())
}

/// Parses process arguments for `--trae-mcp-stdio` mode. Returns `Ok(None)` when
/// `--trae-mcp-stdio` is absent so normal GUI launches (including OS deep-link or
/// `-psn_*` flags) proceed untouched.
pub fn parse_trae_mcp_stdio_args<I, S>(args: I) -> Result<Option<super::McpBridgeTarget>, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let collected: Vec<String> = args.into_iter().map(|s| s.as_ref().to_owned()).collect();
    if !collected.iter().any(|arg| arg == "--trae-mcp-stdio") {
        return Ok(None);
    }

    let mut runtime_file: Option<PathBuf> = None;
    let mut endpoint: Option<String> = None;
    let mut token: Option<String> = None;
    let mut iter = collected.into_iter();

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--trae-mcp-stdio" => {}
            "--runtime-file" => {
                let raw_path = iter
                    .next()
                    .ok_or_else(|| "参数 --runtime-file 缺少运行文件路径。".to_owned())?;
                runtime_file = Some(PathBuf::from(raw_path));
            }
            "--endpoint" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "参数 --endpoint 缺少本地桥接地址。".to_owned())?;
                endpoint = Some(value);
            }
            "--token" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "参数 --token 缺少本地桥接令牌。".to_owned())?;
                token = Some(value);
            }
            other => return Err(format!("不支持的命令行参数：{other}。")),
        }
    }

    if runtime_file.is_some() && (endpoint.is_some() || token.is_some()) {
        return Err("参数 --runtime-file 不能与 --endpoint 或 --token 同时使用。".into());
    }

    let target = if let Some(file_path) = runtime_file {
        if file_path.as_os_str().is_empty() {
            return Err("参数 --runtime-file 不能为空路径。".into());
        }
        super::McpBridgeTarget::RuntimeFile(file_path)
    } else if let (Some(raw_endpoint), Some(raw_token)) = (endpoint, token) {
        super::McpBridgeTarget::Static {
            endpoint: raw_endpoint,
            token: raw_token,
        }
    } else {
        return Err(
            "Trae MCP 桥接模式需要提供 --runtime-file，或同时提供 --endpoint 与 --token。"
                .into(),
        );
    };

    Ok(Some(target))
}

/// Runs the headless JSON-RPC stdio MCP bridge loop without starting the Tauri GUI,
/// enabling single-binary `.app`/`.exe` installations to act as their own Trae MCP server.
pub fn run_trae_mcp_stdio_blocking(target: super::McpBridgeTarget) -> Result<(), String> {
    use std::io::{BufRead, Write};
    use std::time::Duration;

    match &target {
        super::McpBridgeTarget::Static { .. } => {
            super::resolve_bridge_credentials(&target)?;
        }
        super::McpBridgeTarget::RuntimeFile(path) if path.exists() => {
            super::resolve_bridge_credentials(&target)?;
        }
        super::McpBridgeTarget::RuntimeFile(_) => {}
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("初始化桥接异步运行时失败：{e}"))?;

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| format!("初始化桥接客户端失败：{e}"))?;

    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();

    for line_result in stdin.lock().lines() {
        let raw_line = line_result.map_err(|e| format!("读取 MCP 标准输入失败：{e}"))?;
        if raw_line.trim().is_empty() {
            continue;
        }

        let response = match serde_json::from_str::<Value>(&raw_line) {
            Ok(request) => {
                runtime.block_on(super::handle_mcp_request_for_target(&client, &request, &target))
            }
            Err(_) => Some(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": {
                    "code": -32700,
                    "message": "无效的 JSON-RPC 请求。",
                },
            })),
        };

        if let Some(payload) = response {
            writeln!(stdout, "{payload}").map_err(|e| format!("写入 MCP 标准输出失败：{e}"))?;
            stdout
                .flush()
                .map_err(|e| format!("刷新 MCP 标准输出失败：{e}"))?;
        }
    }

    Ok(())
}

#[derive(Clone, Copy)]
enum BridgeConfigAction {
    InspectOnly,
    Install,
    Uninstall,
}

fn manage_bridge_sync(
    app: &tauri::AppHandle,
    action: BridgeConfigAction,
) -> Result<TraeBridgeStatus, String> {
    let env_path = |key: &str| std::env::var_os(key).map(PathBuf::from);
    let (surface, edition) = match super::discover_trae() {
        Ok(super::TraeSurface::Cli { .. }) => ("cli", None),
        Ok(super::TraeSurface::DesktopIde { edition, .. }) => ("desktop_ide", Some(edition.into())),
        Err(_) => ("none", None),
    };

    let home_dir = env_path("HOME").or_else(|| env_path("USERPROFILE"));
    let app_data_env = env_path("APPDATA");
    let config_path = resolve_mcp_path(
        edition.as_deref(),
        home_dir.as_deref(),
        app_data_env.as_deref(),
    );

    let app_data_dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    let bridge_state = local_bridge_endpoint()
        .lock()
        .map_err(|e| e.to_string())?
        .clone();
    let expected_runtime_file = bridge_state
        .as_ref()
        .and_then(|state| state.runtime_file.clone())
        .unwrap_or_else(|| super::bridge_runtime_file_path(&app_data_dir));

    let mut backup_path = None;
    match action {
        BridgeConfigAction::InspectOnly => {}
        BridgeConfigAction::Install => {
            let target_config = config_path
                .as_deref()
                .ok_or("无法定位 Trae MCP 配置文件路径。")?;
            let state = bridge_state.as_ref().ok_or("本地桥接服务尚未就绪。")?;
            super::write_bridge_runtime_file(
                &expected_runtime_file,
                &state.endpoint,
                &state.token,
            )?;

            let relay_binary = locate_relay_binary()?;
            let backup_dir = app_data_dir.join("trae-mcp-backups");
            let install_spec = McpServerInstall {
                relay_binary: &relay_binary,
                connection: McpConnectionArgs::RuntimeFile(&expected_runtime_file),
            };
            let created_backup =
                update_mcp_config(target_config, &backup_dir, Some(&install_spec))?;
            backup_path = created_backup.map(|path| path.to_string_lossy().into_owned());
        }
        BridgeConfigAction::Uninstall => {
            let target_config = config_path
                .as_deref()
                .ok_or("无法定位 Trae MCP 配置文件路径。")?;
            let backup_dir = app_data_dir.join("trae-mcp-backups");
            let created_backup = update_mcp_config(target_config, &backup_dir, None)?;
            backup_path = created_backup.map(|path| path.to_string_lossy().into_owned());
        }
    }

    let active_endpoint = bridge_state.as_ref().map(|state| state.endpoint.as_str());
    let installed = config_path
        .as_deref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .is_some_and(|doc| {
            is_mcp_bridge_installed(&doc, Some(&expected_runtime_file), active_endpoint)
        });

    Ok(TraeBridgeStatus {
        surface: surface.into(),
        edition,
        installed,
        config_path: config_path.map(|path| path.to_string_lossy().into_owned()),
        backup_path,
        endpoint_ready: bridge_state.is_some(),
    })
}

#[tauri::command]
pub async fn trae_bridge_status(app: tauri::AppHandle) -> Result<TraeBridgeStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        manage_bridge_sync(&app, BridgeConfigAction::InspectOnly)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn trae_bridge_install(app: tauri::AppHandle) -> Result<TraeBridgeStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        manage_bridge_sync(&app, BridgeConfigAction::Install)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn trae_bridge_uninstall(app: tauri::AppHandle) -> Result<TraeBridgeStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        manage_bridge_sync(&app, BridgeConfigAction::Uninstall)
    })
    .await
    .map_err(|e| e.to_string())?
}
