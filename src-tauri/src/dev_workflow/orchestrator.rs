//! Orchestrates the task contracts of dev sessions from the background tick:
//! receives contract blocks from the architect's main conversation, starts the
//! coder and reviewer turns, and moves each contract along its status machine
//! (ADR 0004, 0008, 0009, 0010).
//!
//! The stored rows are the authority: every decision is taken from the database
//! after a turn was polled, and every change goes through `contracts::transition`.
//! An observation that cannot be interpreted interrupts the turn instead of being
//! guessed at. One tick starts at most one turn, and it writes only what its own
//! steps need: accepted contracts, status changes and the sub-conversations it
//! starts. Sending a turn, and cancelling one over its round budget, wait while
//! the provider takes the request, as contract section 3 allows; no other step
//! waits.

use super::blocks::{self, CoderResultBlock, ReviewResultBlock};
use super::config::WorkflowConfig;
use super::contracts::{self, ContractChange, DevContract, NewContract};
use super::fs_guard;
use super::render;
use super::snapshot;
use super::store::{self, DevSession, ROLE_MODE_TRIPLE};
use crate::storage::Store;
use rusqlite::{params, OptionalExtension};
use serde_json::Value;
use std::path::Path;
use tauri::Manager;

/// Budget of one coder round (user decision P1, 2026-12-09). A round over budget
/// is cancelled and the contract marked interrupted; it is not sent again.
const CODER_ROUND_BUDGET_MINUTES: i64 = 60;
/// Budget of one reviewer round (user decision P1, 2026-12-09).
const REVIEWER_ROUND_BUDGET_MINUTES: i64 = 30;
/// A rework prompt carries the reviewer's full previous reply into the next
/// coder turn; anything longer is cut before it goes into a prompt.
const REVIEW_TEXT_LIMIT: usize = 32 * 1024;
/// Limits of the summary and note texts that pass from one role to the next and
/// into the event log. Same 8 KiB bound as a parsed summary.
const PROMPT_TEXT_LIMIT: usize = blocks::MAX_SUMMARY_BYTES;
/// Marks a text that `prompt_text` cut short.
const TRUNCATION_MARK: char = '…';

/// Group task statuses that count as executing (ADR 0010). `groups.rs` uses
/// the same set before a group's settings change.
const BUSY_GROUP_TASK_STATUSES: &str = "('running','paused','cancelling')";

// The `reason` values this module writes to the contract event log.
const REASON_LAUNCH: &str = "launch";
const REASON_REWORK: &str = "rework";
const REASON_REWORK_LIMIT: &str = "rework_limit";
const REASON_TIMEOUT: &str = "timeout";
const REASON_NO_REPLY: &str = "no_reply";
/// Followed by the provider's session status: `failed`, `cancelled` or `interrupted`.
const REASON_PROVIDER_PREFIX: &str = "provider_";
const REASON_PROVIDER_STATUS_UNKNOWN: &str = "provider_status_unknown";
const REASON_CODER_RESULT_MISSING: &str = "coder_result_missing";
const REASON_CODER_RESULT_INVALID: &str = "coder_result_invalid";
const REASON_CODER_COMPLETED: &str = "coder_completed";
const REASON_OBJECTION: &str = "objection";
const REASON_REVIEW_RESULT_MISSING: &str = "review_result_missing";
const REASON_REVIEW_RESULT_INVALID: &str = "review_result_invalid";
const REASON_REVIEW_APPROVED: &str = "review_approved";
const REASON_REVIEW_CHANGES_REQUESTED: &str = "review_changes_requested";
const REASON_EVIDENCE_INSUFFICIENT: &str = "evidence_insufficient";
const REASON_SESSION_UNAVAILABLE: &str = "session_unavailable";
const REASON_ROLE_UNBOUND: &str = "role_unbound";
const REASON_AGENT_UNAVAILABLE: &str = "agent_unavailable";
const REASON_CONTRACT_FILE_MISSING: &str = "contract_file_missing";
const REASON_WORKFLOW_NOT_READY: &str = "workflow_not_ready";
const REASON_EFFORT_REJECTED: &str = "effort_rejected";
const REASON_SEND_FAILED: &str = "send_failed";

/// How the observed turn of a role ended.
#[derive(Debug, PartialEq)]
pub(super) enum TurnEnd {
    /// The provider reported `completed`; the reply decides the outcome.
    Completed,
    /// The provider reported the session as failed, cancelled or interrupted.
    ProviderStatus(String),
    /// No session row, no status field or a status this code does not know.
    Unknown,
}

/// What the single reply of a turn holds where the role's result block belongs.
#[derive(Debug)]
pub(super) enum TurnReply<Block> {
    /// The turn left no reply with content.
    NoReply,
    /// The reply has no result block.
    Missing,
    /// The result block is damaged; the text is the parser's message.
    Invalid(String),
    Parsed(Block),
}

impl<Block> TurnReply<Block> {
    /// Classifies one reply with the parser of the role's block. Only the
    /// single reply of the current turn is passed in, never the joined history.
    pub(super) fn from_reply(
        reply: Option<&str>,
        parse: impl FnOnce(&str) -> Result<Option<Block>, String>,
    ) -> Self {
        let Some(reply) = reply else {
            return Self::NoReply;
        };
        match parse(reply) {
            Ok(Some(block)) => Self::Parsed(block),
            Ok(None) => Self::Missing,
            Err(error) => Self::Invalid(error),
        }
    }

    fn invalid_reason(&self) -> Option<&str> {
        match self {
            Self::Invalid(error) => Some(error),
            _ => None,
        }
    }
}

/// The status change a finished turn leads to, as the judgment tables of the
/// task contract define it.
#[derive(Debug, PartialEq)]
pub(super) struct TurnOutcome {
    pub to: &'static str,
    pub reason: String,
    /// The `status`/`verdict` value of the reply block, or `None` when there is none.
    pub last_verdict: Option<String>,
    /// Only set for an objection: the cleaned `objection_reason`.
    pub note: Option<String>,
}

/// Runs one orchestration pass. Only polling runs while the app is paused.
pub fn tick(app: &tauri::AppHandle) {
    let store = app.state::<Store>();

    let is_paused = is_globally_paused(&store);
    if !is_paused {
        accept_main_replies(app, &store);
    }

    poll_turns(app, &store);

    if !is_paused {
        start_one_turn(app, &store);
    }
}

