//! Stored state of the task contracts of dev sessions: one row per contract,
//! an append-only log of its status changes, and how far each session's main
//! conversation has been scanned for contract blocks.
//!
//! Every status change is one `Immediate` transaction that writes the contract
//! row and its event together. Nothing here sends a message, starts a
//! conversation or reads the contract file.

use super::fs_guard;
use super::store::ROLE_MODE_SINGLE;
use crate::storage::Store;
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::Serialize;

/// Waits for the user to confirm it; nothing runs before that.
pub(super) const STATUS_DRAFT: &str = "draft";
pub(super) const STATUS_QUEUED_CODER: &str = "queued_coder";
pub(super) const STATUS_RUNNING_CODER: &str = "running_coder";
pub(super) const STATUS_OBJECTION: &str = "objection";
pub(super) const STATUS_BLOCKED: &str = "blocked";
pub(super) const STATUS_QUEUED_REVIEWER: &str = "queued_reviewer";
pub(super) const STATUS_RUNNING_REVIEWER: &str = "running_reviewer";
pub(super) const STATUS_CHANGES_REQUESTED: &str = "changes_requested";
pub(super) const STATUS_APPROVED: &str = "approved";
pub(super) const STATUS_COMPLETED: &str = "completed";
pub(super) const STATUS_ESCALATED: &str = "escalated_to_architect";
pub(super) const STATUS_INTERRUPTED: &str = "interrupted";
pub(super) const STATUS_CANCELLED: &str = "cancelled";

/// Statuses in which the orchestrator still has work to do without a person.
const PENDING_STATUSES: &str =
    "('queued_coder','running_coder','queued_reviewer','running_reviewer','changes_requested')";

const REASON_CREATED: &str = "created";
const REASON_REVISED: &str = "revised";
/// The app restarted while a role's turn was running.
const REASON_RESTART: &str = "restart";
const REASON_MANUAL_RETRY: &str = "manual_retry";

const CODE_PREFIX: char = 'T';
/// A code is `T` plus a number, like the `-T<n>` suffix of a contract file
/// name. Four digits allow `T1` to `T9999`, more contracts than one session is
/// expected to hold, so the cap only rejects a malformed code.
const MAX_CODE_DIGITS: usize = 4;
/// A title is a one-line label of the contract, not its content. The limit is
/// the one named in the error message the user sees.
const MAX_TITLE_CHARS: usize = 80;
/// A contract names a handful of paths. The cap only stops a malformed block
/// from storing an arbitrarily long list.
const MAX_ALLOWED_PATHS: usize = 64;

const CONTRACT_MISSING_ERROR: &str = "契约不存在。";
const DUPLICATE_CODE_ERROR: &str = "本会话已存在相同编号的契约。";
const WRITER_BUSY_ERROR: &str = "同一项目已有正在写入的契约。";

/// Same format as the column defaults of `created_at` and `updated_at`.
const NOW_SQL: &str = "strftime('%Y-%m-%dT%H:%M:%fZ','now')";

const CONTRACT_SELECT: &str =
    "SELECT id, session_id, project_id, code, title, contract_rel_path, allowed_paths_json,
        status, rework_count, max_reworks, coder_conversation_id, reviewer_conversation_id,
        turn_start_sequence, baseline_tree, latest_tree, review_before_tree, review_after_tree,
        violations_json, last_verdict, note, created_at, updated_at
     FROM dev_contracts";

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DevContract {
    pub id: String,
    pub session_id: String,
    pub project_id: String,
    pub code: String,
    pub title: String,
    /// Relative to `.agentcrew/workflow/`, '/' separated.
    pub contract_rel_path: String,
    pub allowed_paths: Vec<String>,
    pub status: String,
    pub rework_count: u32,
    pub max_reworks: u32,
    pub coder_conversation_id: Option<String>,
    pub reviewer_conversation_id: Option<String>,
    pub turn_start_sequence: Option<i64>,
    pub baseline_tree: Option<String>,
    pub latest_tree: Option<String>,
    pub review_before_tree: Option<String>,
    pub review_after_tree: Option<String>,
    pub violations: Vec<String>,
    pub last_verdict: Option<String>,
    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

pub(super) struct NewContract<'a> {
    pub code: &'a str,
    pub title: &'a str,
    pub contract_rel_path: &'a str,
    pub allowed_paths: &'a [String],
}

