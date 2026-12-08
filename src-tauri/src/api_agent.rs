use crate::storage::Store;
use futures_util::StreamExt;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

type Reply = Result<Value, String>;
const ACTIVE: &str = "('starting','running','waiting_approval','cancel_requested','stopping')";
const MAX_HISTORY_MESSAGES: usize = 40;

#[derive(Default)]
pub struct Runtime {
    active_cancels: Arc<Mutex<HashMap<String, (Arc<AtomicBool>, tauri::async_runtime::JoinHandle<()>)>>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiAgentConfigRecord {
    pub agent_id: String,
    pub display_name: String,
    pub protocol: String,
    pub base_url: String,
    pub api_key: String,
    pub default_model: String,
    pub models: Vec<String>,
    pub system_prompt: String,
    pub temperature: Option<f64>,
    pub max_context_tokens: i64,
}

#[derive(Debug, Serialize)]
pub struct ApiAgentConfigPublic {
    pub agent_id: String,
    pub display_name: String,
    pub protocol: String,
    pub base_url: String,
    pub has_api_key: bool,
    pub api_key_hint: String,
    pub default_model: String,
    pub models: Vec<String>,
    pub system_prompt: String,
    pub temperature: Option<f64>,
    pub max_context_tokens: i64,
}

#[derive(Debug, Deserialize)]
pub struct ApiAgentInput {
    pub display_name: String,
    pub protocol: String,
    pub base_url: String,
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
    pub default_model: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub system_prompt: String,
    pub temperature: Option<f64>,
    pub max_context_tokens: Option<i64>,
}

pub fn protocol_label(protocol: &str) -> &'static str {
    match protocol {
        "anthropic" => "Anthropic API",
        _ => "OpenAI API",
    }
}

pub fn normalize_protocol(raw: &str) -> String {
    match raw.trim() {
        "anthropic" | "anthropic-messages" => "anthropic".to_owned(),
        _ => "openai-chat".to_owned(),
    }
}

pub fn normalize_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("请填写 Base URL。".into());
    }
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("Base URL 必须以 http:// 或 https:// 开头。".into());
    }
    Ok(trimmed.to_owned())
}

pub fn resolve_api_key(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if let Some(rest) = trimmed.strip_prefix('$') {
        let var_name = rest
            .strip_prefix('{')
            .and_then(|s| s.strip_suffix('}'))
            .unwrap_or(rest)
            .trim();
        if var_name.is_empty() {
            return Err("环境变量名称不能为空。".into());
        }
        return std::env::var(var_name)
            .map_err(|_| format!("未找到本机环境变量 {var_name}，请先配置或在设置中直接填写 API Key。"));
    }
    Ok(trimmed.to_owned())
}

pub fn mask_api_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with('$') {
        return trimmed.to_owned();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "••••••••".to_owned();
    }
    let prefix: String = chars.iter().take(4).collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}••••{suffix}")
}

fn auth_summary(raw_key: &str) -> String {
    let trimmed = raw_key.trim();
    if trimmed.is_empty() {
        "无密钥（本地/免鉴权端点）".to_owned()
    } else if trimmed.starts_with('$') {
        format!("环境变量 {trimmed}")
    } else {
        format!("API Key ({})", mask_api_key(trimmed))
    }
}

fn capabilities_json() -> Value {
    json!({
        "resume": true,
        "cancel": true,
        "approval": false,
        "tools": false,
        "streaming": true,
        "acp": false,
        "steer": false
    })
}

fn build_http_client(timeout_secs: u64) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(timeout_secs))
        .build()
        .map_err(|e| format!("初始化 HTTP 客户端失败：{e}"))
}