/// Same query as `delegation::is_globally_paused`, which stays private there.
fn is_globally_paused(store: &Store) -> bool {
    store
        .connect()
        .ok()
        .and_then(|connection| {
            connection
                .query_row("SELECT paused FROM app_controls WHERE id=1", [], |row| {
                    row.get::<_, bool>(0)
                })
                .ok()
        })
        .unwrap_or(false)
}

/// The tick thread has nobody to return an error to, so it goes to stderr. A
/// failure only skips the current session or contract, and the next tick reads
/// the state again.
fn log_diagnostic(step: &str, message: &str) {
    eprintln!("开发编排（{step}）：{message}");
}

// ---------- Step A: receive contract replies ----------

fn accept_main_replies(app: &tauri::AppHandle, store: &Store) {
    let session_ids = match orchestrator_session_ids(store) {
        Ok(session_ids) => session_ids,
        Err(error) => return log_diagnostic("步骤 A", &error),
    };

    for session_id in &session_ids {
        // The session is only read once there is a reply to look at, and a
        // session that cannot be read does not stop the others.
        let main_active = || {
            let session = store::get_session(store, session_id)?;
            main_session_active(app, store, &session)
        };
        if let Err(error) = process_main_replies(store, session_id, main_active) {
            log_diagnostic("步骤 A", &format!("会话 {session_id}：{error}"));
        }
    }
}

