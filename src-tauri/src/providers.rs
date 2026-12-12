use crate::{antigravity, api_agent, claude, codex, deepseek, gemini, storage::Store, trae};
use serde::Serialize;
use serde_json::{json, Value};
use tauri::Manager;

#[derive(Clone, Copy, Debug, Serialize)]
pub struct ProviderDriver {
    pub provider_kind: &'static str,
    pub display_name: &'static str,
    pub runtime_kind: &'static str,
    pub runtime_label: &'static str,
    pub session_table: &'static str,
    pub auth_hint: &'static str,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct ProviderCapabilities {
    pub resume: bool,
    pub cancel: bool,
    pub approval: bool,
    pub tools: bool,
    pub streaming: bool,
    pub acp: bool,
    pub steer: bool,
}

impl ProviderCapabilities {
    pub fn to_value(self) -> Value {
        serde_json::to_value(self).unwrap_or_else(|_| json!({}))
    }
}

/// Unified Provider Adapter trait modeled after T3 Code's Driver/Adapter architecture.
/// Adding a new CLI provider only requires implementing this trait and registering it
/// in `BUILT_IN_DRIVERS`.
pub trait ProviderAdapter: Sync {
    fn driver(&self) -> ProviderDriver;

    /// Returns true if the runtime currently holds an exclusive execution lock and
    /// should not be probed concurrently.
    fn is_busy(&self, _store: &Store) -> bool {
        false
    }

    fn supports_auto_discover(&self) -> bool {
        true
    }

    fn probe(&self, app: &tauri::AppHandle, store: &Store) -> Result<Value, String>;

    fn probe_agent(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        _agent_id: &str,
    ) -> Result<Value, String> {
        self.probe(app, store)
    }

    fn capabilities(&self, _probe: &Value) -> Value {
        ProviderCapabilities {
            resume: true,
            cancel: true,
            approval: false,
            tools: true,
            streaming: true,
            acp: false,
            steer: false,
        }
        .to_value()
    }

