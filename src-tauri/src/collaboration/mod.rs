use crate::{codex, deepseek, storage::Store, task_results};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use tauri::Manager;

const STARTING_TIMEOUT: Duration = Duration::from_secs(60);
const RUNNING_STALL_WARN_AFTER: Duration = Duration::from_secs(600);

#[derive(Debug, Clone)]
struct MemberRunWatch {
    started_at: Instant,
    last_activity_at: Instant,
    last_seen_seq: i64,
    stall_warned: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LivenessDecision {
    Active,
    WarnStalled,
    StartupTimeout,
}

static MEMBER_RUN_WATCH: OnceLock<Mutex<HashMap<(String, String), MemberRunWatch>>> =
    OnceLock::new();
static WRITE_WAIT_NOTIFIED: OnceLock<Mutex<HashSet<(String, String, String)>>> = OnceLock::new();

type PrefetchKey = (String, String, String, i64);

enum Prefetch {
    Pending(Instant),
    Ready(Instant, task_results::WorkspaceEvidence),
}

static PREFETCH: OnceLock<Mutex<HashMap<PrefetchKey, Prefetch>>> = OnceLock::new();

const PREFETCH_PENDING_TIMEOUT: Duration = Duration::from_secs(30);
const PREFETCH_READY_TTL: Duration = Duration::from_secs(60);
const PREFETCH_PRUNE_AGE: Duration = Duration::from_secs(300);

fn prefetch_cache() -> &'static Mutex<HashMap<PrefetchKey, Prefetch>> {
    PREFETCH.get_or_init(|| Mutex::new(HashMap::new()))
}

fn prefetch_timestamp(entry: &Prefetch) -> Instant {
    match entry {
        Prefetch::Pending(ts) | Prefetch::Ready(ts, _) => *ts,
    }
}

fn acquire_workspace_evidence(
    app: Option<&tauri::AppHandle>,
    root: &str,
    current: &Task,
    is_write_task: bool,
) -> Option<task_results::WorkspaceEvidence> {
    if app.is_none() {
        return Some(if is_write_task {
            task_results::capture(root)
        } else {
            task_results::capture_light(root)
        });
    }
    let key: PrefetchKey = (
        current.id.clone(),
        current.current_agent.clone(),
        current.pending_source_message.clone().unwrap_or_default(),
        current.generation,
    );
    let now = Instant::now();
    let mut guard = prefetch_cache().lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|_, v| now.saturating_duration_since(prefetch_timestamp(v)) <= PREFETCH_PRUNE_AGE);
    match guard.remove(&key) {
        Some(Prefetch::Ready(ts, evidence))
            if now.saturating_duration_since(ts) <= PREFETCH_READY_TTL =>
        {
            return Some(evidence);
        }
        Some(Prefetch::Ready(_, _)) => {
            // Stale ready snapshot; fall through to re-capture.
        }
        Some(Prefetch::Pending(ts))
            if now.saturating_duration_since(ts) > PREFETCH_PENDING_TIMEOUT =>
        {
            return Some(task_results::capture_timeout_fallback(root));
        }
        Some(pending @ Prefetch::Pending(_)) => {
            guard.insert(key, pending);
            return None;
        }
        None => {}
    }
    guard.insert(key.clone(), Prefetch::Pending(now));
    drop(guard);
    let root_owned = root.to_owned();
    std::thread::spawn(move || {
        let evidence = if is_write_task {
            task_results::capture(&root_owned)
        } else {
            task_results::capture_light(&root_owned)
        };
        let mut guard = prefetch_cache().lock().unwrap_or_else(|e| e.into_inner());
        if matches!(guard.get(&key), Some(Prefetch::Pending(_))) {
            guard.insert(key, Prefetch::Ready(Instant::now(), evidence));
        }
    });
    None
}

fn write_wait_notified() -> &'static Mutex<HashSet<(String, String, String)>> {
    WRITE_WAIT_NOTIFIED.get_or_init(|| Mutex::new(HashSet::new()))
}

