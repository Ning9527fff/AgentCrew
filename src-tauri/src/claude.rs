use crate::{process::BoundedOutput, storage::Store};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};

type Reply = Result<Value, String>;
const ACTIVE: &str = "('starting','running','waiting_approval','cancel_requested','stopping')";

#[derive(Default)]
pub struct Runtime {
    running_pids: Arc<Mutex<HashMap<String, u32>>>,
    operation: Arc<Mutex<()>>,
    cached_probe: Mutex<Option<Value>>,
}

struct Installation {
    executable: PathBuf,
    version: String,
}

fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    crate::process::apply_system_proxy(&mut cmd);
    cmd
}

impl Installation {
    fn find() -> Result<Self, String> {
        let mut paths = std::env::var_os("PATH")
            .map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
            .unwrap_or_default();

        #[cfg(unix)]
        {
            if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                for extra in [
                    home.join(".local/bin"),
                    home.join(".claude/local"),
                    home.join(".npm-global/bin"),
                    home.join(".volta/bin"),
                    home.join("Library/pnpm"),
                ] {
                    if extra.is_dir() {
                        paths.push(extra);
                    }
                }
                let nvm_root = home.join(".nvm/versions/node");
                if let Ok(entries) = std::fs::read_dir(&nvm_root) {
                    let mut nvm_bins: Vec<PathBuf> = entries
                        .flatten()
                        .map(|entry| entry.path().join("bin"))
                        .filter(|p| p.is_dir())
                        .collect();
                    nvm_bins.sort();
                    nvm_bins.reverse();
                    paths.extend(nvm_bins);
                }
            }
            for extra in [PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")] {
                if extra.is_dir() {
                    paths.push(extra);
                }
            }
        }

        #[cfg(windows)]
        {
            if let Some(roaming) = std::env::var_os("APPDATA").map(PathBuf::from) {
                paths.push(roaming.join("npm"));
            }
            if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
                paths.push(local.join("Programs/claude"));
            }
        }

        let bin_names: &[&str] = if cfg!(windows) {
            &["claude.exe", "claude.cmd"]
        } else {
            &["claude"]
        };

        for dir in &paths {
            for name in bin_names {
                let candidate = dir.join(name);
                if !candidate.is_file() {
                    continue;
                }
                let executable = candidate.canonicalize().unwrap_or(candidate);
                let Ok(output) = command(&executable).arg("--version").bounded_output() else {
                    continue;
                };
                if !output.status.success() {
                    continue;
                }
                let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                let version = raw
                    .split_whitespace()
                    .next()
                    .unwrap_or(&raw)
                    .trim_start_matches('v')
                    .to_owned();
                if version.is_empty() {
                    continue;
                }
                return Ok(Self {
                    executable,
                    version,
                });
            }
        }

        Err("runtime_not_found：未在本机检测到 Claude Code CLI（claude），请先安装并完成 claude login。".into())
    }
}

const MODEL_PROBE_REQUEST_ID: &str = "agentcrew-models";
const MODEL_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

fn effort_description(level: &str) -> String {
    match level {
        "off" => "关闭深度思考，响应最快".into(),
        "low" => "轻量思考，兼顾速度与基础推理".into(),
        "medium" => "均衡思考，适合日常开发与评审".into(),
        "high" => "深度思考，适合复杂问题分析".into(),
        "xhigh" => "超高强度思考，适合长链路与高难度任务".into(),
        "max" => "极限思考，耗时最长、推理最充分".into(),
        other => format!("思考程度：{other}"),
    }
}

/// Maps the `models` array of Claude Code's stream-json `initialize` response onto the
/// catalog shape the UI already consumes (same as Codex `model/list`).
fn parse_models(control_response: &Value) -> Result<Vec<Value>, String> {
    let body = &control_response["response"];
    if body["subtype"] != "success" {
        return Err(format!(
            "Claude Code initialize 失败：{}",
            body["error"].as_str().unwrap_or("未知错误")
        ));
    }
    let list = body["response"]["models"]
        .as_array()
        .ok_or("Claude Code initialize 响应缺少 models 字段（CLI 版本可能过旧）")?;
    let mut models = Vec::new();
    for item in list {
        let Some(value) = item["value"].as_str().map(str::trim).filter(|v| !v.is_empty()) else {
            continue;
        };
        let mut levels: Vec<String> = if item["supportsEffort"].as_bool().unwrap_or(true) {
            item["supportedEffortLevels"]
                .as_array()
                .map(|a| a.iter().filter_map(|l| l.as_str().map(str::to_owned)).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if !levels.is_empty() && item["supportsThinkingOff"].as_bool() == Some(true) {
            levels.insert(0, "off".into());
        }
        let default_effort = ["medium", "high"]
            .iter()
            .find(|l| levels.iter().any(|x| x == *l))
            .map(|l| (*l).to_owned())
            .or_else(|| levels.first().cloned());
        let efforts: Vec<Value> = levels
            .iter()
            .map(|l| json!({"reasoningEffort": l, "description": effort_description(l)}))
            .collect();
        models.push(json!({
            "model": value,
            "displayName": item["displayName"].as_str().filter(|n| !n.is_empty()).unwrap_or(value),
            "description": item["description"].as_str().unwrap_or(""),
            "resolvedModel": item["resolvedModel"],
            "isDefault": value == "default",
            "supportedReasoningEfforts": efforts,
            "defaultReasoningEffort": default_effort,
        }));
    }
    if models.is_empty() {
        return Err("Claude Code 未返回任何可用模型".into());
    }
    Ok(models)
}

/// Asks the installed CLI which models this account can use, the same way the Agent SDK's
/// `supportedModels()` does: a stream-json `initialize` control request.
fn fetch_models(executable: &Path) -> Result<Vec<Value>, String> {
    let mut cmd = command(executable);
    cmd.current_dir(std::env::temp_dir())
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 Claude Code 读取模型列表失败：{e}"))?;
    let pid = child.id();
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        kill_pid(pid);
        let _ = child.wait();
        return Err("无法连接 Claude Code 标准输入输出".into());
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if !line.contains("control_response") {
                continue;
            }
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                if value["type"] == "control_response"
                    && value["response"]["request_id"] == MODEL_PROBE_REQUEST_ID
                {
                    let _ = tx.send(value);
                    break;
                }
            }
        }
    });
    let request = json!({
        "type": "control_request",
        "request_id": MODEL_PROBE_REQUEST_ID,
        "request": {"subtype": "initialize"}
    });
    let sent = writeln!(stdin, "{request}").and_then(|_| stdin.flush());
    let received = match sent {
        Ok(()) => rx
            .recv_timeout(MODEL_PROBE_TIMEOUT)
            .map_err(|_| "读取 Claude Code 模型列表超时".to_owned()),
        Err(e) => Err(format!("向 Claude Code 发送 initialize 失败：{e}")),
    };
    drop(stdin);
    kill_pid(pid);
    let _ = child.wait();
    parse_models(&received?)
}