/// The dev sessions whose main conversation may contain contract blocks.
fn orchestrator_session_ids(store: &Store) -> Result<Vec<String>, String> {
    let connection = store.connect()?;
    let mut statement = connection
        .prepare(
            "SELECT s.conversation_id FROM dev_sessions s
             JOIN dev_projects d ON d.project_id=s.project_id
             JOIN projects p ON p.id=s.project_id
             WHERE s.archived=0 AND s.role_mode IN (?1,?2)
               AND d.archived=0 AND p.removed_at IS NULL
             ORDER BY s.created_at, s.conversation_id",
        )
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map(params![store::ROLE_MODE_DUAL, ROLE_MODE_TRIPLE], |row| {
            row.get(0)
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

/// Accepts every contract block above the session's scan cursor, each reply
/// exactly once, and returns how many replies were looked at. `main_active` is
/// asked before and after the replies are read, so a reply that is still being
/// streamed is left for a later tick; a truncated block would otherwise be
/// refused for good.
pub(super) fn process_main_replies(
    store: &Store,
    session_id: &str,
    main_active: impl Fn() -> Result<bool, String>,
) -> Result<usize, String> {
    // Asking a provider for its session is the costly part, so it is skipped
    // while the conversation has nothing new.
    if !has_unscanned_reply(store, session_id)? || main_active()? {
        return Ok(0);
    }
    let replies = read_main_replies(store, session_id)?;
    if main_active()? {
        return Ok(0);
    }

    for (sequence, text) in &replies {
        accept_reply(store, session_id, *sequence, text)?;
    }
    Ok(replies.len())
}

fn has_unscanned_reply(store: &Store, session_id: &str) -> Result<bool, String> {
    let cursor = contracts::scan_state(store, session_id)?.last_sequence;
    store
        .connect()?
        .query_row(
            "SELECT EXISTS(
                SELECT 1 FROM codex_messages
                WHERE conversation_id=?1 AND role='assistant' AND sequence > ?2
            )",
            params![session_id, cursor],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())
}

/// The main-conversation replies above the session's scan cursor, oldest first.
fn read_main_replies(store: &Store, session_id: &str) -> Result<Vec<(i64, String)>, String> {
    let cursor = contracts::scan_state(store, session_id)?.last_sequence;
    let connection = store.connect()?;
    let mut statement = connection
        .prepare(
            "SELECT sequence, text FROM codex_messages
             WHERE conversation_id=?1 AND role='assistant' AND sequence > ?2
             ORDER BY sequence ASC",
        )
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map(params![session_id, cursor], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

/// Whether the architect's main conversation of the session is still running.
fn main_session_active(
    app: &tauri::AppHandle,
    store: &Store,
    session: &DevSession,
) -> Result<bool, String> {
    let value = crate::agents::session(app, store, &session.roles.architect.agent, &session.id)?;
    Ok(value["status"].as_str().is_some_and(crate::codex::active))
}

/// Handles one main-conversation reply: stores its contract block as a draft or
/// revises the same-numbered contract, and moves the scan cursor once the reply
/// is settled. A field error is refused for good and recorded as the session's
/// `last_error`; a storage error leaves the reply to be read again on the next
/// tick. Nothing is sent to any role.
fn accept_reply(store: &Store, session_id: &str, sequence: i64, text: &str) -> Result<(), String> {
    let block = match blocks::parse_contract(text) {
        Ok(None) => return contracts::advance_scan(store, session_id, sequence, None),
        Ok(Some(block)) => block,
        Err(error) => {
            let message = format!("契约块无法解析：{error}");
            return contracts::advance_scan(store, session_id, sequence, Some(&message));
        }
    };

    if fs_guard::artifact_kind(&block.contract_rel_path) != fs_guard::KIND_CONTRACT {
        let message = "契约文件路径应指向任务契约文件（…-T<数字>.md）。";
        return contracts::advance_scan(store, session_id, sequence, Some(message));
    }

    // `create_contract` only checks the session, so the project is checked here too.
    if !session_accepts_contracts(store, session_id)? {
        let message = "开发会话或开发项目已归档，契约未接收。";
        return contracts::advance_scan(store, session_id, sequence, Some(message));
    }

    let new = NewContract {
        code: &block.code,
        title: &block.title,
        contract_rel_path: &block.contract_rel_path,
        allowed_paths: &block.allowed_paths,
    };

    // A field error never passes on a later tick, so the reply is settled here.
    if let Err(error) = contracts::validate_contract(&new) {
        return contracts::advance_scan(store, session_id, sequence, Some(&error));
    }

    // The store writes the trimmed code, so lookups and messages use it too.
    let code = block.code.trim();
    let existing = contract_status(store, session_id, code)?;

    let Some(status) = existing else {
        return match contracts::create_contract(store, session_id, &new, Some(sequence)) {
            Ok(_) => {
                crate::events::emit_dev_sync();
                Ok(())
            }
            Err(error) => refuse_storage_error(store, session_id, sequence, &error),
        };
    };

    match contracts::revise_contract(store, session_id, &new, Some(sequence)) {
        Ok(Some(_)) => {
            crate::events::emit_dev_sync();
            Ok(())
        }
        Ok(None) => {
            // The status may have moved on since it was read; report the stored one.
            let status = contract_status(store, session_id, code)?.unwrap_or(status);
            let message = format!("契约 {code} 当前为 {status}，不能修订。");
            contracts::advance_scan(store, session_id, sequence, Some(&message))
        }
        Err(error) => refuse_storage_error(store, session_id, sequence, &error),
    }
}

/// A contract that passed the field check whose write failed with another
/// error: a storage or concurrency failure. The cursor stays, so the reply is
/// read again on the next tick, and the error stops the batch here so a later
/// reply cannot move the cursor past it. A `single` session never takes a
/// contract, so its reply is refused for good instead.
fn refuse_storage_error(
    store: &Store,
    session_id: &str,
    sequence: i64,
    error: &str,
) -> Result<(), String> {
    let is_single = store::get_session(store, session_id)
        .map(|session| session.role_mode == store::ROLE_MODE_SINGLE)
        .unwrap_or(false);
    if is_single {
        return contracts::advance_scan(store, session_id, sequence, Some(error));
    }
    Err(format!("契约未写入，下个 tick 重试：{error}"))
}

/// Tells whether the session and its project still accept a contract.
fn session_accepts_contracts(store: &Store, session_id: &str) -> Result<bool, String> {
    let scope: Option<(bool, bool, bool)> = store
        .connect()?
        .query_row(
            "SELECT s.archived, d.archived, p.removed_at IS NOT NULL
             FROM dev_sessions s
             JOIN dev_projects d ON d.project_id=s.project_id
             JOIN projects p ON p.id=s.project_id
             WHERE s.conversation_id=?1",
            [session_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    Ok(matches!(scope, Some((false, false, false))))
}

/// The stored status of the session's contract with this code, if there is one.
fn contract_status(store: &Store, session_id: &str, code: &str) -> Result<Option<String>, String> {
    store
        .connect()?
        .query_row(
            "SELECT status FROM dev_contracts WHERE session_id=?1 AND code=?2",
            params![session_id, code],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
}

// ---------- Step B: poll running turns ----------

fn poll_turns(app: &tauri::AppHandle, store: &Store) {
    let pending = match contracts::list_pending(store) {
        Ok(pending) => pending,
        Err(error) => return log_diagnostic("步骤 B", &error),
    };

    for contract in &pending {
        if !matches!(
            contract.status.as_str(),
            contracts::STATUS_RUNNING_CODER | contracts::STATUS_RUNNING_REVIEWER
        ) {
            continue;
        }
        if let Err(error) = poll_turn(app, store, contract) {
            log_diagnostic("步骤 B", &format!("契约 {}：{error}", contract.code));
        }
    }
}

fn poll_turn(app: &tauri::AppHandle, store: &Store, contract: &DevContract) -> Result<(), String> {
    let is_coder = contract.status == contracts::STATUS_RUNNING_CODER;
    let session = store::get_session(store, &contract.session_id)?;
    let role = if is_coder {
        session.roles.coder.as_ref()
    } else {
        session.roles.reviewer.as_ref()
    };
    let conversation = if is_coder {
        contract.coder_conversation_id.as_deref()
    } else {
        contract.reviewer_conversation_id.as_deref()
    };

    let judge = |end: &TurnEnd, reply: Option<&str>| {
        if is_coder {
            let reply = TurnReply::from_reply(reply, blocks::parse_coder_result);
            log_invalid_block(contract, reply.invalid_reason());
            coder_turn_outcome(&session.role_mode, end, &reply)
        } else {
            let reply = TurnReply::from_reply(reply, blocks::parse_review_result);
            log_invalid_block(contract, reply.invalid_reason());
            review_turn_outcome(end, &reply)
        }
    };

    // Without the role binding or the conversation id nothing proves the turn
    // is running, so it is judged like a session that cannot be read.
    let Some((role, conversation)) = role.zip(conversation) else {
        return finish_outcome(store, contract, judge(&TurnEnd::Unknown, None));
    };

    let end = crate::agents::session(app, store, &role.agent, conversation)
        .map_or(Some(TurnEnd::Unknown), |value| turn_end(&value));
    let Some(end) = end else {
        return interrupt_over_budget(app, store, contract, &role.agent, conversation);
    };

    let reply = if end == TurnEnd::Completed {
        let turn_start = contract.turn_start_sequence.unwrap_or(0);
        last_turn_reply(store, conversation, turn_start)?
    } else {
        None
    };

    let outcome = judge(&end, reply.as_deref());
    if end == TurnEnd::Completed {
        let project = store::get_project(store, &contract.project_id)?;
        return finish_completed_turn(store, contract, &project.primary_root, is_coder, outcome);
    }
    finish_outcome(store, contract, outcome)
}

/// Evaluates the workspace tree snapshot after a turn completed and applies the
/// transition. When the turn had a baseline tree and changed files outside the
/// role's allowed scope, the contract is blocked with the recorded violation
/// list instead of advancing (ADR 0005, 0008).
pub(super) fn finish_completed_turn(
    store: &Store,
    contract: &DevContract,
    primary_root: &str,
    is_coder: bool,
    outcome: TurnOutcome,
) -> Result<(), String> {
    let before_tree = if is_coder {
        contract.baseline_tree.as_deref()
    } else {
        contract.review_before_tree.as_deref()
    };
    let Some(before_tree) = before_tree else {
        return finish_outcome(store, contract, outcome);
    };

    let after_tree = match snapshot::get_tree(primary_root) {
        Ok(tree) => tree,
        Err(error) => {
            log_diagnostic(
                "步骤 B",
                &format!("契约 {}：结束快照未生成：{error}", contract.code),
            );
            return finish_outcome(store, contract, outcome);
        }
    };

    let changed = match snapshot::changed_files(primary_root, before_tree, &after_tree) {
        Ok(files) => files,
        Err(error) => {
            log_diagnostic(
                "步骤 B",
                &format!("契约 {}：工作区差异比对失败：{error}", contract.code),
            );
            return finish_outcome(store, contract, outcome);
        }
    };

    let (violations, violation_reason) = if is_coder {
        (
            snapshot::coder_violations(&changed, &contract.allowed_paths),
            snapshot::REASON_CODER_OUT_OF_SCOPE,
        )
    } else {
        (
            snapshot::reviewer_violations(&changed),
            snapshot::REASON_REVIEWER_WRITE_VIOLATION,
        )
    };

    let (to, reason) = if violations.is_empty() {
        (outcome.to, outcome.reason.as_str())
    } else {
        (contracts::STATUS_BLOCKED, violation_reason)
    };

    let change = ContractChange {
        reason,
        latest_tree: is_coder.then_some(after_tree.as_str()),
        review_after_tree: (!is_coder).then_some(after_tree.as_str()),
        violations: Some(violations.as_slice()),
        last_verdict: outcome.last_verdict.as_deref(),
        note: outcome.note.as_deref(),
        ..Default::default()
    };
    if contracts::transition(store, &contract.id, &contract.status, to, &change)?.is_some() {
        crate::events::emit_dev_sync();
    }
    Ok(())
}

/// The event log only stores the reason code, so the parser's message goes to
/// the diagnostics. It names the damaged field or the position of the damage,
/// never the reply's content.
fn log_invalid_block(contract: &DevContract, error: Option<&str>) {
    if let Some(error) = error {
        log_diagnostic("步骤 B", &format!("契约 {}：{error}", contract.code));
    }
}

/// How the turn ended according to the provider session, or `None` while it is
/// still active. Only `completed` is a normal end; the five providers use the
/// same status values.
fn turn_end(session: &Value) -> Option<TurnEnd> {
    let Some(status) = session["status"].as_str() else {
        return Some(TurnEnd::Unknown);
    };

    if crate::codex::active(status) {
        None
    } else if status == "completed" {
        Some(TurnEnd::Completed)
    } else if matches!(status, "failed" | "cancelled" | "interrupted") {
        Some(TurnEnd::ProviderStatus(status.to_owned()))
    } else {
        Some(TurnEnd::Unknown)
    }
}

/// Cancels an active turn that has run past its budget and marks the contract
/// interrupted. A turn within its budget is left alone.
fn interrupt_over_budget(
    app: &tauri::AppHandle,
    store: &Store,
    contract: &DevContract,
    agent: &str,
    conversation: &str,
) -> Result<(), String> {
    let budget = if contract.status == contracts::STATUS_RUNNING_CODER {
        CODER_ROUND_BUDGET_MINUTES
    } else {
        REVIEWER_ROUND_BUDGET_MINUTES
    };
    if minutes_since_update(store, &contract.id)? <= budget {
        return Ok(());
    }

    // The gate serializes deepseek sends and cancels. While something else
    // holds it, the cancel is tried again on the next tick.
    let is_deepseek = crate::agents::provider(store, agent)? == "deepseek";
    let gate = app.state::<crate::deepseek::ExecutionGate>();
    let _guard = if is_deepseek {
        match gate.0.try_lock() {
            Ok(guard) => Some(guard),
            Err(_) => return Ok(()),
        }
    } else {
        None
    };

    // The contract moves on whether or not the provider confirms the
    // cancellation; what the conversation still writes is no longer read.
    let _ = crate::agents::cancel(app, store, agent, conversation);
    finish_turn(
        store,
        contract,
        contracts::STATUS_INTERRUPTED,
        REASON_TIMEOUT,
        None,
        None,
    )
}

/// Minutes since the contract last changed status, which for a running turn is
/// the moment it was claimed.
fn minutes_since_update(store: &Store, contract_id: &str) -> Result<i64, String> {
    store
        .connect()?
        .query_row(
            "SELECT CAST((julianday('now') - julianday(updated_at)) * 1440 AS INTEGER)
             FROM dev_contracts WHERE id=?1",
            [contract_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())
}

/// The last assistant reply with content that the role's conversation holds
/// after the turn started. `after_sequence` is the message sequence stored when
/// the turn was claimed; a fresh conversation starts from 0.
pub(super) fn last_turn_reply(
    store: &Store,
    conversation: &str,
    after_sequence: i64,
) -> Result<Option<String>, String> {
    let connection = store.connect()?;
    let mut statement = connection
        .prepare(
            "SELECT text FROM codex_messages
             WHERE conversation_id=?1 AND role='assistant' AND sequence > ?2
             ORDER BY sequence DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map(params![conversation, after_sequence], |row| {
            row.get::<_, String>(0)
        })
        .map_err(|e| e.to_string())?;

    // SQLite's `trim` only removes spaces, so blank replies are told apart
    // here. The rows come newest first and reading stops at the first one
    // with content.
    for text in rows {
        let text = text.map_err(|e| e.to_string())?;
        if !text.trim().is_empty() {
            return Ok(Some(text));
        }
    }
    Ok(None)
}

// ---------- Judgment of a finished turn ----------

fn interrupted(reason: &str) -> TurnOutcome {
    TurnOutcome {
        to: contracts::STATUS_INTERRUPTED,
        reason: reason.to_owned(),
        last_verdict: None,
        note: None,
    }
}

fn escalated(reason: &str) -> TurnOutcome {
    TurnOutcome {
        to: contracts::STATUS_ESCALATED,
        reason: reason.to_owned(),
        last_verdict: None,
        note: None,
    }
}

/// The outcome of a turn that did not end normally, or `None` when the reply
/// decides.
fn abnormal_end_outcome(end: &TurnEnd) -> Option<TurnOutcome> {
    match end {
        TurnEnd::Completed => None,
        TurnEnd::ProviderStatus(status) => {
            Some(interrupted(&format!("{REASON_PROVIDER_PREFIX}{status}")))
        }
        TurnEnd::Unknown => Some(interrupted(REASON_PROVIDER_STATUS_UNKNOWN)),
    }
}

/// The coder judgment table. It does no IO, and the block values are mapped to
/// contract statuses one by one instead of being passed through.
pub(super) fn coder_turn_outcome(
    role_mode: &str,
    end: &TurnEnd,
    reply: &TurnReply<CoderResultBlock>,
) -> TurnOutcome {
    if let Some(outcome) = abnormal_end_outcome(end) {
        return outcome;
    }
    let block = match reply {
        TurnReply::NoReply => return interrupted(REASON_NO_REPLY),
        TurnReply::Missing => return escalated(REASON_CODER_RESULT_MISSING),
        TurnReply::Invalid(_) => return escalated(REASON_CODER_RESULT_INVALID),
        TurnReply::Parsed(block) => block,
    };

    match block.status.as_str() {
        blocks::CODER_STATUS_COMPLETED => TurnOutcome {
            // Only a triple session has a reviewer; otherwise the coder ends the contract.
            to: if role_mode == ROLE_MODE_TRIPLE {
                contracts::STATUS_QUEUED_REVIEWER
            } else {
                contracts::STATUS_COMPLETED
            },
            reason: REASON_CODER_COMPLETED.to_owned(),
            last_verdict: Some(block.status.clone()),
            note: None,
        },
        blocks::CODER_STATUS_OBJECTION => TurnOutcome {
            to: contracts::STATUS_OBJECTION,
            reason: REASON_OBJECTION.to_owned(),
            last_verdict: Some(block.status.clone()),
            note: Some(prompt_text(
                block.objection_reason.as_deref().unwrap_or_default(),
                PROMPT_TEXT_LIMIT,
            )),
        },
        _ => escalated(REASON_CODER_RESULT_INVALID),
    }
}

/// The reviewer judgment table. A dual session has no reviewer turn, so the
/// role mode is not an input.
pub(super) fn review_turn_outcome(
    end: &TurnEnd,
    reply: &TurnReply<ReviewResultBlock>,
) -> TurnOutcome {
    if let Some(outcome) = abnormal_end_outcome(end) {
        return outcome;
    }
    let block = match reply {
        TurnReply::NoReply => return interrupted(REASON_NO_REPLY),
        TurnReply::Missing => return escalated(REASON_REVIEW_RESULT_MISSING),
        TurnReply::Invalid(_) => return escalated(REASON_REVIEW_RESULT_INVALID),
        TurnReply::Parsed(block) => block,
    };

    let (to, reason) = match block.verdict.as_str() {
        blocks::VERDICT_APPROVED => (contracts::STATUS_APPROVED, REASON_REVIEW_APPROVED),
        blocks::VERDICT_CHANGES_REQUESTED => (
            contracts::STATUS_CHANGES_REQUESTED,
            REASON_REVIEW_CHANGES_REQUESTED,
        ),
        blocks::VERDICT_EVIDENCE_INSUFFICIENT => {
            (contracts::STATUS_ESCALATED, REASON_EVIDENCE_INSUFFICIENT)
        }
        _ => return escalated(REASON_REVIEW_RESULT_INVALID),
    };
    TurnOutcome {
        to,
        reason: reason.to_owned(),
        last_verdict: Some(block.verdict.clone()),
        note: None,
    }
}

fn finish_outcome(
    store: &Store,
    contract: &DevContract,
    outcome: TurnOutcome,
) -> Result<(), String> {
    finish_turn(
        store,
        contract,
        outcome.to,
        &outcome.reason,
        outcome.last_verdict.as_deref(),
        outcome.note.as_deref(),
    )
}

/// Applies one status change. `Ok(None)` from the store means the contract was
/// advanced elsewhere, so the move is given up without writing anything.
fn finish_turn(
    store: &Store,
    contract: &DevContract,
    to: &str,
    reason: &str,
    last_verdict: Option<&str>,
    note: Option<&str>,
) -> Result<(), String> {
    let change = ContractChange {
        reason,
        last_verdict,
        note,
        ..Default::default()
    };
    if contracts::transition(store, &contract.id, &contract.status, to, &change)?.is_some() {
        crate::events::emit_dev_sync();
    }
    Ok(())
}

// ---------- Step C: start one turn ----------

fn start_one_turn(app: &tauri::AppHandle, store: &Store) {
    let pending = match contracts::list_pending(store) {
        Ok(pending) => pending,
        Err(error) => return log_diagnostic("步骤 C", &error),
    };

    for contract in &pending {
        match contract.status.as_str() {
            contracts::STATUS_CHANGES_REQUESTED => {
                // Not a launch: the contract goes back to the queue and the scan continues.
                if let Err(error) = queue_rework(store, contract) {
                    log_diagnostic("步骤 C", &format!("契约 {}：{error}", contract.code));
                }
            }
            contracts::STATUS_QUEUED_REVIEWER | contracts::STATUS_QUEUED_CODER => {
                match launch_unless_blocked(app, store, contract) {
                    // One turn per tick: the send itself is the slow part.
                    Ok(true) => return,
                    Ok(false) => {}
                    Err(error) => {
                        log_diagnostic("步骤 C", &format!("契约 {}：{error}", contract.code))
                    }
                }
            }
            _ => {}
        }
    }
}

/// Starts the turn of a queued contract and tells whether it was claimed. Only
/// a coder turn can be blocked: a reviewer does not write to the project.
fn launch_unless_blocked(
    app: &tauri::AppHandle,
    store: &Store,
    contract: &DevContract,
) -> Result<bool, String> {
    let is_coder = contract.status == contracts::STATUS_QUEUED_CODER;
    if is_coder && coder_blocked(app, store, contract)? {
        return Ok(false);
    }
    launch_turn(app, store, contract)
}

/// Sends a contract whose review asked for changes back to the coder, or to
/// the architect once the rework limit is reached.
fn queue_rework(store: &Store, contract: &DevContract) -> Result<(), String> {
    let (to, reason) = if contract.rework_count < contract.max_reworks {
        (contracts::STATUS_QUEUED_CODER, REASON_REWORK)
    } else {
        (contracts::STATUS_ESCALATED, REASON_REWORK_LIMIT)
    };
    finish_turn(store, contract, to, reason, None, None)
}

/// True while anything else may write in the same working directory: a coder
/// of the project, a plain project session, a task of a group bound to the
/// project, or the session's own main conversation. Nothing is written for a
/// blocked contract; it is looked at again on the next tick.
fn coder_blocked(
    app: &tauri::AppHandle,
    store: &Store,
    contract: &DevContract,
) -> Result<bool, String> {
    if is_project_busy(store, &contract.project_id)? {
        return Ok(true);
    }

    // Asked last: reading a provider session costs more than the queries above.
    let session = store::get_session(store, &contract.session_id)?;
    main_session_active(app, store, &session)
}

/// The part of the coder's blocked check that only reads the database: a
/// running coder turn, a coder conversation that is still active, a busy plain
/// project session, or a busy group bound to the project.
pub(super) fn is_project_busy(store: &Store, project_id: &str) -> Result<bool, String> {
    let mut connection = store.connect()?;
    // `session_busy` takes a transaction. This one only reads and is dropped unchanged.
    let tx = connection.transaction().map_err(|e| e.to_string())?;

    // The store refuses a second writer when a turn is claimed. Asking first
    // keeps a waiting contract from creating a conversation row on every tick.
    let has_running_coder: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM dev_contracts WHERE project_id=?1 AND status=?2)",
            params![project_id, contracts::STATUS_RUNNING_CODER],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if has_running_coder {
        return Ok(true);
    }

    // A contract leaves `running_coder` without waiting for its coder to stop:
    // a cancel after the round budget can fail, and a session that cannot be
    // read is not cancelled at all. Whatever the contract's status is now, its
    // coder conversation counts as a writer while the provider session is active.
    let coder_conversations = text_column(
        &tx,
        "SELECT DISTINCT coder_conversation_id FROM dev_contracts
         WHERE project_id=?1 AND coder_conversation_id IS NOT NULL
         ORDER BY coder_conversation_id",
        project_id,
    )?;
    for conversation_id in &coder_conversations {
        if crate::providers::has_active_session_for_conversation(&tx, conversation_id)? {
            return Ok(true);
        }
    }

    let project_sessions = text_column(
        &tx,
        "SELECT conversation_id FROM project_sessions
         WHERE project_id=?1 AND archived=0 ORDER BY created_at, conversation_id",
        project_id,
    )?;
    for conversation_id in &project_sessions {
        if crate::project_sessions::session_busy(&tx, conversation_id)?
            || crate::delegation::has_active(store, conversation_id)?
        {
            return Ok(true);
        }
    }

    // A group session keeps the project of its parent group, and the tasks of
    // every session of a group are found through `group_sessions`.
    let groups = text_column(
        &tx,
        "SELECT conversation_id FROM chat_groups
         WHERE project_id=?1 AND parent_group_id IS NULL ORDER BY created_at, conversation_id",
        project_id,
    )?;
    for group_id in &groups {
        let has_busy_task: bool = tx
            .query_row(
                &format!(
                    "SELECT EXISTS(
                        SELECT 1 FROM group_tasks t
                        JOIN group_sessions s ON s.conversation_id=t.conversation_id
                        WHERE s.group_id=?1 AND t.status IN {BUSY_GROUP_TASK_STATUSES}
                    )"
                ),
                [group_id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if has_busy_task || crate::providers::has_active_session_for_group(&tx, group_id)? {
            return Ok(true);
        }
    }

    Ok(false)
}

/// The first column of every row of a query that takes the project id.
fn text_column(
    connection: &rusqlite::Connection,
    sql: &str,
    project_id: &str,
) -> Result<Vec<String>, String> {
    let mut statement = connection.prepare(sql).map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([project_id], |row| row.get(0))
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

/// Starts the coder or reviewer turn of one queued contract. The steps run in a
/// fixed order and any failed step ends the turn without sending. Returns
/// whether the turn was claimed, which is the point after which this tick
/// starts no other turn.
fn launch_turn(
    app: &tauri::AppHandle,
    store: &Store,
    contract: &DevContract,
) -> Result<bool, String> {
    let is_coder = contract.status == contracts::STATUS_QUEUED_CODER;
    let running = if is_coder {
        contracts::STATUS_RUNNING_CODER
    } else {
        contracts::STATUS_RUNNING_REVIEWER
    };

    // Ends a turn that cannot be started, before anything was claimed or sent.
    let refuse = |to: &str, reason: &str| -> Result<bool, String> {
        finish_turn(store, contract, to, reason, None, None).map(|()| false)
    };

    // Phase 1: the session and its project must still be usable.
    let session = store::get_session(store, &contract.session_id)?;
    let project = store::get_project(store, &contract.project_id)?;
    let is_removed = store::is_project_missing_or_removed(store, &contract.project_id)?;
    if session.archived || project.archived || is_removed {
        return refuse(contracts::STATUS_INTERRUPTED, REASON_SESSION_UNAVAILABLE);
    }

    // Phase 2: the role binding. A dual session never queues a reviewer turn.
    let role = if is_coder {
        session.roles.coder.as_ref()
    } else {
        session.roles.reviewer.as_ref()
    };
    let Some(role) = role else {
        return refuse(contracts::STATUS_INTERRUPTED, REASON_ROLE_UNBOUND);
    };

    // Phase 3: the bound agent runs the turn or nobody does.
    let Ok(kind) = crate::agents::ensure_enabled(store, &role.agent) else {
        return refuse(contracts::STATUS_INTERRUPTED, REASON_AGENT_UNAVAILABLE);
    };

    // Phase 4: the contract file is read once to make sure the role can open
    // it. Nothing is written to it.
    let workflow = fs_guard::canonical_project_root(&project.primary_root)
        .and_then(|root| fs_guard::workflow_dirs(&root).ok().flatten())
        .filter(|workflow| is_readable_contract_file(workflow, &contract.contract_rel_path));
    let Some(workflow) = workflow else {
        return refuse(contracts::STATUS_ESCALATED, REASON_CONTRACT_FILE_MISSING);
    };

    // Phase 5: the workflow configuration stored when the tree was materialized.
    let Some(config) = workflow_config(store, &contract.project_id)? else {
        return refuse(contracts::STATUS_INTERRUPTED, REASON_WORKFLOW_NOT_READY);
    };

    // Phase 6: the id of the role's conversation. The coder keeps its
    // conversation across reworks, a reviewer gets a fresh one every round.
    // The row of a new conversation is only written once the gate is held.
    let kept_conversation = if is_coder {
        contract.coder_conversation_id.clone()
    } else {
        None
    };
    let is_new_conversation = kept_conversation.is_none();
    let conversation = kept_conversation.unwrap_or_else(|| {
        let prefix = if is_coder {
            "dev-coder"
        } else {
            "dev-reviewer"
        };
        format!("{prefix}-{}", uuid::Uuid::new_v4())
    });

    // Phase 7: the reply of this turn comes after the conversation's last
    // message. A conversation without a row yet has none.
    let turn_start: i64 = store
        .connect()?
        .query_row(
            "SELECT COALESCE(MAX(sequence),0) FROM codex_messages WHERE conversation_id=?1",
            [&conversation],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;

    // The prompt only reads the database. Built here, a failure leaves the
    // contract queued instead of ending a turn that was already claimed.
    let prompt = turn_prompt(store, &config, &workflow, contract, is_coder)?;

    // Phase 8: the gate that serializes deepseek sends, held until the send returned.
    let gate = app.state::<crate::deepseek::ExecutionGate>();
    let _guard = if kind == "deepseek" {
        match gate.0.try_lock() {
            Ok(guard) => Some(guard),
            // Busy: give up this launch, the next tick tries again.
            Err(_) => return Ok(false),
        }
    } else {
        None
    };

    // A launch that waits for the gate must not leave a row behind on every
    // tick, so the row comes after the gate. It is a plain conversation,
    // neither a project session nor a dev session.
    if is_new_conversation {
        store
            .connect()?
            .execute(
                "INSERT INTO conversations(id,workspace_path) VALUES(?1,?2)",
                params![conversation, project.primary_root],
            )
            .map_err(|e| e.to_string())?;
    }

    // Phase 6a: a built-in deepseek conversation has no binding row of its own,
    // and without one its send cannot resolve the conversation. The sent row
    // must follow the conversations row, so it comes after the block above.
    if kind == "deepseek" {
        let runtime = crate::agents::binding(store, &role.agent, &conversation)?;
        if runtime == conversation {
            if let Err(error) =
                bind_builtin_agent(store, &role.agent, &conversation, &project.primary_root)
            {
                log_diagnostic(
                    "步骤 C",
                    &format!(
                        "契约 {}：内置 deepseek 的会话绑定未写入，下个 tick 重试：{error}",
                        contract.code
                    ),
                );
                return Ok(false);
            }
        }
    }

    // Phase 8a: capture the workspace tree snapshot before claiming the turn.
    // A project outside a Git repository runs without stage-1 runtime blocking
    // and records that reason on the contract (ADR 0005 section 4, ADR 0008).
    let (before_tree, non_git_note) = match snapshot::get_tree(&project.primary_root) {
        Ok(tree) => (Some(tree), None),
        Err(error) => {
            log_diagnostic(
                "步骤 C",
                &format!("契约 {}：工作区树快照跳过：{error}", contract.code),
            );
            (None, Some(snapshot::NOTE_NON_GIT_UNBLOCKED))
        }
    };

    // Phase 9: claim the turn. A lost race leaves the contract queued for the next tick.
    let claim = ContractChange {
        reason: REASON_LAUNCH,
        coder_conversation_id: is_coder.then_some(conversation.as_str()),
        reviewer_conversation_id: (!is_coder).then_some(conversation.as_str()),
        turn_start_sequence: Some(turn_start),
        baseline_tree: if is_coder {
            before_tree.as_deref()
        } else {
            None
        },
        review_before_tree: if !is_coder {
            before_tree.as_deref()
        } else {
            None
        },
        note: non_git_note,
        ..Default::default()
    };
    let claimed = contracts::transition(store, &contract.id, &contract.status, running, &claim)?;
    let Some(claimed) = claimed else {
        return Ok(false);
    };

    // Phase 10: the effort preference of this conversation, written before every send.
    let effort = crate::agents::binding(store, &role.agent, &conversation).and_then(|runtime| {
        crate::reasoning::save(store, &runtime, &kind, &role.model, role.effort.as_deref())
    });
    // From here on the contract is `running_*`, so a failure has to move it on:
    // left alone it would wait for the round budget with nothing running.
    let abandon = |reason: &str, error: &str| -> Result<bool, String> {
        let note = prompt_text(error, PROMPT_TEXT_LIMIT);
        let to = contracts::STATUS_INTERRUPTED;
        finish_turn(store, &claimed, to, reason, None, Some(&note)).map(|()| true)
    };
    if let Err(error) = effort {
        return abandon(REASON_EFFORT_REJECTED, &error);
    }

    // Phase 11: send once. A failed send is not retried.
    let sent = crate::agents::send_with_context(
        app,
        store,
        &role.agent,
        &conversation,
        &role.model,
        &prompt,
        "user",
        None,
    );
    if let Err(error) = sent {
        return abandon(REASON_SEND_FAILED, &error);
    }

    // Phase 12: tell the frontend. The gate is released when `_guard` goes out of scope.
    crate::events::emit_dev_sync();
    Ok(true)
}

/// Writes the row that lets a built-in deepseek conversation send. `binding`
/// returns the conversation itself for the built-in agents and writes nothing;
/// without this row `deepseek` cannot resolve the conversation and refuses the
/// send. All four columns are required: `workspace_path` is NOT NULL without a
/// default, and SQLite silently skips an `INSERT OR IGNORE` row that misses a
/// required column.
pub(super) fn bind_builtin_agent(
    store: &Store,
    agent: &str,
    conversation: &str,
    workspace_path: &str,
) -> Result<(), String> {
    store
        .connect()?
        .execute(
            "INSERT OR IGNORE INTO agent_sessions(agent_id,conversation_id,runtime_conversation_id,workspace_path) VALUES(?1,?2,?2,?3)",
            params![agent, conversation, workspace_path],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Tells whether the contract file is a regular text file inside the workflow
/// tree that is reached without following a link.
fn is_readable_contract_file(workflow: &Path, rel_path: &str) -> bool {
    let Ok(Some(path)) = fs_guard::existing_write_target(workflow, rel_path) else {
        return false;
    };
    matches!(
        fs_guard::read_for_mirror(&path, rel_path),
        Ok(fs_guard::MirrorRead::Text(_))
    )
}

/// The workflow configuration of the project, or `None` when the stored JSON
/// cannot be read as one (the project's tree was never materialized).
fn workflow_config(store: &Store, project_id: &str) -> Result<Option<WorkflowConfig>, String> {
    let json: Option<String> = store
        .connect()?
        .query_row(
            "SELECT workflow_config_json FROM dev_projects WHERE project_id=?1",
            [project_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    Ok(json.and_then(|json| serde_json::from_str(&json).ok()))
}

/// Builds the prompt of the turn about to be sent. The paths are absolute so
/// the role can open them from the project root; which skills exist depends on
/// the project's tier, so the renderer names them.
fn turn_prompt(
    store: &Store,
    config: &WorkflowConfig,
    workflow: &Path,
    contract: &DevContract,
    is_coder: bool,
) -> Result<String, String> {
    let workflow = workflow.to_string_lossy();
    let contract_path = format!("{workflow}/{}", contract.contract_rel_path);
    let skills = render::role_skill_paths(config);

    if !is_coder {
        let reviewer_skills: Vec<String> = skills
            .reviewer
            .iter()
            .map(|skill| format!("{workflow}/{skill}"))
            .collect();
        let coder_summary = coder_result_summary(store, contract)?;
        return Ok(reviewer_prompt(
            &contract_path,
            &reviewer_skills,
            &coder_summary,
        ));
    }

    let coder_skill = format!("{workflow}/{}", skills.coder);
    if contract.rework_count == 0 {
        return Ok(coder_first_prompt(&contract_path, &coder_skill));
    }
    // Every review round has its own conversation, so all of it is the last review.
    let review_text = match contract.reviewer_conversation_id.as_deref() {
        Some(conversation) => last_turn_reply(store, conversation, 0)?,
        None => None,
    };
    Ok(coder_rework_prompt(
        &contract_path,
        &coder_skill,
        contract.rework_count,
        review_text.as_deref().unwrap_or_default(),
    ))
}

/// The `summary` of the coder result block the review is about. The contract
/// still holds the start of the coder's turn; the reviewer's claim replaces it.
fn coder_result_summary(store: &Store, contract: &DevContract) -> Result<String, String> {
    let Some(conversation) = contract.coder_conversation_id.as_deref() else {
        return Ok(String::new());
    };
    let turn_start = contract.turn_start_sequence.unwrap_or(0);
    let reply = last_turn_reply(store, conversation, turn_start)?;

    let block = reply
        .as_deref()
        .and_then(|reply| blocks::parse_coder_result(reply).ok().flatten());
    Ok(block.map(|block| block.summary).unwrap_or_default())
}

// ---------- Prompts ----------

/// The rules every result block follows, whichever role writes it.
fn block_placement_rules() -> &'static str {
    "- 块放在回复的最后，后面不再写其他内容；同一个块里不要出现重复字段。\n\
     - 回复里如果要举例展示代码块，示例用四个反引号围起来，避免示例把真正的结果块包进去。"
}

/// What a coder turn must end its reply with. The example sits in a
/// four-backtick fence, so the block inside it is not read as a result.
fn coder_result_rules() -> String {
    format!(
        "完成后，在回复的最后输出一个 {block} 块。格式示例（示例外层用四个反引号围起来）：\n\
         ````text\n\
         ```{block}\n\
         {{\"status\":\"{completed}\",\"summary\":\"本轮改动与验证结果\"}}\n\
         ```\n\
         ````\n\
         - status 取 \"{completed}\" 或 \"{objection}\"。\n\
         - summary 说明本轮改动与验证结果，不超过 {limit_kib} KiB（字节）。\n\
         - objection_reason 只在 status 为 \"{objection}\" 时给出，写明需要 Architect 答复的问题，不超过 {limit_kib} KiB（字节）。\n\
         {placement}",
        block = blocks::CODER_RESULT_BLOCK,
        completed = blocks::CODER_STATUS_COMPLETED,
        objection = blocks::CODER_STATUS_OBJECTION,
        limit_kib = PROMPT_TEXT_LIMIT / 1024,
        placement = block_placement_rules(),
    )
}

/// What a reviewer turn must end its reply with.
fn review_result_rules() -> String {
    format!(
        "审查结束后，在回复的最后输出一个 {block} 块。格式示例（示例外层用四个反引号围起来）：\n\
         ````text\n\
         ```{block}\n\
         {{\"verdict\":\"{approved}\",\"summary\":\"结论与依据\"}}\n\
         ```\n\
         ````\n\
         - verdict 取 \"{approved}\"、\"{changes_requested}\" 或 \"{evidence_insufficient}\"。\n\
         - summary 说明结论与依据，不超过 {limit_kib} KiB（字节）。\n\
         {placement}",
        block = blocks::REVIEW_RESULT_BLOCK,
        approved = blocks::VERDICT_APPROVED,
        changes_requested = blocks::VERDICT_CHANGES_REQUESTED,
        evidence_insufficient = blocks::VERDICT_EVIDENCE_INSUFFICIENT,
        limit_kib = PROMPT_TEXT_LIMIT / 1024,
        placement = block_placement_rules(),
    )
}

/// The prompt of a contract's first coder turn.
pub(super) fn coder_first_prompt(contract_path: &str, coder_skill: &str) -> String {
    format!(
        "你是本任务契约的 Coder：只依据契约实现、测试并填写执行报告；只修改契约写入范围内的文件；不提交、不推送；不发起审查。先读 Coder skill，再读任务契约。\n\n\
         任务契约：{contract_path}\n\
         Coder skill：{coder_skill}\n\n\
         {rules}",
        rules = coder_result_rules(),
    )
}

/// The prompt of a rework turn. `round` starts at 1; `review_text` is the
/// reviewer's last reply, cleaned and cut here before it goes to the coder.
pub(super) fn coder_rework_prompt(
    contract_path: &str,
    coder_skill: &str,
    round: u32,
    review_text: &str,
) -> String {
    format!(
        "你是本任务契约的 Coder，这是第 {round} 轮返工。按下面的审查意见修改；只修改契约写入范围内的文件；不提交、不推送；不发起审查。\n\n\
         任务契约：{contract_path}\n\
         Coder skill：{coder_skill}\n\n\
         上一轮审查回复全文：\n\
         {review_text}\n\n\
         {rules}",
        review_text = prompt_text(review_text, REVIEW_TEXT_LIMIT),
        rules = coder_result_rules(),
    )
}

/// The prompt of a review turn. One reviewer conversation takes every listed
/// review role in turn; `coder_summary` is cleaned and cut here.
pub(super) fn reviewer_prompt(
    contract_path: &str,
    reviewer_skills: &[String],
    coder_summary: &str,
) -> String {
    let skills: Vec<String> = reviewer_skills
        .iter()
        .map(|skill| format!("- {skill}"))
        .collect();
    format!(
        "你是本任务契约的 Reviewer，只读审查：不修改任何文件，不提交、不推送。依次阅读下列审查职能 skill，并由你一人依次承担这些职能：\n\
         {skills}\n\n\
         任务契约：{contract_path}\n\n\
         Coder 本轮结果摘要：\n\
         {coder_summary}\n\n\
         {rules}",
        skills = skills.join("\n"),
        coder_summary = prompt_text(coder_summary, PROMPT_TEXT_LIMIT),
        rules = review_result_rules(),
    )
}

/// Removes the ASCII control characters other than line feed and tab (NUL, ESC
/// and DEL among them), then cuts the text on a character boundary so that it
/// stays within `limit` bytes, the truncation mark included. Used for the
/// summaries, review texts and notes that go into a prompt or the event log.
pub(super) fn prompt_text(text: &str, limit: usize) -> String {
    let cleaned: String = text
        .chars()
        .filter(|character| !character.is_ascii_control() || matches!(character, '\n' | '\t'))
        .collect();
    if cleaned.len() <= limit {
        return cleaned;
    }

    let mut end = limit.saturating_sub(TRUNCATION_MARK.len_utf8());
    while !cleaned.is_char_boundary(end) {
        end -= 1;
    }
    let mut truncated = cleaned[..end].to_owned();
    truncated.push(TRUNCATION_MARK);
    truncated
}
