use crate::storage::Store;
use rusqlite::{Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};

/// Unified read-only node representing a local delegation, dev workflow contract,
/// creator governance subagent, or cross-client remote dispatch (ADR 0013).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubagentEvolutionNode {
    pub id: String,
    pub kind: String,
    pub parent_id: Option<String>,
    pub title: String,
    pub owner_label: String,
    pub agent_label: String,
    pub mode: String,
    pub status: String,
    pub patch_status: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub summary: Option<String>,
    pub context_preview: String,
}

/// Aggregated Subagent evolution snapshot for a conversation or shared collaboration group.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubagentEvolutionSnapshot {
    pub conversation_id: String,
    pub active_count: usize,
    pub total_count: usize,
    pub nodes: Vec<SubagentEvolutionNode>,
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.and_then(|s| (!s.trim().is_empty()).then(|| s.trim().to_owned()))
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    text.trim().chars().take(max_chars).collect()
}

fn is_active_status(status: &str) -> bool {
    matches!(
        status,
        "queued" | "launching" | "running" | "running_coder" | "running_reviewer"
    )
}

fn query_nodes<F>(
    conn: &Connection,
    sql: &str,
    param: &str,
    map_row: F,
) -> Result<Vec<SubagentEvolutionNode>, String>
where
    F: FnMut(&Row<'_>) -> rusqlite::Result<SubagentEvolutionNode>,
{
    let mut st = conn.prepare(sql).map_err(|e| e.to_string())?;
    let rows = st.query_map([param], map_row).map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

fn map_delegation_row(r: &Row<'_>) -> rusqlite::Result<SubagentEvolutionNode> {
    let (ag, md, inst, raw_mode): (String, String, String, String) =
        (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
    let title = inst
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| truncate_chars(line, 72))
        .unwrap_or_else(|| format!("委派给 {ag}"));
    let agent_label = non_empty(Some(md)).map_or_else(|| ag.clone(), |m| format!("{ag} ({m})"));
    Ok(SubagentEvolutionNode {
        id: r.get(0)?,
        kind: "delegation".into(),
        parent_id: None,
        title,
        owner_label: "本机".into(),
        agent_label,
        mode: non_empty(Some(raw_mode)).unwrap_or_else(|| "read".into()),
        status: r.get(5)?,
        patch_status: None,
        started_at: r.get(8)?,
        finished_at: non_empty(r.get(9)?),
        summary: non_empty(r.get(6)?).or(non_empty(r.get(7)?)),
        context_preview: truncate_chars(&inst, 200),
    })
}

fn map_contract_row(r: &Row<'_>) -> rusqlite::Result<SubagentEvolutionNode> {
    let (code, title, rel, status, reworks): (String, String, String, String, u32) =
        (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?);
    let rev_turn = matches!(status.as_str(), "queued_reviewer" | "running_reviewer");
    let (arch, coder, rev) = (
        non_empty(r.get(10)?),
        non_empty(r.get(11)?),
        non_empty(r.get(12)?),
    );
    let agent_label = if rev_turn {
        rev.or(coder).or(arch).unwrap_or_else(|| "reviewer".into())
    } else {
        coder.or(arch).unwrap_or_else(|| "coder".into())
    };
    let done = matches!(
        status.as_str(),
        "approved" | "completed" | "interrupted" | "cancelled"
    );
    let updated: String = r.get(9)?;
    let summary = match (non_empty(r.get(6)?), non_empty(r.get(7)?)) {
        (Some(v), Some(n)) => Some(format!("[{v}] {n}")),
        (v, n) => v.or(n),
    };
    Ok(SubagentEvolutionNode {
        id: r.get(0)?,
        kind: "dev_contract".into(),
        parent_id: None,
        title: non_empty(Some(code)).map_or_else(|| title.clone(), |c| format!("{c} · {title}")),
        owner_label: "本机".into(),
        agent_label,
        mode: if rev_turn { "review" } else { "write" }.into(),
        status,
        patch_status: None,
        started_at: r.get(8)?,
        finished_at: done.then(|| non_empty(Some(updated))).flatten(),
        summary,
        context_preview: if reworks > 0 {
            format!("{rel}（返工 {reworks} 次）")
        } else {
            rel
        },
    })
}

fn map_subagent_run_row(r: &Row<'_>) -> rusqlite::Result<SubagentEvolutionNode> {
    Ok(SubagentEvolutionNode {
        id: r.get(0)?,
        kind: r.get(2)?,
        parent_id: non_empty(r.get(1)?),
        title: r.get(3)?,
        owner_label: r.get(4)?,
        agent_label: r.get(5)?,
        mode: r.get(6)?,
        status: r.get(7)?,
        patch_status: non_empty(r.get(13)?),
        started_at: r.get(11)?,
        finished_at: non_empty(r.get(12)?),
        summary: non_empty(r.get(9)?).or(non_empty(r.get(10)?)),
        context_preview: r.get(8)?,
    })
}

const DELEGATION_SQL: &str = "SELECT id, worker_agent, worker_model, instruction, mode, status, \
    summary, error, created_at, finished_at FROM delegated_tasks WHERE parent_conversation_id = ?1";
const CONTRACT_SQL: &str = "SELECT c.id, c.code, c.title, c.contract_rel_path, c.status, \
    c.rework_count, c.last_verdict, c.note, c.created_at, c.updated_at, s.architect_agent, \
    s.coder_agent, s.reviewer_agent FROM dev_contracts c LEFT JOIN dev_sessions s \
    ON s.conversation_id = c.session_id WHERE c.session_id = ?1";
const SUBAGENT_RUN_SQL: &str = "SELECT r.id, r.parent_id, r.run_kind, r.title, r.owner_label, \
    r.agent_label, r.mode, r.status, r.context_preview, r.summary, r.error, r.started_at, \
    r.finished_at, (SELECT p.status FROM relay_patch_streams p WHERE p.group_id = r.group_id \
    AND r.id LIKE 'remote-env-%' AND (p.envelope_id = SUBSTR(r.id, 12) \
    OR (r.envelope_id IS NOT NULL AND p.envelope_id = r.envelope_id)) \
    ORDER BY p.created_at DESC, p.id DESC LIMIT 1) FROM subagent_runs r WHERE r.group_id = ?1";

/// Builds a unified chronological evolution snapshot across local delegations, dev contracts,
/// creator governance Subagent runs, and cross-client remote dispatches.
pub fn build_evolution_snapshot(
    store: &Store,
    conversation_id: &str,
) -> Result<SubagentEvolutionSnapshot, String> {
    let cid = conversation_id.trim();
    if cid.is_empty() {
        return Err("会话 ID 不能为空。".into());
    }
    let conn = store.connect()?;
    let gid = conn
        .query_row(
            "SELECT COALESCE(parent_group_id, conversation_id) FROM chat_groups WHERE conversation_id = ?1",
            [cid],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .unwrap_or_else(|| cid.to_owned());
    let mut nodes = query_nodes(&conn, DELEGATION_SQL, cid, map_delegation_row)?;
    nodes.extend(query_nodes(&conn, CONTRACT_SQL, cid, map_contract_row)?);
    nodes.extend(query_nodes(
        &conn,
        SUBAGENT_RUN_SQL,
        &gid,
        map_subagent_run_row,
    )?);
    nodes.sort_by(|a, b| {
        a.started_at
            .cmp(&b.started_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    let active_count = nodes.iter().filter(|n| is_active_status(&n.status)).count();
    let total_count = nodes.len();
    Ok(SubagentEvolutionSnapshot {
        conversation_id: cid.to_owned(),
        active_count,
        total_count,
        nodes,
    })
}
