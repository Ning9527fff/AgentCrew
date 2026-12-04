use crate::{agents, chat_queue, collaboration::dispatch::parse_dispatch_blocks, providers, storage::Store};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::Manager;

const MAX_DELEGATION_HOPS: u32 = 20;
const MAX_RECEIPT_ATTEMPTS: u32 = 5;
const RECEIPT_RETRY_BACKOFF: Duration = Duration::from_secs(3);
/// Soft budget a read-only worker is asked to stay within.
const WORKER_TOOL_BUDGET: usize = 20;
/// Runaway guard for read-only workers: exceeding this many tool calls stops
/// the worker and returns its partial output to the lead. Write tasks have no
/// cap, since stopping them midway can leave files half-edited.
const MAX_WORKER_TOOL_CALLS: usize = 60;
/// Number of trailing worker replies kept when a worker is stopped.
const PARTIAL_REPLY_COUNT: i64 = 3;
const WORKER_BUDGET_STOP_MARKER: &str = "[budget-stop]";
/// Per-task cap on the worker reply inlined into the receipt.
const RECEIPT_TASK_CHAR_LIMIT: usize = 4_000;
/// Cap on all worker replies inlined into one receipt.
const RECEIPT_TOTAL_CHAR_LIMIT: usize = 16_000;

#[derive(Debug, Clone)]
struct ReceiptRetryState {
    attempts: u32,
    next_retry_at: Instant,
}

#[derive(Debug, Clone)]
struct InFlightReceipt {
    parent_cid: String,
    lead_agent: String,
    lead_model: String,
    task_ids: Vec<String>,
    seq_before: i64,
    max_hop: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum InFlightReceiptState {
    Pending,
    Confirmed,
    Cancelled,
    StartupFailed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ReceiptDeliveryOutcome {
    Dispatched,
    RetryScheduled,
    GaveUp,
}

#[derive(Debug, Clone)]
struct WatchEntry {
    conversation_id: String,
    lead_agent: String,
    lead_model: String,
    last_checked_sequence: i64,
    hop_count: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct DelegatedTask {
    pub id: String,
    pub parent_conversation_id: String,
    pub parent_message_id: Option<String>,
    pub lead_agent: String,
    pub lead_model: String,
    pub worker_agent: String,
    pub worker_model: String,
    pub worker_conversation_id: String,
    pub instruction: String,
    pub return_to_sender: bool,
    pub status: String,
    pub hop_count: u32,
    pub summary: Option<String>,
    pub error: Option<String>,
    pub created_at: String,
    pub finished_at: Option<String>,
    pub changed_files_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct DelegatedTaskMessage {
    pub id: String,
    pub role: String,
    pub text: String,
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DelegatedTaskDetail {
    pub task: DelegatedTask,
    pub messages: Vec<DelegatedTaskMessage>,
    pub turn_diffs: Value,
}

static WATCH_LIST: OnceLock<Mutex<HashMap<String, WatchEntry>>> = OnceLock::new();
static RECEIPT_RETRIES: OnceLock<Mutex<HashMap<String, ReceiptRetryState>>> = OnceLock::new();
static IN_FLIGHT_RECEIPTS: OnceLock<Mutex<HashMap<String, InFlightReceipt>>> = OnceLock::new();
static PENDING_CANCELS: OnceLock<Mutex<HashMap<String, (String, String)>>> = OnceLock::new();
static PROMPT_CONTEXT_SENT: OnceLock<Mutex<HashMap<(String, String), PromptContextMarker>>> =
    OnceLock::new();

/// Records which delegation instructions were already delivered into a
/// provider thread, so they are not re-sent with every user message.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PromptContextMarker {
    hash: u64,
    thread_id: Option<String>,
    compacted_sequence: i64,
}

fn prompt_context_sent() -> &'static Mutex<HashMap<(String, String), PromptContextMarker>> {
    PROMPT_CONTEXT_SENT.get_or_init(|| Mutex::new(HashMap::new()))
}

fn watches() -> &'static Mutex<HashMap<String, WatchEntry>> {
    WATCH_LIST.get_or_init(|| Mutex::new(HashMap::new()))
}

fn receipt_retries() -> &'static Mutex<HashMap<String, ReceiptRetryState>> {
    RECEIPT_RETRIES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn in_flight_receipts() -> &'static Mutex<HashMap<String, InFlightReceipt>> {
    IN_FLIGHT_RECEIPTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn pending_cancels() -> &'static Mutex<HashMap<String, (String, String)>> {
    PENDING_CANCELS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn record_cancel_outcome(
    pending: &mut HashMap<String, (String, String)>,
    task_id: &str,
    worker_agent: &str,
    worker_cid: &str,
    cancel_result: Result<(), String>,
    session_still_active: bool,
) -> bool {
    if cancel_result.is_ok() || !session_still_active {
        pending.remove(task_id);
        true
    } else {
        pending.insert(
            task_id.to_owned(),
            (worker_agent.to_owned(), worker_cid.to_owned()),
        );
        false
    }
}

fn try_cancel_worker(
    app: &tauri::AppHandle,
    store: &Store,
    task_id: &str,
    worker_agent: &str,
    worker_cid: &str,
) {
    let cancel_result = agents::provider(store, worker_agent)
        .and_then(|kind| providers::resolve(&kind))
        .and_then(|adapter| adapter.cancel(app, store, worker_cid).map(|_| ()));
    let session_still_active = if cancel_result.is_ok() {
        false
    } else {
        chat_queue::session_status(app, store, worker_agent, worker_cid)
            .ok()
            .flatten()
            .as_deref()
            .map_or(true, crate::codex::active)
    };
    if let Ok(mut guard) = pending_cancels().lock() {
        record_cancel_outcome(
            &mut guard,
            task_id,
            worker_agent,
            worker_cid,
            cancel_result,
            session_still_active,
        );
    }
}

fn evaluate_inflight_receipt(
    status: Option<&str>,
    error: Option<&str>,
    has_new_output: bool,
) -> InFlightReceiptState {
    if has_new_output {
        return InFlightReceiptState::Confirmed;
    }
    match status {
        Some("starting") => InFlightReceiptState::Pending,
        Some("running" | "waiting_approval" | "completed" | "idle") => {
            InFlightReceiptState::Confirmed
        }
        Some("cancelled") => InFlightReceiptState::Cancelled,
        Some("failed" | "interrupted") => InFlightReceiptState::StartupFailed(
            error
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("主 Agent 后台启动失败")
                .to_owned(),
        ),
        _ => InFlightReceiptState::StartupFailed("主 Agent 会话状态不可用".to_owned()),
    }
}

fn has_new_lead_output(
    connection: &rusqlite::Connection,
    parent_cid: &str,
    lead_agent: &str,
    seq_before: i64,
) -> bool {
    connection
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM codex_messages
                WHERE conversation_id=?1 AND agent=?2 AND role IN ('assistant','tool','thinking') AND sequence>?3
            )",
            params![parent_cid, lead_agent, seq_before],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false)
}

fn claim_queued_task(connection: &rusqlite::Connection, task_id: &str) -> Result<bool, String> {
    let changed = connection
        .execute(
            "UPDATE delegated_tasks SET status='running' WHERE id=?1 AND status='queued'",
            [task_id],
        )
        .map_err(|e| e.to_string())?;
    Ok(changed == 1)
}

fn mark_task_failed_if_status(
    connection: &rusqlite::Connection,
    task_id: &str,
    expected_status: &str,
    error: &str,
) -> Result<bool, String> {
    let changed = connection
        .execute(
            "UPDATE delegated_tasks
             SET status='failed',
                 error=?2,
                 finished_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id=?1 AND status=?3",
            params![task_id, error, expected_status],
        )
        .map_err(|e| e.to_string())?;
    Ok(changed == 1)
}

fn is_task_cancelled(connection: &rusqlite::Connection, task_id: &str) -> bool {
    connection
        .query_row(
            "SELECT status='cancelled' FROM delegated_tasks WHERE id=?1",
            [task_id],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false)
}

fn mark_receipts_dispatched(connection: &rusqlite::Connection, task_ids: &[String]) {
    for tid in task_ids {
        let _ = connection.execute(
            "UPDATE delegated_tasks SET receipt_dispatched=1 WHERE id=?1",
            [tid],
        );
    }
}

fn receipt_in_backoff(
    retries: &HashMap<String, ReceiptRetryState>,
    batch_key: &str,
    now: Instant,
) -> bool {
    retries
        .get(batch_key)
        .is_some_and(|state| now < state.next_retry_at)
}