/// Degraded list used only when the CLI cannot be queried. It names CLI aliases (which the
/// CLI resolves to its own latest versions), never concrete model versions.
fn fallback_models() -> Vec<Value> {
    let efforts: Vec<Value> = ["low", "medium", "high", "max"]
        .iter()
        .map(|l| json!({"reasoningEffort": l, "description": effort_description(l)}))
        .collect();
    [("default", "默认"), ("opus", "Opus"), ("sonnet", "Sonnet"), ("haiku", "Haiku")]
        .iter()
        .map(|(value, name)| {
            json!({
                "model": value,
                "displayName": name,
                "description": "未能从 Claude Code 读取模型列表，使用别名备用",
                "isDefault": *value == "default",
                "supportedReasoningEfforts": efforts,
                "defaultReasoningEffort": "medium",
            })
        })
        .collect()
}

fn apply_reasoning_effort(cmd: &mut Command, effort: Option<&str>) {
    match effort {
        Some("off") => {
            cmd.env("CLAUDE_CODE_DISABLE_THINKING", "1");
            cmd.env("CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING", "1");
            cmd.env("MAX_THINKING_TOKENS", "0");
            cmd.env("CLAUDE_CODE_EFFORT_LEVEL", "low");
            cmd.args(["--settings", r#"{"alwaysThinkingEnabled":false}"#]);
        }
        Some(level)
            if !level.is_empty()
                && level.len() <= 32
                && level.bytes().all(|b| b.is_ascii_lowercase()) =>
        {
            cmd.env("CLAUDE_CODE_EFFORT_LEVEL", level);
        }
        _ => {}
    }
}

/// Context window the CLI reports in the `result` event (`modelUsage.<model>.contextWindow`).
/// When several models ran (e.g. sub-agents), the one that consumed the most input is the main model.
fn claude_context_window(model_usage: &Value) -> i64 {
    let Some(map) = model_usage.as_object() else {
        return 0;
    };
    map.values()
        .filter_map(|m| {
            let window = m["contextWindow"].as_i64().filter(|w| *w > 0)?;
            let load = m["inputTokens"].as_i64().unwrap_or(0)
                + m["cacheReadInputTokens"].as_i64().unwrap_or(0)
                + m["cacheCreationInputTokens"].as_i64().unwrap_or(0);
            Some((load, window))
        })
        .max_by_key(|(load, _)| *load)
        .map(|(_, window)| window)
        .unwrap_or(0)
}

fn extract_claude_usage(u: &Value) -> Option<(i64, i64, i64)> {
    let input = u["input_tokens"].as_i64().unwrap_or(0).max(0);
    let cache_creation = u["cache_creation_input_tokens"]
        .as_i64()
        .unwrap_or(0)
        .max(0);
    let cache_read = u["cache_read_input_tokens"].as_i64().unwrap_or(0).max(0);
    let output = u["output_tokens"].as_i64().unwrap_or(0).max(0);
    let non_cached_input = input + cache_creation;
    if non_cached_input > 0 || cache_read > 0 || output > 0 {
        Some((non_cached_input, output, cache_read))
    } else {
        None
    }
}

fn claude_image_media_type(mime: &str) -> Option<&'static str> {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/gif" => Some("image/gif"),
        "image/webp" => Some("image/webp"),
        _ => None,
    }
}

struct PreparedPrompt {
    text: String,
    stream_json_input: Option<String>,
    extra_dirs: Vec<PathBuf>,
}