/// Columns written together with a status change. `None` leaves a column as it is.
#[derive(Default)]
pub(super) struct ContractChange<'a> {
    pub reason: &'a str,
    pub coder_conversation_id: Option<&'a str>,
    pub reviewer_conversation_id: Option<&'a str>,
    pub turn_start_sequence: Option<i64>,
    pub baseline_tree: Option<&'a str>,
    pub latest_tree: Option<&'a str>,
    pub review_before_tree: Option<&'a str>,
    pub review_after_tree: Option<&'a str>,
    pub violations: Option<&'a [String]>,
    pub last_verdict: Option<&'a str>,
    pub note: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DevContractEvent {
    pub from_status: Option<String>,
    pub to_status: String,
    pub rework_count: u32,
    pub reason: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ContractScan {
    /// `codex_messages.sequence` of the last main-conversation reply that was looked at.
    pub last_sequence: i64,
    /// Why the last contract block was not accepted, shown to the user.
    pub last_error: Option<String>,
}

/// The editable fields of a contract as they are stored.
struct ContractFields<'a> {
    title: &'a str,
    contract_rel_path: &'a str,
    allowed_paths_json: String,
}

/// The only place that says which status may follow which. Going back to
/// `draft` is not listed: that happens through `revise_contract` alone.
fn is_allowed(from: &str, to: &str) -> bool {
    match from {
        STATUS_DRAFT => matches!(to, STATUS_QUEUED_CODER | STATUS_CANCELLED),
        STATUS_QUEUED_CODER => matches!(
            to,
            STATUS_RUNNING_CODER | STATUS_INTERRUPTED | STATUS_ESCALATED | STATUS_CANCELLED
        ),
        STATUS_RUNNING_CODER => matches!(
            to,
            STATUS_QUEUED_REVIEWER
                | STATUS_COMPLETED
                | STATUS_OBJECTION
                | STATUS_BLOCKED
                | STATUS_ESCALATED
                | STATUS_INTERRUPTED
                | STATUS_CANCELLED
        ),
        STATUS_OBJECTION => matches!(to, STATUS_QUEUED_CODER | STATUS_CANCELLED),
        STATUS_BLOCKED => matches!(
            to,
            STATUS_QUEUED_CODER
                | STATUS_QUEUED_REVIEWER
                | STATUS_COMPLETED
                | STATUS_ESCALATED
                | STATUS_CANCELLED
        ),
        STATUS_QUEUED_REVIEWER => matches!(
            to,
            STATUS_RUNNING_REVIEWER | STATUS_INTERRUPTED | STATUS_ESCALATED | STATUS_CANCELLED
        ),
        STATUS_RUNNING_REVIEWER => matches!(
            to,
            STATUS_APPROVED
                | STATUS_CHANGES_REQUESTED
                | STATUS_BLOCKED
                | STATUS_ESCALATED
                | STATUS_INTERRUPTED
                | STATUS_CANCELLED
        ),
        STATUS_CHANGES_REQUESTED => matches!(to, STATUS_QUEUED_CODER | STATUS_ESCALATED),
        STATUS_ESCALATED => matches!(to, STATUS_QUEUED_CODER | STATUS_APPROVED | STATUS_CANCELLED),
        STATUS_INTERRUPTED => matches!(
            to,
            STATUS_QUEUED_CODER | STATUS_QUEUED_REVIEWER | STATUS_ESCALATED | STATUS_CANCELLED
        ),
        _ => false,
    }
}

