use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

/// File name under `<app_data_dir>` storing the active loopback bridge endpoint and token
/// so `mcp.json` remains valid across AgentCrew restarts with dynamic ports and tokens.
pub const BRIDGE_RUNTIME_FILE_NAME: &str = "trae-bridge-runtime.json";

/// JSON schema definition for the two MCP tools exposed to Trae Desktop IDE.
const MCP_TOOLS_JSON: &str = r#"[
  {
    "name": "agentcrew_poll_tasks",
    "description": "查询 AgentCrew 当前发给 @trae 的待执行任务队列（含 conversation_id、workspace_path 与 prompt）。",
    "inputSchema": {
      "type": "object",
      "properties": {},
      "additionalProperties": false
    }
  },
  {
    "name": "agentcrew_submit_result",
    "description": "将 Trae IDE 执行完成的 @trae 任务结果回传至 AgentCrew 会话流。",
    "inputSchema": {
      "type": "object",
      "properties": {
        "conversation_id": { "type": "string" },
        "summary": { "type": "string" },
        "status": { "type": "string", "enum": ["completed", "failed"] }
      },
      "required": ["conversation_id", "summary"]
    }
  }
]"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BridgeCredentials {
    pub endpoint: String,
    pub token: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpBridgeTarget {
    RuntimeFile(PathBuf),
    Static { endpoint: String, token: String },
}

pub fn bridge_runtime_file_path(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join(BRIDGE_RUNTIME_FILE_NAME)
}

/// Strictly parses and normalizes a local loopback bridge URL, rejecting userinfo (`@`),
/// `localhost`, non-HTTP schemes, missing ports, extra paths, queries, and fragments.
pub fn validate_loopback_endpoint(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let invalid_msg = "Trae MCP 桥接仅允许连接无附加凭据的 http://127.0.0.1:<port> 本机回环端点。";

    let parsed = reqwest::Url::parse(trimmed).map_err(|_| invalid_msg.to_owned())?;
    if parsed.scheme() != "http"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.host_str() != Some("127.0.0.1")
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(invalid_msg.into());
    }

    let Some(port) = parsed.port() else {
        return Err(invalid_msg.into());
    };

    Ok(format!("http://127.0.0.1:{port}"))
}

/// Atomically writes the active loopback endpoint and bridge token to `runtime_file`
/// with owner-only `0o600` permissions on Unix.
pub fn write_bridge_runtime_file(
    runtime_file: &Path,
    endpoint: &str,
    token: &str,
) -> Result<(), String> {
    let normalized_endpoint = validate_loopback_endpoint(endpoint)?;
    let trimmed_token = token.trim();
    if trimmed_token.is_empty() {
        return Err("Trae 本地桥接令牌不能为空。".into());
    }

    if let Some(parent_dir) = runtime_file.parent() {
        std::fs::create_dir_all(parent_dir)
            .map_err(|e| format!("创建桥接运行文件目录失败：{e}"))?;
    }

    let payload = serde_json::to_string_pretty(&json!({
        "endpoint": normalized_endpoint,
        "token": trimmed_token,
    }))
    .map_err(|e| e.to_string())?;

    let temp_path = runtime_file.with_extension("json.tmp");
    write_restricted_file(&temp_path, format!("{payload}\n").as_bytes())?;

    std::fs::rename(&temp_path, runtime_file).map_err(|e| {
        let _ = std::fs::remove_file(&temp_path);
        format!("更新 Trae 桥接运行文件失败：{e}")
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(runtime_file, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("设置 Trae 桥接运行文件权限失败：{e}"))?;
    }

    Ok(())
}

fn write_restricted_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut file = options
        .open(path)
        .map_err(|e| format!("创建 Trae 桥接运行文件失败：{e}"))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("限制 Trae 桥接运行文件权限失败：{e}"))?;
    }

    file.write_all(bytes)
        .and_then(|()| file.flush())
        .map_err(|e| format!("写入 Trae 桥接运行文件失败：{e}"))
}