fn prepare_prompt(store: &Store, text: &str) -> PreparedPrompt {
    let mut prompt_text = text.to_owned();
    let mut image_blocks = Vec::new();
    let mut extra_dirs = Vec::new();

    for attachment_id in crate::attachments::extract_ids(text) {
        if let Ok((mime, data)) = crate::attachments::read_base64(store, &attachment_id) {
            if let Some(media_type) = claude_image_media_type(&mime) {
                image_blocks.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": media_type,
                        "data": data,
                    }
                }));
                continue;
            }
        }
        if let Ok(file) = crate::attachments::find(store, &attachment_id) {
            prompt_text.push_str(&format!("\n[附件本地路径: {}]", file.path.display()));
            if let Some(parent) = file.path.parent() {
                let parent_buf = parent.to_path_buf();
                if !extra_dirs.iter().any(|existing| existing == &parent_buf) {
                    extra_dirs.push(parent_buf);
                }
            }
        }
    }

    let stream_json_input = if image_blocks.is_empty() {
        None
    } else {
        let mut content = Vec::with_capacity(image_blocks.len() + 1);
        content.push(json!({
            "type": "text",
            "text": prompt_text,
        }));
        content.extend(image_blocks);
        Some(
            json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": content,
                }
            })
            .to_string(),
        )
    };

    PreparedPrompt {
        text: prompt_text,
        stream_json_input,
        extra_dirs,
    }
}

fn apply_session_persistence_args(
    cmd: &mut Command,
    ephemeral: bool,
    resume_session_id: Option<&str>,
) {
    if ephemeral {
        cmd.arg("--no-session-persistence");
    } else if let Some(sid) = resume_session_id.filter(|s| !s.is_empty() && !s.starts_with("pending:")) {
        cmd.args(["--resume", sid]);
    }
}

fn logical_conversation(connection: &rusqlite::Connection, conversation: &str) -> String {
    if !conversation.starts_with("runtime:") {
        return conversation.to_owned();
    }
    connection
        .query_row(
            "SELECT conversation_id FROM agent_sessions WHERE runtime_conversation_id=?1",
            [conversation],
            |r| r.get::<_, String>(0),
        )
        .unwrap_or_else(|_| conversation.to_owned())
}

pub fn session(store: &Store, conversation: &str) -> Reply {
    store
        .connect()?
        .query_row(
            "SELECT thread_id,turn_id,model,runtime_version,workspace_path,status,error FROM claude_sessions WHERE conversation_id=?1",
            [conversation],
            |r| {
                Ok(json!({
                    "thread_id": r.get::<_, String>(0)?,
                    "turn_id": r.get::<_, Option<String>>(1)?,
                    "model": r.get::<_, String>(2)?,
                    "runtime_version": r.get::<_, String>(3)?,
                    "workspace_path": r.get::<_, String>(4)?,
                    "status": r.get::<_, String>(5)?,
                    "error": r.get::<_, Option<String>>(6)?
                }))
            },
        )
        .optional()
        .map(|s| s.unwrap_or(Value::Null))
        .map_err(|e| e.to_string())
}