    fn session(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String>;

    #[allow(dead_code)]
    fn send(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
        model: &str,
        text: &str,
        role: &str,
    ) -> Result<Value, String> {
        self.send_with_context(app, store, runtime_conversation, model, text, role, None)
    }

    fn send_with_context(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
        model: &str,
        text: &str,
        role: &str,
        extra_context: Option<&str>,
    ) -> Result<Value, String>;

    fn cancel(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String>;

    fn supports_approval(&self) -> bool {
        false
    }

    fn approvals(
        &self,
        _app: &tauri::AppHandle,
        _store: &Store,
        _runtime_conversation: &str,
    ) -> Result<Vec<Value>, String> {
        Ok(Vec::new())
    }

    fn approve(
        &self,
        _app: &tauri::AppHandle,
        _store: &Store,
        _runtime_conversation: &str,
        _id: &str,
        _allow: bool,
    ) -> Result<Value, String> {
        Err("此运行组件不提供交互审批。".into())
    }

    fn answer_user_input(
        &self,
        _app: &tauri::AppHandle,
        _store: &Store,
        _runtime_conversation: &str,
        _id: &str,
        _answers: Value,
    ) -> Result<Value, String> {
        Err("此运行组件不提供交互式提问。".into())
    }

    fn supports_steer(&self) -> bool {
        false
    }

    fn steer(
        &self,
        _app: &tauri::AppHandle,
        _store: &Store,
        _runtime_conversation: &str,
        _text: &str,
    ) -> Result<Value, String> {
        Err("此运行组件暂不支持运行中直接纠偏。".into())
    }
}

struct CodexAdapter;

impl ProviderAdapter for CodexAdapter {
    fn driver(&self) -> ProviderDriver {
        ProviderDriver {
            provider_kind: "codex",
            display_name: "Codex",
            runtime_kind: "codex-app-server",
            runtime_label: "App Server",
            session_table: "codex_sessions",
            auth_hint: "请先在本机执行 codex login 完成登录，认证与额度以真实执行为准。",
        }
    }

    fn probe(&self, app: &tauri::AppHandle, store: &Store) -> Result<Value, String> {
        app.state::<codex::Runtime>().probe(store)
    }

    fn capabilities(&self, _probe: &Value) -> Value {
        ProviderCapabilities {
            resume: true,
            cancel: true,
            approval: true,
            tools: true,
            streaming: true,
            acp: false,
            steer: true,
        }
        .to_value()
    }

    fn session(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String> {
        Ok(app
            .state::<codex::Runtime>()
            .snapshot(store, runtime_conversation)?["session"]
            .clone())
    }

    fn send_with_context(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
        model: &str,
        text: &str,
        role: &str,
        extra_context: Option<&str>,
    ) -> Result<Value, String> {
        app.state::<codex::Runtime>()
            .send_recorded_with_context(store, runtime_conversation, model, text, role, extra_context)
    }

    fn cancel(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String> {
        app.state::<codex::Runtime>()
            .cancel(store, runtime_conversation)
    }

    fn supports_approval(&self) -> bool {
        true
    }

    fn approvals(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Vec<Value>, String> {
        Ok(app
            .state::<codex::Runtime>()
            .snapshot(store, runtime_conversation)?["approvals"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    fn approve(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
        id: &str,
        allow: bool,
    ) -> Result<Value, String> {
        app.state::<codex::Runtime>()
            .approve(store, runtime_conversation, id, allow)
    }

    fn answer_user_input(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
        id: &str,
        answers: Value,
    ) -> Result<Value, String> {
        app.state::<codex::Runtime>()
            .answer_user_input(store, runtime_conversation, id, answers)
    }

    fn supports_steer(&self) -> bool {
        true
    }

    fn steer(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
        text: &str,
    ) -> Result<Value, String> {
        app.state::<codex::Runtime>()
            .steer(store, runtime_conversation, text)
    }
}

struct DeepSeekAdapter;

impl ProviderAdapter for DeepSeekAdapter {
    fn driver(&self) -> ProviderDriver {
        ProviderDriver {
            provider_kind: "deepseek",
            display_name: "DeepSeek",
            runtime_kind: "deepseek-harness-sdk",
            runtime_label: "Harness SDK",
            session_table: "deepseek_sessions",
            auth_hint: "请在 DeepSeek Harness 中配置模型服务凭证，认证与额度以真实执行为准。",
        }
    }

    fn is_busy(&self, store: &Store) -> bool {
        deepseek::ensure_idle(store).is_err()
    }

    fn probe(&self, app: &tauri::AppHandle, store: &Store) -> Result<Value, String> {
        app.state::<deepseek::Runtime>().probe(store)
    }

    fn session(
        &self,
        _app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String> {
        deepseek::session(store, runtime_conversation)
    }

    fn send_with_context(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
        model: &str,
        text: &str,
        role: &str,
        extra_context: Option<&str>,
    ) -> Result<Value, String> {
        app.state::<deepseek::Runtime>()
            .send_recorded_with_context(store, runtime_conversation, model, text, role, extra_context)
    }

    fn cancel(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String> {
        app.state::<deepseek::Runtime>()
            .cancel_in(store, runtime_conversation)
    }
}

struct GeminiAdapter;

impl ProviderAdapter for GeminiAdapter {
    fn driver(&self) -> ProviderDriver {
        ProviderDriver {
            provider_kind: "gemini",
            display_name: "Gemini",
            runtime_kind: "gemini-cli-acp",
            runtime_label: "ACP v1",
            session_table: "gemini_sessions",
            auth_hint: "请先在本机完成 Gemini CLI 登录配置，认证与额度以真实执行为准。",
        }
    }

    fn probe(&self, app: &tauri::AppHandle, store: &Store) -> Result<Value, String> {
        app.state::<gemini::Runtime>().probe(store)
    }

    fn capabilities(&self, probe: &Value) -> Value {
        let raw = &probe["capabilities"];
        ProviderCapabilities {
            resume: raw["resume"].as_bool().unwrap_or(true),
            cancel: raw["cancel"].as_bool().unwrap_or(true),
            approval: raw["approval"].as_bool().unwrap_or(true),
            tools: raw["tools"].as_bool().unwrap_or(true),
            streaming: raw["streaming"].as_bool().unwrap_or(true),
            acp: true,
            steer: false,
        }
        .to_value()
    }

    fn session(
        &self,
        _app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String> {
        gemini::session(store, runtime_conversation)
    }

    fn send_with_context(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
        model: &str,
        text: &str,
        role: &str,
        extra_context: Option<&str>,
    ) -> Result<Value, String> {
        app.state::<gemini::Runtime>()
            .send_recorded_with_context(store, runtime_conversation, model, text, role, extra_context)
    }

    fn cancel(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String> {
        app.state::<gemini::Runtime>()
            .cancel(store, runtime_conversation)
    }

    fn supports_approval(&self) -> bool {
        true
    }

    fn approvals(
        &self,
        app: &tauri::AppHandle,
        _store: &Store,
        runtime_conversation: &str,
    ) -> Result<Vec<Value>, String> {
        app.state::<gemini::Runtime>()
            .approvals(runtime_conversation)
    }

    fn approve(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
        id: &str,
        allow: bool,
    ) -> Result<Value, String> {
        app.state::<gemini::Runtime>()
            .approve(store, runtime_conversation, id, allow)
    }
}

struct AntigravityAdapter;

impl ProviderAdapter for AntigravityAdapter {
    fn driver(&self) -> ProviderDriver {
        ProviderDriver {
            provider_kind: "antigravity",
            display_name: "Antigravity",
            runtime_kind: "antigravity-acp",
            runtime_label: "Antigravity ACP",
            session_table: "antigravity_sessions",
            auth_hint: "请先在本机打开 Antigravity 完成原厂登录，认证与额度以真实执行为准。",
        }
    }

    fn probe(&self, app: &tauri::AppHandle, store: &Store) -> Result<Value, String> {
        app.state::<antigravity::Runtime>().probe(store)
    }

    fn capabilities(&self, probe: &Value) -> Value {
        let raw = &probe["capabilities"];
        ProviderCapabilities {
            resume: raw["resume"].as_bool().unwrap_or(true),
            cancel: raw["cancel"].as_bool().unwrap_or(true),
            approval: raw["approval"].as_bool().unwrap_or(true),
            tools: raw["tools"].as_bool().unwrap_or(true),
            streaming: raw["streaming"].as_bool().unwrap_or(true),
            acp: true,
            steer: false,
        }
        .to_value()
    }

    fn session(
        &self,
        _app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String> {
        antigravity::session(store, runtime_conversation)
    }

    fn send_with_context(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
        model: &str,
        text: &str,
        role: &str,
        extra_context: Option<&str>,
    ) -> Result<Value, String> {
        app.state::<antigravity::Runtime>()
            .send_recorded_with_context(store, runtime_conversation, model, text, role, extra_context)
    }

    fn cancel(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String> {
        app.state::<antigravity::Runtime>()
            .cancel(store, runtime_conversation)
    }

    fn supports_approval(&self) -> bool {
        true
    }

    fn approvals(
        &self,
        app: &tauri::AppHandle,
        _store: &Store,
        runtime_conversation: &str,
    ) -> Result<Vec<Value>, String> {
        app.state::<antigravity::Runtime>()
            .approvals(runtime_conversation)
    }

    fn approve(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
        id: &str,
        allow: bool,
    ) -> Result<Value, String> {
        app.state::<antigravity::Runtime>()
            .approve(store, runtime_conversation, id, allow)
    }
}

struct ClaudeAdapter;

impl ProviderAdapter for ClaudeAdapter {
    fn driver(&self) -> ProviderDriver {
        ProviderDriver {
            provider_kind: "claude",
            display_name: "Claude Code",
            runtime_kind: "claude-code-cli",
            runtime_label: "Claude CLI",
            session_table: "claude_sessions",
            auth_hint: "请先在本机安装 Claude Code CLI 并执行 claude login 完成登录。",
        }
    }

    fn probe(&self, app: &tauri::AppHandle, store: &Store) -> Result<Value, String> {
        app.state::<claude::Runtime>().probe(store)
    }

    fn session(
        &self,
        _app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String> {
        claude::session(store, runtime_conversation)
    }

    fn send_with_context(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
        model: &str,
        text: &str,
        role: &str,
        extra_context: Option<&str>,
    ) -> Result<Value, String> {
        app.state::<claude::Runtime>()
            .send_recorded_with_context(store, runtime_conversation, model, text, role, extra_context)
    }

    fn cancel(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String> {
        app.state::<claude::Runtime>()
            .cancel(store, runtime_conversation)
    }
}

struct TraeAdapter;

impl ProviderAdapter for TraeAdapter {
    fn driver(&self) -> ProviderDriver {
        ProviderDriver {
            provider_kind: "trae",
            display_name: "Trae",
            runtime_kind: "trae-agent",
            runtime_label: "Trae Agent",
            session_table: "trae_sessions",
            auth_hint: "请在本机配置 trae-cli（~/.trae/trae_config.yaml）或通过 Trae 桌面版 MCP 任务桥接协同。",
        }
    }

    fn probe(&self, app: &tauri::AppHandle, store: &Store) -> Result<Value, String> {
        app.state::<trae::Runtime>().probe(store)
    }

    fn capabilities(&self, probe: &Value) -> Value {
        let raw = &probe["capabilities"];
        ProviderCapabilities {
            resume: raw["resume"].as_bool().unwrap_or(false),
            cancel: raw["cancel"].as_bool().unwrap_or(true),
            approval: false,
            tools: raw["tools"].as_bool().unwrap_or(true),
            streaming: raw["streaming"].as_bool().unwrap_or(true),
            acp: false,
            steer: false,
        }
        .to_value()
    }

    fn session(
        &self,
        _app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String> {
        trae::session(store, runtime_conversation)
    }

    fn send_with_context(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
        model: &str,
        text: &str,
        role: &str,
        extra_context: Option<&str>,
    ) -> Result<Value, String> {
        app.state::<trae::Runtime>()
            .send_recorded_with_context(store, runtime_conversation, model, text, role, extra_context)
    }

    fn cancel(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String> {
        app.state::<trae::Runtime>()
            .cancel(store, runtime_conversation)
    }
}

struct ApiAdapter;

impl ProviderAdapter for ApiAdapter {
    fn driver(&self) -> ProviderDriver {
        ProviderDriver {
            provider_kind: "api",
            display_name: "API Agent",
            runtime_kind: "api-http",
            runtime_label: "API",
            session_table: "api_sessions",
            auth_hint: "请在「设置 → 成员与接入」中检查该 API 成员的 Base URL 与 API Key 配置。",
        }
    }

    fn supports_auto_discover(&self) -> bool {
        false
    }

    fn probe(&self, _app: &tauri::AppHandle, _store: &Store) -> Result<Value, String> {
        Err("API 成员请按具体实例配置进行检测。".into())
    }

    fn probe_agent(
        &self,
        _app: &tauri::AppHandle,
        store: &Store,
        agent_id: &str,
    ) -> Result<Value, String> {
        api_agent::probe_agent(store, agent_id)
    }

    fn capabilities(&self, _probe: &Value) -> Value {
        ProviderCapabilities {
            resume: true,
            cancel: true,
            approval: false,
            tools: false,
            streaming: true,
            acp: false,
            steer: false,
        }
        .to_value()
    }

    fn session(
        &self,
        _app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String> {
        api_agent::session(store, runtime_conversation)
    }

    fn send_with_context(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
        model: &str,
        text: &str,
        role: &str,
        extra_context: Option<&str>,
    ) -> Result<Value, String> {
        app.state::<api_agent::Runtime>().send_recorded_with_context(
            store,
            runtime_conversation,
            model,
            text,
            role,
            extra_context,
        )
    }

    fn cancel(
        &self,
        app: &tauri::AppHandle,
        store: &Store,
        runtime_conversation: &str,
    ) -> Result<Value, String> {
        app.state::<api_agent::Runtime>()
            .cancel(store, runtime_conversation)
    }
}

static CODEX_ADAPTER: CodexAdapter = CodexAdapter;
static DEEPSEEK_ADAPTER: DeepSeekAdapter = DeepSeekAdapter;
static GEMINI_ADAPTER: GeminiAdapter = GeminiAdapter;
static CLAUDE_ADAPTER: ClaudeAdapter = ClaudeAdapter;
static ANTIGRAVITY_ADAPTER: AntigravityAdapter = AntigravityAdapter;
static TRAE_ADAPTER: TraeAdapter = TraeAdapter;
static API_ADAPTER: ApiAdapter = ApiAdapter;

pub static BUILT_IN_DRIVERS: &[&'static dyn ProviderAdapter] = &[
    &CODEX_ADAPTER,
    &DEEPSEEK_ADAPTER,
    &GEMINI_ADAPTER,
    &CLAUDE_ADAPTER,
    &ANTIGRAVITY_ADAPTER,
    &TRAE_ADAPTER,
    &API_ADAPTER,
];

pub fn all() -> &'static [&'static dyn ProviderAdapter] {
    BUILT_IN_DRIVERS
}

pub fn resolve(provider_kind: &str) -> Result<&'static dyn ProviderAdapter, String> {
    BUILT_IN_DRIVERS
        .iter()
        .copied()
        .find(|adapter| adapter.driver().provider_kind == provider_kind)
        .ok_or_else(|| "provider_not_supported".into())
}

pub fn driver(provider_kind: &str) -> Option<ProviderDriver> {
    resolve(provider_kind).ok().map(|adapter| adapter.driver())
}

pub const ACTIVE_SESSION_STATUSES: &str =
    "('starting','running','waiting_approval','cancel_requested','stopping')";

pub fn has_active_session_for_conversation(
    conn: &rusqlite::Connection,
    conversation_id: &str,
) -> Result<bool, String> {
    for adapter in all() {
        let table = adapter.driver().session_table;
        let sql = format!(
            "WITH session_ids AS (
                 SELECT ?1 AS id
                 UNION
                 SELECT runtime_conversation_id FROM agent_sessions WHERE conversation_id=?1
             )
             SELECT EXISTS(
                 SELECT 1 FROM {table}
                 WHERE conversation_id IN (SELECT id FROM session_ids)
                   AND status IN {ACTIVE_SESSION_STATUSES}
             )"
        );
        let active: bool = conn
            .query_row(&sql, [conversation_id], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if active {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn has_active_session_for_group(
    conn: &rusqlite::Connection,
    group_id: &str,
) -> Result<bool, String> {
    for adapter in all() {
        let table = adapter.driver().session_table;
        let sql = format!(
            "WITH session_ids AS (
                 SELECT conversation_id AS id FROM group_sessions WHERE group_id=?1
                 UNION
                 SELECT a.runtime_conversation_id AS id
                 FROM agent_sessions a
                 JOIN group_sessions s ON s.conversation_id=a.conversation_id
                 WHERE s.group_id=?1
             )
             SELECT EXISTS(
                 SELECT 1 FROM {table}
                 WHERE conversation_id IN (SELECT id FROM session_ids)
                   AND status IN {ACTIVE_SESSION_STATUSES}
             )"
        );
        let active: bool = conn
            .query_row(&sql, [group_id], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if active {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn has_any_active_session(conn: &rusqlite::Connection) -> Result<bool, String> {
    for adapter in all() {
        let table = adapter.driver().session_table;
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM {table} WHERE status IN {ACTIVE_SESSION_STATUSES})"
        );
        let active: bool = conn
            .query_row(&sql, [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if active {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn delete_sessions_for_conversation(
    conn: &rusqlite::Connection,
    conversation_id: &str,
) -> Result<(), String> {
    for adapter in all() {
        let table = adapter.driver().session_table;
        conn.execute(
            &format!("DELETE FROM {table} WHERE conversation_id=?1"),
            [conversation_id],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}
