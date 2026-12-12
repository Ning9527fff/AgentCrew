mod cli_runner;
mod discover;
mod mcp_bridge;
mod mcp_stdio;
#[cfg(test)]
mod tests;
mod trajectory;

#[allow(unused_imports)]
pub(crate) use cli_runner::CliRunner;
#[allow(unused_imports)]
pub(crate) use discover::{
    discover_trae, discover_trae_in, parse_trae_config_models, TraeSurface, WindowsProgramRoots,
};
pub use mcp_bridge::*;
pub use mcp_stdio::*;

use crate::providers::ACTIVE_SESSION_STATUSES;
use crate::storage::Store;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Mutex;

/// Upper bound on user prompt bytes accepted for a single Trae turn to prevent
/// oversized CLI argument vectors or unbounded in-memory bridge payloads.
const MAX_PROMPT_BYTES: usize = 100_000;

pub(super) struct TurnRequest<'a> {
    pub conversation_id: &'a str,
    pub model: &'a str,
    pub runtime_version: &'a str,
    pub role: &'a str,
    pub text: &'a str,
    pub extra_context: Option<&'a str>,
}

pub(super) struct PreparedTurn {
    pub turn_id: String,
    pub prompt: String,
    pub workspace_path: String,
    pub logical_conversation_id: String,
}

pub(super) fn model_catalog_item(
    model_id: &str,
    display_name: &str,
    description: &str,
    is_default: bool,
) -> Value {
    json!({
        "model": model_id,
        "displayName": display_name,
        "description": description,
        "isDefault": is_default,
        "supportedReasoningEfforts": [],
        "defaultReasoningEffort": Value::Null,
    })
}

pub(crate) fn default_trae_models() -> Vec<Value> {
    vec![
        model_catalog_item(
            "doubao-seed-1.6",
            "Doubao Seed 1.6",
            "Trae 默认模型别名",
            true,
        ),
        model_catalog_item("deepseek-chat", "DeepSeek V3", "Trae 默认模型别名", false),
        model_catalog_item(
            "deepseek-reasoner",
            "DeepSeek R1",
            "Trae 默认模型别名",
            false,
        ),
        model_catalog_item(
            "claude-sonnet-4-20250514",
            "Claude Sonnet 4",
            "Trae 默认模型别名",
            false,
        ),
    ]
}