fn is_write_intent_text(raw: &str) -> bool {
    let body = decode_dispatch_return_to(raw).1;
    // For structured dispatch messages, inspect the mode tag and actual instruction after the template header.
    let effective = if let Some((_, after_mode)) = body.split_once("[mode:read_only]") {
        let _ = after_mode;
        return false;
    } else if body.contains("[mode:write]") {
        return true;
    } else if body.starts_with("来自 ") {
        body.rsplit_once("\n\n").map(|(_, tail)| tail).unwrap_or(body)
    } else {
        body
    };
    let lower = effective.to_ascii_lowercase();
    if [
        "只读",
        "不要修改文件",
        "不修改文件",
        "只读检查",
        "只读复核",
        "read_only",
        "read-only",
        "讨论",
        "方案",
        "评审",
        "利弊",
        "先别改",
        "先不要改",
        "不要动",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return false;
    }
    [
        "修改", "改写", "修复", "实现", "重构", "编写", "新增文件", "删除文件", "写入", "写测试",
        "改为", "替换", "edit ", "modify ", "implement ", "refactor ", "fix ", "patch ",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn member_input_text(
    connection: &rusqlite::Connection,
    task_id: &str,
    agent: &str,
    source_message: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(msg) = source_message.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    connection
        .query_row(
            "SELECT text FROM group_task_inputs WHERE task_id=?1 AND target_agent=?2 AND message_id=?3 ORDER BY id DESC LIMIT 1",
            params![task_id, agent, msg],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
}

fn agent_has_file_tools(
    connection: &rusqlite::Connection,
    agent_id: &str,
) -> Result<bool, String> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT capabilities FROM agents WHERE id=?1",
            [agent_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let Some(raw) = raw else {
        return Ok(true);
    };
    let Ok(caps) = serde_json::from_str::<Value>(&raw) else {
        return Ok(true);
    };
    Ok(caps.get("tools").and_then(Value::as_bool) != Some(false))
}

fn current_is_write_task(store: &Store, current: &Task) -> Result<bool, String> {
    let connection = store.connect()?;
    if !agent_has_file_tools(&connection, &current.current_agent)? {
        return Ok(false);
    }
    let Some(own_text) = member_input_text(
        &connection,
        &current.id,
        &current.current_agent,
        current.pending_source_message.as_deref(),
    )? else {
        return Ok(false);
    };
    Ok(is_write_intent_text(&own_text))
}

fn workspace_write_conflict_holder(
    store: &Store,
    current: &Task,
    root: &str,
) -> Result<Option<String>, String> {
    if root.trim().is_empty() {
        return Ok(None);
    }
    if !current_is_write_task(store, current)? {
        return Ok(None);
    }
    let connection = store.connect()?;
    let mut statement = connection
        .prepare(
            "SELECT m.task_id, m.agent, m.source_message
             FROM group_task_members m
             JOIN group_tasks t ON t.id = m.task_id
             WHERE m.status = 'running'
               AND t.workspace_path = ?1
               AND NOT (m.task_id = ?2 AND m.agent = ?3)
             ORDER BY m.agent",
        )
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map(params![root, current.id, current.current_agent], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    for row in rows {
        let (other_task_id, other_agent, other_msg) = row.map_err(|e| e.to_string())?;
        if !agent_has_file_tools(&connection, &other_agent)? {
            continue;
        }
        if let Some(other_text) =
            member_input_text(&connection, &other_task_id, &other_agent, other_msg.as_deref())?
        {
            if is_write_intent_text(&other_text) {
                return Ok(Some(other_agent));
            }
        }
    }
    Ok(None)
}

fn member_watches() -> &'static Mutex<HashMap<(String, String), MemberRunWatch>> {
    MEMBER_RUN_WATCH.get_or_init(|| Mutex::new(HashMap::new()))
}

fn reset_member_watch(task_id: &str, agent: &str, start_seq: i64) {
    let now = Instant::now();
    if let Ok(mut guard) = member_watches().lock() {
        guard.insert(
            (task_id.to_owned(), agent.to_owned()),
            MemberRunWatch {
                started_at: now,
                last_activity_at: now,
                last_seen_seq: start_seq,
                stall_warned: false,
            },
        );
    }
}

fn clear_member_watch(task_id: &str, agent: &str) {
    if let Ok(mut guard) = member_watches().lock() {
        guard.remove(&(task_id.to_owned(), agent.to_owned()));
    }
}

fn check_member_liveness(
    now: Instant,
    watch: &mut MemberRunWatch,
    status: Option<&str>,
    has_thread: bool,
    latest_seq: i64,
) -> LivenessDecision {
    if latest_seq > watch.last_seen_seq {
        watch.last_seen_seq = latest_seq;
        watch.last_activity_at = now;
        watch.stall_warned = false;
        return LivenessDecision::Active;
    }
    if status == Some("waiting_approval") {
        // Waiting for user approval is not a hung turn; keep refreshing activity timestamp.
        watch.last_activity_at = now;
        return LivenessDecision::Active;
    }
    if status == Some("starting")
        && !has_thread
        && now.saturating_duration_since(watch.started_at) >= STARTING_TIMEOUT
    {
        return LivenessDecision::StartupTimeout;
    }
    if matches!(status, Some("running" | "starting"))
        && !watch.stall_warned
        && now.saturating_duration_since(watch.last_activity_at) >= RUNNING_STALL_WARN_AFTER
    {
        watch.stall_warned = true;
        return LivenessDecision::WarnStalled;
    }
    LivenessDecision::Active
}

fn observe_member_liveness(
    store: &Store,
    current: &Task,
    status: Option<&str>,
    has_thread: bool,
) -> Result<LivenessDecision, String> {
    let latest_seq: i64 = store
        .connect()?
        .query_row(
            "SELECT COALESCE(MAX(sequence), 0) FROM codex_messages WHERE conversation_id=?1 AND agent=?2 AND role IN ('assistant','tool','thinking')",
            params![current.conversation_id, current.current_agent],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let now = Instant::now();
    let Ok(mut guard) = member_watches().lock() else {
        return Ok(LivenessDecision::Active);
    };
    let entry = guard
        .entry((current.id.clone(), current.current_agent.clone()))
        .or_insert(MemberRunWatch {
            started_at: now,
            last_activity_at: now,
            last_seen_seq: current.sequence_start.max(latest_seq),
            stall_warned: false,
        });
    Ok(check_member_liveness(
        now, entry, status, has_thread, latest_seq,
    ))
}

#[cfg(test)]
mod tests;

#[derive(Serialize)]
pub struct Task {
    pub id: String,
    pub conversation_id: String,
    pub objective: String,
    pub status: String,
    pub current_agent: String,
    pub codex_model: String,
    pub deepseek_model: String,
    pub turn_count: u32,
    pub queued_count: u32,
    pub members: Vec<MemberState>,
    #[serde(skip_serializing)]
    pub sequence_start: i64,
    #[serde(skip_serializing)]
    pub thread_id: Option<String>,
    #[serde(skip_serializing)]
    pub turn_id: Option<String>,
    #[serde(skip_serializing)]
    pub pending_prompt: String,
    pub error: Option<String>,
    pub workspace_path: Option<String>,
    #[serde(skip_serializing)]
    pub pending_source_agent: String,
    #[serde(skip_serializing)]
    pub pending_source_message: Option<String>,
    #[serde(skip_serializing)]
    pub generation: i64,
}

#[derive(Serialize)]
pub struct MemberState {
    pub agent: String,
    pub model: String,
    pub status: String,
    pub queued_count: u32,
    pub error: Option<String>,
}

fn read_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<Task> {
    Ok(Task {
        id: row.get(0)?,
        conversation_id: row.get(1)?,
        objective: row.get(2)?,
        status: row.get(3)?,
        current_agent: row.get(4)?,
        codex_model: row.get(5)?,
        deepseek_model: row.get(6)?,
        turn_count: row.get(7)?,
        queued_count: row.get(8)?,
        members: Vec::new(),
        sequence_start: row.get(9)?,
        thread_id: row.get(10)?,
        turn_id: row.get(11)?,
        pending_prompt: row.get(12)?,
        error: row.get(13)?,
        workspace_path: row.get(14)?,
        pending_source_agent: row.get(15)?,
        pending_source_message: row.get(16)?,
        generation: row.get(17)?,
    })
}
const COLUMNS: &str = "id,conversation_id,objective,status,current_agent,codex_model,deepseek_model,turn_count,(SELECT COUNT(*) FROM group_task_inputs i WHERE i.task_id=group_tasks.id AND i.status IN ('queued','selected')),sequence_start,thread_id,turn_id,pending_prompt,error,workspace_path,pending_source_agent,pending_source_message,generation";

pub fn latest(store: &Store, group: &str) -> Result<Option<Task>, String> {
    let mut latest = store.connect()?.query_row(
        &format!("SELECT {COLUMNS} FROM group_tasks WHERE conversation_id=?1 ORDER BY rowid DESC LIMIT 1"),
        [group], read_task,
    ).optional().map_err(|e| e.to_string())?;
    if let Some(current) = latest.as_mut() {
        let connection = store.connect()?;
        let mut statement = connection.prepare("SELECT m.agent,m.status,m.error,(SELECT COUNT(*) FROM group_task_inputs i WHERE i.task_id=m.task_id AND i.target_agent=m.agent AND i.status IN ('queued','selected')),m.model FROM group_task_members m WHERE m.task_id=?1 ORDER BY m.agent").map_err(|e| e.to_string())?;
        current.members = statement
            .query_map([&current.id], |r| {
                Ok(MemberState {
                    agent: r.get(0)?,
                    model: r.get(4)?,
                    status: r.get(1)?,
                    error: r.get(2)?,
                    queued_count: r.get(3)?,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
    }
    Ok(latest)
}

fn member_task(store: &Store, id: &str, agent: &str) -> Result<Task, String> {
    store.connect()?.query_row(
        "SELECT t.id,t.conversation_id,t.objective,m.status,m.agent,t.codex_model,t.deepseek_model,t.turn_count,0,m.sequence_start,m.thread_id,m.turn_id,m.pending_prompt,m.error,t.workspace_path,m.source_agent,m.source_message,t.generation FROM group_tasks t JOIN group_task_members m ON m.task_id=t.id WHERE t.id=?1 AND m.agent=?2",
        params![id,agent], read_task,
    ).map_err(|e| e.to_string())
}

fn member_status(
    store: &Store,
    current: &Task,
    status: &str,
    error: Option<&str>,
) -> Result<(), String> {
    store.connect()?.execute("UPDATE group_task_members SET status=?3,error=?4,thread_id=NULL,turn_id=NULL,pending_prompt='' WHERE task_id=?1 AND agent=?2",params![current.id,current.current_agent,status,error]).map_err(|e| e.to_string())?;
    Ok(())
}

fn task(store: &Store, id: &str) -> Result<Task, String> {
    store
        .connect()?
        .query_row(
            &format!("SELECT {COLUMNS} FROM group_tasks WHERE id=?1"),
            [id],
            read_task,
        )
        .map_err(|e| e.to_string())
}

fn note(connection: &rusqlite::Connection, group: &str, text: &str) -> Result<(), String> {
    connection.execute(
        "INSERT INTO codex_messages(conversation_id,item_id,role,text) VALUES(?1,?2,'system',?3)",
        params![group, uuid::Uuid::new_v4().to_string(), text],
    ).map_err(|e| e.to_string())?;
    Ok(())
}

fn change(store: &Store, task: &Task, status: &str, reason: &str) -> Result<(), String> {
    let mut connection = store.connect()?;
    let tx = connection.transaction().map_err(|e| e.to_string())?;
    if matches!(status, "cancelling" | "completed" | "cancelled") && task.status != "cancelling" {
        tx.execute(
            "UPDATE group_tasks SET generation=generation+1 WHERE id=?1",
            [&task.id],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.execute("UPDATE group_tasks SET status=?2,error=?3,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id=?1", params![task.id,status,reason]).map_err(|e| e.to_string())?;
    if matches!(status, "cancelled" | "completed" | "cancelling") {
        tx.execute("UPDATE group_task_inputs SET status='cancelled' WHERE task_id=?1 AND status IN ('queued','selected')", [&task.id]).map_err(|e| e.to_string())?;
    }
    note(&tx, &task.conversation_id, reason)?;
    tx.commit().map_err(|e| e.to_string())?;
    if task.status != status {
        crate::notifications::notify_group_task_state(
            store,
            &task.conversation_id,
            &task.id,
            status,
            reason,
        );
    }
    Ok(())
}

pub fn recover(store: &Store) -> Result<(), String> {
    let mut connection = store.connect()?;
    let tx = connection.transaction().map_err(|e| e.to_string())?;
    // A selected input has not reached the persisted launch intent and is safe to requeue.
    tx.execute_batch("UPDATE group_task_inputs SET status='queued',attempt_id=NULL,owner_instance=NULL,lease_until=NULL WHERE status='selected' AND NOT EXISTS(SELECT 1 FROM agent_attempts a WHERE a.id=group_task_inputs.attempt_id AND a.phase NOT IN ('reserved','failed'));
        UPDATE agent_attempts SET phase='completed',finished_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE phase='running' AND (
            EXISTS(SELECT 1 FROM codex_sessions s WHERE s.thread_id=agent_attempts.native_run_id AND s.status='completed') OR
            EXISTS(SELECT 1 FROM deepseek_sessions s WHERE s.thread_id=agent_attempts.native_run_id AND s.status='completed') OR EXISTS(SELECT 1 FROM gemini_sessions s WHERE s.thread_id=agent_attempts.native_run_id AND s.status='completed') OR EXISTS(SELECT 1 FROM antigravity_sessions s WHERE s.thread_id=agent_attempts.native_run_id AND s.status='completed') OR EXISTS(SELECT 1 FROM claude_sessions s WHERE s.thread_id=agent_attempts.native_run_id AND s.status='completed') OR EXISTS(SELECT 1 FROM trae_sessions s WHERE s.thread_id=agent_attempts.native_run_id AND s.status='completed') OR EXISTS(SELECT 1 FROM api_sessions s WHERE s.thread_id=agent_attempts.native_run_id AND s.status='completed'));
        UPDATE agent_attempts SET phase='interrupted_unknown',error='应用已退出，执行副作用未知。' WHERE phase IN ('launching','running');
        UPDATE group_tasks SET status='interrupted',error='上次执行的副作用未知，请核对文件后重新指派。' WHERE status IN ('running','paused','cancelling') AND EXISTS(SELECT 1 FROM group_task_inputs i JOIN agent_attempts a ON a.id=i.attempt_id WHERE i.task_id=group_tasks.id AND a.phase='interrupted_unknown');
        UPDATE group_task_steps SET status='interrupted',finished_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE status='running' AND NOT EXISTS(SELECT 1 FROM group_task_inputs i JOIN agent_attempts a ON a.id=i.attempt_id WHERE i.task_id=group_task_steps.task_id AND i.target_agent=group_task_steps.agent AND i.message_id=group_task_steps.source_message AND a.phase='completed');
        UPDATE group_task_members SET status='interrupted',error='上次执行结果未知。',thread_id=NULL,turn_id=NULL,pending_prompt='' WHERE status='running' AND NOT EXISTS(SELECT 1 FROM group_task_inputs i JOIN agent_attempts a ON a.id=i.attempt_id WHERE i.task_id=group_task_members.task_id AND i.target_agent=group_task_members.agent AND i.message_id=group_task_members.source_message AND a.phase='completed');
        UPDATE group_task_members SET status='idle',pending_prompt='',source_message=NULL WHERE status='starting' AND task_id IN (SELECT id FROM group_tasks WHERE status IN ('running','paused'));
        UPDATE group_task_inputs SET status='interrupted_unknown' WHERE attempt_id IN (SELECT id FROM agent_attempts WHERE phase='interrupted_unknown');
        UPDATE group_tasks SET status='interrupted',error='旧版运行结果未知，请核对文件后重新指派。' WHERE status IN ('running','paused','cancelling') AND EXISTS(SELECT 1 FROM group_task_members m WHERE m.task_id=group_tasks.id AND m.status='interrupted');
        UPDATE group_tasks SET status='cancelled' WHERE status='cancelling';
        UPDATE group_task_inputs SET status='cancelled' WHERE task_id IN (SELECT id FROM group_tasks WHERE status IN ('cancelled','completed')) AND status IN ('queued','selected');").map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())
}

fn member_ids(store: &Store, task: &str) -> Result<Vec<String>, String> {
    let connection = store.connect()?;
    let mut statement = connection
        .prepare("SELECT agent FROM group_task_members WHERE task_id=?1 ORDER BY agent")
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([task], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
}
fn model_for(store: &Store, task: &str, agent: &str) -> Result<String, String> {
    store
        .connect()?
        .query_row(
            "SELECT model FROM group_task_members WHERE task_id=?1 AND agent=?2",
            params![task, agent],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())
}
fn named_mentions(store: &Store, group: &str, text: &str) -> Result<Vec<String>, String> {
    let members = store.group(group)?.members;
    Ok(mentions_with(
        text,
        &crate::agents::mention_targets(store, &members)?,
    ))
}

// Private chats still share the execution slot, but never enter the group inbox.
pub fn manual_send(store: &Store, model: &str, text: &str) -> Result<(), String> {
    if store
        .connect()?
        .query_row("SELECT paused FROM app_controls WHERE id=1", [], |r| {
            r.get::<_, bool>(0)
        })
        .map_err(|e| e.to_string())?
    {
        return Err("所有派发已暂停，请先继续。".into());
    }
    if model.is_empty() || text.trim().is_empty() || text.len() > 100_000 {
        return Err("请先选择模型，并填写有效长度的消息。".into());
    }
    Ok(())
}

pub fn start(
    app: &tauri::AppHandle,
    store: &Store,
    group: &str,
    first: &str,
    codex_model: &str,
    deepseek_model: &str,
    text: &str,
) -> Result<Value, String> {
    let models = store
        .group(group)?
        .members
        .into_iter()
        .map(|id| {
            let model = if id == "codex" {
                codex_model
            } else if id == "deepseek" {
                deepseek_model
            } else {
                ""
            };
            (id, model.to_owned())
        })
        .collect();
    start_instances(
        app,
        store,
        group,
        first,
        codex_model,
        deepseek_model,
        text,
        &models,
    )
}

fn is_retryable_startup_error(error: &str) -> bool {
    error.starts_with("无法启动 Codex App Server")
        || error.starts_with("无法启动 DeepSeek Harness SDK")
        || error.starts_with("无法启动 Gemini CLI ACP")
        || error.starts_with("无法启动 Antigravity ACP")
        || error.starts_with("无法启动 Gemini / Antigravity ACP")
        || error.starts_with("启动 Claude Code 失败")
        || error.starts_with("启动 Trae ")
}

fn strip_leading_member_mention<'a>(store: &Store, group: &str, text: &'a str) -> &'a str {
    let trimmed = text.trim();
    if !trimmed.starts_with('@') {
        return trimmed;
    }
    let Ok(group_info) = store.group(group) else {
        return trimmed;
    };
    let Ok(mut targets) = crate::agents::mention_targets(store, &group_info.members) else {
        return trimmed;
    };
    // Match longer display names first so "@Claude Code 停止" strips the full mention before "@Claude".
    targets.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    for (label, _) in &targets {
        if trimmed
            .get(..label.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(label))
        {
            let rest = &trimmed[label.len()..];
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                return rest.trim();
            }
        }
    }
    trimmed
}

fn is_stop_command(store: &Store, group: &str, text: &str) -> bool {
    let command = strip_leading_member_mention(store, group, text);
    matches!(
        command.trim_end_matches(['。', '！', '!', '.']),
        "停止" | "停止执行" | "停止任务" | "停止协作" | "取消任务" | "stop" | "cancel"
    )
}

fn review_counterparty_label(store: &Store, group: &str, recipient: &str) -> String {
    let Ok(members) = store.group(group).map(|g| g.members) else {
        return "原执行者".to_owned();
    };
    let others: Vec<String> = members
        .into_iter()
        .filter(|id| id != recipient)
        .map(|id| {
            crate::agents::mention_targets(store, std::slice::from_ref(&id))
                .ok()
                .and_then(|targets| {
                    targets
                        .into_iter()
                        .next()
                        .map(|(label, _)| label.trim_start_matches('@').to_owned())
                })
                .filter(|name| !name.is_empty())
                .unwrap_or(id)
        })
        .collect();
    if others.is_empty() {
        "原执行者".to_owned()
    } else {
        others.join("、")
    }
}

pub fn start_instances(
    app: &tauri::AppHandle,
    store: &Store,
    group: &str,
    first: &str,
    codex_model: &str,
    deepseek_model: &str,
    text: &str,
    models: &std::collections::BTreeMap<String, String>,
) -> Result<Value, String> {
    start_instances_with_wiki_refs(
        app,
        store,
        group,
        first,
        codex_model,
        deepseek_model,
        text,
        models,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn start_instances_with_wiki_refs(
    app: &tauri::AppHandle,
    store: &Store,
    group: &str,
    first: &str,
    codex_model: &str,
    deepseek_model: &str,
    text: &str,
    models: &std::collections::BTreeMap<String, String>,
    wiki_refs: Option<&[crate::wiki::ExplicitWikiRef]>,
) -> Result<Value, String> {
    if text.trim().is_empty() || text.len() > 20_000 {
        return Err("群消息请填写 1–20000 字节，较大材料请放在项目文件中。".into());
    }
    store.validate_group_target(group, first)?;
    store.ensure_session_open(group)?;
    let previous = latest(store, group)?;
    if is_stop_command(store, group, text) {
        store.connect()?.execute("INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,'user',?3,?4)",params![group,uuid::Uuid::new_v4().to_string(),text,first]).map_err(|e|e.to_string())?;
        if let Some(current) = previous
            .as_ref()
            .filter(|task| matches!(task.status.as_str(), "running" | "paused" | "cancelling"))
        {
            control(app, store, group, &current.id, "cancel")?;
        } else {
            note(
                &*store.connect()?,
                group,
                "当前没有正在执行的任务，未启动新的模型调用。",
            )?;
        }
        return Ok(json!({"stopped":true}));
    }
    enqueue_group_user_message(
        store,
        group,
        codex_model,
        deepseek_model,
        text,
        models,
        wiki_refs,
        previous,
    )
}

#[allow(clippy::too_many_arguments)]
fn enqueue_group_user_message(
    store: &Store,
    group: &str,
    codex_model: &str,
    deepseek_model: &str,
    text: &str,
    models: &std::collections::BTreeMap<String, String>,
    wiki_refs: Option<&[crate::wiki::ExplicitWikiRef]>,
    previous: Option<Task>,
) -> Result<Value, String> {
    let recipients = message_recipients_with(store, group, text)?;
    for recipient in &recipients {
        store.validate_group_target(group, recipient)?;
        let model = models.get(recipient).map(String::as_str).unwrap_or("");
        if model.is_empty() {
            return Err(format!("请等待 {recipient} 连接完成并选择模型。"));
        }
    }
    let continuing = previous.as_ref().filter(|task| {
        matches!(
            task.status.as_str(),
            "running" | "paused" | "idle" | "awaiting_review"
        )
    });
    let worker_exists =
        continuing.is_some_and(|task| matches!(task.status.as_str(), "running" | "paused"));
    if previous
        .as_ref()
        .is_some_and(|task| task.status == "cancelling")
    {
        return Err("正在停止，请等待进程清理完成后发送。".into());
    }
    let named = named_mentions(store, group, text)?;
    let group_members = store.group(group)?.members;
    let is_broadcast = named.is_empty() || recipients.len() >= group_members.len();
    let id = continuing
        .map(|task| task.id.clone())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let root = store.conversation_root(group)?;
    let mut connection = store.connect()?;
    let tx = connection.transaction().map_err(|e| e.to_string())?;
    if continuing.is_none() {
        tx.execute("INSERT INTO group_tasks(id,conversation_id,objective,status,current_agent,codex_model,deepseek_model,pending_prompt,max_turns,workspace_path) VALUES(?1,?2,?3,'running',?4,?5,?6,'',?7,?8)", params![id,group,text,recipients[0],codex_model,deepseek_model,dispatch::DEFAULT_DISCUSSION_ROUNDS,root]).map_err(|e|e.to_string())?;
    }
    for agent in &group_members {
        tx.execute(
            "INSERT INTO group_task_members(task_id,agent,model) VALUES(?1,?2,?3) ON CONFLICT(task_id,agent) DO UPDATE SET model=CASE WHEN excluded.model!='' THEN excluded.model ELSE model END",
            params![id, agent,models.get(agent).map(String::as_str).unwrap_or("")],
        )
        .map_err(|e| e.to_string())?;
    }
    let mut cancelled_total: usize = 0;
    let mut cancelled_agents: Vec<String> = Vec::new();
    if continuing.is_some() {
        if is_broadcast {
            tx.execute(
                "UPDATE group_tasks SET generation=generation+1, max_turns=?2 WHERE id=?1",
                params![id, dispatch::DEFAULT_DISCUSSION_ROUNDS],
            )
            .map_err(|e| e.to_string())?;
            {
                let mut stmt = tx
                    .prepare(
                        "SELECT target_agent, COUNT(*)
                         FROM group_task_inputs
                         WHERE task_id=?1 AND status IN ('queued','selected') AND source_agent!='user'
                         GROUP BY target_agent
                         ORDER BY target_agent",
                    )
                    .map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map([&id], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
                    })
                    .map_err(|e| e.to_string())?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?;
                for (agent, count) in rows {
                    cancelled_total += count;
                    cancelled_agents.push(agent);
                }
            }
            // Cancel all queued/selected inputs (including receipts and any stale queued items).
            tx.execute(
                "UPDATE group_task_inputs SET status='cancelled'
                 WHERE task_id=?1 AND status IN ('queued','selected')",
                [&id],
            )
            .map_err(|e| e.to_string())?;
        } else {
            for recipient in &recipients {
                let cancelled = tx
                    .execute(
                        "UPDATE group_task_inputs SET status='cancelled'
                         WHERE task_id=?1 AND target_agent=?2 AND status='queued'
                           AND source_agent!='user' AND resume_input_id IS NULL",
                        params![id, recipient],
                    )
                    .map_err(|e| e.to_string())?;
                if cancelled > 0 {
                    cancelled_total += cancelled;
                    cancelled_agents.push(recipient.clone());
                }
            }
        }
    }
    let message = uuid::Uuid::new_v4().to_string();
    tx.execute("INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,'user',?3,?4)", params![group,message,text,recipients[0]]).map_err(|e|e.to_string())?;
    for recipient in &recipients {
        let model = models.get(recipient).map(String::as_str).unwrap_or("");
        tx.execute("INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,generation) VALUES(?1,?2,?3,?4,?5,(SELECT generation FROM group_tasks WHERE id=?1))", params![id,message,recipient,model,text]).map_err(|e|e.to_string())?;
    }
    tx.execute("UPDATE group_tasks SET status=CASE WHEN status='paused' THEN 'paused' ELSE 'running' END,error=NULL,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id=?1", [&id]).map_err(|e|e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    if cancelled_total > 0 {
        let members = cancelled_agents.join("、");
        note(
            &*store.connect()?,
            group,
            &format!(
                "已作废插话前尚未开始的 {cancelled_total} 条旧派发（{members}）。正在执行的任务不受影响，如需中断请点击停止。"
            ),
        )?;
    }
    if let Some(refs) = wiki_refs.filter(|r| !r.is_empty()) {
        crate::wiki::set_pending_group_refs_for_recipients(group, &message, &recipients, refs);
    }
    if worker_exists {
        return Ok(json!({"task_id":id,"queued":true}));
    }
    Ok(json!({"task_id":id}))
}

pub fn start_scheduler(app: &tauri::AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let mut cleanup_at = 0;
        let mut relay_tick_counter: u32 = 0;
        while !app
            .state::<crate::lifecycle::Lifecycle>()
            .exiting
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            let store = app.state::<Store>();
            if crate::pairing::now() >= cleanup_at {
                if let Ok(connection) = store.connect() {
                    let _=connection.execute_batch("DELETE FROM pairing_claims WHERE invitation_id IN (SELECT id FROM pairing_invitations WHERE expires_at<unixepoch()-86400); DELETE FROM pairing_invitations WHERE expires_at<unixepoch()-86400;");
                }
                cleanup_at = crate::pairing::now() + 60;
            }
            let ids = (|| -> Result<Vec<String>, String> {
                let connection = store.connect()?;
                let mut statement=connection.prepare("SELECT id FROM group_tasks WHERE status IN ('running','paused') ORDER BY rowid").map_err(|e|e.to_string())?;
                let rows = statement
                    .query_map([], |r| r.get(0))
                    .map_err(|e| e.to_string())?;
                rows.collect::<Result<_, _>>().map_err(|e| e.to_string())
            })();
            if let Ok(ids) = ids {
                for id in ids {
                    match tick(&app, &id) {
                        Ok(_) => {
                            if !app
                                .state::<crate::lifecycle::Lifecycle>()
                                .exiting
                                .load(std::sync::atomic::Ordering::SeqCst)
                            {
                                if let Ok(current) = task(&store, &id) {
                                    crate::events::emit_conversation_sync(&current.conversation_id);
                                }
                            }
                        }
                        Err(error) => {
                            if let Ok(current) = task(&store, &id) {
                                let _ = stop_members_with(&store, &id, &|member| {
                                    cancel_member(&app, &store, member)
                                });
                                let _ = change(
                                    &store,
                                    &current,
                                    "interrupted",
                                    &format!("自动协作停止：{error}。请核对执行记录后处理。"),
                                );
                                crate::events::emit_conversation_sync(&current.conversation_id);
                            }
                        }
                    }
                }
            }
            crate::delegation::tick(&app);
            crate::dev_workflow::tick(&app);
            crate::chat_queue::tick(&app);
            crate::schedules::tick(&app);
            if relay_tick_counter % 5 == 0 {
                crate::relay_client::tick(&app);
            }
            relay_tick_counter = relay_tick_counter.wrapping_add(1);
            std::thread::sleep(Duration::from_millis(600));
        }
    });
}

fn provider_snapshot(
    app: &tauri::AppHandle,
    store: &Store,
    current: &Task,
) -> Result<Value, String> {
    crate::agents::session(app, store, &current.current_agent, &current.conversation_id)
}

fn cancel_member(app: &tauri::AppHandle, store: &Store, current: &Task) -> Result<(), String> {
    let session = provider_snapshot(app, store, current)?;
    if session["status"].as_str().is_some_and(codex::active) {
        crate::agents::cancel(app, store, &current.current_agent, &current.conversation_id)?;
    }
    Ok(())
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let excerpt: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{excerpt}...")
    } else {
        excerpt
    }
}

fn prepare_input(store: &Store, current: &Task) -> Result<bool, String> {
    let mut connection = store.connect()?;
    let tx = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let input: Option<(i64,String,String,String,String,Option<i64>)> = tx.query_row(
        "SELECT id,message_id,model,text,source_agent,resume_input_id FROM group_task_inputs WHERE task_id=?1 AND target_agent=?2 AND status='queued' AND next_attempt_at<=unixepoch() AND generation=(SELECT generation FROM group_tasks WHERE id=task_id) ORDER BY (source_agent='user') DESC,id LIMIT 1", params![current.id,current.current_agent],
        |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?)),
    ).optional().map_err(|e|e.to_string())?;
    let Some((id, message, model, text, source, resume_input_id)) = input else {
        return Ok(false);
    };
    let prompt = if source == "user" {
        let named = named_mentions(store, &current.conversation_id, &text)?;
        let routing = if named.is_empty() {
            "用户未点名，本消息已同时投递给群内所有成员。只有收到具体任务后才协商各自负责的部分，不预设固定角色，不代替对方发言，避免重复工作或同时修改同一文件。问候、闲聊或尚未给出任务时直接回应，不介绍分工、不调用工具、不回顾旧任务。无论是派发代码修改还是开展多轮方案讨论/交叉复核，需要把子任务交给对方并收回执时，请使用 ```agentcrew-dispatch 代码块。"
        } else if named.len() == 1 {
            "用户只点名了你，本轮由你统筹处理。普通问候或你能独立完成的问题直接回复用户即可，不要在正文中随便 @ 其他成员（正文中普通 @ 不会唤醒对方）；无论是需要其他成员执行/修改，还是需要进行多轮方案讨论与交叉复核，请在回复末尾使用 ```agentcrew-dispatch 代码块下发精确指令，系统会在对方完成后自动将结果回传给你验收或继续下一轮。"
        } else {
            "用户点名了多位成员，本消息已同时投递给这些成员。只有收到具体任务后才协商分工，避免重复工作或同时修改同一文件；问候、闲聊时直接回应，不介绍分工或调用工具。无论是代码分工还是多轮方案讨论与交叉复核，需要结构化派发与回传时请使用 ```agentcrew-dispatch 代码块。"
        };
        format!("本轮处理用户消息 {message}，你是 {}。{routing}这是用户亲自补充的指令；如与原目标或其他 Agent 的提议冲突，以用户的新消息为准。\n\n{text}",current.current_agent)
    } else {
        let stripped = dispatch::decode_closing_turn(&text).1;
        let base = decode_dispatch_return_to(stripped).1.to_string();
        if let Some(resume_id) = resume_input_id {
            let latest_user_interjection: Option<(String, String)> = tx
                .query_row(
                    "SELECT message_id, text FROM group_task_inputs
                     WHERE task_id=?1 AND source_agent='user' AND id>?2
                     ORDER BY id DESC LIMIT 1",
                    params![current.id, resume_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            if let Some((interject_msg_id, interject_text)) = latest_user_interjection {
                let mut stmt = tx
                    .prepare(
                        "SELECT DISTINCT target_agent FROM group_task_inputs
                         WHERE task_id=?1 AND message_id=?2 AND source_agent='user'
                         ORDER BY id",
                    )
                    .map_err(|e| e.to_string())?;
                let targets: Vec<String> = stmt
                    .query_map(params![current.id, interject_msg_id], |r| r.get(0))
                    .map_err(|e| e.to_string())?
                    .collect::<Result<_, _>>()
                    .map_err(|e| e.to_string())?;
                let target_label = if targets.is_empty() {
                    "群成员".to_owned()
                } else {
                    targets.join("、")
                };
                let excerpt = truncate_chars(interject_text.trim(), 200);
                format!(
                    "【注意】这份回执对应用户插话之前你派发的任务。用户之后已发来新消息（发给 {target_label}），请以用户最新消息为准，本回执只作参考资料；如与新方向冲突，不要按回执继续推进旧任务。\n用户最新插话（发给 {target_label}）：{excerpt}\n\n{base}"
                )
            } else {
                base
            }
        } else {
            base
        }
    };
    let attempt = uuid::Uuid::new_v4().to_string();
    tx.execute("INSERT INTO agent_attempts(id,input_id,generation,phase) SELECT ?2,id,generation,'reserved' FROM group_task_inputs WHERE id=?1",params![id,attempt]).map_err(|e|e.to_string())?;
    tx.execute(
        "UPDATE group_task_inputs SET status='selected',attempt_id=?2,owner_instance=(SELECT instance_id FROM app_controls WHERE id=1),lease_until=unixepoch()+60 WHERE id=?1 AND status='queued'",
        params![id,attempt],
    )
    .map_err(|e| e.to_string())?;
    tx.execute("UPDATE group_task_members SET status='starting',pending_prompt=?3,source_agent=?4,source_message=?5,error=NULL WHERE task_id=?1 AND agent=?2",params![current.id,current.current_agent,prompt,source,message]).map_err(|e|e.to_string())?;
    tx.execute("UPDATE group_tasks SET codex_model=CASE WHEN ?2='codex' THEN ?3 ELSE codex_model END,deepseek_model=CASE WHEN ?2='deepseek' THEN ?3 ELSE deepseek_model END WHERE id=?1",params![current.id,current.current_agent,model]).map_err(|e|e.to_string())?;
    tx.execute(
        "UPDATE group_task_members SET model=?3 WHERE task_id=?1 AND agent=?2",
        params![current.id, current.current_agent, model],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(true)
}

const STALE_LAUNCH_ERR: &str = "__agentcrew_stale_launch__";

fn launch_still_valid(store: &Store, current: &Task) -> Result<bool, String> {
    let mut connection = store.connect()?;
    let tx = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let globally_paused: bool = tx
        .query_row("SELECT paused FROM app_controls WHERE id=1", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if globally_paused {
        return Ok(false);
    }
    let valid: bool = tx
        .query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM group_tasks
                 WHERE id=?1 AND status='running' AND generation=?2
             ) AND EXISTS(
                 SELECT 1 FROM group_task_inputs
                 WHERE task_id=?1
                   AND target_agent=?3
                   AND status='selected'
                   AND generation=?2
                   AND (?4 IS NULL OR message_id=?4)
             )",
            params![
                current.id,
                current.generation,
                current.current_agent,
                current.pending_source_message
            ],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    Ok(valid)
}

fn finalize_if_quiescent(store: &Store, id: &str) -> Result<bool, String> {
    let mut connection = store.connect()?;
    let tx = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let state: Option<(String, String)> = tx
        .query_row(
            "SELECT status, conversation_id FROM group_tasks WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let Some((status, conversation_id)) = state else {
        return Ok(false);
    };
    if status == "paused" {
        return Ok(true);
    }
    if status != "running" {
        return Ok(false);
    }
    let pending: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM group_task_members WHERE task_id=?1 AND status IN ('starting','running'))
             OR EXISTS(SELECT 1 FROM group_task_inputs WHERE task_id=?1 AND status IN ('queued','selected'))",
            [id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if pending {
        return Ok(true);
    }
    let failed: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM group_task_members WHERE task_id=?1 AND status='blocked')",
            [id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    let closed_cleanly: bool = if failed {
        false
    } else {
        tx.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM group_task_inputs
                 WHERE task_id=?1
                   AND generation=(SELECT generation FROM group_tasks WHERE id=?1)
                   AND status='delivered'
                   AND message_id LIKE 'closing:%'
                   AND id>COALESCE((SELECT MAX(id) FROM group_task_inputs WHERE task_id=?1 AND generation=(SELECT generation FROM group_tasks WHERE id=?1) AND source_agent='user' AND status!='cancelled'),0)
             )",
            [id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?
    };
    let (next_status, reason) = if failed {
        (
            "blocked",
            "有成员执行未完成，请查看各成员状态和执行记录。",
        )
    } else if closed_cleanly {
        ("completed", "已完成收口总结。")
    } else {
        ("idle", "本轮已回复，正在等待新消息。")
    };
    let changed = tx
        .execute(
            "UPDATE group_tasks SET status=?2,error=?3,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id=?1 AND status='running'",
            params![id, next_status, reason],
        )
        .map_err(|e| e.to_string())?;
    if changed > 0 {
        note(&tx, &conversation_id, reason)?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    if changed > 0 {
        crate::notifications::notify_group_task_state(
            store,
            &conversation_id,
            id,
            next_status,
            reason,
        );
    }
    Ok(false)
}

fn tick(app: &tauri::AppHandle, id: &str) -> Result<bool, String> {
    if app
        .state::<crate::lifecycle::Lifecycle>()
        .exiting
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        return Ok(false);
    }
    let store = app.state::<Store>();
    // Keep ExecutionGate scoped strictly to provider send/cancel calls so heavy read-only I/O
    // (e.g. git status snapshots in task_results::capture) never stalls unrelated chats or queues.
    tick_with_app(
        Some(app),
        &store,
        id,
        &|current| provider_snapshot(app, &store, current),
        &|current, prompt| {
            let gate = app.state::<deepseek::ExecutionGate>();
            let _guard = gate.0.lock().map_err(|e| e.to_string())?;
            if app
                .state::<crate::lifecycle::Lifecycle>()
                .exiting
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return Err("应用正在退出，已取消本次派发。".into());
            }
            if !launch_still_valid(&store, current)? {
                return Err(STALE_LAUNCH_ERR.to_owned());
            }
            crate::agents::send(
                app,
                &store,
                &current.current_agent,
                &current.conversation_id,
                &model_for(&store, &current.id, &current.current_agent)?,
                prompt,
                "assignment",
            )?;
            Ok(())
        },
        &|current| {
            let gate = app.state::<deepseek::ExecutionGate>();
            let _guard = gate.0.lock().map_err(|e| e.to_string())?;
            cancel_member(app, &store, current)
        },
    )
}

// Provider starts return after launch, so both members can remain active independently.
#[cfg_attr(not(test), allow(dead_code))]
fn tick_with(
    store: &Store,
    id: &str,
    snapshot: &impl Fn(&Task) -> Result<Value, String>,
    send: &impl Fn(&Task, &str) -> Result<(), String>,
    cancel: &impl Fn(&Task) -> Result<(), String>,
) -> Result<bool, String> {
    tick_with_app(None, store, id, snapshot, send, cancel)
}

fn tick_with_app(
    app: Option<&tauri::AppHandle>,
    store: &Store,
    id: &str,
    snapshot: &impl Fn(&Task) -> Result<Value, String>,
    send: &impl Fn(&Task, &str) -> Result<(), String>,
    cancel: &impl Fn(&Task) -> Result<(), String>,
) -> Result<bool, String> {
    store.connect()?.execute("UPDATE group_task_inputs SET lease_until=unixepoch()+60 WHERE task_id=?1 AND status IN ('selected','delivered') AND owner_instance=(SELECT instance_id FROM app_controls WHERE id=1) AND COALESCE(lease_until,0)<unixepoch()+45",[id]).map_err(|e|e.to_string())?;
    let parent = task(store, id)?;
    if !matches!(parent.status.as_str(), "running" | "paused") {
        return Ok(false);
    }
    for agent in member_ids(store, id)? {
        let current = member_task(store, id, &agent)?;
        if let Err(error) = tick_member(app, store, &current, snapshot, send, cancel) {
            let latest_member = member_task(store, id, &agent).unwrap_or(current);
            finish_attempt(store, &latest_member, "interrupted_unknown", Some(&error))?;
            let error = match cancel(&latest_member) {
                Ok(()) => error,
                Err(stop_error) => format!("{error}；取消未确认：{stop_error}"),
            };
            task_results::finish(store, &latest_member, "failed")?;
            member_status(store, &latest_member, "blocked", Some(&error))?;
            store.connect()?.execute("UPDATE group_task_inputs SET status='cancelled' WHERE task_id=?1 AND target_agent=?2 AND status IN ('queued','selected')",params![id,agent]).map_err(|e|e.to_string())?;
            crate::wiki::clear_pending_group_refs(
                &latest_member.conversation_id,
                latest_member.pending_source_message.as_deref(),
                &latest_member.current_agent,
            );
            let _ = dispatch::flush_batch_receipt_after_failure(store, &latest_member);
            note(
                &*store.connect()?,
                &latest_member.conversation_id,
                &format!("{agent} 执行未完成：{error}"),
            )?;
        }
    }
    finalize_if_quiescent(store, id)
}

fn try_retry_startup_timeout(
    store: &Store,
    current: &Task,
    cancel: &impl Fn(&Task) -> Result<(), String>,
) -> Result<bool, String> {
    let connection = store.connect()?;
    let target_input: Option<(i64, u32)> = match current.pending_source_message.as_deref() {
        Some(msg_id) => connection
            .query_row(
                "SELECT id, retry_count FROM group_task_inputs WHERE task_id=?1 AND target_agent=?2 AND message_id=?3 ORDER BY id DESC LIMIT 1",
                params![current.id, current.current_agent, msg_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?,
        None => connection
            .query_row(
                "SELECT id, retry_count FROM group_task_inputs WHERE task_id=?1 AND target_agent=?2 ORDER BY id DESC LIMIT 1",
                params![current.id, current.current_agent],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?,
    };
    let Some((input_id, retry_count)) = target_input else {
        return Ok(false);
    };
    if retry_count >= 3 {
        return Ok(false);
    }
    let _ = cancel(current);
    finish_attempt(store, current, "failed", Some("启动超时，正在有限自动重试"))?;
    task_results::finish(store, current, "failed")?;
    let delay = [1, 3, 10][retry_count as usize];
    connection
        .execute(
            "UPDATE group_task_inputs SET status='queued',attempt_id=NULL,owner_instance=NULL,lease_until=NULL,retry_count=retry_count+1,next_attempt_at=unixepoch()+?2 WHERE id=?1",
            params![input_id, delay],
        )
        .map_err(|e| e.to_string())?;
    member_status(
        store,
        current,
        "idle",
        Some("启动超时，正在有限自动重试"),
    )?;
    Ok(true)
}

fn tick_member(
    app: Option<&tauri::AppHandle>,
    store: &Store,
    current: &Task,
    snapshot: &impl Fn(&Task) -> Result<Value, String>,
    send: &impl Fn(&Task, &str) -> Result<(), String>,
    cancel: &impl Fn(&Task) -> Result<(), String>,
) -> Result<(), String> {
    if current.status == "running" || current.thread_id.is_some() {
        let session = snapshot(current)?;
        let session_thread = session["thread_id"]
            .as_str()
            .filter(|id| !id.is_empty() && !id.starts_with("pending:"));
        let session_turn = session["turn_id"].as_str().filter(|id| !id.is_empty());
        if current.thread_id.is_none() {
            if let Some(thread) = session_thread {
                let connection = store.connect()?;
                connection
                    .execute(
                        "UPDATE group_task_members SET thread_id=?3,turn_id=COALESCE(turn_id,?4) WHERE task_id=?1 AND agent=?2",
                        params![current.id, current.current_agent, thread, session_turn],
                    )
                    .map_err(|e| e.to_string())?;
                connection
                    .execute(
                        "UPDATE agent_attempts SET native_run_id=?3 WHERE native_run_id='' AND id IN (SELECT attempt_id FROM group_task_inputs WHERE task_id=?1 AND target_agent=?2 AND message_id=?4)",
                        params![
                            current.id,
                            current.current_agent,
                            thread,
                            current.pending_source_message
                        ],
                    )
                    .map_err(|e| e.to_string())?;
            } else if session["status"].as_str().is_some_and(codex::active) {
                match observe_member_liveness(store, current, session["status"].as_str(), false)? {
                    LivenessDecision::StartupTimeout => {
                        clear_member_watch(&current.id, &current.current_agent);
                        if try_retry_startup_timeout(store, current, cancel)? {
                            return Ok(());
                        }
                        return Err("启动超时（超过 60 秒未建立会话），已自动中断。".into());
                    }
                    LivenessDecision::WarnStalled => {
                        let _ = note(
                            &*store.connect()?,
                            &current.conversation_id,
                            &format!(
                                "提示：{} 已超过 10 分钟无新输出，可能已卡住；若无需继续等待，可点击停止并重试。",
                                current.current_agent
                            ),
                        );
                    }
                    LivenessDecision::Active => {}
                }
                return Ok(());
            }
        } else if session_thread != current.thread_id.as_deref()
            || (current.turn_id.is_some() && session_turn != current.turn_id.as_deref())
        {
            clear_member_watch(&current.id, &current.current_agent);
            return Err("会话或轮次标识不匹配，未接收旧回执".into());
        } else if current.turn_id.is_none() && session_turn.is_some() {
            store
                .connect()?
                .execute(
                    "UPDATE group_task_members SET turn_id=?3 WHERE task_id=?1 AND agent=?2",
                    params![current.id, current.current_agent, session_turn],
                )
                .map_err(|e| e.to_string())?;
        }
        if session["status"].as_str().is_some_and(codex::active) {
            let has_thread = current.thread_id.is_some() || session_thread.is_some();
            match observe_member_liveness(store, current, session["status"].as_str(), has_thread)? {
                LivenessDecision::StartupTimeout => {
                    clear_member_watch(&current.id, &current.current_agent);
                    if !has_thread && try_retry_startup_timeout(store, current, cancel)? {
                        return Ok(());
                    }
                    return Err("启动超时（超过 60 秒未建立会话），已自动中断。".into());
                }
                LivenessDecision::WarnStalled => {
                    let _ = note(
                        &*store.connect()?,
                        &current.conversation_id,
                        &format!(
                            "提示：{} 已超过 10 分钟无新输出，可能已卡住；若无需继续等待，可点击停止并重试。",
                            current.current_agent
                        ),
                    );
                }
                LivenessDecision::Active => {}
            }
            return Ok(());
        }
        clear_member_watch(&current.id, &current.current_agent);
        let final_status = session["status"].as_str().unwrap_or("interrupted");
        if app.is_some() {
            task_results::finish_async(store, current, final_status)?;
        } else {
            task_results::finish(store, current, final_status)?;
        }
        if session["status"] != "completed" {
            return Err(format!(
                "本轮未正常完成（{}）。",
                session["status"].as_str().unwrap_or("未知")
            ));
        }
        finish_attempt(store, current, "completed", None)?;
        queue_handoff(store, current)?;
        member_status(store, current, "completed", None)?;
    }
    if task(store, &current.id)?.status == "paused"
        || store
            .connect()?
            .query_row("SELECT paused FROM app_controls WHERE id=1", [], |r| {
                r.get::<_, bool>(0)
            })
            .map_err(|e| e.to_string())?
    {
        return Ok(());
    }
    let mut current = member_task(store, &current.id, &current.current_agent)?;
    if current.pending_prompt.is_empty() {
        if !prepare_input(store, &current)? {
            return Ok(());
        }
        current = member_task(store, &current.id, &current.current_agent)?;
    }
    let runtime_cid =
        crate::agents::binding(store, &current.current_agent, &current.conversation_id)?;
    let connection = store.connect()?;
    let table =
        crate::agents::session_table(&crate::agents::provider(store, &current.current_agent)?)?;
    let busy: bool = connection
        .query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE conversation_id=?1 AND status IN ('starting','running','waiting_approval','cancel_requested','stopping'))"),
            [&runtime_cid],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if busy {
        return Ok(());
    }
    store.validate_group_target(&current.conversation_id, &current.current_agent)?;
    let model = model_for(store, &current.id, &current.current_agent)?;
    if model.is_empty() {
        return Err("尚未连接或未选择模型，请连接后重新指派。".into());
    }
    let recent: u32 = connection.query_row("SELECT COUNT(*) FROM codex_messages WHERE conversation_id IN (SELECT conversation_id FROM group_sessions WHERE group_id=(SELECT group_id FROM group_sessions WHERE conversation_id=?1)) AND role='assignment' AND created_at>=strftime('%Y-%m-%dT%H:%M:%fZ','now','-1 hour')",[&current.conversation_id],|r|r.get(0)).map_err(|e|e.to_string())?;
    if recent >= 500 {
        change(
            store,
            &task(store, &current.id)?,
            "paused",
            "本群一小时内已启动 500 次执行，已暂停；留言保留，可稍后继续或停止。",
        )?;
        return Ok(());
    }
    let root = store.conversation_root(&current.conversation_id)?;
    if current
        .workspace_path
        .as_ref()
        .is_some_and(|expected| expected != &root)
    {
        return Err("任务工作目录已变化，未继续执行；请重新指派".into());
    }
    let wait_key = (
        current.id.clone(),
        current.current_agent.clone(),
        current.pending_source_message.clone().unwrap_or_default(),
    );
    if let Some(holder) = workspace_write_conflict_holder(store, &current, &root)? {
        let should_notify = write_wait_notified()
            .lock()
            .map(|mut guard| guard.insert(wait_key))
            .unwrap_or(false);
        if should_notify {
            let _ = note(
                &connection,
                &current.conversation_id,
                &format!(
                    "检测到同工作目录已有成员（{holder}）正在修改代码，{} 的代码修改任务已自动排队，待其完成后立即执行以避免文件冲突。",
                    current.current_agent
                ),
            );
        }
        return Ok(());
    }
    if let Ok(mut guard) = write_wait_notified().lock() {
        guard.remove(&wait_key);
    }
    let is_write_task = current_is_write_task(store, &current)?;
    let Some(evidence) = acquire_workspace_evidence(app, &root, &current, is_write_task) else {
        return Ok(());
    };
    if let Err(err) = crate::context_governance::check_auto_compact_before_send(
        app,
        store,
        &current.conversation_id,
        &current.current_agent,
    ) {
        change(store, &task(store, &current.id)?, "paused", &err)?;
        return Ok(());
    }
    if !launch_still_valid(store, &current)? {
        return Ok(());
    }
    let prompt = build_prompt(store, &current, &evidence)?;
    let start: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(sequence),0) FROM codex_messages WHERE conversation_id=?1",
            [&current.conversation_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    task_results::begin(store, &current, start, &evidence)?;
    connection.execute("UPDATE group_tasks SET turn_count=turn_count+1,workspace_path=COALESCE(workspace_path,?2),updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id=?1 AND status='running' AND generation=?3",params![current.id,root,current.generation]).map_err(|e|e.to_string())?;
    connection.execute("UPDATE agent_attempts SET phase='launching' WHERE id IN (SELECT attempt_id FROM group_task_inputs WHERE task_id=?1 AND target_agent=?2 AND status='selected' AND generation=?3) AND phase='reserved'",params![current.id,current.current_agent,current.generation]).map_err(|e|e.to_string())?;
    if let Err(error) = send(&current, &prompt) {
        if error == STALE_LAUNCH_ERR {
            let paused_now = task(store, &current.id)
                .map(|t| t.status == "paused")
                .unwrap_or(false)
                || store
                    .connect()
                    .and_then(|c| {
                        c.query_row("SELECT paused FROM app_controls WHERE id=1", [], |r| {
                            r.get::<_, bool>(0)
                        })
                        .map_err(|e| e.to_string())
                    })
                    .unwrap_or(false);
            if paused_now {
                let _ = connection.execute(
                    "UPDATE agent_attempts SET phase='reserved' WHERE id IN (SELECT attempt_id FROM group_task_inputs WHERE task_id=?1 AND target_agent=?2 AND status='selected' AND generation=?3) AND phase='launching'",
                    params![current.id, current.current_agent, current.generation],
                );
            } else {
                let _ = finish_attempt(store, &current, "cancelled", None);
            }
            let _ = task_results::finish(store, &current, "cancelled");
            return Ok(());
        }
        if is_retryable_startup_error(&error) {
            finish_attempt(store, &current, "failed", Some(&error))?;
            task_results::finish(store, &current, "failed")?;
            let retry: u32=connection.query_row("SELECT retry_count FROM group_task_inputs WHERE task_id=?1 AND target_agent=?2 AND status='selected'",params![current.id,current.current_agent],|r|r.get(0)).map_err(|e|e.to_string())?;
            if retry < 3 {
                let delay = [1, 3, 10][retry as usize];
                connection.execute("UPDATE group_task_inputs SET status='queued',attempt_id=NULL,owner_instance=NULL,lease_until=NULL,retry_count=retry_count+1,next_attempt_at=unixepoch()+?3 WHERE task_id=?1 AND target_agent=?2 AND status='selected'",params![current.id,current.current_agent,delay]).map_err(|e|e.to_string())?;
                member_status(
                    store,
                    &current,
                    "idle",
                    Some("运行组件尚未启动，将有限重试。"),
                )?;
                return Ok(());
            }
        }
        return Err(error);
    }
    let session = snapshot(&current)?;
    let thread = session["thread_id"]
        .as_str()
        .filter(|id| !id.is_empty() && !id.starts_with("pending:"));
    let turn = session["turn_id"].as_str().filter(|id| !id.is_empty());
    if thread.is_none() && !session["status"].as_str().is_some_and(codex::active) {
        return Err("执行未返回会话标识".into());
    }
    let mut commit_conn = store.connect()?;
    let tx = commit_conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let still_current: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM group_tasks WHERE id=?1 AND status='running' AND generation=?2)
             AND EXISTS(SELECT 1 FROM group_task_inputs WHERE task_id=?1 AND target_agent=?3 AND status='selected' AND generation=?2)",
            params![current.id, current.generation, current.current_agent],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    if !still_current {
        tx.commit().map_err(|e| e.to_string())?;
        return Ok(());
    }
    tx.execute("UPDATE group_task_members SET status='running',sequence_start=?3,thread_id=?4,turn_id=?5 WHERE task_id=?1 AND agent=?2 AND EXISTS(SELECT 1 FROM group_tasks WHERE id=?1 AND status='running' AND generation=?6)",params![current.id,current.current_agent,start,thread,turn,current.generation]).map_err(|e|e.to_string())?;
    tx.execute("UPDATE agent_attempts SET phase='running',native_run_id=?3 WHERE id IN (SELECT attempt_id FROM group_task_inputs WHERE task_id=?1 AND target_agent=?2 AND status='selected' AND generation=?4)",params![current.id,current.current_agent,thread.unwrap_or(""),current.generation]).map_err(|e|e.to_string())?;
    tx.execute("UPDATE group_task_inputs SET status='delivered' WHERE task_id=?1 AND target_agent=?2 AND status='selected' AND generation=?3",params![current.id,current.current_agent,current.generation]).map_err(|e|e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    crate::wiki::clear_pending_group_refs(
        &current.conversation_id,
        current.pending_source_message.as_deref(),
        &current.current_agent,
    );
    reset_member_watch(&current.id, &current.current_agent, start);
    Ok(())
}

fn finish_attempt(
    store: &Store,
    current: &Task,
    phase: &str,
    error: Option<&str>,
) -> Result<(), String> {
    store.connect()?.execute("UPDATE agent_attempts SET phase=?3,error=?4,finished_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id IN (SELECT attempt_id FROM group_task_inputs WHERE task_id=?1 AND target_agent=?2 AND message_id=?5) AND phase IN ('reserved','launching','running')",params![current.id,current.current_agent,phase,error,current.pending_source_message]).map_err(|e|e.to_string())?;
    Ok(())
}

pub(crate) mod dispatch;
mod mentions;
mod prompt;

use dispatch::*;
use mentions::*;
use prompt::*;
pub(crate) use prompt::git_output;

pub(crate) fn retry_member(
    store: &Store,
    group: &str,
    task_id: &str,
    recipient: &str,
) -> Result<(), String> {
    let current = latest(store, group)?.ok_or("本群没有协作任务")?;
    store.ensure_session_open(group)?;
    if current.id != task_id {
        return Err("此任务已不是本群最新任务，请刷新后操作。".into());
    }
    store.validate_group_target(group, recipient)?;
    if let Some(ref pid) = store.group(group)?.project_id {
        if crate::dev_workflow::is_project_busy(store, pid) {
            return Err(json!({
                "status": "blocked",
                "blocked": true,
                "project_id": pid,
                "reason": "当前项目已有正在执行的 Coder 任务，为保证同一工作区单写者约束，本次发送已被阻断。",
                "suggested_command": "agent_cancel"
            })
            .to_string());
        }
    }
    if matches!(
        current.status.as_str(),
        "cancelling" | "cancelled" | "completed"
    ) {
        return Err("任务已结束或正在停止，当前操作不可用。".into());
    }
    let member = current
        .members
        .iter()
        .find(|m| m.agent == recipient)
        .ok_or("目标成员不在当前协作任务中。")?;
    if !matches!(member.status.as_str(), "blocked" | "interrupted") {
        return Err("该成员当前未处于失败或中断状态，无需重试。".into());
    }
    let mut connection = store.connect()?;
    let tx = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let last_input: Option<(i64, String, String, String, String, Option<i64>)> = tx
        .query_row(
            "SELECT id, message_id, model, text, source_agent, resume_input_id
             FROM group_task_inputs
             WHERE task_id=?1 AND target_agent=?2
             ORDER BY id DESC LIMIT 1",
            params![current.id, recipient],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let fallback_model = if member.model.is_empty() {
        model_for(store, &current.id, recipient).unwrap_or_default()
    } else {
        member.model.clone()
    };
    let (retry_msg_id, model, text, source_agent, resume_input_id) = match last_input {
        Some((input_id, _msg_id, input_model, input_text, src_agent, resume_id)) => {
            let effective_model = if input_model.is_empty() {
                fallback_model
            } else {
                input_model
            };
            let effective_resume_id = if src_agent != "user" {
                Some(resume_id.unwrap_or(input_id))
            } else {
                resume_id
            };
            (
                format!("retry-{}", uuid::Uuid::new_v4()),
                effective_model,
                input_text,
                src_agent,
                effective_resume_id,
            )
        }
        None => (
            format!("retry-{}", uuid::Uuid::new_v4()),
            fallback_model,
            current.objective.clone(),
            "user".to_owned(),
            None,
        ),
    };
    if model.is_empty() {
        return Err("该 Agent 尚未选择模型，请先在群内向它发送消息。".into());
    }
    tx.execute(
        "INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,source_agent,status,generation,retry_count,resume_input_id)
         VALUES(?1,?2,?3,?4,?5,?6,'queued',(SELECT generation FROM group_tasks WHERE id=?1),0,?7)",
        params![
            current.id,
            retry_msg_id,
            recipient,
            model,
            text,
            source_agent,
            resume_input_id
        ],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "UPDATE group_task_members SET status='idle',error=NULL,thread_id=NULL,turn_id=NULL,pending_prompt='' WHERE task_id=?1 AND agent=?2",
        params![current.id, recipient],
    )
    .map_err(|e| e.to_string())?;
    tx.execute(
        "UPDATE group_tasks
         SET status=CASE WHEN status IN ('blocked','interrupted','idle','paused','awaiting_review') THEN 'running' ELSE status END,
             error=NULL,
             updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE id=?1",
        [&current.id],
    )
    .map_err(|e| e.to_string())?;
    note(
        &tx,
        group,
        &format!("已发起 {recipient} 单成员重试，其他成员已完成进度保留。"),
    )?;
    tx.commit().map_err(|e| e.to_string())?;
    clear_member_watch(&current.id, recipient);
    Ok(())
}

pub fn control(
    app: &tauri::AppHandle,
    store: &Store,
    group: &str,
    task_id: &str,
    action: &str,
) -> Result<Value, String> {
    if let Some(recipient) = action.strip_prefix("retry_") {
        retry_member(store, group, task_id, recipient)?;
        return Ok(Value::Null);
    }
    let current = latest(store, group)?.ok_or("本群没有协作任务")?;
    if action == "resume" || action.starts_with("review_") {
        store.ensure_session_open(group)?;
    }
    if current.id != task_id {
        return Err("此任务已不是本群最新任务，请刷新后操作。".into());
    }
    match action {
        review
            if review.starts_with("review_")
                && matches!(current.status.as_str(), "idle" | "awaiting_review") =>
        {
            let recipient = review.strip_prefix("review_").ok_or("复核目标无效")?;
            store.validate_group_target(group, recipient)?;
            let model = model_for(store, &current.id, recipient)?;
            if model.is_empty() {
                return Err("该 Agent 尚未选择模型，请先在群内向它发送消息。".into());
            }
            let mut connection = store.connect()?;
            let tx = connection.transaction().map_err(|e| e.to_string())?;
            let message = uuid::Uuid::new_v4().to_string();
            let other = review_counterparty_label(store, group, recipient);
            let request = format!("@{recipient} 请独立复核本任务最近的执行结果。先通过文件工具读取实际文件，对照用户目标、已有交接和工具记录，报告：读取过的文件路径；具体问题及位置、依据；已检查和未验证的内容；需要执行者继续处理的事项。本次指派给 {recipient} 的复核轮只读检查，不修改文件，不主动运行测试或调用其他模型，不提交或发布。不要将对方的结论当成验证结果，没有足够依据时明确说明。需要修正时列出交给 {other} 的具体问题，等待用户另行指派；本条只由你处理，不主动交接。" );
            tx.execute("INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,'user',?3,?4)", params![group,message,request,recipient]).map_err(|e|e.to_string())?;
            tx.execute("INSERT INTO group_task_inputs(task_id,message_id,target_agent,model,text,generation) VALUES(?1,?2,?3,?4,?5,(SELECT generation FROM group_tasks WHERE id=?1))",params![current.id,message,recipient,model,request]).map_err(|e|e.to_string())?;
            tx.execute("UPDATE group_tasks SET status='running',thread_id=NULL,turn_id=NULL,error='用户发起了实际文件复核。',updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id=?1",[&current.id]).map_err(|e|e.to_string())?;
            tx.commit().map_err(|e| e.to_string())?;
        }
        "pause" if current.status == "running" => change(
            store,
            &current,
            "paused",
            "已暂停后续执行，当前一轮可继续。新消息保存到队列；点击继续才会恢复派发。",
        )?,
        "resume" if current.status == "paused" => {
            change(store, &current, "running", "用户恢复了自动协作。")?;
        }
        "accept" if matches!(current.status.as_str(), "idle" | "awaiting_review") => {
            change(store, &current, "completed", "用户已验收本次协作任务。")?
        }
        "close" if matches!(current.status.as_str(), "idle" | "awaiting_review") => change(
            store,
            &current,
            "cancelled",
            "用户结束了本任务，未确认验收通过；记录与已写文件保留。",
        )?,
        "cancel" if matches!(current.status.as_str(), "running" | "paused" | "cancelling") => {
            change(
                store,
                &current,
                "cancelling",
                "正在停止，未执行的留言和 Agent 交接均已取消。",
            )?;
            if let Err(error) = stop_members_with(store, &current.id, &|member| {
                cancel_member(app, store, member)
            }) {
                change(store, &current, "interrupted", &error)?;
                return Err(error);
            }
            change(
                store,
                &current,
                "cancelled",
                "已停止群内执行；留言和聊天记录保留，已写文件不回滚。",
            )?;
        }
        _ => return Err("任务状态已变化，当前操作不可用。".into()),
    }
    Ok(Value::Null)
}

fn stop_members_with(
    store: &Store,
    id: &str,
    cancel: &impl Fn(&Task) -> Result<(), String>,
) -> Result<(), String> {
    let mut errors = Vec::new();
    for agent in member_ids(store, id)? {
        let member = member_task(store, id, &agent)?;
        clear_member_watch(id, &agent);
        if let Err(error) = cancel(&member) {
            member_status(store, &member, "blocked", Some(&error))?;
            errors.push(format!("{agent}：{error}"));
        } else {
            finish_attempt(store, &member, "cancelled", None)?;
            task_results::finish(store, &member, "cancelled")?;
            if matches!(member.status.as_str(), "starting" | "running") {
                member_status(store, &member, "cancelled", None)?;
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!("取消未全部确认：{}", errors.join("；")))
    }
}