/// A contract can be revised while no role is working on it and it has not
/// reached a final status.
fn is_revisable(status: &str) -> bool {
    matches!(
        status,
        STATUS_DRAFT
            | STATUS_QUEUED_CODER
            | STATUS_OBJECTION
            | STATUS_BLOCKED
            | STATUS_ESCALATED
            | STATUS_INTERRUPTED
    )
}

fn validate_code(code: &str) -> Result<&str, String> {
    let code = code.trim();
    let digits = code.strip_prefix(CODE_PREFIX).unwrap_or_default();
    let has_valid_number = (1..=MAX_CODE_DIGITS).contains(&digits.len())
        && digits.bytes().all(|byte| byte.is_ascii_digit());
    if !has_valid_number {
        return Err("契约编号格式无效。".into());
    }
    Ok(code)
}

fn validate_title(title: &str) -> Result<&str, String> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
        return Err("契约标题请填写 1–80 个字。".into());
    }
    Ok(title)
}

fn validate_contract_rel_path(rel_path: &str) -> Result<&str, String> {
    let is_contract_file = fs_guard::safe_rel_path(rel_path).is_ok()
        && rel_path.starts_with(fs_guard::AGENT_RECORD_DIR)
        && rel_path.ends_with(fs_guard::MARKDOWN_EXTENSION);
    if !is_contract_file {
        return Err("契约文件路径无效。".into());
    }
    Ok(rel_path)
}

/// Returns the paths as they are stored: trimmed and without one trailing '/',
/// in the order given.
fn normalize_allowed_paths(paths: &[String]) -> Result<Vec<String>, String> {
    let invalid = || "契约允许修改的路径无效。".to_owned();
    if paths.len() > MAX_ALLOWED_PATHS {
        return Err(invalid());
    }

    paths
        .iter()
        .map(|path| {
            let path = path.trim();
            let path = path.strip_suffix('/').unwrap_or(path);
            fs_guard::safe_rel_path(path)
                .map(|_| path.to_owned())
                .map_err(|_| invalid())
        })
        .collect()
}

fn validate_fields<'a>(new: &NewContract<'a>) -> Result<ContractFields<'a>, String> {
    let title = validate_title(new.title)?;
    let contract_rel_path = validate_contract_rel_path(new.contract_rel_path)?;
    let allowed_paths = normalize_allowed_paths(new.allowed_paths)?;
    let allowed_paths_json = serde_json::to_string(&allowed_paths).map_err(|e| e.to_string())?;

    Ok(ContractFields {
        title,
        contract_rel_path,
        allowed_paths_json,
    })
}

/// A list that cannot be parsed is an error instead of an empty list, so a
/// damaged row never reads as "no paths allowed" or "no violations".
fn string_list_from_json(json: &str, column: &str) -> Result<Vec<String>, String> {
    serde_json::from_str(json).map_err(|_| format!("契约数据损坏：{column}"))
}

/// The outer error is the database's; the inner one reports a damaged JSON column.
fn contract_from_row(row: &Row<'_>) -> rusqlite::Result<Result<DevContract, String>> {
    let allowed_paths_json: String = row.get(6)?;
    let violations_json: String = row.get(17)?;
    let lists = string_list_from_json(&allowed_paths_json, "allowed_paths_json").and_then(
        |allowed_paths| {
            let violations = string_list_from_json(&violations_json, "violations_json")?;
            Ok((allowed_paths, violations))
        },
    );
    let (allowed_paths, violations) = match lists {
        Ok(lists) => lists,
        Err(error) => return Ok(Err(error)),
    };

    Ok(Ok(DevContract {
        id: row.get(0)?,
        session_id: row.get(1)?,
        project_id: row.get(2)?,
        code: row.get(3)?,
        title: row.get(4)?,
        contract_rel_path: row.get(5)?,
        allowed_paths,
        status: row.get(7)?,
        rework_count: row.get(8)?,
        max_reworks: row.get(9)?,
        coder_conversation_id: row.get(10)?,
        reviewer_conversation_id: row.get(11)?,
        turn_start_sequence: row.get(12)?,
        baseline_tree: row.get(13)?,
        latest_tree: row.get(14)?,
        review_before_tree: row.get(15)?,
        review_after_tree: row.get(16)?,
        violations,
        last_verdict: row.get(18)?,
        note: row.get(19)?,
        created_at: row.get(20)?,
        updated_at: row.get(21)?,
    }))
}