pub(crate) fn logical_conversation_id(
    connection: &rusqlite::Connection,
    conversation_id: &str,
) -> Result<String, String> {
    if !conversation_id.starts_with("runtime:") {
        return Ok(conversation_id.to_owned());
    }

    let mapped: Option<String> = connection
        .query_row(
            "SELECT conversation_id FROM agent_sessions WHERE runtime_conversation_id=?1",
            [conversation_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    Ok(mapped.unwrap_or_else(|| conversation_id.to_owned()))
}

pub fn session(store: &Store, conversation_id: &str) -> Result<Value, String> {
    let connection = store.connect()?;
    let raw_json: Option<String> = connection
        .query_row(
            "SELECT json_object(\
                'thread_id',thread_id,\
                'turn_id',turn_id,\
                'model',model,\
                'runtime_version',runtime_version,\
                'workspace_path',workspace_path,\
                'status',status,\
                'error',error\
            ) FROM trae_sessions WHERE conversation_id=?1",
            [conversation_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    match raw_json {
        Some(serialized) => serde_json::from_str(&serialized).map_err(|e| e.to_string()),
        None => Ok(Value::Null),
    }
}

pub fn recover(store: &Store) -> Result<(), String> {
    let interrupted_reason = "应用已重启，上次 Trae 执行结果未知；请核对后处理。";
    let sql = format!(
        "UPDATE trae_sessions SET status='interrupted',error=?1 WHERE status IN {ACTIVE_SESSION_STATUSES}"
    );
    store
        .connect()?
        .execute(&sql, [interrupted_reason])
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub(crate) fn save_message(
    store: &Store,
    conversation_id: &str,
    item_id: &str,
    role: &str,
    text: &str,
) {
    let Ok(connection) = store.connect() else {
        return;
    };

    let inserted = connection.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) \
         VALUES(?1,?2,?3,?4,'trae') \
         ON CONFLICT(conversation_id,item_id) DO UPDATE SET text=excluded.text",
        params![conversation_id, item_id, role, text],
    );
    if inserted.is_ok() {
        let sync_id = logical_conversation_id(&connection, conversation_id)
            .unwrap_or_else(|_| conversation_id.to_owned());
        crate::events::emit_conversation_sync(&sync_id);
    }
}

pub(crate) fn set_status(
    store: &Store,
    conversation_id: &str,
    turn_id: &str,
    status: &str,
    error_message: Option<&str>,
) {
    let Ok(mut connection) = store.connect() else {
        return;
    };
    let sync_id = logical_conversation_id(&connection, conversation_id)
        .unwrap_or_else(|_| conversation_id.to_owned());

    let Ok(tx) = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
    else {
        return;
    };

    let update_sql = format!(
        "UPDATE trae_sessions \
         SET status=?3,error=?4,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') \
         WHERE conversation_id=?1 AND turn_id=?2 AND status IN {ACTIVE_SESSION_STATUSES}"
    );
    let updated_rows = tx
        .execute(
            &update_sql,
            params![conversation_id, turn_id, status, error_message],
        )
        .unwrap_or(0);
    let is_terminal = matches!(status, "completed" | "failed" | "interrupted" | "cancelled");

    if updated_rows > 0 && is_terminal {
        let end_item_id = format!("trae:end:{turn_id}");
        let _ = tx.execute(
            "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) \
             VALUES(?1,?2,'task_end',?3,'trae')",
            params![conversation_id, end_item_id, status],
        );
    }

    if tx.commit().is_ok() && updated_rows > 0 {
        if is_terminal {
            crate::git::finish_turn_snapshot(store, conversation_id, "trae");
            crate::notifications::notify_turn_finished(
                store,
                conversation_id,
                &sync_id,
                "trae",
                status,
                error_message,
            );
        }
        crate::events::emit_conversation_sync(&sync_id);
    }
}

fn build_turn_prompt(store: &Store, text: &str, extra_context: Option<&str>) -> String {
    let trimmed_context = extra_context.map(str::trim).filter(|ctx| !ctx.is_empty());
    let mut prompt = match trimmed_context {
        Some(context) => format!("{context}\n\n---\n\n{text}"),
        None => text.to_owned(),
    };

    for attachment_id in crate::attachments::extract_ids(text) {
        if let Ok(file) = crate::attachments::find(store, &attachment_id) {
            prompt.push_str(&format!("\n[附件本地路径: {}]", file.path.display()));
        }
    }
    prompt
}

pub(super) fn begin_turn_prompt(
    store: &Store,
    request: TurnRequest<'_>,
) -> Result<PreparedTurn, String> {
    // Phase 1: validate inputs and resolve workspace & attachments before opening a write transaction.
    if request.text.trim().is_empty()
        || request.text.len() > MAX_PROMPT_BYTES
        || request.model.trim().is_empty()
    {
        return Err("请选择 Trae 模型，并填写有效消息。".into());
    }

    let raw_root = store.conversation_root(request.conversation_id)?;
    let canonical_root = crate::storage::canonicalize_path(Path::new(&raw_root))
        .map_err(|e| format!("Trae 工作目录不可用：{e}"))?;
    let workspace_path = canonical_root
        .to_str()
        .ok_or("Trae 工作目录路径无效。")?
        .to_owned();

    let prompt = build_turn_prompt(store, request.text, request.extra_context);
    let turn_id = uuid::Uuid::new_v4().to_string();

    // Phase 2: atomically check busy state and persist starting turn inside an Immediate transaction.
    let mut connection = store.connect()?;
    let tx = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;

    let busy_sql = format!(
        "SELECT EXISTS(SELECT 1 FROM trae_sessions WHERE conversation_id=?1 AND status IN {ACTIVE_SESSION_STATUSES})"
    );
    let is_busy: bool = tx
        .query_row(&busy_sql, [request.conversation_id], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    if is_busy {
        return Err("当前 Trae 会话正在执行中，请等待完成或先取消。".into());
    }

    let sync_id = logical_conversation_id(&tx, request.conversation_id)?;
    let previous_thread_id: Option<String> = tx
        .query_row(
            "SELECT thread_id FROM trae_sessions WHERE conversation_id=?1",
            [request.conversation_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;

    let is_ephemeral = crate::codex::is_ephemeral_invocation(&sync_id, request.role);
    let thread_id = match previous_thread_id {
        Some(existing) if !is_ephemeral => existing,
        _ => format!("trae:{turn_id}"),
    };

    tx.execute(
        "INSERT INTO trae_sessions(conversation_id,thread_id,turn_id,model,runtime_version,workspace_path,status,error) \
         VALUES(?1,?2,?3,?4,?5,?6,'starting',NULL) \
         ON CONFLICT(conversation_id) DO UPDATE SET \
           thread_id=excluded.thread_id,\
           turn_id=excluded.turn_id,\
           model=excluded.model,\
           runtime_version=excluded.runtime_version,\
           workspace_path=excluded.workspace_path,\
           status='starting',\
           error=NULL,\
           updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')",
        params![
            request.conversation_id,
            thread_id,
            turn_id,
            request.model,
            request.runtime_version,
            workspace_path,
        ],
    )
    .map_err(|e| e.to_string())?;

    let input_item_id = format!("trae:in:{turn_id}");
    tx.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,?3,?4,'trae')",
        params![
            request.conversation_id,
            input_item_id,
            request.role,
            request.text,
        ],
    )
    .map_err(|e| e.to_string())?;

    tx.commit().map_err(|e| e.to_string())?;

    // Phase 3: notify frontend of the newly recorded turn.
    crate::events::emit_conversation_sync(&sync_id);

    Ok(PreparedTurn {
        turn_id,
        prompt,
        workspace_path,
        logical_conversation_id: sync_id,
    })
}

#[derive(Default)]
pub struct Runtime {
    operation: Mutex<()>,
    cli_runner: cli_runner::CliRunner,
    cached_probe: Mutex<Option<Value>>,
}

impl Runtime {
    pub fn probe(&self, _store: &Store) -> Result<Value, String> {
        {
            let cached = self.cached_probe.lock().map_err(|e| e.to_string())?.clone();
            if let Some(existing) = cached {
                return Ok(existing);
            }
        }

        let capabilities = json!({
            "resume": false,
            "cancel": true,
            "approval": false,
            "tools": true,
            "streaming": true,
            "workspace_isolation": false,
        });

        let payload = match discover_trae()? {
            TraeSurface::Cli {
                executable,
                version,
                config_models,
            } => json!({
                "runtime_kind": "trae-agent",
                "capabilities": capabilities,
                "version": version,
                "surface": "cli",
                "executable": executable,
                "auth": "Trae CLI (trae-agent) 无头直连（认证与额度以真实执行为准）",
                "requires_auth": true,
                "models_source": "config",
                "models": config_models,
            }),
            TraeSurface::DesktopIde {
                edition,
                app_path,
                launcher,
                version,
            } => {
                let executable = launcher.unwrap_or_else(|| app_path.clone());
                let auth_text = format!(
                    "已检测到本机 {edition} 桌面版，可通过 MCP 任务桥接或安装 trae-cli 协同"
                );
                json!({
                    "runtime_kind": "trae-agent",
                    "capabilities": capabilities,
                    "version": version,
                    "surface": "desktop_ide",
                    "edition": edition,
                    "executable": executable,
                    "app_path": app_path,
                    "auth": auth_text,
                    "requires_auth": false,
                    "models_source": "desktop_ide",
                    "models": default_trae_models(),
                })
            }
        };

        *self.cached_probe.lock().map_err(|e| e.to_string())? = Some(payload.clone());
        Ok(payload)
    }

    pub fn send_recorded_with_context(
        &self,
        store: &Store,
        conversation_id: &str,
        model: &str,
        text: &str,
        role: &str,
        extra_context: Option<&str>,
    ) -> Result<Value, String> {
        let _operation_guard = self.operation.lock().map_err(|e| e.to_string())?;

        match discover_trae()? {
            TraeSurface::Cli {
                executable,
                version,
                ..
            } => self.cli_runner.send_cli(
                store,
                executable,
                TurnRequest {
                    conversation_id,
                    model,
                    runtime_version: &version,
                    role,
                    text,
                    extra_context,
                },
            ),
            TraeSurface::DesktopIde {
                edition, version, ..
            } => mcp_bridge::enqueue_bridge_turn(
                store,
                edition,
                TurnRequest {
                    conversation_id,
                    model,
                    runtime_version: &version,
                    role,
                    text,
                    extra_context,
                },
            ),
        }
    }

    pub fn cancel(&self, store: &Store, conversation_id: &str) -> Result<Value, String> {
        self.cli_runner.cancel(store, conversation_id)
    }

    pub fn shutdown(&self) {
        mcp_bridge::clear_bridge_tasks();
        self.cli_runner.shutdown();
    }
}