fn finalize_receipt_attempt(
    connection: &rusqlite::Connection,
    retries: &mut HashMap<String, ReceiptRetryState>,
    batch_key: &str,
    parent_cid: &str,
    lead_agent: &str,
    task_ids: &[String],
    now: Instant,
    send_result: Result<(), String>,
) -> ReceiptDeliveryOutcome {
    match send_result {
        Ok(()) => {
            mark_receipts_dispatched(connection, task_ids);
            retries.remove(batch_key);
            ReceiptDeliveryOutcome::Dispatched
        }
        Err(err) => {
            let attempts = retries.get(batch_key).map_or(1, |s| s.attempts + 1);
            if attempts < MAX_RECEIPT_ATTEMPTS {
                retries.insert(
                    batch_key.to_owned(),
                    ReceiptRetryState {
                        attempts,
                        next_retry_at: now + RECEIPT_RETRY_BACKOFF,
                    },
                );
                ReceiptDeliveryOutcome::RetryScheduled
            } else {
                mark_receipts_dispatched(connection, task_ids);
                retries.remove(batch_key);
                let _ = connection.execute(
                    "INSERT INTO codex_messages(conversation_id, item_id, role, text) VALUES(?1, ?2, 'system', ?3)",
                    params![
                        parent_cid,
                        format!("delegation-receipt-error-{}", uuid::Uuid::new_v4()),
                        format!("委派子任务已完成，但结果回传给 {lead_agent} 多次失败：{err}")
                    ],
                );
                ReceiptDeliveryOutcome::GaveUp
            }
        }
    }
}

fn should_skip_cancelled_batch(statuses: &[&str]) -> bool {
    statuses.iter().any(|s| *s == "cancelled")
}