pub fn resolve_bridge_credentials(target: &McpBridgeTarget) -> Result<BridgeCredentials, String> {
    match target {
        McpBridgeTarget::Static { endpoint, token } => {
            let normalized_endpoint = validate_loopback_endpoint(endpoint)?;
            let trimmed_token = token.trim();
            if trimmed_token.is_empty() {
                return Err("Trae MCP 桥接缺少有效令牌。".into());
            }
            Ok(BridgeCredentials {
                endpoint: normalized_endpoint,
                token: trimmed_token.to_owned(),
            })
        }
        McpBridgeTarget::RuntimeFile(runtime_file) => {
            let raw_content = std::fs::read_to_string(runtime_file)
                .map_err(|e| format!("读取 Trae 桥接运行文件失败：{e}"))?;
            let document: Value = serde_json::from_str(&raw_content)
                .map_err(|_| "Trae 桥接运行文件格式无效。".to_owned())?;

            let raw_endpoint = document["endpoint"]
                .as_str()
                .ok_or("Trae 桥接运行文件缺少 endpoint 字段。")?;
            let normalized_endpoint = validate_loopback_endpoint(raw_endpoint)?;

            let trimmed_token = document["token"].as_str().unwrap_or("").trim();
            if trimmed_token.is_empty() {
                return Err("Trae 桥接运行文件缺少有效令牌。".into());
            }

            Ok(BridgeCredentials {
                endpoint: normalized_endpoint,
                token: trimmed_token.to_owned(),
            })
        }
    }
}

pub async fn handle_mcp_request_for_target(
    client: &reqwest::Client,
    request: &Value,
    target: &McpBridgeTarget,
) -> Option<Value> {
    let request_id = request.get("id")?.clone();
    let jsonrpc_ok = |result: Value| {
        Some(json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "result": result,
        }))
    };
    let jsonrpc_err = |code: i64, message: &str| {
        Some(json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "error": {
                "code": code,
                "message": message,
            },
        }))
    };

    match request["method"].as_str().unwrap_or("") {
        "initialize" => {
            let protocol_version = request["params"]["protocolVersion"]
                .as_str()
                .unwrap_or("2024-11-05");
            jsonrpc_ok(json!({
                "protocolVersion": protocol_version,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "agentcrew-trae-bridge",
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }))
        }
        "ping" => jsonrpc_ok(json!({})),
        "tools/list" => {
            let tools = serde_json::from_str::<Value>(MCP_TOOLS_JSON).unwrap_or_default();
            jsonrpc_ok(json!({ "tools": tools }))
        }
        "tools/call" => {
            let tool_name = request["params"]["name"].as_str().unwrap_or("");
            if !matches!(
                tool_name,
                "agentcrew_poll_tasks" | "agentcrew_submit_result"
            ) {
                return jsonrpc_err(-32602, "未知的 MCP 工具名称。");
            }

            let credentials = match resolve_bridge_credentials(target) {
                Ok(resolved) => resolved,
                Err(error) => {
                    return jsonrpc_ok(json!({
                        "content": [{ "type": "text", "text": error }],
                        "isError": true,
                    }));
                }
            };

            let arguments = &request["params"]["arguments"];
            let request_builder = if tool_name == "agentcrew_poll_tasks" {
                client.get(format!(
                    "{}/local-bridge/trae/pending",
                    credentials.endpoint
                ))
            } else {
                client
                    .post(format!(
                        "{}/local-bridge/trae/complete",
                        credentials.endpoint
                    ))
                    .json(&json!({
                        "conversation_id": arguments["conversation_id"],
                        "summary": arguments["summary"],
                        "status": arguments["status"],
                    }))
            };

            let (is_error, response_text) = match request_builder
                .header("x-agentcrew-bridge-token", &credentials.token)
                .send()
                .await
            {
                Ok(response) => {
                    let failed = !response.status().is_success();
                    let body = response.text().await.unwrap_or_default();
                    (failed, body)
                }
                Err(error) => (true, format!("连接本地 AgentCrew 桥接端点失败：{error}")),
            };

            jsonrpc_ok(json!({
                "content": [{ "type": "text", "text": response_text }],
                "isError": is_error,
            }))
        }
        _ => jsonrpc_err(-32601, "不支持的 MCP 方法。"),
    }
}

pub async fn handle_mcp_request(
    client: &reqwest::Client,
    request: &Value,
    endpoint: &str,
    token: &str,
) -> Option<Value> {
    let target = McpBridgeTarget::Static {
        endpoint: endpoint.to_owned(),
        token: token.to_owned(),
    };
    handle_mcp_request_for_target(client, request, &target).await
}