fn endpoint_url(base_url: &str, suffix: &str) -> String {
    format!("{}{}", base_url.trim_end_matches('/'), suffix)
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

fn resolve_agent_id(store: &Store, runtime_conversation: &str) -> Result<String, String> {
    if let Some((agent_id, _)) = crate::agents::logical_identity(store, runtime_conversation)? {
        return Ok(agent_id);
    }
    if let Some(rest) = runtime_conversation.strip_prefix("agent:") {
        if let Some((id, _)) = rest.split_once(':') {
            return Ok(id.to_owned());
        }
    }
    store
        .connect()?
        .query_row(
            "SELECT id FROM agents WHERE provider_kind='api' AND registration_state='active' ORDER BY created_at LIMIT 1",
            [],
            |r| r.get(0),
        )
        .map_err(|_| "未找到对应的 API Agent 配置。".into())
}

pub fn load_config(store: &Store, agent_id: &str) -> Result<ApiAgentConfigRecord, String> {
    let conn = store.connect()?;
    conn.query_row(
        "SELECT c.agent_id, a.display_name, c.protocol, c.base_url, c.api_key, c.default_model, c.models_json, c.system_prompt, c.temperature, c.max_context_tokens
         FROM api_agent_configs c
         JOIN agents a ON a.id = c.agent_id
         WHERE c.agent_id = ?1",
        [agent_id],
        |r| {
            let models_raw: String = r.get(6)?;
            let models: Vec<String> = serde_json::from_str(&models_raw).unwrap_or_default();
            Ok(ApiAgentConfigRecord {
                agent_id: r.get(0)?,
                display_name: r.get(1)?,
                protocol: r.get(2)?,
                base_url: r.get(3)?,
                api_key: r.get(4)?,
                default_model: r.get(5)?,
                models,
                system_prompt: r.get(7)?,
                temperature: r.get(8)?,
                max_context_tokens: r.get(9)?,
            })
        },
    )
    .map_err(|_| "未找到该 API Agent 的配置。".into())
}

pub fn get_config_public(store: &Store, agent_id: &str) -> Result<ApiAgentConfigPublic, String> {
    let cfg = load_config(store, agent_id)?;
    Ok(ApiAgentConfigPublic {
        agent_id: cfg.agent_id,
        display_name: cfg.display_name,
        protocol: cfg.protocol,
        base_url: cfg.base_url,
        has_api_key: !cfg.api_key.trim().is_empty(),
        api_key_hint: mask_api_key(&cfg.api_key),
        default_model: cfg.default_model,
        models: cfg.models,
        system_prompt: cfg.system_prompt,
        temperature: cfg.temperature,
        max_context_tokens: cfg.max_context_tokens,
    })
}

fn normalized_models(default_model: &str, models: &[String]) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    let dm = default_model.trim();
    if !dm.is_empty() {
        list.push(dm.to_owned());
    }
    for m in models {
        let trimmed = m.trim();
        if !trimmed.is_empty() && !list.iter().any(|x| x == trimmed) {
            list.push(trimmed.to_owned());
        }
    }
    list
}

fn build_models_payload(default_model: &str, models: &[String]) -> Vec<Value> {
    let all = normalized_models(default_model, models);
    all.into_iter()
        .enumerate()
        .map(|(idx, m)| {
            json!({
                "model": m,
                "displayName": m,
                "isDefault": idx == 0
            })
        })
        .collect()
}

pub async fn test_connection(
    protocol: &str,
    base_url: &str,
    raw_api_key: &str,
) -> Result<Value, String> {
    let protocol = normalize_protocol(protocol);
    let base_url = normalize_base_url(base_url)?;
    let api_key = resolve_api_key(raw_api_key)?;
    let client = build_http_client(20)?;
    let started = Instant::now();

    let url = if protocol == "anthropic" {
        if base_url.ends_with("/v1") {
            endpoint_url(&base_url, "/models")
        } else {
            endpoint_url(&base_url, "/v1/models")
        }
    } else {
        endpoint_url(&base_url, "/models")
    };

    let mut req = client.get(&url);
    if protocol == "anthropic" {
        if !api_key.is_empty() {
            req = req.header("x-api-key", &api_key);
        }
        req = req.header("anthropic-version", "2023-06-01");
    } else if !api_key.is_empty() {
        req = req.bearer_auth(&api_key);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("无法连接到 {url}：{e}"))?;
    let latency_ms = started.elapsed().as_millis() as u64;
    let status = resp.status();
    let body_text = resp.text().await.unwrap_or_default();

    if !status.is_success() {
        let snippet: String = body_text.trim().chars().take(240).collect();
        return Err(format!(
            "接口返回 HTTP {}：{}",
            status.as_u16(),
            if snippet.is_empty() {
                status.canonical_reason().unwrap_or("请求失败").to_owned()
            } else {
                snippet
            }
        ));
    }

    let parsed: Value = serde_json::from_str(&body_text).unwrap_or(Value::Null);
    let mut models: Vec<String> = Vec::new();
    if let Some(arr) = parsed["data"].as_array() {
        for item in arr {
            if let Some(id) = item["id"].as_str() {
                let id = id.trim();
                if !id.is_empty() && !models.iter().any(|x| x == id) {
                    models.push(id.to_owned());
                }
            }
        }
    } else if let Some(arr) = parsed["models"].as_array() {
        for item in arr {
            if let Some(id) = item["name"].as_str().or_else(|| item["id"].as_str()) {
                let id = id.trim();
                if !id.is_empty() && !models.iter().any(|x| x == id) {
                    models.push(id.to_owned());
                }
            }
        }
    }
    models.sort();

    Ok(json!({
        "ok": true,
        "latency_ms": latency_ms,
        "models": models,
        "protocol": protocol,
        "base_url": base_url
    }))
}