pub fn recover(store: &Store) -> Result<(), String> {
    store
        .connect()?
        .execute(
            &format!(
                "UPDATE claude_sessions SET status='interrupted',error='应用已重启，上次 Claude Code 执行结果未知；请核对后处理。' WHERE status IN {ACTIVE}"
            ),
            [],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn set_status(
    store: &Store,
    conversation: &str,
    turn: &str,
    status: &str,
    error: Option<&str>,
) -> Result<(), String> {
    let mut connection = store.connect()?;
    let logical_cid = logical_conversation(&connection, conversation);
    let tx = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let changed = tx
        .execute(
            &format!("UPDATE claude_sessions SET status=?3,error=?4 WHERE conversation_id=?1 AND turn_id=?2 AND status IN {ACTIVE}"),
            params![conversation, turn, status, error],
        )
        .map_err(|e| e.to_string())?;
    if changed > 0 && matches!(status, "completed" | "failed" | "interrupted" | "cancelled") {
        tx.execute(
            "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,'task_end',?3,'claude')",
            params![conversation, format!("claude:end:{turn}"), status],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    if changed > 0 {
        if matches!(status, "completed" | "failed" | "interrupted" | "cancelled") {
            crate::git::finish_turn_snapshot(store, conversation, "claude");
            crate::notifications::notify_turn_finished(store, conversation, &logical_cid, "claude", status, error);
        }
        crate::events::emit_conversation_sync(&logical_cid);
    }
    Ok(())
}

fn extract_tool_result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter(|b| b["type"].as_str() == Some("text"))
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}\n…（已截断）")
    } else {
        prefix
    }
}

fn save_message(
    store: &Store,
    conversation: &str,
    item_id: &str,
    role: &str,
    text: &str,
    append: bool,
) -> Result<(), String> {
    let connection = store.connect()?;
    let logical_cid = logical_conversation(&connection, conversation);
    if append {
        let updated = connection
            .execute(
                "UPDATE codex_messages SET text=text||?3 WHERE conversation_id=?1 AND item_id=?2",
                params![conversation, item_id, text],
            )
            .map_err(|e| e.to_string())?;
        if updated == 0 {
            connection
                .execute(
                    "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,?3,?4,'claude')",
                    params![conversation, item_id, role, text],
                )
                .map_err(|e| e.to_string())?;
        }
        let end_chars: Option<u64> = connection
            .query_row(
                "SELECT length(text) FROM codex_messages WHERE conversation_id=?1 AND item_id=?2",
                params![conversation, item_id],
                |r| r.get::<_, i64>(0),
            )
            .ok()
            .and_then(|v| u64::try_from(v).ok());
        crate::events::emit_delta_with_end(
            &logical_cid,
            item_id,
            role,
            Some("claude"),
            "append",
            text,
            end_chars,
        );
    } else {
        connection
            .execute(
                "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,?3,?4,'claude')
                 ON CONFLICT(conversation_id,item_id) DO UPDATE SET text=excluded.text",
                params![conversation, item_id, role, text],
            )
            .map_err(|e| e.to_string())?;
        crate::events::emit_conversation_sync(&logical_cid);
    }
    Ok(())
}

fn kill_pid(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

impl Runtime {
    pub fn probe(&self, _store: &Store) -> Reply {
        if let Some(cached) = self.cached_probe.lock().map_err(|e| e.to_string())?.as_ref() {
            if cached["auth"].is_string() {
                return Ok(cached.clone());
            }
        }
        // No `operation` lock here: reading the model list can take seconds and must not block sends.
        let install = Installation::find()?;
        let caps = json!({
            "resume": true,
            "cancel": true,
            "approval": false,
            "tools": true,
            "streaming": true,
            "workspace_isolation": false
        });
        let (models, source, models_error) = match fetch_models(&install.executable) {
            Ok(models) => (models, "cli", None),
            Err(error) => (fallback_models(), "fallback", Some(error)),
        };
        let result = json!({
            "version": install.version,
            "executable": install.executable,
            "runtime_kind": "claude-code-cli",
            "auth": "Claude Code CLI 原厂登录（额度以真实执行为准）",
            "requires_auth": true,
            "models": models,
            "models_source": source,
            "models_error": models_error,
            "sidebar_warning": null,
            "capabilities": caps
        });
        // A degraded list is not cached, so the next probe asks the CLI again.
        if source == "cli" {
            *self.cached_probe.lock().map_err(|e| e.to_string())? = Some(result.clone());
        }
        Ok(result)
    }

    #[allow(dead_code)]
    pub fn send_recorded(
        &self,
        store: &Store,
        conversation: &str,
        model: &str,
        text: &str,
        role: &str,
    ) -> Reply {
        self.send_recorded_with_context(store, conversation, model, text, role, None)
    }

    pub fn send_recorded_with_context(
        &self,
        store: &Store,
        conversation: &str,
        model: &str,
        text: &str,
        role: &str,
        extra_context: Option<&str>,
    ) -> Reply {
        let _operation = self.operation.lock().map_err(|e| e.to_string())?;
        if text.trim().is_empty() || text.len() > 100_000 || model.is_empty() {
            return Err("请选择 Claude 模型，并填写有效消息。".into());
        }
        let busy: bool = store
            .connect()?
            .query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM claude_sessions WHERE conversation_id=?1 AND status IN {ACTIVE})"),
                [conversation],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if busy {
            return Err("当前 Claude Code 会话正在执行中，请等待完成或先取消。".into());
        }

        let install = Installation::find()?;
        let workspace = crate::storage::canonicalize_path(&PathBuf::from(
            store.conversation_root(conversation)?,
        ))
        .map_err(|e| format!("Claude Code 工作目录不可用：{e}"))?
        .to_str()
        .ok_or("Claude Code 工作目录无效")?
        .to_owned();
        let turn_id = uuid::Uuid::new_v4().to_string();

        let existing_thread: Option<String> = store
            .connect()?
            .query_row(
                "SELECT thread_id FROM claude_sessions WHERE conversation_id=?1",
                [conversation],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        let (logical_cid, ephemeral) = {
            let mut connection = store.connect()?;
            let logical_cid = logical_conversation(&connection, conversation);
            let ephemeral = crate::codex::is_ephemeral_invocation(&logical_cid, role);
            let initial_thread = if ephemeral {
                format!("pending:{turn_id}")
            } else {
                existing_thread
                    .clone()
                    .unwrap_or_else(|| format!("pending:{turn_id}"))
            };
            let tx = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO claude_sessions(conversation_id,thread_id,turn_id,model,runtime_version,workspace_path,status,error)
                 VALUES(?1,?2,?3,?4,?5,?6,'starting',NULL)
                 ON CONFLICT(conversation_id) DO UPDATE SET
                   thread_id=excluded.thread_id,
                   turn_id=excluded.turn_id,
                   model=excluded.model,
                   runtime_version=excluded.runtime_version,
                   workspace_path=excluded.workspace_path,
                   status='starting',
                   error=NULL",
                params![
                    conversation,
                    initial_thread,
                    turn_id,
                    model,
                    install.version,
                    workspace
                ],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,?3,?4,'claude')",
                params![conversation, format!("claude:in:{turn_id}"), role, text],
            )
            .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
            crate::events::emit_conversation_sync(&logical_cid);
            (logical_cid, ephemeral)
        };

        let resume_session_id = if ephemeral {
            None
        } else {
            existing_thread
                .as_deref()
                .filter(|id| !id.starts_with("pending:"))
                .map(str::to_owned)
        };

        let store_path = store.path.clone();
        let conv_owned = conversation.to_owned();
        let model_owned = model.to_owned();
        let effort_owned = crate::reasoning::read(store, conversation, "claude", model)?;
        let text_owned = match extra_context.map(str::trim).filter(|s| !s.is_empty()) {
            Some(ctx) => format!("{ctx}\n\n---\n\n{text}"),
            None => text.to_owned(),
        };
        let turn_owned = turn_id.clone();
        let pids = self.running_pids.clone();

        std::thread::spawn(move || {
            let store = Store { path: store_path };
            let still_starting = store
                .connect()
                .ok()
                .and_then(|c| {
                    c.query_row(
                        "SELECT status='starting' FROM claude_sessions WHERE conversation_id=?1 AND turn_id=?2",
                        params![conv_owned, turn_owned],
                        |r| r.get::<_, bool>(0),
                    )
                    .ok()
                })
                .unwrap_or(false);
            if !still_starting {
                return;
            }
            crate::git::begin_turn_snapshot(&conv_owned, "claude", &workspace);
            let prepared = prepare_prompt(&store, &text_owned);
            let mut cmd = command(&install.executable);
            cmd.current_dir(&workspace);
            if prepared.stream_json_input.is_some() {
                cmd.args([
                    "-p",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--include-partial-messages",
                    "--verbose",
                    "--permission-mode",
                    "bypassPermissions",
                    "--model",
                    &model_owned,
                ])
                .stdin(Stdio::piped());
            } else {
                cmd.args([
                    "-p",
                    &prepared.text,
                    "--output-format",
                    "stream-json",
                    "--include-partial-messages",
                    "--verbose",
                    "--permission-mode",
                    "bypassPermissions",
                    "--model",
                    &model_owned,
                ])
                .stdin(Stdio::null());
            }
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

            for dir in &prepared.extra_dirs {
                cmd.arg("--add-dir").arg(dir);
            }

            apply_reasoning_effort(&mut cmd, effort_owned.as_deref());
            apply_session_persistence_args(&mut cmd, ephemeral, resume_session_id.as_deref());

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(err) => {
                    let _ = set_status(
                        &store,
                        &conv_owned,
                        &turn_owned,
                        "failed",
                        Some(&format!("启动 Claude Code 失败：{err}")),
                    );
                    return;
                }
            };

            if let Some(payload) = prepared.stream_json_input {
                if let Some(mut stdin) = child.stdin.take() {
                    std::thread::spawn(move || {
                        let _ = stdin.write_all(payload.as_bytes());
                        let _ = stdin.write_all(b"\n");
                        let _ = stdin.flush();
                    });
                }
            }

            let pid = child.id();
            if let Ok(mut map) = pids.lock() {
                map.insert(conv_owned.clone(), pid);
            }
            let transitioned_to_running = store
                .connect()
                .ok()
                .and_then(|c| {
                    c.execute(
                        "UPDATE claude_sessions SET status='running' WHERE conversation_id=?1 AND turn_id=?2 AND status='starting'",
                        params![conv_owned, turn_owned],
                    )
                    .ok()
                })
                .unwrap_or(0)
                > 0;
            if !transitioned_to_running {
                if let Ok(mut map) = pids.lock() {
                    map.remove(&conv_owned);
                }
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            crate::events::emit_conversation_sync(&logical_cid);

            let mut msg_seq: usize = 0;
            let mut msg_item = format!("claude:msg:{turn_owned}:{msg_seq}");
            let mut current_msg_text = String::new();
            let mut any_emitted_text = false;
            let mut saw_tool_in_msg = false;
            let mut had_error: Option<String> = None;
            let mut last_assistant_usage: Option<(i64, i64, i64)> = None;
            let mut tool_payloads: std::collections::HashMap<String, Value> =
                std::collections::HashMap::new();

            if let Some(stdout) = child.stdout.take() {
                let reader = BufReader::new(stdout);
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                        continue;
                    };
                    let kind = val["type"].as_str().unwrap_or("");
                    if let Some(sid) = val["session_id"].as_str().filter(|s| !s.is_empty()) {
                        if let Ok(conn) = store.connect() {
                            let _ = conn.execute(
                                "UPDATE claude_sessions SET thread_id=?2 WHERE conversation_id=?1",
                                params![conv_owned, sid],
                            );
                        }
                    }

                    match kind {
                        "stream_event" => {
                            let event = &val["event"];
                            match event["type"].as_str().unwrap_or("") {
                                "message_start" => {
                                    if saw_tool_in_msg || !current_msg_text.is_empty() {
                                        msg_seq += 1;
                                        msg_item = format!("claude:msg:{turn_owned}:{msg_seq}");
                                        current_msg_text.clear();
                                        saw_tool_in_msg = false;
                                    }
                                }
                                "content_block_delta" => {
                                    let delta = &event["delta"];
                                    match delta["type"].as_str().unwrap_or("") {
                                        "text_delta" => {
                                            if let Some(chunk) = delta["text"].as_str() {
                                                if !chunk.is_empty() {
                                                    current_msg_text.push_str(chunk);
                                                    any_emitted_text = true;
                                                    let _ = save_message(
                                                        &store,
                                                        &conv_owned,
                                                        &msg_item,
                                                        "assistant",
                                                        chunk,
                                                        true,
                                                    );
                                                }
                                            }
                                        }
                                        "thinking_delta" => {
                                            if let Some(chunk) = delta["thinking"].as_str() {
                                                if !chunk.is_empty() {
                                                    let idx = event["index"].as_u64().unwrap_or(0);
                                                    let tid = format!("claude:think:{turn_owned}:{msg_seq}:{idx}");
                                                    let _ = save_message(
                                                        &store,
                                                        &conv_owned,
                                                        &tid,
                                                        "thinking",
                                                        chunk,
                                                        true,
                                                    );
                                                }
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                _ => {}
                            }
                        }
                        "assistant" => {
                            if let Some(usage) = extract_claude_usage(&val["message"]["usage"]) {
                                last_assistant_usage = Some(usage);
                            }
                            if let Some(blocks) = val["message"]["content"].as_array() {
                                for (idx, block) in blocks.iter().enumerate() {
                                    match block["type"].as_str().unwrap_or("") {
                                        "text" => {
                                            if let Some(t) = block["text"].as_str() {
                                                let delta = if t.starts_with(&current_msg_text) {
                                                    &t[current_msg_text.len()..]
                                                } else if current_msg_text.is_empty() {
                                                    t
                                                } else {
                                                    ""
                                                };
                                                if !delta.is_empty() {
                                                    current_msg_text.push_str(delta);
                                                    any_emitted_text = true;
                                                    let _ = save_message(
                                                        &store,
                                                        &conv_owned,
                                                        &msg_item,
                                                        "assistant",
                                                        delta,
                                                        true,
                                                    );
                                                }
                                            }
                                        }
                                        "thinking" => {
                                            if let Some(thinking) = block["thinking"].as_str() {
                                                if !thinking.trim().is_empty() {
                                                    let tid = format!("claude:think:{turn_owned}:{msg_seq}:{idx}");
                                                    let _ = save_message(
                                                        &store,
                                                        &conv_owned,
                                                        &tid,
                                                        "thinking",
                                                        thinking,
                                                        false,
                                                    );
                                                }
                                            }
                                        }
                                        "tool_use" => {
                                            saw_tool_in_msg = true;
                                            let tool_id = block["id"]
                                                .as_str()
                                                .unwrap_or("tool");
                                            let name = block["name"].as_str().unwrap_or("tool");
                                            let input = &block["input"];
                                            let payload_value = json!({
                                                "tool": name,
                                                "input": input
                                            });
                                            tool_payloads
                                                .insert(tool_id.to_owned(), payload_value.clone());
                                            let payload = payload_value.to_string();
                                            let tid = format!("claude:tool:{turn_owned}:{tool_id}");
                                            let _ = save_message(
                                                &store,
                                                &conv_owned,
                                                &tid,
                                                "tool",
                                                &payload,
                                                false,
                                            );
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        "user" => {
                            if let Some(blocks) = val["message"]["content"].as_array() {
                                for block in blocks {
                                    if block["type"].as_str() != Some("tool_result") {
                                        continue;
                                    }
                                    let Some(id) = block["tool_use_id"]
                                        .as_str()
                                        .filter(|s| !s.is_empty())
                                    else {
                                        continue;
                                    };
                                    let Some(mut payload) = tool_payloads.remove(id) else {
                                        continue;
                                    };
                                    let result_text = truncate_chars(
                                        &extract_tool_result_text(&block["content"]),
                                        4_000,
                                    );
                                    let is_error =
                                        block["is_error"].as_bool().unwrap_or(false);
                                    if let Some(obj) = payload.as_object_mut() {
                                        obj.insert(
                                            "result".to_owned(),
                                            Value::String(result_text),
                                        );
                                        obj.insert(
                                            "is_error".to_owned(),
                                            Value::Bool(is_error),
                                        );
                                    }
                                    let tid = format!("claude:tool:{turn_owned}:{id}");
                                    let _ = save_message(
                                        &store,
                                        &conv_owned,
                                        &tid,
                                        "tool",
                                        &payload.to_string(),
                                        false,
                                    );
                                }
                            }
                        }
                        "result" => {
                            if val["is_error"].as_bool().unwrap_or(false) {
                                had_error = val["result"]
                                    .as_str()
                                    .map(str::to_owned)
                                    .or_else(|| Some("Claude Code 执行失败".to_owned()));
                            } else if !any_emitted_text {
                                if let Some(res_text) = val["result"].as_str() {
                                    if !res_text.trim().is_empty() {
                                        current_msg_text.push_str(res_text);
                                        any_emitted_text = true;
                                        let _ = save_message(
                                            &store,
                                            &conv_owned,
                                            &msg_item,
                                            "assistant",
                                            res_text,
                                            true,
                                        );
                                    }
                                }
                            }
                            if let Some((input_tokens, output_tokens, cache_read)) =
                                last_assistant_usage.or_else(|| extract_claude_usage(&val["usage"]))
                            {
                                crate::usage::record(
                                    &store.path,
                                    "claude",
                                    "claude",
                                    &model_owned,
                                    &conv_owned,
                                    input_tokens,
                                    output_tokens,
                                    cache_read,
                                    claude_context_window(&val["modelUsage"]),
                                    if val["is_error"].as_bool().unwrap_or(false) {
                                        "failed"
                                    } else {
                                        "completed"
                                    },
                                );
                            }
                        }
                        _ => {}
                    }
                }
            }

            let status = child.wait();
            if let Ok(mut map) = pids.lock() {
                map.remove(&conv_owned);
            }

            if let Some(err_msg) = had_error {
                let _ = set_status(&store, &conv_owned, &turn_owned, "failed", Some(&err_msg));
            } else if status.map(|s| s.success()).unwrap_or(false) {
                let _ = set_status(&store, &conv_owned, &turn_owned, "completed", None);
            } else {
                let mut stderr_msg = String::new();
                if let Some(mut err_stream) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut err_stream, &mut stderr_msg);
                }
                let detail = stderr_msg.trim();
                let msg = if detail.is_empty() {
                    "Claude Code 进程异常退出，请确认本机已完成 claude login。".to_owned()
                } else {
                    detail.chars().take(400).collect()
                };
                let _ = set_status(&store, &conv_owned, &turn_owned, "failed", Some(&msg));
            }
        });

        Ok(json!({
            "turn_id": turn_id,
            "status": "starting"
        }))
    }

    pub fn cancel(&self, store: &Store, conversation: &str) -> Reply {
        if let Ok(mut map) = self.running_pids.lock() {
            if let Some(pid) = map.remove(conversation) {
                kill_pid(pid);
            }
        }
        let turn: Option<String> = store
            .connect()?
            .query_row(
                "SELECT turn_id FROM claude_sessions WHERE conversation_id=?1",
                [conversation],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .flatten();
        if let Some(t) = turn {
            let _ = set_status(store, conversation, &t, "cancelled", None);
        }
        Ok(json!({ "cancelled": true }))
    }

    pub fn shutdown(&self) {
        if let Ok(mut map) = self.running_pids.lock() {
            for (_, pid) in map.drain() {
                kill_pid(pid);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepares_stream_json_payload_for_image_attachments() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store {
            path: dir.path().join("ai-gent.sqlite"),
        };
        let saved_png = crate::attachments::save(&store, "shot.png", "image/png", "iVBORw0KGgo=").unwrap();
        let saved_txt = crate::attachments::save(&store, "notes.txt", "text/plain", "aGVsbG8=").unwrap();

        let prompt = format!(
            "选哪个？\n![shot.png](ai-gent-attachment:{})\n[notes.txt](ai-gent-attachment:{})",
            saved_png.id, saved_txt.id
        );
        let prepared = prepare_prompt(&store, &prompt);

        assert!(prepared.text.contains(&format!("[附件本地路径: {}]", saved_txt.path)));
        assert_eq!(prepared.extra_dirs.len(), 1);
        let payload_str = prepared.stream_json_input.expect("expected stream-json payload");
        let payload: Value = serde_json::from_str(&payload_str).unwrap();
        assert_eq!(payload["type"], "user");
        assert_eq!(payload["message"]["role"], "user");
        let content = payload["message"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], prepared.text);
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["source"]["type"], "base64");
        assert_eq!(content[1]["source"]["media_type"], "image/png");
        assert_eq!(content[1]["source"]["data"], "iVBORw0KGgo=");
    }

    #[test]
    fn keeps_plain_text_mode_when_no_image_attachments() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store {
            path: dir.path().join("ai-gent.sqlite"),
        };
        let prepared = prepare_prompt(&store, "你好，帮我看下代码");
        assert!(prepared.stream_json_input.is_none());
        assert!(prepared.extra_dirs.is_empty());
        assert_eq!(prepared.text, "你好，帮我看下代码");
    }

    #[test]
    fn extracts_and_truncates_tool_result_text_on_char_boundaries() {
        assert_eq!(
            extract_tool_result_text(&json!("命令执行成功")),
            "命令执行成功"
        );
        assert_eq!(
            extract_tool_result_text(&json!([
                {"type": "text", "text": "第一行"},
                {"type": "image", "source": {}},
                {"type": "text", "text": "第二行"}
            ])),
            "第一行\n第二行"
        );
        assert_eq!(extract_tool_result_text(&json!(null)), "");

        let long_zh = "汉".repeat(4_005);
        let truncated = truncate_chars(&long_zh, 4_000);
        assert!(truncated.ends_with("\n…（已截断）"));
        assert_eq!(
            truncated.strip_suffix("\n…（已截断）").unwrap().chars().count(),
            4_000
        );
        assert_eq!(truncate_chars("短输出", 4_000), "短输出");
    }

    fn sample_initialize_response() -> Value {
        json!({"type":"control_response","response":{"subtype":"success","request_id":"agentcrew-models","response":{"models":[
            {"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default (recommended)","description":"d","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"],"supportsThinkingOff":false},
            {"value":"claude-fable-5-2","resolvedModel":"claude-fable-5-2","displayName":"Fable","supportsEffort":true,"supportedEffortLevels":["low","medium","high","xhigh","max"]},
            {"value":"plain","displayName":"","supportsEffort":false},
            {"value":"thinker","supportsEffort":true,"supportedEffortLevels":["low","high"],"supportsThinkingOff":true},
            {"displayName":"no value"}
        ]}}})
    }

    #[test]
    fn parses_models_from_initialize_response() {
        let models = parse_models(&sample_initialize_response()).unwrap();
        let ids: Vec<&str> = models.iter().filter_map(|m| m["model"].as_str()).collect();
        assert_eq!(ids, vec!["default", "claude-fable-5-2", "plain", "thinker"]);
        assert_eq!(models[0]["isDefault"], true);
        assert_eq!(models[1]["isDefault"], false);
        let efforts = |m: &Value| -> Vec<String> {
            m["supportedReasoningEfforts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["reasoningEffort"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(efforts(&models[0]), ["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(models[0]["defaultReasoningEffort"], "medium");
        // supportsEffort=false -> no picker; displayName empty -> falls back to the id.
        assert!(efforts(&models[2]).is_empty());
        assert_eq!(models[2]["displayName"], "plain");
        // "off" only appears when the CLI says thinking can be turned off.
        assert_eq!(efforts(&models[3]), ["off", "low", "high"]);
        assert_eq!(models[3]["defaultReasoningEffort"], "high");
    }

    /// Needs a logged-in local `claude`; run with `cargo test --lib live_claude_models -- --ignored`.
    #[test]
    #[ignore]
    fn live_claude_models() {
        let install = Installation::find().unwrap();
        let models = fetch_models(&install.executable).unwrap();
        for m in &models {
            println!("{} | {} | {:?}", m["model"], m["displayName"], m["supportedReasoningEfforts"]);
        }
        assert!(models.iter().any(|m| m["isDefault"] == true));
    }

    #[test]
    fn rejects_failed_or_empty_initialize_response() {
        let failed = json!({"type":"control_response","response":{"subtype":"error","error":"boom"}});
        assert!(parse_models(&failed).unwrap_err().contains("boom"));
        let missing = json!({"response":{"subtype":"success","response":{}}});
        assert!(parse_models(&missing).is_err());
        let empty = json!({"response":{"subtype":"success","response":{"models":[]}}});
        assert!(parse_models(&empty).is_err());
    }

    #[test]
    fn fallback_models_use_aliases_only() {
        let models = fallback_models();
        assert_eq!(models.iter().filter(|m| m["isDefault"] == true).count(), 1);
        for m in &models {
            let id = m["model"].as_str().unwrap();
            assert!(!id.contains('-') && !id.chars().any(|c| c.is_ascii_digit()), "{id}");
        }
    }

    #[test]
    fn applies_reasoning_effort_args_and_env() {
        let mut cmd_off = Command::new("claude");
        apply_reasoning_effort(&mut cmd_off, Some("off"));
        let args_off: Vec<String> = cmd_off
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args_off,
            vec!["--settings", r#"{"alwaysThinkingEnabled":false}"#]
        );
        let envs_off: Vec<(String, Option<String>)> = cmd_off
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| val.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert!(envs_off
            .iter()
            .any(|(k, v)| k == "CLAUDE_CODE_DISABLE_THINKING" && v.as_deref() == Some("1")));
        assert!(envs_off
            .iter()
            .any(|(k, v)| k == "CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING" && v.as_deref() == Some("1")));
        assert!(envs_off
            .iter()
            .any(|(k, v)| k == "MAX_THINKING_TOKENS" && v.as_deref() == Some("0")));
        assert!(envs_off
            .iter()
            .any(|(k, v)| k == "CLAUDE_CODE_EFFORT_LEVEL" && v.as_deref() == Some("low")));

        let mut cmd_low = Command::new("claude");
        apply_reasoning_effort(&mut cmd_low, Some("low"));
        assert_eq!(cmd_low.get_args().count(), 0);
        let envs_low: Vec<(String, Option<String>)> = cmd_low
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| val.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert!(envs_low
            .iter()
            .any(|(k, v)| k == "CLAUDE_CODE_EFFORT_LEVEL" && v.as_deref() == Some("low")));

        let mut cmd_none = Command::new("claude");
        apply_reasoning_effort(&mut cmd_none, None);
        assert_eq!(cmd_none.get_args().count(), 0);
        assert_eq!(cmd_none.get_envs().count(), 0);
    }

    #[test]
    fn extracts_claude_single_turn_usage_including_cache_creation() {
        let u = json!({
            "input_tokens": 3,
            "cache_creation_input_tokens": 6459,
            "cache_read_input_tokens": 133304,
            "output_tokens": 485
        });
        assert_eq!(extract_claude_usage(&u), Some((6462, 485, 133304)));
        assert_eq!(extract_claude_usage(&json!({})), None);
        assert_eq!(
            extract_claude_usage(&json!({"cache_read_input_tokens": 1000})),
            Some((0, 0, 1000))
        );
    }

    #[test]
    fn reads_context_window_from_result_model_usage() {
        let mu = json!({
            "claude-haiku-5-5": {"inputTokens": 47165, "cacheReadInputTokens": 0, "contextWindow": 1000000},
            "claude-opus-5-5": {"inputTokens": 900, "contextWindow": 200000}
        });
        assert_eq!(claude_context_window(&mu), 1_000_000);
        assert_eq!(claude_context_window(&json!({})), 0);
        assert_eq!(claude_context_window(&Value::Null), 0);
    }

    #[test]
    fn applies_session_persistence_args_for_ephemeral_and_persistent_calls() {
        for (cid, role) in [
            ("group-1", "assignment"),
            ("delegate-task-1", "user"),
            ("dev-reviewer-round-1", "user"),
        ] {
            let ephemeral = crate::codex::is_ephemeral_invocation(cid, role);
            assert!(ephemeral, "expected ephemeral for {cid}/{role}");
            let mut cmd = Command::new("claude");
            apply_session_persistence_args(&mut cmd, ephemeral, Some("old-session-123"));
            let args: Vec<String> = cmd
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert_eq!(args, vec!["--no-session-persistence"]);
        }

        for (cid, role) in [
            ("dev-coder-round-1", "user"),
            ("codex-personal", "user"),
            ("project-session-1", "user"),
            ("dev-session-main", "user"),
        ] {
            let ephemeral = crate::codex::is_ephemeral_invocation(cid, role);
            assert!(!ephemeral, "expected persistent for {cid}/{role}");
            let mut cmd_resume = Command::new("claude");
            apply_session_persistence_args(&mut cmd_resume, ephemeral, Some("saved-session-456"));
            let args_resume: Vec<String> = cmd_resume
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert_eq!(args_resume, vec!["--resume", "saved-session-456"]);

            let mut cmd_fresh = Command::new("claude");
            apply_session_persistence_args(&mut cmd_fresh, ephemeral, Some("pending:turn-1"));
            assert_eq!(cmd_fresh.get_args().count(), 0);
        }
    }
}