fn read_contract(connection: &Connection, id: &str) -> Result<DevContract, String> {
    connection
        .query_row(
            &format!("{CONTRACT_SELECT} WHERE id=?1"),
            [id],
            contract_from_row,
        )
        .optional()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| CONTRACT_MISSING_ERROR.to_owned())?
}

fn query_contracts(
    connection: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<DevContract>, String> {
    let mut statement = connection.prepare(sql).map_err(|e| e.to_string())?;
    let rows = statement
        .query_map(params, contract_from_row)
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?
        .into_iter()
        .collect()
}

fn insert_event(
    connection: &Connection,
    contract_id: &str,
    from_status: Option<&str>,
    to_status: &str,
    rework_count: u32,
    reason: &str,
) -> Result<(), String> {
    connection
        .execute(
            "INSERT INTO dev_contract_events(contract_id,from_status,to_status,rework_count,reason)
             VALUES(?1,?2,?3,?4,?5)",
            params![contract_id, from_status, to_status, rework_count, reason],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Moves the scan cursor of a session forward, never back, and replaces the
/// stored error with the given one.
fn write_scan(
    connection: &Connection,
    session_id: &str,
    sequence: i64,
    error: Option<&str>,
) -> Result<(), String> {
    connection
        .execute(
            &format!(
                "INSERT INTO dev_contract_scans(session_id,last_sequence,last_error)
                 VALUES(?1,?2,?3)
                 ON CONFLICT(session_id) DO UPDATE SET
                    last_sequence=MAX(last_sequence,excluded.last_sequence),
                    last_error=excluded.last_error,
                    updated_at={NOW_SQL}"
            ),
            params![session_id, sequence, error],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn is_unique_violation(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
    )
}

/// Checks the fields of a new contract without touching the database, so a
/// caller can tell a field error, which will never pass on a retry, from a
/// storage error before calling `create_contract` or `revise_contract`.
pub(super) fn validate_contract(new: &NewContract<'_>) -> Result<(), String> {
    validate_code(new.code)?;
    validate_fields(new)?;
    Ok(())
}

/// Stores a new contract as a draft. With `scanned_sequence` the session's scan
/// cursor moves in the same transaction, so one reply never creates two contracts.
pub(super) fn create_contract(
    store: &Store,
    session_id: &str,
    new: &NewContract<'_>,
    scanned_sequence: Option<i64>,
) -> Result<DevContract, String> {
    // Phase 1: validate the session and the fields before opening the write transaction.
    let mut connection = store.connect()?;
    let session: Option<(String, bool, String)> = connection
        .query_row(
            "SELECT project_id, archived, role_mode FROM dev_sessions WHERE conversation_id=?1",
            [session_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let (project_id, is_archived, role_mode) = session.ok_or("开发会话不存在。")?;
    if is_archived {
        return Err("开发会话已归档，请恢复后再派发契约。".into());
    }
    if role_mode == ROLE_MODE_SINGLE {
        return Err("单 Agent 模式由主会话直接执行，不派发契约。".into());
    }

    let code = validate_code(new.code)?;
    let fields = validate_fields(new)?;

    // Phase 2: insert the contract, its first event and the scan cursor together.
    let id = format!("ct-{}", uuid::Uuid::new_v4());
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let is_code_taken: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM dev_contracts WHERE session_id=?1 AND code=?2)",
            params![session_id, code],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())?;
    if is_code_taken {
        return Err(DUPLICATE_CODE_ERROR.into());
    }

    tx.execute(
        "INSERT INTO dev_contracts(id,session_id,project_id,code,title,contract_rel_path,
            allowed_paths_json,status)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            id,
            session_id,
            project_id,
            code,
            fields.title,
            fields.contract_rel_path,
            fields.allowed_paths_json,
            STATUS_DRAFT,
        ],
    )
    .map_err(|e| {
        if is_unique_violation(&e) {
            DUPLICATE_CODE_ERROR.to_owned()
        } else {
            e.to_string()
        }
    })?;
    insert_event(&tx, &id, None, STATUS_DRAFT, 0, REASON_CREATED)?;
    if let Some(sequence) = scanned_sequence {
        write_scan(&tx, session_id, sequence, None)?;
    }

    let contract = read_contract(&tx, &id)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(contract)
}

/// Replaces the editable fields of a contract and puts it back to draft, so the
/// user confirms the revised contract before it runs. Returns `None`, with
/// nothing written, when the contract is running, under review or finished.
pub(super) fn revise_contract(
    store: &Store,
    session_id: &str,
    new: &NewContract<'_>,
    scanned_sequence: Option<i64>,
) -> Result<Option<DevContract>, String> {
    // Phase 1: find the contract and validate the fields before opening the
    // write transaction.
    let mut connection = store.connect()?;
    let existing: Option<(String, String)> = connection
        .query_row(
            "SELECT id, status FROM dev_contracts WHERE session_id=?1 AND code=?2",
            params![session_id, new.code.trim()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let (id, status) = existing.ok_or(CONTRACT_MISSING_ERROR)?;

    let fields = validate_fields(new)?;
    if !is_revisable(&status) {
        return Ok(None);
    }

    // Phase 2: the update only applies while the status is still the one read above.
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let changed = tx
        .execute(
            &format!(
                "UPDATE dev_contracts
                 SET title=?3,contract_rel_path=?4,allowed_paths_json=?5,rework_count=0,
                    status=?6,updated_at={NOW_SQL}
                 WHERE id=?1 AND status=?2"
            ),
            params![
                id,
                status,
                fields.title,
                fields.contract_rel_path,
                fields.allowed_paths_json,
                STATUS_DRAFT,
            ],
        )
        .map_err(|e| e.to_string())?;
    if changed == 0 {
        return Ok(None);
    }
    insert_event(&tx, &id, Some(&status), STATUS_DRAFT, 0, REASON_REVISED)?;
    if let Some(sequence) = scanned_sequence {
        write_scan(&tx, session_id, sequence, None)?;
    }

    let contract = read_contract(&tx, &id)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(Some(contract))
}

pub(super) fn get_contract(store: &Store, id: &str) -> Result<DevContract, String> {
    let connection = store.connect()?;
    read_contract(&connection, id)
}

pub(super) fn list_contracts(store: &Store, session_id: &str) -> Result<Vec<DevContract>, String> {
    let connection = store.connect()?;
    query_contracts(
        &connection,
        &format!("{CONTRACT_SELECT} WHERE session_id=?1 ORDER BY created_at, id"),
        [session_id],
    )
}

pub(super) fn list_events(
    store: &Store,
    contract_id: &str,
) -> Result<Vec<DevContractEvent>, String> {
    let connection = store.connect()?;
    let mut statement = connection
        .prepare(
            "SELECT from_status, to_status, rework_count, reason, created_at
             FROM dev_contract_events WHERE contract_id=?1 ORDER BY id",
        )
        .map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([contract_id], |row| {
            Ok(DevContractEvent {
                from_status: row.get(0)?,
                to_status: row.get(1)?,
                rework_count: row.get(2)?,
                reason: row.get(3)?,
                created_at: row.get(4)?,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

/// Every contract the orchestrator still has to advance, oldest change first.
pub(super) fn list_pending(store: &Store) -> Result<Vec<DevContract>, String> {
    let connection = store.connect()?;
    query_contracts(
        &connection,
        &format!("{CONTRACT_SELECT} WHERE status IN {PENDING_STATUSES} ORDER BY updated_at, id"),
        [],
    )
}

pub(super) fn scan_state(store: &Store, session_id: &str) -> Result<ContractScan, String> {
    let scan = store
        .connect()?
        .query_row(
            "SELECT last_sequence, last_error FROM dev_contract_scans WHERE session_id=?1",
            [session_id],
            |row| {
                Ok(ContractScan {
                    last_sequence: row.get(0)?,
                    last_error: row.get(1)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())?;
    Ok(scan.unwrap_or(ContractScan {
        last_sequence: 0,
        last_error: None,
    }))
}

pub(super) fn advance_scan(
    store: &Store,
    session_id: &str,
    sequence: i64,
    error: Option<&str>,
) -> Result<(), String> {
    let connection = store.connect()?;
    write_scan(&connection, session_id, sequence, error)
}

/// Moves a contract from `from` to `to` and logs the change. Returns `None`,
/// with nothing written, when the stored status is no longer `from`: something
/// else advanced the contract and the caller gives up.
pub(super) fn transition(
    store: &Store,
    id: &str,
    from: &str,
    to: &str,
    change: &ContractChange<'_>,
) -> Result<Option<DevContract>, String> {
    if !is_allowed(from, to) {
        return Err("契约状态迁移无效。".into());
    }
    let violations_json = change
        .violations
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| e.to_string())?;

    let mut connection = store.connect()?;
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let stored: Option<(String, u32, u32)> = tx
        .query_row(
            "SELECT project_id, rework_count, max_reworks FROM dev_contracts WHERE id=?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let (project_id, rework_count, max_reworks) = stored.ok_or(CONTRACT_MISSING_ERROR)?;

    let is_rework = from == STATUS_CHANGES_REQUESTED && to == STATUS_QUEUED_CODER;
    if is_rework && rework_count >= max_reworks {
        return Err("已达返工上限。".into());
    }
    let rework_count = if is_rework {
        rework_count + 1
    } else {
        rework_count
    };

    if to == STATUS_RUNNING_CODER {
        let has_other_writer: bool = tx
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM dev_contracts WHERE project_id=?1 AND status=?2 AND id<>?3
                )",
                params![project_id, STATUS_RUNNING_CODER, id],
                |row| row.get(0),
            )
            .map_err(|e| e.to_string())?;
        if has_other_writer {
            return Err(WRITER_BUSY_ERROR.into());
        }
    }

    let changed = tx
        .execute(
            &format!(
                "UPDATE dev_contracts
                 SET status=?3,rework_count=?4,
                    coder_conversation_id=COALESCE(?5,coder_conversation_id),
                    reviewer_conversation_id=COALESCE(?6,reviewer_conversation_id),
                    turn_start_sequence=COALESCE(?7,turn_start_sequence),
                    baseline_tree=COALESCE(?8,baseline_tree),
                    latest_tree=COALESCE(?9,latest_tree),
                    review_before_tree=COALESCE(?10,review_before_tree),
                    review_after_tree=COALESCE(?11,review_after_tree),
                    violations_json=COALESCE(?12,violations_json),
                    last_verdict=COALESCE(?13,last_verdict),
                    note=COALESCE(?14,note),
                    updated_at={NOW_SQL}
                 WHERE id=?1 AND status=?2"
            ),
            params![
                id,
                from,
                to,
                rework_count,
                change.coder_conversation_id,
                change.reviewer_conversation_id,
                change.turn_start_sequence,
                change.baseline_tree,
                change.latest_tree,
                change.review_before_tree,
                change.review_after_tree,
                violations_json,
                change.last_verdict,
                change.note,
            ],
        )
        .map_err(|e| {
            // The only unique index an update of these columns can hit is the
            // one that allows a single writer per project.
            if is_unique_violation(&e) {
                WRITER_BUSY_ERROR.to_owned()
            } else {
                e.to_string()
            }
        })?;
    if changed == 0 {
        return Ok(None);
    }
    insert_event(&tx, id, Some(from), to, rework_count, change.reason)?;

    let contract = read_contract(&tx, id)?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(Some(contract))
}

/// Tells whether the session has a contract the orchestrator still advances.
/// A draft waits for the user, so it does not count.
pub(super) fn has_pending_contract(store: &Store, session_id: &str) -> Result<bool, String> {
    store
        .connect()?
        .query_row(
            &format!(
                "SELECT EXISTS(
                    SELECT 1 FROM dev_contracts
                    WHERE session_id=?1 AND status IN {PENDING_STATUSES}
                )"
            ),
            [session_id],
            |row| row.get(0),
        )
        .map_err(|e| e.to_string())
}

/// Marks every contract whose role was running as interrupted and returns how
/// many there were. Whether such a turn finished cannot be told after a
/// restart, so nothing is sent again.
pub(super) fn interrupt_running(store: &Store) -> Result<usize, String> {
    let mut connection = store.connect()?;
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    // The events are written first, while the rows still hold the status they leave.
    tx.execute(
        "INSERT INTO dev_contract_events(contract_id,from_status,to_status,rework_count,reason)
         SELECT id,status,?3,rework_count,?4 FROM dev_contracts WHERE status IN (?1,?2)",
        params![
            STATUS_RUNNING_CODER,
            STATUS_RUNNING_REVIEWER,
            STATUS_INTERRUPTED,
            REASON_RESTART,
        ],
    )
    .map_err(|e| e.to_string())?;
    let interrupted = tx
        .execute(
            &format!(
                "UPDATE dev_contracts SET status=?3,updated_at={NOW_SQL} WHERE status IN (?1,?2)"
            ),
            params![
                STATUS_RUNNING_CODER,
                STATUS_RUNNING_REVIEWER,
                STATUS_INTERRUPTED,
            ],
        )
        .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(interrupted)
}

/// Tells whether the project currently has a contract with a running coder turn (`status = 'running_coder'`).
pub fn is_project_busy(store: &Store, project_id: &str) -> bool {
    store
        .connect()
        .ok()
        .and_then(|connection| {
            connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM dev_contracts WHERE project_id=?1 AND status=?2)",
                    params![project_id, STATUS_RUNNING_CODER],
                    |row| row.get(0),
                )
                .ok()
        })
        .unwrap_or(false)
}

/// Re-queues an interrupted contract back to the role stage (`queued_coder` or
/// `queued_reviewer`) that was running or queued before it entered `interrupted`
/// (ADR 0011 section 2).
pub(super) fn retry_interrupted_contract(
    store: &Store,
    contract_id: &str,
) -> Result<DevContract, String> {
    let contract = get_contract(store, contract_id)?;
    if contract.status != STATUS_INTERRUPTED {
        return Err("只有处于中断状态的契约才能重试。".into());
    }
    let session = super::store::get_session(store, &contract.session_id)?;
    if session.archived {
        return Err("开发会话已归档，请恢复后再重试契约。".into());
    }
    let project = super::store::get_project(store, &contract.project_id)?;
    if project.archived {
        return Err("开发项目已归档，请恢复后再重试契约。".into());
    }
    if super::store::is_project_missing_or_removed(store, &contract.project_id)? {
        return Err("关联项目不存在或已移除。".into());
    }
    let last_from: Option<String> = store
        .connect()?
        .query_row(
            "SELECT from_status FROM dev_contract_events
             WHERE contract_id=?1 AND to_status=?2
             ORDER BY id DESC LIMIT 1",
            params![contract_id, STATUS_INTERRUPTED],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .flatten();
    let target_status = match last_from.as_deref() {
        Some(STATUS_RUNNING_REVIEWER | STATUS_QUEUED_REVIEWER) => STATUS_QUEUED_REVIEWER,
        _ => STATUS_QUEUED_CODER,
    };
    transition(
        store,
        contract_id,
        STATUS_INTERRUPTED,
        target_status,
        &ContractChange {
            reason: REASON_MANUAL_RETRY,
            ..Default::default()
        },
    )?
    .ok_or_else(|| "契约状态已变化，请刷新后重试。".to_owned())
}

/// Startup recovery: no role turn survives a restart of the app.
pub fn recover(store: &Store) -> Result<(), String> {
    interrupt_running(store).map(|_| ())
}