pub fn create(store: &Store, input: ApiAgentInput) -> Result<Value, String> {
    let display_name = input.display_name.trim();
    if display_name.is_empty() || display_name.chars().count() > 40 || display_name.chars().any(char::is_control) {
        return Err("显示名称不能为空、不能超过 40 个字，且不能包含控制字符。".into());
    }
    let protocol = normalize_protocol(&input.protocol);
    let base_url = normalize_base_url(&input.base_url)?;
    let default_model = input.default_model.trim();
    if default_model.is_empty() {
        return Err("请填写或选择一个默认模型 ID。".into());
    }
    let models = normalized_models(default_model, &input.models);
    let models_json = serde_json::to_string(&models).map_err(|e| e.to_string())?;
    let api_key = input.api_key.unwrap_or_default().trim().to_owned();
    let max_ctx = input.max_context_tokens.unwrap_or(128_000).clamp(2048, 4_000_000);
    let label = protocol_label(&protocol);
    let caps = capabilities_json().to_string();
    let id = format!("api-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);

    let mut conn = store.connect()?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO agents(id,display_name,provider_kind,runtime_kind,registration_state,availability,enabled,source,runtime_version,executable_path,capabilities,error,updated_at)
         VALUES(?1,?2,'api','api-http','active','ready',1,'api',?3,?4,?5,NULL,strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
        params![id, display_name, label, base_url, caps],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO api_agent_configs(agent_id,protocol,base_url,api_key,default_model,models_json,system_prompt,temperature,max_context_tokens)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            id,
            protocol,
            base_url,
            api_key,
            default_model,
            models_json,
            input.system_prompt.trim(),
            input.temperature,
            max_ctx
        ],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;

    crate::events::emit_agents_sync();
    Ok(json!({ "agent_id": id }))
}

pub fn update(store: &Store, agent_id: &str, input: ApiAgentInput) -> Result<Value, String> {
    let existing = load_config(store, agent_id)?;
    let display_name = input.display_name.trim();
    if display_name.is_empty() || display_name.chars().count() > 40 || display_name.chars().any(char::is_control) {
        return Err("显示名称不能为空、不能超过 40 个字，且不能包含控制字符。".into());
    }
    let protocol = normalize_protocol(&input.protocol);
    let base_url = normalize_base_url(&input.base_url)?;
    let default_model = input.default_model.trim();
    if default_model.is_empty() {
        return Err("请填写或选择一个默认模型 ID。".into());
    }
    let models = normalized_models(
        default_model,
        if input.models.is_empty() {
            &existing.models
        } else {
            &input.models
        },
    );
    let models_json = serde_json::to_string(&models).map_err(|e| e.to_string())?;
    let next_key = if input.clear_api_key {
        String::new()
    } else if let Some(k) = input.api_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        k.to_owned()
    } else {
        existing.api_key
    };
    let max_ctx = input
        .max_context_tokens
        .unwrap_or(existing.max_context_tokens)
        .clamp(2048, 4_000_000);
    let label = protocol_label(&protocol);
    let caps = capabilities_json().to_string();

    let mut conn = store.connect()?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    tx.execute(
        "UPDATE agents SET display_name=?2,runtime_version=?3,executable_path=?4,capabilities=?5,availability='ready',error=NULL,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id=?1",
        params![agent_id, display_name, label, base_url, caps],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "UPDATE api_agent_configs SET protocol=?2,base_url=?3,api_key=?4,default_model=?5,models_json=?6,system_prompt=?7,temperature=?8,max_context_tokens=?9,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE agent_id=?1",
        params![
            agent_id,
            protocol,
            base_url,
            next_key,
            default_model,
            models_json,
            input.system_prompt.trim(),
            input.temperature,
            max_ctx
        ],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;

    crate::events::emit_agents_sync();
    Ok(json!({ "agent_id": agent_id }))
}

pub fn probe_agent(store: &Store, agent_id: &str) -> Reply {
    let cfg = load_config(store, agent_id)?;
    let auth = auth_summary(&cfg.api_key);
    let models = build_models_payload(&cfg.default_model, &cfg.models);
    Ok(json!({
        "version": protocol_label(&cfg.protocol),
        "executable": cfg.base_url,
        "runtime_kind": "api-http",
        "auth": auth,
        "requires_auth": false,
        "models": models,
        "sidebar_warning": null,
        "capabilities": capabilities_json()
    }))
}

pub fn session(store: &Store, conversation: &str) -> Reply {
    store
        .connect()?
        .query_row(
            "SELECT thread_id,turn_id,model,runtime_version,workspace_path,status,error FROM api_sessions WHERE conversation_id=?1",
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
                "UPDATE api_sessions SET status='interrupted',error='应用已重启，上次 API 请求已中断。' WHERE status IN {ACTIVE}"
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
    agent_id: &str,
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
            &format!("UPDATE api_sessions SET status=?3,error=?4 WHERE conversation_id=?1 AND turn_id=?2 AND status IN {ACTIVE}"),
            params![conversation, turn, status, error],
        )
        .map_err(|e| e.to_string())?;
    if changed > 0 && matches!(status, "completed" | "failed" | "interrupted" | "cancelled") {
        tx.execute(
            "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,'task_end',?3,?4)",
            params![conversation, format!("api:end:{turn}"), status, agent_id],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    if changed > 0 {
        if matches!(status, "completed" | "failed" | "interrupted" | "cancelled") {
            crate::notifications::notify_turn_finished(store, conversation, &logical_cid, agent_id, status, error);
        }
        crate::events::emit_conversation_sync(&logical_cid);
    }
    Ok(())
}

fn save_message(
    store: &Store,
    conversation: &str,
    agent_id: &str,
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
                    "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,?3,?4,?5)",
                    params![conversation, item_id, role, text, agent_id],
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
            Some(agent_id),
            "append",
            text,
            end_chars,
        );
    } else {
        connection
            .execute(
                "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,?3,?4,?5)
                 ON CONFLICT(conversation_id,item_id) DO UPDATE SET text=excluded.text",
                params![conversation, item_id, role, text, agent_id],
            )
            .map_err(|e| e.to_string())?;
        crate::events::emit_conversation_sync(&logical_cid);
    }
    Ok(())
}

fn load_history(store: &Store, conversation: &str) -> Result<Vec<(String, String)>, String> {
    let conn = store.connect()?;
    let mut stmt = conn
        .prepare(
            "SELECT role, text FROM codex_messages
             WHERE conversation_id=?1 AND role IN ('user','assistant','assignment')
             ORDER BY rowid DESC LIMIT ?2",
        )
        .map_err(|e| e.to_string())?;
    let mut rows = stmt
        .query_map(params![conversation, MAX_HISTORY_MESSAGES as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    rows.reverse();
    Ok(rows)
}

fn build_chat_messages(history: &[(String, String)]) -> Vec<Value> {
    history
        .iter()
        .map(|(r, content)| {
            let role = if r == "assistant" { "assistant" } else { "user" };
            json!({ "role": role, "content": content })
        })
        .collect()
}

impl Runtime {
    pub fn send_recorded_with_context(
        &self,
        store: &Store,
        conversation: &str,
        model: &str,
        text: &str,
        role: &str,
        extra_context: Option<&str>,
    ) -> Reply {
        if text.trim().is_empty() || text.len() > 200_000 {
            return Err("请输入有效消息内容。".into());
        }
        let busy: bool = store
            .connect()?
            .query_row(
                &format!("SELECT EXISTS(SELECT 1 FROM api_sessions WHERE conversation_id=?1 AND status IN {ACTIVE})"),
                [conversation],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if busy {
            return Err("当前 API 会话正在生成回复中，请等待完成或先取消。".into());
        }

        let agent_id = resolve_agent_id(store, conversation)?;
        let cfg = load_config(store, &agent_id)?;
        let api_key = resolve_api_key(&cfg.api_key)?;
        let chosen_model = if model.trim().is_empty() {
            cfg.default_model.clone()
        } else {
            model.trim().to_owned()
        };
        if chosen_model.is_empty() {
            return Err("请先选择或配置默认模型。".into());
        }

        let workspace = store
            .conversation_root(conversation)
            .unwrap_or_else(|_| ".".to_owned());
        let turn_id = uuid::Uuid::new_v4().to_string();
        let thread_id: String = store
            .connect()?
            .query_row(
                "SELECT thread_id FROM api_sessions WHERE conversation_id=?1",
                [conversation],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .unwrap_or_else(|| format!("api-thread:{turn_id}"));

        let logical_cid = {
            let mut connection = store.connect()?;
            let logical_cid = logical_conversation(&connection, conversation);
            let tx = connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO api_sessions(conversation_id,thread_id,turn_id,model,runtime_version,workspace_path,status,error)
                 VALUES(?1,?2,?3,?4,?5,?6,'starting',NULL)
                 ON CONFLICT(conversation_id) DO UPDATE SET
                   turn_id=excluded.turn_id,
                   model=excluded.model,
                   runtime_version=excluded.runtime_version,
                   workspace_path=excluded.workspace_path,
                   status='starting',
                   error=NULL",
                params![
                    conversation,
                    thread_id,
                    turn_id,
                    chosen_model,
                    protocol_label(&cfg.protocol),
                    workspace
                ],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,?3,?4,?5)",
                params![conversation, format!("api:in:{turn_id}"), role, text, agent_id],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,'task_start','running',?3)",
                params![conversation, format!("api:start:{turn_id}"), agent_id],
            )
            .map_err(|e| e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
            crate::events::emit_conversation_sync(&logical_cid);
            logical_cid
        };

        let history = load_history(store, conversation)?;
        let store_path = store.path.clone();
        let conv_owned = conversation.to_owned();
        let turn_owned = turn_id.clone();
        let agent_owned = agent_id.clone();
        let model_owned = chosen_model.clone();
        let extra_ctx_owned = extra_context
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let cancel_for_task = cancel_flag.clone();
        let cancels_map = self.active_cancels.clone();

        let handle = tauri::async_runtime::spawn(async move {
            let store = Store { path: store_path };
            let transitioned = store
                .connect()
                .and_then(|c| {
                    c.execute(
                        "UPDATE api_sessions SET status='running' WHERE conversation_id=?1 AND turn_id=?2 AND status='starting'",
                        params![conv_owned, turn_owned],
                    )
                    .map_err(|e| e.to_string())
                })
                .unwrap_or(0);
            if transitioned == 0 {
                if let Ok(mut map) = cancels_map.lock() {
                    map.remove(&conv_owned);
                }
                return;
            }
            crate::events::emit_conversation_sync(&logical_cid);

            let result = if cfg.protocol == "anthropic" {
                run_anthropic_stream(
                    &store,
                    &cfg,
                    &api_key,
                    &agent_owned,
                    &conv_owned,
                    &turn_owned,
                    &model_owned,
                    &history,
                    extra_ctx_owned.as_deref(),
                    &cancel_for_task,
                )
                .await
            } else {
                run_openai_stream(
                    &store,
                    &cfg,
                    &api_key,
                    &agent_owned,
                    &conv_owned,
                    &turn_owned,
                    &model_owned,
                    &history,
                    extra_ctx_owned.as_deref(),
                    &cancel_for_task,
                )
                .await
            };

            if let Ok(mut map) = cancels_map.lock() {
                map.remove(&conv_owned);
            }

            if cancel_for_task.load(Ordering::SeqCst) {
                let _ = set_status(&store, &conv_owned, &turn_owned, &agent_owned, "cancelled", None);
                return;
            }

            match result {
                Ok((in_tok, out_tok, cached_tok)) => {
                    if in_tok > 0 || out_tok > 0 {
                        crate::usage::record(
                            &store.path,
                            &agent_owned,
                            "api",
                            &model_owned,
                            &conv_owned,
                            in_tok,
                            out_tok,
                            cached_tok,
                            0,
                            "completed",
                        );
                    }
                    let _ = set_status(&store, &conv_owned, &turn_owned, &agent_owned, "completed", None);
                }
                Err(err_msg) => {
                    let _ = set_status(
                        &store,
                        &conv_owned,
                        &turn_owned,
                        &agent_owned,
                        "failed",
                        Some(&err_msg),
                    );
                }
            }
        });

        if let Ok(mut map) = self.active_cancels.lock() {
            map.insert(conversation.to_owned(), (cancel_flag, handle));
        }

        Ok(json!({
            "turn_id": turn_id,
            "status": "starting"
        }))
    }

    pub fn cancel(&self, store: &Store, conversation: &str) -> Reply {
        if let Ok(mut map) = self.active_cancels.lock() {
            if let Some((flag, handle)) = map.remove(conversation) {
                flag.store(true, Ordering::SeqCst);
                handle.abort();
            }
        }
        let agent_id = resolve_agent_id(store, conversation).unwrap_or_else(|_| "api".to_owned());
        let turn: Option<String> = store
            .connect()?
            .query_row(
                "SELECT turn_id FROM api_sessions WHERE conversation_id=?1",
                [conversation],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .flatten();
        if let Some(t) = turn {
            let _ = set_status(store, conversation, &t, &agent_id, "cancelled", None);
        }
        Ok(json!({ "cancelled": true }))
    }

    pub fn shutdown(&self) {
        if let Ok(mut map) = self.active_cancels.lock() {
            for (_, (flag, handle)) in map.drain() {
                flag.store(true, Ordering::SeqCst);
                handle.abort();
            }
        }
    }
}

fn compose_system_prompt(base_prompt: &str, extra_context: Option<&str>) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    let trimmed = base_prompt.trim();
    if !trimmed.is_empty() {
        parts.push(trimmed);
    }
    if let Some(ctx) = extra_context.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(ctx);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n---\n\n"))
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_openai_stream(
    store: &Store,
    cfg: &ApiAgentConfigRecord,
    api_key: &str,
    agent_id: &str,
    conversation: &str,
    turn_id: &str,
    model: &str,
    history: &[(String, String)],
    extra_context: Option<&str>,
    cancel_flag: &AtomicBool,
) -> Result<(i64, i64, i64), String> {
    let client = build_http_client(300)?;
    let url = endpoint_url(&cfg.base_url, "/chat/completions");

    let mut messages: Vec<Value> = Vec::new();
    if let Some(sys) = compose_system_prompt(&cfg.system_prompt, extra_context) {
        messages.push(json!({ "role": "system", "content": sys }));
    }
    messages.extend(build_chat_messages(history));

    let mut body = json!({
        "model": model,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true }
    });
    if let Some(temp) = cfg.temperature {
        body["temperature"] = json!(temp);
    }

    let mut req = client.post(&url).json(&body);
    if !api_key.is_empty() {
        req = req.bearer_auth(api_key);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("请求 {url} 失败：{e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let err_text = resp.text().await.unwrap_or_default();
        let snippet: String = err_text.trim().chars().take(400).collect();
        return Err(format!("API 返回 HTTP {}：{}", status.as_u16(), snippet));
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    let msg_item = format!("api:msg:{turn_id}");
    let think_item = format!("api:think:{turn_id}");

    // Fallback when a gateway returns non-streaming JSON despite stream=true.
    if content_type.contains("application/json") && !content_type.contains("event-stream") {
        let raw = resp.text().await.map_err(|e| e.to_string())?;
        let val: Value = serde_json::from_str(&raw).map_err(|e| format!("解析响应 JSON 失败：{e}"))?;
        if let Some(reasoning) = val["choices"][0]["message"]["reasoning_content"].as_str() {
            if !reasoning.is_empty() {
                let _ = save_message(store, conversation, agent_id, &think_item, "thinking", reasoning, true);
            }
        }
        let text = val["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("");
        if !text.is_empty() {
            let _ = save_message(store, conversation, agent_id, &msg_item, "assistant", text, true);
        }
        let in_tok = val["usage"]["prompt_tokens"].as_i64().unwrap_or(0);
        let out_tok = val["usage"]["completion_tokens"].as_i64().unwrap_or(0);
        let cached = val["usage"]["prompt_tokens_details"]["cached_tokens"]
            .as_i64()
            .unwrap_or(0);
        return Ok((in_tok, out_tok, cached));
    }

    let mut stream = resp.bytes_stream();
    let mut buffer = String::new();
    let mut in_tok = 0i64;
    let mut out_tok = 0i64;
    let mut cached_tok = 0i64;

    while let Some(chunk) = stream.next().await {
        if cancel_flag.load(Ordering::SeqCst) {
            return Ok((in_tok, out_tok, cached_tok));
        }
        let bytes = chunk.map_err(|e| format!("读取流式响应失败：{e}"))?;
        buffer.push_str(&String::from_utf8_lossy(&bytes));

        while let Some(pos) = buffer.find('\n') {
            let line = buffer[..pos].trim().to_owned();
            buffer.drain(..=pos);
            if line.is_empty() || line.starts_with(':') {
                continue;
            }
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data == "[DONE]" {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if let Some(err) = val.get("error") {
                if !err.is_null() {
                    let msg = err["message"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| err.to_string());
                    return Err(msg);
                }
            }
            if let Some(delta) = val["choices"][0]["delta"].as_object() {
                if let Some(reasoning) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(|v| v.as_str())
                {
                    if !reasoning.is_empty() {
                        let _ = save_message(
                            store,
                            conversation,
                            agent_id,
                            &think_item,
                            "thinking",
                            reasoning,
                            true,
                        );
                    }
                }
                if let Some(text) = delta.get("content").and_then(|v| v.as_str()) {
                    if !text.is_empty() {
                        let _ = save_message(
                            store,
                            conversation,
                            agent_id,
                            &msg_item,
                            "assistant",
                            text,
                            true,
                        );
                    }
                }
            }
            if let Some(usage) = val.get("usage").and_then(|v| v.as_object()) {
                in_tok = usage
                    .get("prompt_tokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(in_tok);
                out_tok = usage
                    .get("completion_tokens")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(out_tok);
                if let Some(c) = usage
                    .get("prompt_tokens_details")
                    .and_then(|v| v["cached_tokens"].as_i64())
                {
                    cached_tok = c;
                }
            }
        }
    }

    Ok((in_tok, out_tok, cached_tok))
}

#[allow(clippy::too_many_arguments)]
async fn run_anthropic_stream(
    store: &Store,
    cfg: &ApiAgentConfigRecord,
    api_key: &str,
    agent_id: &str,
    conversation: &str,
    turn_id: &str,
    model: &str,
    history: &[(String, String)],
    extra_context: Option<&str>,
    cancel_flag: &AtomicBool,
) -> Result<(i64, i64, i64), String> {
    let client = build_http_client(300)?;
    let url = if cfg.base_url.ends_with("/v1") {
        endpoint_url(&cfg.base_url, "/messages")
    } else {
        endpoint_url(&cfg.base_url, "/v1/messages")
    };

    let messages = build_chat_messages(history);

    let mut body = json!({
        "model": model,
        "max_tokens": 8192,
        "messages": messages,
        "stream": true
    });
    if let Some(sys) = compose_system_prompt(&cfg.system_prompt, extra_context) {
        body["system"] = json!(sys);
    }
    if let Some(temp) = cfg.temperature {
        body["temperature"] = json!(temp);
    }

    let mut req = client
        .post(&url)
        .header("anthropic-version", "2023-06-01")
        .json(&body);
    if !api_key.is_empty() {
        req = req.header("x-api-key", api_key);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("请求 {url} 失败：{e}"))?;
    let status = resp.status();
    if !status.is_success() {
        let err_text = resp.text().await.unwrap_or_default();
        let snippet: String = err_text.trim().chars().take(400).collect();
        return Err(format!("Anthropic API 返回 HTTP {}：{}", status.as_u16(), snippet));
    }

    let msg_item = format!("api:msg:{turn_id}");
    let think_item = format!("api:think:{turn_id}");
    let mut stream = resp.bytes_stream();
    let mut buffer = String::new();
    let mut in_tok = 0i64;
    let mut out_tok = 0i64;
    let mut cached_tok = 0i64;

    while let Some(chunk) = stream.next().await {
        if cancel_flag.load(Ordering::SeqCst) {
            return Ok((in_tok, out_tok, cached_tok));
        }
        let bytes = chunk.map_err(|e| format!("读取流式响应失败：{e}"))?;
        buffer.push_str(&String::from_utf8_lossy(&bytes));

        while let Some(pos) = buffer.find('\n') {
            let line = buffer[..pos].trim().to_owned();
            buffer.drain(..=pos);
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data.is_empty() {
                continue;
            }
            let Ok(val) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            match val["type"].as_str().unwrap_or("") {
                "message_start" => {
                    let u = &val["message"]["usage"];
                    in_tok = u["input_tokens"].as_i64().unwrap_or(in_tok);
                    cached_tok = u["cache_read_input_tokens"].as_i64().unwrap_or(cached_tok);
                }
                "content_block_delta" => {
                    let delta = &val["delta"];
                    match delta["type"].as_str().unwrap_or("") {
                        "text_delta" => {
                            if let Some(t) = delta["text"].as_str() {
                                if !t.is_empty() {
                                    let _ = save_message(
                                        store,
                                        conversation,
                                        agent_id,
                                        &msg_item,
                                        "assistant",
                                        t,
                                        true,
                                    );
                                }
                            }
                        }
                        "thinking_delta" => {
                            if let Some(t) = delta["thinking"].as_str() {
                                if !t.is_empty() {
                                    let _ = save_message(
                                        store,
                                        conversation,
                                        agent_id,
                                        &think_item,
                                        "thinking",
                                        t,
                                        true,
                                    );
                                }
                            }
                        }
                        _ => {}
                    }
                }
                "message_delta" => {
                    let u = &val["usage"];
                    out_tok = u["output_tokens"].as_i64().unwrap_or(out_tok);
                }
                "error" => {
                    let msg = val["error"]["message"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| val["error"].to_string());
                    return Err(msg);
                }
                _ => {}
            }
        }
    }

    Ok((in_tok, out_tok, cached_tok))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_history_includes_group_assignments_and_maps_to_user() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("app.sqlite")).unwrap();
        let conn = store.connect().unwrap();
        conn.execute(
            "INSERT INTO conversations(id, workspace_path) VALUES('runtime:api-1', '.')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO codex_messages(conversation_id, item_id, role, text, agent) VALUES
             ('runtime:api-1', 'in-1', 'assignment', '请评估方案 A', 'api-reviewer'),
             ('runtime:api-1', 'start-1', 'task_start', 'running', 'api-reviewer'),
             ('runtime:api-1', 'think-1', 'thinking', 'internal thoughts', 'api-reviewer'),
             ('runtime:api-1', 'msg-1', 'assistant', '方案 A 可行', 'api-reviewer'),
             ('runtime:api-1', 'end-1', 'task_end', 'completed', 'api-reviewer'),
             ('runtime:api-1', 'in-2', 'assignment', '补充性能风险', 'api-reviewer')",
            [],
        )
        .unwrap();

        let history = load_history(&store, "runtime:api-1").unwrap();
        assert_eq!(
            history,
            vec![
                ("assignment".to_owned(), "请评估方案 A".to_owned()),
                ("assistant".to_owned(), "方案 A 可行".to_owned()),
                ("assignment".to_owned(), "补充性能风险".to_owned()),
            ]
        );

        let messages = build_chat_messages(&history);
        assert_eq!(
            messages,
            vec![
                json!({ "role": "user", "content": "请评估方案 A" }),
                json!({ "role": "assistant", "content": "方案 A 可行" }),
                json!({ "role": "user", "content": "补充性能风险" }),
            ]
        );
    }
}