pub fn recover(store: &Store) -> Result<(), String> {
    store
        .connect()?
        .execute(
            "UPDATE delegated_tasks
             SET status='interrupted_unknown',
                 error=COALESCE(error,'应用重启，委派子任务中断。'),
                 finished_at=COALESCE(finished_at,strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             WHERE status IN ('queued','launching','running')",
            [],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn has_active(store: &Store, parent_conversation_id: &str) -> Result<bool, String> {
    store
        .connect()?
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM delegated_tasks WHERE parent_conversation_id=?1 AND status IN ('queued','launching','running'))",
            [parent_conversation_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())
}

fn worker_turn_diffs(connection: &rusqlite::Connection, worker_cid: &str) -> Vec<Value> {
    let Ok(mut stmt) = connection.prepare(
        "SELECT item_id, text FROM codex_messages WHERE conversation_id=?1 AND role='turn_diff' ORDER BY sequence ASC",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([worker_cid], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    }) else {
        return Vec::new();
    };
    let mut diffs = Vec::new();
    for (id, text) in rows.flatten() {
        if let Ok(mut parsed) = serde_json::from_str::<Value>(&text) {
            parsed["turn_id"] = json!(id);
            diffs.push(parsed);
        }
    }
    diffs
}

pub fn list_for_conversation(
    store: &Store,
    parent_conversation_id: &str,
) -> Result<Vec<DelegatedTask>, String> {
    let connection = store.connect()?;
    let mut stmt = connection
        .prepare(
            "SELECT id, parent_conversation_id, parent_message_id, lead_agent, lead_model,
                    worker_agent, worker_model, worker_conversation_id, instruction,
                    return_to_sender, status, hop_count, summary, error, created_at, finished_at
             FROM delegated_tasks
             WHERE parent_conversation_id=?1
             ORDER BY created_at ASC, rowid ASC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([parent_conversation_id], |r| {
            let worker_cid: String = r.get(7)?;
            Ok(DelegatedTask {
                id: r.get(0)?,
                parent_conversation_id: r.get(1)?,
                parent_message_id: r.get(2)?,
                lead_agent: r.get(3)?,
                lead_model: r.get(4)?,
                worker_agent: r.get(5)?,
                worker_model: r.get(6)?,
                worker_conversation_id: worker_cid,
                instruction: r.get(8)?,
                return_to_sender: r.get::<_, i64>(9)? != 0,
                status: r.get(10)?,
                hop_count: r.get::<_, u32>(11)?,
                summary: r.get(12)?,
                error: r.get(13)?,
                created_at: r.get(14)?,
                finished_at: r.get(15)?,
                changed_files_count: 0,
            })
        })
        .map_err(|e| e.to_string())?;
    let mut list = rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    for item in &mut list {
        let diffs = worker_turn_diffs(&connection, &item.worker_conversation_id);
        item.changed_files_count = diffs
            .iter()
            .filter_map(|d| d.get("files").and_then(Value::as_array))
            .map(|arr| arr.len())
            .sum();
    }
    Ok(list)
}

pub fn task_detail(store: &Store, task_id: &str) -> Result<DelegatedTaskDetail, String> {
    let connection = store.connect()?;
    let mut task = connection
        .query_row(
            "SELECT id, parent_conversation_id, parent_message_id, lead_agent, lead_model,
                    worker_agent, worker_model, worker_conversation_id, instruction,
                    return_to_sender, status, hop_count, summary, error, created_at, finished_at
             FROM delegated_tasks
             WHERE id=?1",
            [task_id],
            |r| {
                Ok(DelegatedTask {
                    id: r.get(0)?,
                    parent_conversation_id: r.get(1)?,
                    parent_message_id: r.get(2)?,
                    lead_agent: r.get(3)?,
                    lead_model: r.get(4)?,
                    worker_agent: r.get(5)?,
                    worker_model: r.get(6)?,
                    worker_conversation_id: r.get(7)?,
                    instruction: r.get(8)?,
                    return_to_sender: r.get::<_, i64>(9)? != 0,
                    status: r.get(10)?,
                    hop_count: r.get::<_, u32>(11)?,
                    summary: r.get(12)?,
                    error: r.get(13)?,
                    created_at: r.get(14)?,
                    finished_at: r.get(15)?,
                    changed_files_count: 0,
                })
            },
        )
        .map_err(|_| "未找到指定的委派子任务。".to_string())?;

    let mut stmt = connection
        .prepare(
            "SELECT item_id, role, text, created_at
             FROM codex_messages
             WHERE conversation_id=?1 AND role IN ('assistant','tool','thinking')
             ORDER BY sequence ASC",
        )
        .map_err(|e| e.to_string())?;
    let messages = stmt
        .query_map([&task.worker_conversation_id], |r| {
            Ok(DelegatedTaskMessage {
                id: r.get(0)?,
                role: r.get(1)?,
                text: r.get(2)?,
                created_at: r.get(3)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let turns = worker_turn_diffs(&connection, &task.worker_conversation_id);
    task.changed_files_count = turns
        .iter()
        .filter_map(|d| d.get("files").and_then(Value::as_array))
        .map(|arr| arr.len())
        .sum();

    Ok(DelegatedTaskDetail {
        task,
        messages,
        turn_diffs: json!(turns),
    })
}

pub fn active_worker_approvals(
    app: &tauri::AppHandle,
    store: &Store,
    parent_conversation_id: &str,
) -> Result<Vec<Value>, String> {
    let connection = store.connect()?;
    let mut stmt = connection
        .prepare(
            "SELECT id, worker_agent, worker_conversation_id
             FROM delegated_tasks
             WHERE parent_conversation_id=?1 AND status IN ('launching','running')",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([parent_conversation_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    let mut approvals = Vec::new();
    for (task_id, worker_agent, worker_cid) in rows {
        let Ok(kind) = agents::provider(store, &worker_agent) else {
            continue;
        };
        let Ok(adapter) = providers::resolve(&kind) else {
            continue;
        };
        if !adapter.supports_approval() {
            continue;
        }
        if let Ok(items) = adapter.approvals(app, store, &worker_cid) {
            for mut item in items {
                item["agent_id"] = json!(worker_agent);
                item["delegated_task_id"] = json!(task_id);
                item["is_delegated"] = json!(true);
                approvals.push(item);
            }
        }
    }
    Ok(approvals)
}

pub fn cancel_all(
    app: &tauri::AppHandle,
    store: &Store,
    parent_conversation_id: &str,
) -> Result<(), String> {
    {
        if let Ok(mut guard) = watches().lock() {
            guard.remove(parent_conversation_id);
        }
        let prefix = format!("{parent_conversation_id}:");
        if let Ok(mut guard) = receipt_retries().lock() {
            guard.retain(|k, _| !k.starts_with(&prefix));
        }
        if let Ok(mut guard) = in_flight_receipts().lock() {
            guard.retain(|k, _| !k.starts_with(&prefix));
        }
    }
    let connection = store.connect()?;
    let mut stmt = connection
        .prepare(
            "SELECT id, worker_agent, worker_conversation_id
             FROM delegated_tasks
             WHERE parent_conversation_id=?1 AND status IN ('queued','launching','running')",
        )
        .map_err(|e| e.to_string())?;
    let active = stmt
        .query_map([parent_conversation_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    drop(stmt);

    for (task_id, worker_agent, worker_cid) in active {
        let _ = connection.execute(
            "UPDATE delegated_tasks
             SET status='cancelled',
                 error=COALESCE(error,'用户停止任务，已取消委派。'),
                 finished_at=COALESCE(finished_at,strftime('%Y-%m-%dT%H:%M:%fZ','now'))
             WHERE id=?1 AND status IN ('queued','launching','running')",
            [&task_id],
        );
        try_cancel_worker(app, store, &task_id, &worker_agent, &worker_cid);
    }
    crate::events::emit_conversation_sync(parent_conversation_id);
    Ok(())
}

fn build_prompt_context(store: &Store, lead_agent: &str) -> Result<Option<String>, String> {
    let available: Vec<agents::Agent> = agents::list(store)?
        .into_iter()
        .filter(|a| {
            a.id != lead_agent
                && a.enabled
                && a.registration_state == "active"
                && a.availability != "unavailable"
        })
        .collect();
    if available.is_empty() {
        return Ok(None);
    }
    let roster = available
        .iter()
        .map(|a| format!("{} (@{})", a.display_name, a.id))
        .collect::<Vec<_>>()
        .join("、");
    Ok(Some(format!(
        "【按需委派】可协作成员：{roster}。\n\
         用户要求让其他成员协助，或某个独立子任务更适合交给对方时，在回复末尾输出：\n\
         ```agentcrew-dispatch\n\
         {{\"to\":\"成员id\",\"instruction\":\"自包含的任务指令\",\"mode\":\"read_only\",\"return_to_sender\":true}}\n\
         ```\n\
         - mode 必填：分析、评审、只读复核用 read_only；需要改文件用 write。\n\
         - 对方看不到本会话。instruction 要写明目标、要查的文件或表、范围、要回答的问题和期望的返回格式。\n\
         - 结果会自动回传给你，不用催问。对方发现的小问题你自己改，不必再派。\n\
         - 能自己完成且用户没要求委派时，直接回答，不输出派发块。"
    )))
}

fn text_hash(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn runtime_thread_id(store: &Store, agent: &str, conversation_id: &str) -> Option<String> {
    let kind = agents::provider(store, agent).ok()?;
    let table = agents::session_table(&kind).ok()?;
    let runtime = agents::binding(store, agent, conversation_id).ok()?;
    let connection = store.connect().ok()?;
    connection
        .query_row(
            &format!("SELECT thread_id FROM {table} WHERE conversation_id=?1"),
            [&runtime],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .ok()
        .flatten()
        .flatten()
        .filter(|t| is_real_thread_id(t))
}

/// Claude/Gemini store a `pending:{turn}` placeholder until the CLI reports
/// its session id; treat that as "no thread yet".
fn is_real_thread_id(thread_id: &str) -> bool {
    let t = thread_id.trim();
    !t.is_empty() && !t.starts_with("pending:")
}

/// Normalizes a dispatch `mode` to `read_only`, `write`, or `` (unspecified).
fn normalize_mode(mode: Option<&str>) -> &'static str {
    match mode.map(|m| m.trim().to_ascii_lowercase()).as_deref() {
        Some("read_only" | "readonly" | "read-only") => "read_only",
        Some("write") => "write",
        _ => "",
    }
}

fn last_compacted_sequence(store: &Store, conversation_id: &str, agent: &str) -> i64 {
    store
        .connect()
        .ok()
        .and_then(|c| {
            c.query_row(
                "SELECT last_compacted_sequence FROM context_governance_state WHERE conversation_id=?1 AND agent_id=?2",
                params![conversation_id, agent],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .ok()
            .flatten()
        })
        .unwrap_or(0)
}

/// Whether instructions must be (re)sent, given what was last delivered.
/// A marker recorded before the provider assigned a thread id adopts the first
/// thread id seen afterwards.
fn prompt_context_needed(
    marker: Option<&mut PromptContextMarker>,
    hash: u64,
    thread_id: Option<&str>,
    compacted_sequence: i64,
) -> bool {
    let Some(marker) = marker else {
        return true;
    };
    if marker.hash != hash || marker.compacted_sequence != compacted_sequence {
        return true;
    }
    match (marker.thread_id.as_deref(), thread_id) {
        (_, None) => true,
        (None, Some(current)) => {
            marker.thread_id = Some(current.to_owned());
            false
        }
        (Some(sent), Some(current)) => sent != current,
    }
}

/// Delegation instructions for the lead agent. Thread-based providers keep
/// every user message in their history, so the instructions are only sent
/// when the thread is new, was rotated/compacted, or the roster changed.
/// The `api` provider rebuilds history from storage and carries this in the
/// system prompt, so it always gets the instructions.
pub fn prompt_context(
    store: &Store,
    conversation_id: &str,
    lead_agent: &str,
) -> Result<Option<String>, String> {
    let Some(text) = build_prompt_context(store, lead_agent)? else {
        return Ok(None);
    };
    if agents::provider(store, lead_agent).ok().as_deref() == Some("api") {
        return Ok(Some(text));
    }
    let hash = text_hash(&text);
    let thread_id = runtime_thread_id(store, lead_agent, conversation_id);
    let compacted = last_compacted_sequence(store, conversation_id, lead_agent);
    let key = (conversation_id.to_owned(), lead_agent.to_owned());
    let needed = match prompt_context_sent().lock() {
        Ok(mut guard) => prompt_context_needed(guard.get_mut(&key), hash, thread_id.as_deref(), compacted),
        Err(_) => true,
    };
    Ok(needed.then_some(text))
}

/// Call after a send that carried `prompt_context` output succeeded.
pub fn note_prompt_context_sent(store: &Store, conversation_id: &str, lead_agent: &str, text: &str) {
    let marker = PromptContextMarker {
        hash: text_hash(text),
        thread_id: runtime_thread_id(store, lead_agent, conversation_id),
        compacted_sequence: last_compacted_sequence(store, conversation_id, lead_agent),
    };
    if let Ok(mut guard) = prompt_context_sent().lock() {
        guard.insert((conversation_id.to_owned(), lead_agent.to_owned()), marker);
    }
}

pub fn watch(store: &Store, conversation_id: &str, lead_agent: &str, lead_model: &str) {
    let seq: i64 = store
        .connect()
        .ok()
        .and_then(|c| {
            c.query_row(
                "SELECT COALESCE(MAX(sequence),0) FROM codex_messages WHERE conversation_id=?1",
                [conversation_id],
                |r| r.get(0),
            )
            .ok()
        })
        .unwrap_or(0);
    if let Ok(mut guard) = watches().lock() {
        guard.insert(
            conversation_id.to_owned(),
            WatchEntry {
                conversation_id: conversation_id.to_owned(),
                lead_agent: lead_agent.to_owned(),
                lead_model: lead_model.to_owned(),
                last_checked_sequence: seq,
                hop_count: 0,
            },
        );
    }
}

fn watch_next_hop(
    conversation_id: &str,
    lead_agent: &str,
    lead_model: &str,
    last_checked_sequence: i64,
    hop_count: u32,
) {
    if let Ok(mut guard) = watches().lock() {
        guard.insert(
            conversation_id.to_owned(),
            WatchEntry {
                conversation_id: conversation_id.to_owned(),
                lead_agent: lead_agent.to_owned(),
                lead_model: lead_model.to_owned(),
                last_checked_sequence,
                hop_count,
            },
        );
    }
}

fn resolve_target_agent(store: &Store, lead_agent: &str, raw_to: &str) -> Option<String> {
    let trimmed = raw_to.trim().trim_start_matches('@');
    if trimmed.is_empty() {
        return None;
    }
    let list = agents::list(store).ok()?;
    list.into_iter()
        .find(|a| {
            a.id != lead_agent
                && a.enabled
                && a.registration_state == "active"
                && (a.id.eq_ignore_ascii_case(trimmed)
                    || a.display_name.eq_ignore_ascii_case(trimmed))
        })
        .map(|a| a.id)
}

fn resolve_worker_model(
    app: &tauri::AppHandle,
    store: &Store,
    worker_agent: &str,
    lead_model: &str,
) -> Result<String, String> {
    if let Ok(Some(def)) = crate::model_defaults::resolve_for(store, "private", worker_agent) {
        if !def.model.trim().is_empty() {
            return Ok(def.model);
        }
    }
    let kind = agents::provider(store, worker_agent)?;
    if let Ok(table) = agents::session_table(&kind) {
        if let Ok(Some(recent)) = store.connect()?.query_row(
            &format!("SELECT model FROM {table} WHERE model!='' ORDER BY updated_at DESC LIMIT 1"),
            [],
            |r| r.get::<_, String>(0),
        ).optional() {
            if !recent.trim().is_empty() {
                return Ok(recent);
            }
        }
    }
    if let Ok(adapter) = providers::resolve(&kind) {
        if let Ok(probe) = adapter.probe(app, store) {
            if let Some(models) = probe.get("models").and_then(Value::as_array) {
                if let Some(def) = models.iter().find(|m| m.get("isDefault").and_then(Value::as_bool) == Some(true)) {
                    if let Some(name) = def.get("model").and_then(Value::as_str) {
                        return Ok(name.to_owned());
                    }
                }
                if let Some(first) = models.first().and_then(|m| m.get("model")).and_then(Value::as_str) {
                    return Ok(first.to_owned());
                }
            }
        }
    }
    if !lead_model.trim().is_empty() && worker_agent == "codex" {
        return Ok(lead_model.to_owned());
    }
    Err(format!("{worker_agent} 尚未配置可用模型，无法委派。"))
}

fn ensure_worker_conversation(
    store: &Store,
    parent_conversation_id: &str,
    worker_agent: &str,
    worker_conversation_id: &str,
) -> Result<(), String> {
    let root = store.conversation_root(parent_conversation_id)?;
    let connection = store.connect()?;
    let project_id: Option<String> = connection
        .query_row(
            "SELECT project_id FROM conversations WHERE id=?1",
            [parent_conversation_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .flatten();
    connection
        .execute(
            "INSERT OR IGNORE INTO conversations(id, project_id, workspace_path) VALUES(?1, ?2, ?3)",
            params![worker_conversation_id, project_id, root],
        )
        .map_err(|e| e.to_string())?;
    connection
        .execute(
            "INSERT OR IGNORE INTO agent_sessions(agent_id, conversation_id, runtime_conversation_id) VALUES(?1, ?2, ?2)",
            params![worker_agent, worker_conversation_id],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn worker_tool_count(connection: &rusqlite::Connection, worker_conversation_id: &str) -> usize {
    connection
        .query_row(
            // DeepSeek stores a call row (`deepseek:call:{id}`) and a separate
            // result row per tool call; count only the call rows for it.
            "SELECT COUNT(*) FROM codex_messages
             WHERE conversation_id=?1 AND role='tool'
               AND NOT (COALESCE(agent,'')='deepseek' AND item_id NOT LIKE '%call:%')",
            [worker_conversation_id],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n.max(0) as usize)
        .unwrap_or(0)
}

/// The last few worker replies (oldest first), so a trailing transition line
/// such as "next I'll check table X" doesn't hide the findings before it.
fn worker_partial_reply(connection: &rusqlite::Connection, worker_conversation_id: &str) -> Option<String> {
    let mut stmt = connection
        .prepare(
            "SELECT text FROM codex_messages
             WHERE conversation_id=?1 AND role='assistant' AND TRIM(COALESCE(text,''))!=''
             ORDER BY sequence DESC LIMIT ?2",
        )
        .ok()?;
    let mut texts = stmt
        .query_map(params![worker_conversation_id, PARTIAL_REPLY_COUNT], |r| r.get::<_, String>(0))
        .ok()?
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    if texts.is_empty() {
        return None;
    }
    texts.reverse();
    Some(texts.join("\n\n"))
}

fn one_line(text: &str, max_chars: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max_chars {
        format!("{}…", flat.chars().take(max_chars).collect::<String>())
    } else {
        flat
    }
}

fn build_worker_prompt(lead_agent: &str, instruction: &str, mode: &str) -> String {
    let mode_rule = if mode == "read_only" {
        format!(
            "- 本次是只读任务，不要修改任何文件。\n\
             - 先想清楚再动手，尽量把多个查询合并到一条命令或一个脚本里；工具调用尽量不超过 {WORKER_TOOL_BUDGET} 次，超过 {MAX_WORKER_TOOL_CALLS} 次会被系统停止。\n"
        )
    } else {
        "- 先想清楚再动手，尽量把多个查询合并到一条命令或一个脚本里，避免重复查看同样的内容。\n".to_owned()
    };
    format!(
        "来自主负责人 {lead_agent} 的委派子任务。你看不到主会话，只按下面的指令做。\n\
         要求：\n\
         - 自己完成，不要再委派给其他 Agent。\n\
         {mode_rule}\
         - 命令只打印汇总和少量样本行，不要输出大段原始数据。\n\
         - 最后只返回结论、关键依据（文件路径和行号，或关键数据）、不确定点，控制在 1500 字以内；有代码修改时列出改动的文件。\n\
         完成后系统会自动回传给 {lead_agent}。\n\n\
         指令：\n{instruction}"
    )
}

/// Builds the receipt for the lead agent: final replies only (no tool
/// transcripts, no echoed instruction), capped per task and in total.
fn build_receipt(items: &[(String, String, String, Option<String>, Option<String>, usize)]) -> String {
    let mut remaining = RECEIPT_TOTAL_CHAR_LIMIT;
    let mut blocks = Vec::new();
    for (worker_agent, instruction, status, summary, error, tool_calls) in items {
        let body = if status == "completed" {
            summary
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("（无正文输出）")
                .to_owned()
        } else {
            format!("执行未完成（{status}）：{}", error.as_deref().unwrap_or("未知错误"))
        };
        let limit = RECEIPT_TASK_CHAR_LIMIT.min(remaining);
        let total_chars = body.chars().count();
        let shown = if total_chars > limit {
            let cut: String = body.chars().take(limit).collect();
            format!("{cut}\n…（已截断，共 {total_chars} 字，完整内容见子会话）")
        } else {
            body
        };
        remaining = remaining.saturating_sub(total_chars.min(limit));
        blocks.push(format!(
            "### {worker_agent} · {status} · 工具调用 {tool_calls} 次\n任务：{}\n\n{shown}",
            one_line(instruction, 80)
        ));
    }
    format!(
        "【委派子任务回执】以下是子任务的最终回复（工具过程见各自子会话）。只读结论可直接采用，有明显疑点再自己核实；改文件的任务抽查关键改动即可。整理后向用户给出结论，需要继续时可再次委派。\n\n{}",
        blocks.join("\n\n---\n\n")
    )
}

fn is_globally_paused(store: &Store) -> bool {
    store
        .connect()
        .ok()
        .and_then(|c| {
            c.query_row("SELECT paused FROM app_controls WHERE id=1", [], |r| {
                r.get::<_, bool>(0)
            })
            .ok()
        })
        .unwrap_or(false)
}

pub fn tick(app: &tauri::AppHandle) {
    let store = app.state::<Store>();

    // Step 0: retry any worker cancellations that failed during startup.
    let cancels: Vec<(String, String, String)> = pending_cancels()
        .lock()
        .map(|g| {
            g.iter()
                .map(|(tid, (agent, cid))| (tid.clone(), agent.clone(), cid.clone()))
                .collect()
        })
        .unwrap_or_default();
    for (task_id, worker_agent, worker_cid) in cancels {
        try_cancel_worker(app, &store, &task_id, &worker_agent, &worker_cid);
    }

    // Step 0.5: confirm or retry in-flight async receipts once provider startup settles.
    let inflight: Vec<(String, InFlightReceipt)> = in_flight_receipts()
        .lock()
        .map(|g| g.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    for (batch_key, entry) in inflight {
        let session_snapshot = agents::provider(&store, &entry.lead_agent)
            .and_then(|kind| providers::resolve(&kind))
            .and_then(|adapter| adapter.session(app, &store, &entry.parent_cid))
            .ok();
        let status = session_snapshot
            .as_ref()
            .and_then(|s| s["status"].as_str());
        let error = session_snapshot
            .as_ref()
            .and_then(|s| s["error"].as_str());
        let Ok(c) = store.connect() else {
            continue;
        };
        let has_output =
            has_new_lead_output(&c, &entry.parent_cid, &entry.lead_agent, entry.seq_before);
        match evaluate_inflight_receipt(status, error, has_output) {
            InFlightReceiptState::Pending => {}
            InFlightReceiptState::Confirmed => {
                if let Ok(mut guard) = in_flight_receipts().lock() {
                    guard.remove(&batch_key);
                }
                if let Ok(mut guard) = receipt_retries().lock() {
                    finalize_receipt_attempt(
                        &c,
                        &mut guard,
                        &batch_key,
                        &entry.parent_cid,
                        &entry.lead_agent,
                        &entry.task_ids,
                        Instant::now(),
                        Ok(()),
                    );
                } else {
                    mark_receipts_dispatched(&c, &entry.task_ids);
                }
                watch_next_hop(
                    &entry.parent_cid,
                    &entry.lead_agent,
                    &entry.lead_model,
                    entry.seq_before,
                    entry.max_hop,
                );
                crate::events::emit_conversation_sync(&entry.parent_cid);
            }
            InFlightReceiptState::Cancelled => {
                if let Ok(mut guard) = in_flight_receipts().lock() {
                    guard.remove(&batch_key);
                }
                mark_receipts_dispatched(&c, &entry.task_ids);
                if let Ok(mut guard) = receipt_retries().lock() {
                    guard.remove(&batch_key);
                }
                crate::events::emit_conversation_sync(&entry.parent_cid);
            }
            InFlightReceiptState::StartupFailed(err) => {
                if let Ok(mut guard) = in_flight_receipts().lock() {
                    guard.remove(&batch_key);
                }
                let outcome = match receipt_retries().lock() {
                    Ok(mut guard) => finalize_receipt_attempt(
                        &c,
                        &mut guard,
                        &batch_key,
                        &entry.parent_cid,
                        &entry.lead_agent,
                        &entry.task_ids,
                        Instant::now(),
                        Err(err),
                    ),
                    Err(_) => ReceiptDeliveryOutcome::RetryScheduled,
                };
                if outcome == ReceiptDeliveryOutcome::GaveUp {
                    crate::events::emit_conversation_sync(&entry.parent_cid);
                }
            }
        }
    }

    let paused = is_globally_paused(&store);

    // Step A: check watched single-chat conversations for completed lead turns containing dispatch blocks.
    let entries: Vec<WatchEntry> = if paused {
        Vec::new()
    } else {
        watches()
            .lock()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default()
    };

    for entry in entries {
        let Ok(status) = chat_queue::session_status(app, &store, &entry.lead_agent, &entry.conversation_id) else {
            continue;
        };
        if status.as_deref().is_some_and(crate::codex::active) {
            continue;
        }
        if let Ok(mut guard) = watches().lock() {
            guard.remove(&entry.conversation_id);
        }
        if matches!(
            status.as_deref(),
            Some("cancelled" | "interrupted" | "failed")
        ) {
            continue;
        }

        let Ok(connection) = store.connect() else {
            continue;
        };
        let response: Option<(String, String, i64)> = connection
            .query_row(
                "SELECT item_id, text, sequence
                 FROM codex_messages
                 WHERE conversation_id=?1 AND agent=?2 AND role='assistant' AND sequence>?3
                 ORDER BY sequence DESC LIMIT 1",
                params![entry.conversation_id, entry.lead_agent, entry.last_checked_sequence],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .ok()
            .flatten();
        let Some((msg_id, text, _seq)) = response else {
            continue;
        };
        let raw_blocks = parse_dispatch_blocks(&text);
        if raw_blocks.is_empty() {
            continue;
        }
        let valid: Vec<_> = raw_blocks
            .into_iter()
            .filter_map(|req| {
                resolve_target_agent(&store, &entry.lead_agent, &req.to).map(|target| (target, req))
            })
            .collect();
        if valid.is_empty() {
            continue;
        }
        if entry.hop_count >= MAX_DELEGATION_HOPS {
            let _ = connection.execute(
                "INSERT INTO codex_messages(conversation_id, item_id, role, text) VALUES(?1, ?2, 'system', ?3)",
                params![
                    entry.conversation_id,
                    format!("delegation-limit-{}", uuid::Uuid::new_v4()),
                    format!("按需委派已达 {MAX_DELEGATION_HOPS} 轮上限，已停止自动委派。")
                ],
            );
            crate::events::emit_conversation_sync(&entry.conversation_id);
            continue;
        }

        for (worker_agent, req) in valid {
            let task_id = format!("del-{}", uuid::Uuid::new_v4());
            let worker_cid = format!("delegate-{}", uuid::Uuid::new_v4());
            let worker_model = resolve_worker_model(app, &store, &worker_agent, &entry.lead_model)
                .unwrap_or_default();
            let _ = connection.execute(
                "INSERT INTO delegated_tasks(
                    id, parent_conversation_id, parent_message_id, lead_agent, lead_model,
                    worker_agent, worker_model, worker_conversation_id, instruction,
                    return_to_sender, status, hop_count, mode
                 ) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'queued',?11,?12)",
                params![
                    task_id,
                    entry.conversation_id,
                    msg_id,
                    entry.lead_agent,
                    entry.lead_model,
                    worker_agent,
                    worker_model,
                    worker_cid,
                    req.instruction,
                    if req.return_to_sender { 1 } else { 0 },
                    entry.hop_count + 1,
                    normalize_mode(req.mode.as_deref()),
                ],
            );
        }
        crate::events::emit_conversation_sync(&entry.conversation_id);
    }

    // Step B: launch queued delegated tasks (skipped while globally paused).
    let queued: Vec<(String, String, String, String, String, String, String, String)> = if paused {
        Vec::new()
    } else {
        store
            .connect()
            .ok()
            .and_then(|c| {
                let mut stmt = c
                    .prepare(
                        "SELECT id, parent_conversation_id, lead_agent, worker_agent, worker_model, worker_conversation_id, instruction, mode
                         FROM delegated_tasks WHERE status='queued' ORDER BY created_at ASC",
                    )
                    .ok()?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                        ))
                    })
                    .ok()?;
                rows.collect::<Result<Vec<_>, _>>().ok()
            })
            .unwrap_or_default()
    };

    for (task_id, parent_cid, lead_agent, worker_agent, worker_model, worker_cid, instruction, mode) in queued {
        if worker_model.trim().is_empty() {
            if let Ok(c) = store.connect() {
                let _ = mark_task_failed_if_status(&c, &task_id, "queued", "未找到可用的模型配置");
            }
            crate::events::emit_conversation_sync(&parent_cid);
            continue;
        }
        let kind = match agents::ensure_enabled(&store, &worker_agent) {
            Ok(k) => k,
            Err(err) => {
                if let Ok(c) = store.connect() {
                    let _ = mark_task_failed_if_status(&c, &task_id, "queued", &err);
                }
                crate::events::emit_conversation_sync(&parent_cid);
                continue;
            }
        };
        let gate = app.state::<crate::deepseek::ExecutionGate>();
        let _guard = if kind == "deepseek" {
            let Ok(g) = gate.0.try_lock() else {
                continue;
            };
            Some(g)
        } else {
            None
        };
        if let Err(err) = ensure_worker_conversation(&store, &parent_cid, &worker_agent, &worker_cid) {
            if let Ok(c) = store.connect() {
                let _ = mark_task_failed_if_status(&c, &task_id, "queued", &err);
            }
            crate::events::emit_conversation_sync(&parent_cid);
            continue;
        }
        let claimed = store
            .connect()
            .and_then(|c| claim_queued_task(&c, &task_id))
            .unwrap_or(false);
        if !claimed {
            continue;
        }
        let worker_prompt = build_worker_prompt(&lead_agent, &instruction, &mode);
        let send_res = providers::resolve(&kind).and_then(|adapter| {
            adapter.send_with_context(app, &store, &worker_cid, &worker_model, &worker_prompt, "user", None)
        });
        match send_res {
            Err(err) => {
                if let Ok(c) = store.connect() {
                    let _ = mark_task_failed_if_status(&c, &task_id, "running", &err);
                }
            }
            Ok(_) => {
                let cancelled_during_launch = store
                    .connect()
                    .map(|c| is_task_cancelled(&c, &task_id))
                    .unwrap_or(false);
                if cancelled_during_launch {
                    try_cancel_worker(app, &store, &task_id, &worker_agent, &worker_cid);
                }
            }
        }
        crate::events::emit_conversation_sync(&parent_cid);
    }

    // Step C: poll running delegated tasks.
    let running: Vec<(String, String, String, String, String)> = store
        .connect()
        .ok()
        .and_then(|c| {
            let mut stmt = c
                .prepare(
                    "SELECT id, parent_conversation_id, worker_agent, worker_conversation_id, mode
                     FROM delegated_tasks WHERE status='running'",
                )
                .ok()?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
                .ok()?;
            rows.collect::<Result<Vec<_>, _>>().ok()
        })
        .unwrap_or_default();

    for (task_id, parent_cid, worker_agent, worker_cid, mode) in running {
        let Ok(kind) = agents::provider(&store, &worker_agent) else {
            continue;
        };
        let Ok(adapter) = providers::resolve(&kind) else {
            continue;
        };
        let Ok(session) = adapter.session(app, &store, &worker_cid) else {
            continue;
        };
        let status = session["status"].as_str().unwrap_or("");
        let Ok(c) = store.connect() else {
            continue;
        };
        if crate::codex::active(status) {
            if mode == "read_only" && worker_tool_count(&c, &worker_cid) > MAX_WORKER_TOOL_CALLS {
                let flagged = c
                    .execute(
                        "UPDATE delegated_tasks SET error=?2
                         WHERE id=?1 AND status='running' AND COALESCE(error,'') NOT LIKE ?3",
                        params![
                            task_id,
                            format!("{WORKER_BUDGET_STOP_MARKER} 工具调用超过 {MAX_WORKER_TOOL_CALLS} 次，已被系统停止"),
                            format!("{WORKER_BUDGET_STOP_MARKER}%"),
                        ],
                    )
                    .unwrap_or(0);
                if flagged > 0 {
                    try_cancel_worker(app, &store, &task_id, &worker_agent, &worker_cid);
                    crate::events::emit_conversation_sync(&parent_cid);
                }
            }
            continue;
        }
        let budget_stopped = c
            .query_row(
                "SELECT COALESCE(error,'') LIKE ?2 FROM delegated_tasks WHERE id=?1",
                params![task_id, format!("{WORKER_BUDGET_STOP_MARKER}%")],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(false);
        if budget_stopped {
            // Return the partial reply to the lead as a completed receipt
            // instead of a user cancellation (which would skip the receipt).
            let partial = worker_partial_reply(&c, &worker_cid);
            let summary = format!(
                "（注意：这是被截断的结果。子任务工具调用超过 {MAX_WORKER_TOOL_CALLS} 次，已被系统停止，以下是停止前最后几段输出，不代表最终结论。如需继续，请缩小范围后重新派发。）\n\n{}",
                partial.unwrap_or_else(|| "（停止前没有正文输出）".to_owned())
            );
            let _ = c.execute(
                "UPDATE delegated_tasks
                 SET status='completed', summary=?2, error=NULL, finished_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE id=?1 AND status='running'",
                params![task_id, summary],
            );
            crate::events::emit_conversation_sync(&parent_cid);
            continue;
        }
        if matches!(status, "cancelled" | "interrupted" | "failed") {
            let err_msg = session["error"].as_str().map(str::to_owned);
            let final_status = if status == "cancelled" { "cancelled" } else { "failed" };
            let _ = c.execute(
                "UPDATE delegated_tasks
                 SET status=?2, error=COALESCE(error,?3), finished_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE id=?1 AND status='running'",
                params![task_id, final_status, err_msg],
            );
        } else {
            let summary: Option<String> = c
                .query_row(
                    "SELECT text FROM codex_messages WHERE conversation_id=?1 AND role='assistant' ORDER BY sequence DESC LIMIT 1",
                    [&worker_cid],
                    |r| r.get(0),
                )
                .optional()
                .ok()
                .flatten();
            let _ = c.execute(
                "UPDATE delegated_tasks
                 SET status='completed', summary=?2, finished_at=strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE id=?1 AND status='running'",
                params![task_id, summary.unwrap_or_default()],
            );
        }
        crate::events::emit_conversation_sync(&parent_cid);
    }

    // Step D: deliver receipts back to lead agent once all tasks for a parent_message_id finish.
    if paused {
        return;
    }
    let pending_batches: Vec<(String, Option<String>)> = store
        .connect()
        .ok()
        .and_then(|c| {
            let mut stmt = c
                .prepare(
                    "SELECT DISTINCT parent_conversation_id, parent_message_id
                     FROM delegated_tasks
                     WHERE return_to_sender=1 AND receipt_dispatched=0 AND status IN ('completed','failed','cancelled')",
                )
                .ok()?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .ok()?;
            rows.collect::<Result<Vec<_>, _>>().ok()
        })
        .unwrap_or_default();

    for (parent_cid, parent_msg_id) in pending_batches {
        let Ok(c) = store.connect() else {
            continue;
        };
        let still_running: bool = c
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM delegated_tasks
                    WHERE parent_conversation_id=?1
                      AND COALESCE(parent_message_id,'')=COALESCE(?2,'')
                      AND status IN ('queued','launching','running')
                )",
                params![parent_cid, parent_msg_id],
                |r| r.get(0),
            )
            .unwrap_or(true);
        if still_running {
            continue;
        }
        let mut stmt = match c.prepare(
            "SELECT id, lead_agent, lead_model, worker_agent, worker_conversation_id, instruction, status, summary, error, hop_count
             FROM delegated_tasks
             WHERE parent_conversation_id=?1
               AND COALESCE(parent_message_id,'')=COALESCE(?2,'')
               AND return_to_sender=1
               AND receipt_dispatched=0
             ORDER BY created_at ASC",
        ) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let items: Vec<(String, String, String, String, String, String, String, Option<String>, Option<String>, u32)> = stmt
            .query_map(params![parent_cid, parent_msg_id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            })
            .ok()
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>().ok())
            .unwrap_or_default();
        drop(stmt);
        if items.is_empty() {
            continue;
        }
        let lead_agent = items[0].1.clone();
        let lead_model = items[0].2.clone();
        let max_hop = items.iter().map(|i| i.9).max().unwrap_or(1);
        let task_ids: Vec<String> = items.iter().map(|i| i.0.clone()).collect();
        let statuses: Vec<&str> = items.iter().map(|i| i.6.as_str()).collect();
        let batch_key = format!("{parent_cid}:{}", parent_msg_id.as_deref().unwrap_or(""));

        // If any task was cancelled by user, do not wake lead agent; just mark receipt_dispatched=1.
        if should_skip_cancelled_batch(&statuses) {
            mark_receipts_dispatched(&c, &task_ids);
            if let Ok(mut guard) = receipt_retries().lock() {
                guard.remove(&batch_key);
            }
            if let Ok(mut guard) = in_flight_receipts().lock() {
                guard.remove(&batch_key);
            }
            continue;
        }
        let already_inflight = in_flight_receipts()
            .lock()
            .map(|guard| guard.contains_key(&batch_key))
            .unwrap_or(false);
        if already_inflight {
            continue;
        }
        let now = Instant::now();
        let in_backoff = receipt_retries()
            .lock()
            .map(|guard| receipt_in_backoff(&guard, &batch_key, now))
            .unwrap_or(false);
        if in_backoff {
            continue;
        }
        if chat_queue::session_status(app, &store, &lead_agent, &parent_cid)
            .ok()
            .flatten()
            .as_deref()
            .is_some_and(crate::codex::active)
        {
            continue;
        }

        let receipt_items: Vec<_> = items
            .iter()
            .map(|(_, _, _, worker_agent, worker_cid, instruction, status, summary, error, _)| {
                (
                    worker_agent.clone(),
                    instruction.clone(),
                    status.clone(),
                    summary.clone(),
                    error.clone(),
                    worker_tool_count(&c, worker_cid),
                )
            })
            .collect();
        let receipt = build_receipt(&receipt_items);

        let seq_before: i64 = c
            .query_row(
                "SELECT COALESCE(MAX(sequence),0) FROM codex_messages WHERE conversation_id=?1",
                [&parent_cid],
                |r| r.get(0),
            )
            .unwrap_or(0);

        let send_result = agents::send_with_context(
            app,
            &store,
            &lead_agent,
            &parent_cid,
            &lead_model,
            &receipt,
            "user",
            None,
        );

        match send_result {
            Ok(reply) if reply["status"].as_str() == Some("starting") => {
                // Provider launched asynchronously; keep receipt_dispatched=0 until startup is confirmed.
                if let Ok(mut guard) = in_flight_receipts().lock() {
                    guard.insert(
                        batch_key,
                        InFlightReceipt {
                            parent_cid: parent_cid.clone(),
                            lead_agent,
                            lead_model,
                            task_ids,
                            seq_before,
                            max_hop,
                        },
                    );
                }
                crate::events::emit_conversation_sync(&parent_cid);
            }
            Ok(_) => {
                let outcome = match receipt_retries().lock() {
                    Ok(mut guard) => finalize_receipt_attempt(
                        &c,
                        &mut guard,
                        &batch_key,
                        &parent_cid,
                        &lead_agent,
                        &task_ids,
                        Instant::now(),
                        Ok(()),
                    ),
                    Err(_) => {
                        mark_receipts_dispatched(&c, &task_ids);
                        ReceiptDeliveryOutcome::Dispatched
                    }
                };
                if outcome == ReceiptDeliveryOutcome::Dispatched {
                    watch_next_hop(&parent_cid, &lead_agent, &lead_model, seq_before, max_hop);
                    crate::events::emit_conversation_sync(&parent_cid);
                }
            }
            Err(err) => {
                let outcome = match receipt_retries().lock() {
                    Ok(mut guard) => finalize_receipt_attempt(
                        &c,
                        &mut guard,
                        &batch_key,
                        &parent_cid,
                        &lead_agent,
                        &task_ids,
                        Instant::now(),
                        Err(err),
                    ),
                    Err(_) => ReceiptDeliveryOutcome::RetryScheduled,
                };
                if outcome == ReceiptDeliveryOutcome::GaveUp {
                    crate::events::emit_conversation_sync(&parent_cid);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insert_task(conn: &rusqlite::Connection, id: &str, parent_cid: &str, status: &str) {
        conn.execute(
            "INSERT OR IGNORE INTO conversations(id, workspace_path) VALUES(?1, '/tmp')",
            [parent_cid],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO delegated_tasks(id,parent_conversation_id,parent_message_id,lead_agent,lead_model,worker_agent,worker_model,worker_conversation_id,instruction,status)
             VALUES(?1,?2,'msg-1','codex','m1','gemini','m2',?3,'do x',?4)",
            params![id, parent_cid, format!("w-{id}"), status],
        )
        .unwrap();
    }

    #[test]
    fn delegation_recover_marks_inflight_as_interrupted_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("test.sqlite")).unwrap();
        let conn = store.connect().unwrap();
        insert_task(&conn, "t1", "p1", "running");
        insert_task(&conn, "t2", "p1", "completed");
        assert!(has_active(&store, "p1").unwrap());
        recover(&store).unwrap();
        assert!(!has_active(&store, "p1").unwrap());
        let s1: String = conn
            .query_row("SELECT status FROM delegated_tasks WHERE id='t1'", [], |r| r.get(0))
            .unwrap();
        let s2: String = conn
            .query_row("SELECT status FROM delegated_tasks WHERE id='t2'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(s1, "interrupted_unknown");
        assert_eq!(s2, "completed");
    }

    #[test]
    fn claim_queued_task_rejects_cancelled_and_preserves_cancelled_status() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("claim.sqlite")).unwrap();
        let conn = store.connect().unwrap();
        insert_task(&conn, "t-queued", "p1", "queued");
        insert_task(&conn, "t-cancelled", "p1", "cancelled");

        assert!(claim_queued_task(&conn, "t-queued").unwrap());
        // Second claim on an already running task must fail.
        assert!(!claim_queued_task(&conn, "t-queued").unwrap());
        // Cancelled task must never be claimed for launch.
        assert!(!claim_queued_task(&conn, "t-cancelled").unwrap());
        assert!(is_task_cancelled(&conn, "t-cancelled"));

        // Marking failed only applies to the expected status and never overwrites cancelled.
        assert!(!mark_task_failed_if_status(&conn, "t-cancelled", "running", "boom").unwrap());
        let cancelled_status: String = conn
            .query_row(
                "SELECT status FROM delegated_tasks WHERE id='t-cancelled'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cancelled_status, "cancelled");
    }

    #[test]
    fn receipt_delivery_retries_on_failure_and_marks_dispatched_only_after_success() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("receipt-retry.sqlite")).unwrap();
        let conn = store.connect().unwrap();
        insert_task(&conn, "t1", "p1", "completed");
        let task_ids = vec!["t1".to_owned()];
        let mut retries = HashMap::new();
        let t0 = Instant::now();

        let first = finalize_receipt_attempt(
            &conn,
            &mut retries,
            "p1:msg-1",
            "p1",
            "codex",
            &task_ids,
            t0,
            Err("temporary error".to_owned()),
        );
        assert_eq!(first, ReceiptDeliveryOutcome::RetryScheduled);
        assert!(receipt_in_backoff(&retries, "p1:msg-1", t0 + Duration::from_secs(1)));
        assert!(!receipt_in_backoff(
            &retries,
            "p1:msg-1",
            t0 + RECEIPT_RETRY_BACKOFF
        ));

        let dispatched_after_fail: i64 = conn
            .query_row(
                "SELECT receipt_dispatched FROM delegated_tasks WHERE id='t1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dispatched_after_fail, 0);

        let second = finalize_receipt_attempt(
            &conn,
            &mut retries,
            "p1:msg-1",
            "p1",
            "codex",
            &task_ids,
            t0 + RECEIPT_RETRY_BACKOFF,
            Ok(()),
        );
        assert_eq!(second, ReceiptDeliveryOutcome::Dispatched);
        assert!(!retries.contains_key("p1:msg-1"));

        let dispatched_after_ok: i64 = conn
            .query_row(
                "SELECT receipt_dispatched FROM delegated_tasks WHERE id='t1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dispatched_after_ok, 1);
    }

    #[test]
    fn receipt_delivery_gives_up_after_max_attempts_and_records_system_message() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("receipt-giveup.sqlite")).unwrap();
        let conn = store.connect().unwrap();
        insert_task(&conn, "t1", "p1", "completed");
        let task_ids = vec!["t1".to_owned()];
        let mut retries = HashMap::new();
        let t0 = Instant::now();

        for attempt in 1..MAX_RECEIPT_ATTEMPTS {
            let outcome = finalize_receipt_attempt(
                &conn,
                &mut retries,
                "p1:msg-1",
                "p1",
                "codex",
                &task_ids,
                t0 + RECEIPT_RETRY_BACKOFF * attempt,
                Err("lead agent disabled".to_owned()),
            );
            assert_eq!(outcome, ReceiptDeliveryOutcome::RetryScheduled);
        }

        let final_outcome = finalize_receipt_attempt(
            &conn,
            &mut retries,
            "p1:msg-1",
            "p1",
            "codex",
            &task_ids,
            t0 + RECEIPT_RETRY_BACKOFF * MAX_RECEIPT_ATTEMPTS,
            Err("lead agent disabled".to_owned()),
        );
        assert_eq!(final_outcome, ReceiptDeliveryOutcome::GaveUp);
        assert!(!retries.contains_key("p1:msg-1"));

        let dispatched: i64 = conn
            .query_row(
                "SELECT receipt_dispatched FROM delegated_tasks WHERE id='t1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dispatched, 1);

        let sys_msg: String = conn
            .query_row(
                "SELECT text FROM codex_messages WHERE conversation_id='p1' AND role='system' ORDER BY sequence DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(sys_msg.contains("lead agent disabled"));
    }

    #[test]
    fn cancelled_batch_skips_lead_wakeup_when_any_task_cancelled() {
        assert!(should_skip_cancelled_batch(&["cancelled"]));
        assert!(should_skip_cancelled_batch(&["completed", "cancelled"]));
        assert!(!should_skip_cancelled_batch(&["completed", "failed"]));
    }

    #[test]
    fn async_receipt_startup_failure_retries_until_runtime_confirms() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("async-receipt.sqlite")).unwrap();
        let conn = store.connect().unwrap();
        insert_task(&conn, "t1", "p1", "completed");
        let task_ids = vec!["t1".to_owned()];
        let mut retries = HashMap::new();
        let t0 = Instant::now();

        // Provider returned Ok({"status": "starting"}): still pending, not dispatched yet.
        assert_eq!(
            evaluate_inflight_receipt(Some("starting"), None, false),
            InFlightReceiptState::Pending
        );

        // Background startup fails before runtime accepts turn -> StartupFailed triggers retry.
        let failed = evaluate_inflight_receipt(Some("failed"), Some("turn/start failed"), false);
        assert_eq!(
            failed,
            InFlightReceiptState::StartupFailed("turn/start failed".to_owned())
        );
        let InFlightReceiptState::StartupFailed(err) = failed else {
            unreachable!();
        };
        let outcome = finalize_receipt_attempt(
            &conn,
            &mut retries,
            "p1:msg-1",
            "p1",
            "codex",
            &task_ids,
            t0,
            Err(err),
        );
        assert_eq!(outcome, ReceiptDeliveryOutcome::RetryScheduled);
        let dispatched: i64 = conn
            .query_row(
                "SELECT receipt_dispatched FROM delegated_tasks WHERE id='t1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dispatched, 0);

        // Next attempt transitions to running -> confirmed and marked dispatched.
        assert_eq!(
            evaluate_inflight_receipt(Some("running"), None, false),
            InFlightReceiptState::Confirmed
        );
        let confirmed = finalize_receipt_attempt(
            &conn,
            &mut retries,
            "p1:msg-1",
            "p1",
            "codex",
            &task_ids,
            t0 + RECEIPT_RETRY_BACKOFF,
            Ok(()),
        );
        assert_eq!(confirmed, ReceiptDeliveryOutcome::Dispatched);
        let dispatched_after: i64 = conn
            .query_row(
                "SELECT receipt_dispatched FROM delegated_tasks WHERE id='t1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dispatched_after, 1);
    }

    #[test]
    fn cancel_during_native_startup_cancels_starting_codex_and_tracks_failed_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("cancel-starting.sqlite")).unwrap();
        let conn = store.connect().unwrap();
        insert_task(&conn, "t1", "p1", "queued");

        // Task is claimed and Codex session enters 'starting' with turn_id=NULL.
        assert!(claim_queued_task(&conn, "t1").unwrap());
        conn.execute(
            "INSERT OR IGNORE INTO conversations(id, workspace_path) VALUES('w-t1', '/tmp')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO codex_sessions(conversation_id,thread_id,model,runtime_version,provider,status,turn_id,error)
             VALUES('w-t1','pending:1','gpt-5','','','starting',NULL,NULL)",
            [],
        )
        .unwrap();

        // Cancelling before turn_id exists must succeed and transition session to 'cancelled'
        // so the background startup thread aborts before calling turn/start.
        let codex = crate::codex::Runtime::default();
        codex.cancel(&store, "w-t1").unwrap();
        let session_status: String = conn
            .query_row(
                "SELECT status FROM codex_sessions WHERE conversation_id='w-t1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(session_status, "cancelled");

        // If a provider cancel still returns Err while active, pending_cancels retains it until resolved.
        let mut pending = HashMap::new();
        assert!(!record_cancel_outcome(
            &mut pending,
            "t1",
            "codex",
            "w-t1",
            Err("transient cancel failure".to_owned()),
            true,
        ));
        assert!(pending.contains_key("t1"));
        assert!(record_cancel_outcome(
            &mut pending,
            "t1",
            "codex",
            "w-t1",
            Ok(()),
            false,
        ));
        assert!(!pending.contains_key("t1"));
    }

    #[test]
    fn global_pause_flag_reflects_app_controls() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("pause-check.sqlite")).unwrap();
        assert!(!is_globally_paused(&store));

        store
            .connect()
            .unwrap()
            .execute("UPDATE app_controls SET paused=1 WHERE id=1", [])
            .unwrap();
        assert!(is_globally_paused(&store));

        store
            .connect()
            .unwrap()
            .execute("UPDATE app_controls SET paused=0 WHERE id=1", [])
            .unwrap();
        assert!(!is_globally_paused(&store));
    }

    #[test]
    fn prompt_context_is_sent_once_per_thread_and_resent_on_change() {
        let mut marker: Option<PromptContextMarker> = None;
        assert!(prompt_context_needed(marker.as_mut(), 1, None, 0));

        // Sent before the provider assigned a thread id: adopt the first thread seen.
        marker = Some(PromptContextMarker { hash: 1, thread_id: None, compacted_sequence: 0 });
        assert!(!prompt_context_needed(marker.as_mut(), 1, Some("t1"), 0));
        assert_eq!(marker.as_ref().unwrap().thread_id.as_deref(), Some("t1"));
        assert!(!prompt_context_needed(marker.as_mut(), 1, Some("t1"), 0));

        // Roster change, compaction, new thread, or rollover (thread cleared) resend.
        assert!(prompt_context_needed(marker.as_mut(), 2, Some("t1"), 0));
        assert!(prompt_context_needed(marker.as_mut(), 1, Some("t1"), 42));
        assert!(prompt_context_needed(marker.as_mut(), 1, Some("t2"), 0));
        assert!(prompt_context_needed(marker.as_mut(), 1, None, 0));
    }

    #[test]
    fn receipt_carries_final_reply_only_and_is_capped() {
        let long_instruction = "检查 ".repeat(100);
        let items = vec![
            ("gemini".to_owned(), long_instruction, "completed".to_owned(), Some("结".repeat(10_000)), None, 12),
            ("codex".to_owned(), "改 a.rs".to_owned(), "failed".to_owned(), None, Some("boom".to_owned()), 0),
        ];
        let receipt = build_receipt(&items);
        assert!(receipt.contains("工具调用 12 次"));
        assert!(receipt.contains("已截断，共 10000 字"));
        assert!(receipt.contains("执行未完成（failed）：boom"));
        assert!(!receipt.contains(&"检查 ".repeat(30)), "instruction must not be echoed in full");
        assert!(!receipt.contains("读取相关实际文件"));
        assert!(receipt.chars().count() < RECEIPT_TASK_CHAR_LIMIT + 1_000);

        let many: Vec<_> = (0..6)
            .map(|i| (format!("w{i}"), "t".to_owned(), "completed".to_owned(), Some("x".repeat(5_000)), None, 1))
            .collect();
        let receipt = build_receipt(&many);
        assert!(receipt.matches('x').count() <= RECEIPT_TOTAL_CHAR_LIMIT);
    }

    #[test]
    fn worker_prompt_forbids_redelegation_and_sets_budget() {
        let prompt = build_worker_prompt("claude", "查 a 表", "read_only");
        assert!(prompt.contains("不要再委派"));
        assert!(prompt.contains("不要修改任何文件"));
        assert!(prompt.contains(&MAX_WORKER_TOOL_CALLS.to_string()));
        assert!(prompt.ends_with("查 a 表"));

        let write = build_worker_prompt("claude", "改 a 文件", "write");
        assert!(write.contains("不要再委派"));
        assert!(!write.contains("会被系统停止"));
        assert!(!write.contains("不要修改任何文件"));
        assert!(write.ends_with("改 a 文件"));
    }

    #[test]
    fn mode_normalization_and_pending_thread_ids() {
        assert_eq!(normalize_mode(Some("read-only")), "read_only");
        assert_eq!(normalize_mode(Some(" READONLY ")), "read_only");
        assert_eq!(normalize_mode(Some("write")), "write");
        assert_eq!(normalize_mode(Some("other")), "");
        assert_eq!(normalize_mode(None), "");
        assert!(!is_real_thread_id("pending:3"));
        assert!(!is_real_thread_id("  "));
        assert!(is_real_thread_id("8f2c-session"));
    }

    #[test]
    fn worker_tool_count_counts_deepseek_calls_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("tool-count.sqlite")).unwrap();
        let c = store.connect().unwrap();
        for cid in ["w-ds", "w-cl"] {
            c.execute("INSERT INTO conversations(id, workspace_path) VALUES(?1, '/tmp')", [cid]).unwrap();
        }
        for (cid, item, agent) in [
            ("w-ds", "deepseek:call:a", "deepseek"),
            ("w-ds", "deepseek:r1", "deepseek"),
            ("w-ds", "deepseek:call:b", "deepseek"),
            ("w-ds", "deepseek:r2", "deepseek"),
            ("w-cl", "tool-1", "claude"),
            ("w-cl", "tool-2", "claude"),
        ] {
            c.execute(
                "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES(?1,?2,'tool','x',?3)",
                params![cid, item, agent],
            )
            .unwrap();
        }
        assert_eq!(worker_tool_count(&c, "w-ds"), 2);
        assert_eq!(worker_tool_count(&c, "w-cl"), 2);
    }

    #[test]
    fn partial_reply_keeps_last_few_replies_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("partial.sqlite")).unwrap();
        let c = store.connect().unwrap();
        c.execute("INSERT INTO conversations(id, workspace_path) VALUES('w', '/tmp')", []).unwrap();
        assert_eq!(worker_partial_reply(&c, "w"), None);
        for (i, text) in ["一", "二", "", "三", "接下来查 x 表"].iter().enumerate() {
            c.execute(
                "INSERT INTO codex_messages(conversation_id,item_id,role,text,agent) VALUES('w',?1,'assistant',?2,'claude')",
                params![format!("m{i}"), text],
            )
            .unwrap();
        }
        assert_eq!(worker_partial_reply(&c, "w").as_deref(), Some("二\n\n三\n\n接下来查 x 表"));
    }
}
