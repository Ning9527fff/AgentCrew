use crate::events::{self, NotificationEvent};
use crate::storage::Store;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::Manager;

const SOUND_COOLDOWN: Duration = Duration::from_millis(1800);
const DEDUPE_TTL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotificationSettings {
    /// "off" | "background" | "always"
    pub mode: String,
    pub sound: bool,
    pub on_approval: bool,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            mode: "background".to_owned(),
            sound: true,
            on_approval: true,
        }
    }
}

pub fn normalize_mode(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" => "off",
        "always" => "always",
        _ => "background",
    }
}

pub fn get_settings(store: &Store) -> Result<NotificationSettings, String> {
    let conn = store.connect()?;
    let row = conn
        .query_row(
            "SELECT notification_mode, notification_sound, notification_on_approval FROM app_controls WHERE id=1",
            [],
            |r| {
                let mode: String = r.get(0)?;
                let sound: i64 = r.get(1)?;
                let on_approval: i64 = r.get(2)?;
                Ok(NotificationSettings {
                    mode: normalize_mode(&mode).to_owned(),
                    sound: sound != 0,
                    on_approval: on_approval != 0,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())?;
    Ok(row.unwrap_or_default())
}

pub fn set_settings(
    store: &Store,
    settings: NotificationSettings,
) -> Result<NotificationSettings, String> {
    let normalized = NotificationSettings {
        mode: normalize_mode(&settings.mode).to_owned(),
        sound: settings.sound,
        on_approval: settings.on_approval,
    };
    store
        .connect()?
        .execute(
            "UPDATE app_controls SET notification_mode=?1, notification_sound=?2, notification_on_approval=?3 WHERE id=1",
            params![
                normalized.mode,
                if normalized.sound { 1 } else { 0 },
                if normalized.on_approval { 1 } else { 0 }
            ],
        )
        .map_err(|e| e.to_string())?;
    Ok(normalized)
}

#[derive(Default)]
struct GuardState {
    last_sound_at: Option<Instant>,
    seen_keys: HashMap<String, Instant>,
}

fn guard_state() -> &'static Mutex<GuardState> {
    static STATE: OnceLock<Mutex<GuardState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(GuardState::default()))
}

fn should_deliver_dedupe(state: &mut GuardState, dedupe_key: &str, now: Instant) -> bool {
    state
        .seen_keys
        .retain(|_, seen_at| now.saturating_duration_since(*seen_at) < DEDUPE_TTL);
    if state.seen_keys.contains_key(dedupe_key) {
        return false;
    }
    state.seen_keys.insert(dedupe_key.to_owned(), now);
    true
}

fn claim_sound_slot(state: &mut GuardState, now: Instant) -> bool {
    if let Some(last) = state.last_sound_at {
        if now.saturating_duration_since(last) < SOUND_COOLDOWN {
            return false;
        }
    }
    state.last_sound_at = Some(now);
    true
}

fn is_main_window_focused() -> bool {
    let Some(app) = events::app_handle() else {
        return false;
    };
    let Some(window) = app.get_webview_window("main") else {
        return false;
    };
    let visible = window.is_visible().unwrap_or(false);
    let focused = window.is_focused().unwrap_or(false);
    visible && focused
}

fn should_send_os_notification(mode: &str, window_focused: bool) -> bool {
    match normalize_mode(mode) {
        "off" => false,
        "always" => true,
        _ => !window_focused,
    }
}

fn agent_display_name(store: &Store, agent_id: &str) -> String {
    if let Ok(conn) = store.connect() {
        if let Ok(Some(name)) = conn
            .query_row(
                "SELECT name FROM agent_registry WHERE id=?1",
                [agent_id],
                |r| r.get::<_, String>(0),
            )
            .optional()
        {
            if !name.trim().is_empty() {
                return name;
            }
        }
    }
    match agent_id {
        "codex" => "Codex".to_owned(),
        "deepseek" => "DeepSeek".to_owned(),
        "gemini" => "Gemini".to_owned(),
        "claude" => "Claude".to_owned(),
        "antigravity" => "Antigravity".to_owned(),
        "trae" => "Trae".to_owned(),
        other => other.to_owned(),
    }
}

fn conversation_title(store: &Store, conversation_id: &str) -> Option<String> {
    let conn = store.connect().ok()?;
    if let Ok(Some(name)) = conn
        .query_row(
            "SELECT name FROM private_sessions WHERE conversation_id=?1",
            [conversation_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
    {
        if !name.trim().is_empty() {
            return Some(name);
        }
    }
    if let Ok(Some(name)) = conn
        .query_row(
            "SELECT name FROM project_sessions WHERE conversation_id=?1",
            [conversation_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
    {
        if !name.trim().is_empty() {
            return Some(name);
        }
    }
    if let Ok(Some((group_name, session_name))) = conn
        .query_row(
            "SELECT COALESCE(g.name, ''), gs.name
             FROM group_sessions gs
             LEFT JOIN chat_groups g ON g.conversation_id = gs.group_id
             WHERE gs.conversation_id=?1",
            [conversation_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
    {
        let label = match (group_name.trim().is_empty(), session_name.trim().is_empty()) {
            (false, false) if session_name != "默认会话" => {
                format!("{group_name} · {session_name}")
            }
            (false, _) => group_name,
            (true, false) => session_name,
            (true, true) => String::new(),
        };
        if !label.is_empty() {
            return Some(label);
        }
    }
    if let Ok(Some(name)) = conn
        .query_row(
            "SELECT name FROM chat_groups WHERE conversation_id=?1",
            [conversation_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
    {
        if !name.trim().is_empty() {
            return Some(name);
        }
    }
    None
}

fn is_delegated_worker_conversation(store: &Store, conversation_id: &str) -> bool {
    let Ok(conn) = store.connect() else {
        return false;
    };
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM delegated_tasks WHERE worker_conversation_id=?1)",
        [conversation_id],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

fn is_group_conversation(store: &Store, conversation_id: &str) -> bool {
    let Ok(conn) = store.connect() else {
        return false;
    };
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM chat_groups WHERE conversation_id=?1)
         OR EXISTS(SELECT 1 FROM group_sessions WHERE conversation_id=?1)",
        [conversation_id],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

fn truncate_text(raw: &str, max_chars: usize) -> String {
    let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = compact.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

fn dispatch(
    store: &Store,
    kind: &str,
    title: String,
    body: String,
    conversation_id: Option<String>,
    agent: Option<String>,
    dedupe_key: &str,
    is_approval: bool,
    force_os: bool,
) {
    let settings = get_settings(store).unwrap_or_default();
    if is_approval && !settings.on_approval && !force_os {
        return;
    }

    let now = Instant::now();
    let play_sound = {
        let mut guard = guard_state().lock().unwrap_or_else(|e| e.into_inner());
        if !force_os && !should_deliver_dedupe(&mut guard, dedupe_key, now) {
            return;
        }
        if settings.sound {
            claim_sound_slot(&mut guard, now)
        } else {
            false
        }
    };

    events::emit_notification(NotificationEvent {
        id: uuid::Uuid::new_v4().to_string(),
        kind: kind.to_owned(),
        title: title.clone(),
        body: body.clone(),
        conversation_id: conversation_id.clone(),
        agent,
    });

    // Skip OS dispatch when running headless unit tests (EventHub not initialized).
    if events::app_handle().is_none() {
        return;
    }

    let window_focused = is_main_window_focused();
    if !force_os && !should_send_os_notification(&settings.mode, window_focused) {
        return;
    }

    send_os_notification_async(title, body, play_sound, conversation_id);
}

pub fn notify_turn_finished(
    store: &Store,
    conversation_id: &str,
    logical_cid: &str,
    agent: &str,
    status: &str,
    error: Option<&str>,
) {
    if !matches!(status, "completed" | "failed") {
        return;
    }
    if is_delegated_worker_conversation(store, conversation_id)
        || is_delegated_worker_conversation(store, logical_cid)
    {
        return;
    }
    // Group member turns are coordinated by collaboration::change at the group-task level.
    if is_group_conversation(store, logical_cid) || is_group_conversation(store, conversation_id) {
        return;
    }

    let agent_label = agent_display_name(store, agent);
    let session_label = conversation_title(store, logical_cid)
        .map(|name| format!("「{}」", truncate_text(&name, 28)))
        .unwrap_or_else(|| "当前会话".to_owned());

    let (kind, title, body) = if status == "completed" {
        (
            "completed",
            format!("AgentCrew · {agent_label} 已完成"),
            format!("{session_label}已完成本轮回复"),
        )
    } else {
        let reason = error
            .map(|e| truncate_text(e, 72))
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| "执行出现错误，请查看详情".to_owned());
        (
            "failed",
            format!("AgentCrew · {agent_label} 执行失败"),
            format!("{session_label}：{reason}"),
        )
    };

    let dedupe_key = format!("turn:{logical_cid}:{agent}:{status}");
    dispatch(
        store,
        kind,
        title,
        body,
        Some(logical_cid.to_owned()),
        Some(agent.to_owned()),
        &dedupe_key,
        false,
        false,
    );
}

pub fn notify_approval_needed(
    store: &Store,
    conversation_id: &str,
    logical_cid: &str,
    agent: &str,
    request_id: &str,
    is_user_input: bool,
) {
    if is_delegated_worker_conversation(store, conversation_id) {
        return;
    }
    let agent_label = agent_display_name(store, agent);
    let session_label = conversation_title(store, logical_cid)
        .map(|name| format!("「{}」", truncate_text(&name, 28)))
        .unwrap_or_else(|| "当前会话".to_owned());

    let (kind, title, body) = if is_user_input {
        (
            "user_input",
            format!("AgentCrew · {agent_label} 等待你回答"),
            format!("{session_label}有一个问题需要你确认"),
        )
    } else {
        (
            "approval",
            format!("AgentCrew · {agent_label} 等待你审批"),
            format!("{session_label}请求批准工具操作"),
        )
    };

    let dedupe_key = format!("approval:{logical_cid}:{request_id}");
    dispatch(
        store,
        kind,
        title,
        body,
        Some(logical_cid.to_owned()),
        Some(agent.to_owned()),
        &dedupe_key,
        true,
        false,
    );
}

pub fn notify_group_task_state(
    store: &Store,
    conversation_id: &str,
    task_id: &str,
    status: &str,
    reason: &str,
) {
    if !matches!(status, "awaiting_review" | "blocked" | "interrupted") {
        return;
    }
    let session_label = conversation_title(store, conversation_id)
        .map(|name| format!("「{}」", truncate_text(&name, 28)))
        .unwrap_or_else(|| "群聊任务".to_owned());

    let (kind, title, default_body) = match status {
        "awaiting_review" => (
            "review",
            "AgentCrew · 群聊任务待你验收".to_owned(),
            format!("{session_label}已完成本轮协作，请检查结果"),
        ),
        "blocked" => (
            "blocked",
            "AgentCrew · 群聊协作需要你处理".to_owned(),
            format!("{session_label}已暂停，等待你的指示"),
        ),
        _ => (
            "failed",
            "AgentCrew · 群聊协作已中断".to_owned(),
            format!("{session_label}执行中断，请核对记录"),
        ),
    };
    let summary = truncate_text(reason, 72);
    let body = if summary.is_empty() {
        default_body
    } else {
        format!("{session_label}：{summary}")
    };

    let dedupe_key = format!("group:{task_id}:{status}");
    dispatch(
        store,
        kind,
        title,
        body,
        Some(conversation_id.to_owned()),
        None,
        &dedupe_key,
        status == "blocked",
        false,
    );
}

pub fn notify_schedule_failed(
    store: &Store,
    task_id: &str,
    task_name: &str,
    conversation_id: Option<&str>,
    error: &str,
) {
    let title = format!("AgentCrew · 定时任务失败");
    let body = format!(
        "「{}」：{}",
        truncate_text(task_name, 24),
        truncate_text(error, 72)
    );
    let dedupe_key = format!("schedule:{task_id}:failed");
    dispatch(
        store,
        "schedule_failed",
        title,
        body,
        conversation_id.map(str::to_owned),
        None,
        &dedupe_key,
        false,
        false,
    );
}

pub fn send_test_notification(store: &Store) -> Result<(), String> {
    let dedupe_key = format!("test:{}", uuid::Uuid::new_v4());
    dispatch(
        store,
        "completed",
        "AgentCrew · 测试提醒".to_owned(),
        "任务完成与审批通知已正常工作。".to_owned(),
        None,
        None,
        &dedupe_key,
        false,
        true,
    );
    Ok(())
}

fn send_os_notification_async(
    title: String,
    body: String,
    play_sound: bool,
    conversation_id: Option<String>,
) {
    std::thread::spawn(move || {
        send_os_notification(&title, &body, play_sound, conversation_id.as_deref());
    });
}

#[cfg(target_os = "macos")]
fn send_os_notification(title: &str, body: &str, play_sound: bool, conversation_id: Option<&str>) {
    crate::notifications_macos::send(title, body, play_sound, conversation_id);
}

#[cfg(any(target_os = "windows", test))]
fn escape_xml(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(any(target_os = "windows", test))]
fn windows_notification_script(
    title: &str,
    body: &str,
    play_sound: bool,
    conversation_id: Option<&str>,
    app_id: &str,
) -> String {
    let launch = escape_xml(&crate::notification_activation::notification_url(
        conversation_id,
    ));
    let app_id = app_id.replace('\'', "''");
    let xml_title = escape_xml(title);
    let xml_body = escape_xml(body);
    let audio_node = if play_sound {
        ""
    } else {
        "<audio silent=\"true\"/>"
    };
    format!(
        "[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime] | Out-Null; \
         [Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom.XmlDocument, ContentType = WindowsRuntime] | Out-Null; \
         $xml = New-Object Windows.Data.Xml.Dom.XmlDocument; \
         $xml.LoadXml('<toast activationType=\"protocol\" launch=\"{launch}\"><visual><binding template=\"ToastGeneric\"><text>{xml_title}</text><text>{xml_body}</text></binding></visual>{audio_node}</toast>'); \
         $toast = [Windows.UI.Notifications.ToastNotification]::new($xml); \
         [Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier('{app_id}').Show($toast);"
    )
}

#[cfg(target_os = "windows")]
fn send_os_notification(title: &str, body: &str, play_sound: bool, conversation_id: Option<&str>) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Some(app) = events::app_handle() else {
        return;
    };
    let script = windows_notification_script(
        title,
        body,
        play_sound,
        conversation_id,
        &app.config().identifier,
    );
    match std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(output) if !output.status.success() => eprintln!(
            "发送 Windows 通知失败: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(error) => eprintln!("启动 Windows 通知失败: {error}"),
        _ => {}
    }
}

#[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
fn send_os_notification(
    title: &str,
    body: &str,
    _play_sound: bool,
    _conversation_id: Option<&str>,
) {
    let _ = std::process::Command::new("notify-send")
        .args([title, body])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[tauri::command]
pub fn notification_settings_get(
    store: tauri::State<'_, Store>,
) -> Result<NotificationSettings, String> {
    get_settings(&store)
}

#[tauri::command]
pub fn notification_settings_set(
    store: tauri::State<'_, Store>,
    mode: String,
    sound: bool,
    on_approval: bool,
) -> Result<NotificationSettings, String> {
    set_settings(
        &store,
        NotificationSettings {
            mode,
            sound,
            on_approval,
        },
    )
}

#[tauri::command]
pub fn notification_test(store: tauri::State<'_, Store>) -> Result<(), String> {
    send_test_notification(&store)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_and_normalize() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("notify.sqlite")).unwrap();

        let defaults = get_settings(&store).unwrap();
        assert_eq!(defaults.mode, "background");
        assert!(defaults.sound);
        assert!(defaults.on_approval);

        let updated = set_settings(
            &store,
            NotificationSettings {
                mode: "ALWAYS".to_owned(),
                sound: false,
                on_approval: false,
            },
        )
        .unwrap();
        assert_eq!(updated.mode, "always");
        assert!(!updated.sound);
        assert!(!updated.on_approval);

        let loaded = get_settings(&store).unwrap();
        assert_eq!(loaded, updated);

        let fallback = set_settings(
            &store,
            NotificationSettings {
                mode: "invalid-mode".to_owned(),
                sound: true,
                on_approval: true,
            },
        )
        .unwrap();
        assert_eq!(fallback.mode, "background");
    }

    #[test]
    fn mode_respects_window_focus() {
        assert!(!should_send_os_notification("off", false));
        assert!(!should_send_os_notification("off", true));
        assert!(should_send_os_notification("background", false));
        assert!(!should_send_os_notification("background", true));
        assert!(should_send_os_notification("always", false));
        assert!(should_send_os_notification("always", true));
    }

    #[test]
    fn dedupe_and_sound_cooldown_work() {
        let mut state = GuardState::default();
        let t0 = Instant::now();
        assert!(should_deliver_dedupe(&mut state, "approval:c1:req-1", t0));
        assert!(!should_deliver_dedupe(
            &mut state,
            "approval:c1:req-1",
            t0 + Duration::from_secs(1)
        ));
        // Distinct request id should still trigger immediately.
        assert!(should_deliver_dedupe(
            &mut state,
            "approval:c1:req-2",
            t0 + Duration::from_secs(1)
        ));
        // Sound cooldown prevents overlapping sound clipping.
        assert!(claim_sound_slot(&mut state, t0));
        assert!(!claim_sound_slot(
            &mut state,
            t0 + Duration::from_millis(500)
        ));
        assert!(claim_sound_slot(
            &mut state,
            t0 + Duration::from_millis(2000)
        ));
    }

    #[test]
    fn windows_toast_uses_protocol_activation_and_escapes_content() {
        let script = windows_notification_script(
            "O'Brien <done>",
            "A&B \"ok\"",
            false,
            Some("session & /?#'"),
            "local.agentcrew.desktop",
        );
        assert!(script.contains("activationType=\"protocol\""));
        assert!(script.contains(
            "launch=\"agentcrew://notification?conversation_id=session+%26+%2F%3F%23%27\""
        ));
        assert!(script.contains("O&apos;Brien &lt;done&gt;"));
        assert!(script.contains("A&amp;B &quot;ok&quot;"));
        assert!(script.contains("<audio silent=\"true\"/>"));
        assert!(script.contains("CreateToastNotifier('local.agentcrew.desktop')"));
        let test =
            windows_notification_script("Test", "Body", true, None, "local.agentcrew.desktop");
        assert!(test.contains("launch=\"agentcrew://notification\""));
        assert!(!test.contains("<audio"));
    }
}
