use crate::{agents, storage::Store};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use tauri::Manager;

const AUTO_COMPACT_THRESHOLD_PERCENT: f64 = 80.0;
const COOLDOWN_MIN_TURNS: i64 = 3;

static COMPACTING_CONVERSATIONS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
static PENDING_ROLLOVER_CONTEXT: OnceLock<Mutex<HashMap<(String, String), String>>> = OnceLock::new();

fn compacting_map() -> &'static Mutex<HashMap<String, String>> {
    COMPACTING_CONVERSATIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn rollover_map() -> &'static Mutex<HashMap<(String, String), String>> {
    PENDING_ROLLOVER_CONTEXT.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn current_compacting_agent(conversation_id: &str) -> Option<String> {
    compacting_map()
        .lock()
        .ok()
        .and_then(|g| g.get(conversation_id).cloned())
}

pub fn set_compacting(conversation_id: &str, agent_id: &str) {
    if let Ok(mut guard) = compacting_map().lock() {
        guard.insert(conversation_id.to_owned(), agent_id.to_owned());
    }
    crate::events::emit_conversation_sync(conversation_id);
}

pub fn clear_compacting(conversation_id: &str) {
    if let Ok(mut guard) = compacting_map().lock() {
        guard.remove(conversation_id);
    }
    crate::events::emit_conversation_sync(conversation_id);
}

pub fn take_pending_rollover_context(conversation_id: &str, agent_id: &str) -> Option<String> {
    rollover_map()
        .lock()
        .ok()
        .and_then(|mut g| g.remove(&(conversation_id.to_owned(), agent_id.to_owned())))
}

pub fn pending_rollover_tokens(conversation_id: &str, agent_id: &str) -> Option<i64> {
    rollover_map().lock().ok().and_then(|g| {
        g.get(&(conversation_id.to_owned(), agent_id.to_owned()))
            .map(|ctx| ((ctx.len() as f64) / 3.2).round() as i64)
    })
}

fn is_in_cooldown(
    connection: &rusqlite::Connection,
    conversation_id: &str,
    agent_id: &str,
) -> Result<bool, String> {
    let last_seq: i64 = connection
        .query_row(
            "SELECT last_compacted_sequence FROM context_governance_state WHERE conversation_id=?1 AND agent_id=?2",
            params![conversation_id, agent_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .unwrap_or(0);
    if last_seq <= 0 {
        return Ok(false);
    }
    let assistant_turns_since: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM codex_messages WHERE conversation_id=?1 AND role='assistant' AND sequence>?2",
            params![conversation_id, last_seq],
            |r| r.get(0),
        )
        .unwrap_or(0);
    Ok(assistant_turns_since < COOLDOWN_MIN_TURNS)
}

pub fn get_auto_compact(store: &Store) -> Result<bool, String> {
    let val: Option<i64> = store
        .connect()?
        .query_row(
            "SELECT auto_compact_context FROM app_controls WHERE id=1",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    Ok(val.unwrap_or(1) != 0)
}

pub fn set_auto_compact(store: &Store, enabled: bool) -> Result<(), String> {
    store
        .connect()?
        .execute(
            "UPDATE app_controls SET auto_compact_context=?1 WHERE id=1",
            [if enabled { 1 } else { 0 }],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn format_tokens(n: i64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{}k", (n as f64 / 1_000.0).round() as i64)
    } else {
        n.to_string()
    }
}

fn clip_str(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_owned();
    }
    let taken: String = s.chars().take(max_chars).collect();
    format!("{taken}…")
}

fn is_substantive_summary_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed == "[历史结构化控制块已省略]" {
        return false;
    }
    if trimmed.starts_with('#')
        || trimmed.starts_with("```")
        || trimmed.starts_with("~~~")
        || trimmed
            .chars()
            .all(|c| matches!(c, '-' | '=' | '*' | '_' | ' ' | '\t'))
    {
        return false;
    }
    let cleaned = trimmed.trim_matches(|c: char| {
        matches!(
            c,
            '。' | '.' | '！' | '!' | '，' | ',' | '：' | ':' | '~' | '～' | ' '
        )
    });
    if cleaned.chars().count() < 6
        && matches!(
            cleaned.to_ascii_lowercase().as_str(),
            "好的"
                | "收到"
                | "明白"
                | "了解"
                | "没问题"
                | "可以"
                | "已收到"
                | "好的收到"
                | "ok"
                | "okay"
                | "sure"
                | "got it"
        )
    {
        return false;
    }
    true
}

fn extract_substantive_summary_line(text: &str) -> String {
    let picked: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| is_substantive_summary_line(l))
        .take(2)
        .collect();
    if picked.is_empty() {
        let fallback = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && *l != "[历史结构化控制块已省略]")
            .unwrap_or("");
        clip_str(fallback, 220)
    } else {
        clip_str(&picked.join(" "), 220)
    }
}

/// Build a structured rolling checkpoint summary from conversation messages up to `up_to_sequence`.
pub fn build_structured_summary(
    store: &Store,
    conversation_id: &str,
    up_to_sequence: Option<i64>,
) -> Result<(i64, String), String> {
    let connection = store.connect()?;
    let max_seq: i64 = match up_to_sequence {
        Some(seq) => seq,
        None => connection
            .query_row(
                "SELECT COALESCE(MAX(sequence),0) FROM codex_messages WHERE conversation_id=?1",
                [conversation_id],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?,
    };
    let mut stmt = connection
        .prepare(
            "SELECT sequence, role, agent, text
             FROM codex_messages
             WHERE conversation_id=?1 AND sequence<=?2 AND role IN ('user','assistant')
             ORDER BY sequence ASC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![conversation_id, max_seq], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    if rows.is_empty() {
        return Ok((max_seq, "（暂无可摘要的历史对话）".to_owned()));
    }

    let first_goal = rows
        .iter()
        .find(|(_, role, _, _)| role == "user")
        .map(|(_, _, _, text)| {
            let clean = crate::group_context::sanitize_history_text(text);
            clip_str(clean.trim(), 400)
        })
        .unwrap_or_else(|| "未记录".to_owned());

    let mut conclusions = Vec::new();
    let mut open_questions = Vec::new();
    let mut file_mentions = HashSet::new();

    for (_, role, agent, raw_text) in rows.iter().rev().take(24) {
        let sanitized = crate::group_context::sanitize_history_text(raw_text);
        let trimmed = sanitized.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Extract plausible file paths (containing / and an extension)
        for token in trimmed.split(|c: char| c.is_whitespace() || matches!(c, '`' | '"' | '\'' | ',' | '，' | '。' | '(' | ')' | '[' | ']')) {
            if token.contains('/') && token.contains('.') && token.len() >= 4 && token.len() <= 120 && !token.starts_with("http") {
                file_mentions.insert(token.to_owned());
            }
        }
        if role == "assistant" {
            let who = agent.as_deref().unwrap_or("助手");
            let substantive = extract_substantive_summary_line(trimmed);
            if substantive.is_empty() {
                continue;
            }
            if trimmed.contains('?') || trimmed.contains('？') || trimmed.contains("分歧") || trimmed.contains("待确认") {
                if open_questions.len() < 4 {
                    open_questions.push(format!("- [{who}] {}", clip_str(&substantive, 180)));
                }
            }
            if conclusions.len() < 6 {
                conclusions.push(format!("- [{who}] {substantive}"));
            }
        }
    }
    conclusions.reverse();
    open_questions.reverse();

    let mut files_vec: Vec<String> = file_mentions.into_iter().collect();
    files_vec.sort();
    files_vec.truncate(16);

    let mut sections = vec![
        format!("### 阶段检查点摘要（截至消息序号 {max_seq}，共 {} 条核心对话）", rows.len()),
        format!("**核心目标**：{first_goal}"),
    ];
    if !conclusions.is_empty() {
        sections.push(format!("**阶段结论与共识**：\n{}", conclusions.join("\n")));
    }
    if !open_questions.is_empty() {
        sections.push(format!("**待对齐/分歧项**：\n{}", open_questions.join("\n")));
    }
    if !files_vec.is_empty() {
        sections.push(format!("**涉及文件路径**：{}", files_vec.join("、")));
    }
    Ok((max_seq, sections.join("\n\n")))
}

pub fn ensure_checkpoint(store: &Store, conversation_id: &str) -> Result<Option<String>, String> {
    let connection = store.connect()?;
    let latest_cp_seq: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(up_to_sequence), 0) FROM context_checkpoints WHERE conversation_id=?1",
            [conversation_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let new_turns: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM codex_messages WHERE conversation_id=?1 AND sequence>?2 AND role IN ('user','assistant')",
            params![conversation_id, latest_cp_seq],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if new_turns >= 10 {
        let (max_seq, summary) = build_structured_summary(store, conversation_id, None)?;
        if max_seq > latest_cp_seq {
            connection
                .execute(
                    "INSERT INTO context_checkpoints(id, conversation_id, up_to_sequence, summary) VALUES(?1, ?2, ?3, ?4)",
                    params![format!("cp-{}", uuid::Uuid::new_v4()), conversation_id, max_seq, summary],
                )
                .map_err(|e| e.to_string())?;
        }
    }
    connection
        .query_row(
            "SELECT summary FROM context_checkpoints WHERE conversation_id=?1 ORDER BY up_to_sequence DESC LIMIT 1",
            [conversation_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())
}

#[derive(Debug, Clone, Serialize)]
pub struct CompactResult {
    pub compacted: bool,
    pub pre_tokens: i64,
    pub post_tokens: i64,
    pub mode: String,
    pub message: String,
}

fn clear_runtime_thread_id(
    store: &Store,
    conversation_id: &str,
    agent_id: &str,
) -> Result<(), String> {
    let kind = agents::provider(store, agent_id)?;
    let table = agents::session_table(&kind)?;
    let runtime = agents::binding(store, agent_id, conversation_id)?;
    let connection = store.connect()?;
    // All provider session tables define `thread_id TEXT NOT NULL UNIQUE`, so
    // resetting the underlying runtime thread must remove the row rather than
    // setting `thread_id = NULL`.
    connection
        .execute(
            &format!("DELETE FROM {table} WHERE conversation_id=?1"),
            [&runtime],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn compact_or_rollover(
    app: Option<&tauri::AppHandle>,
    store: &Store,
    conversation_id: &str,
    agent_id: &str,
    force_manual: bool,
) -> Result<CompactResult, String> {
    let connection = store.connect()?;
    let current_seq: i64 = connection
        .query_row(
            "SELECT COALESCE(MAX(sequence),0) FROM codex_messages WHERE conversation_id=?1",
            [conversation_id],
            |r| r.get(0),
        )
        .unwrap_or(0);

    if !force_manual && is_in_cooldown(&connection, conversation_id, agent_id)? {
        return Err("上下文刚整理过但占用仍超过 80%，触发冷却保护。请手动精简要求或点击「从这里分叉」开启新会话。".into());
    }

    // Measure pre_tokens
    let mut sessions = serde_json::Map::new();
    if let Some(handle) = app {
        if let Ok(sess) = agents::session(handle, store, agent_id, conversation_id) {
            sessions.insert(agent_id.to_owned(), sess);
        }
    }
    let codex_rt = app.and_then(|h| h.try_state::<crate::codex::Runtime>());
    let ctx_usage = crate::usage::conversation_context(
        store,
        conversation_id,
        &[agent_id.to_owned()],
        &sessions,
        codex_rt.as_deref(),
    )?;
    let pre_tokens = ctx_usage
        .get(agent_id)
        .and_then(|v| v.get("usedTokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);

    if let Ok(mut guard) = compacting_map().lock() {
        guard.insert(conversation_id.to_owned(), agent_id.to_owned());
    }
    crate::events::emit_conversation_sync(conversation_id);

    let result = (|| -> Result<CompactResult, String> {
        // Align with T3 Code: prefer provider-native in-place compaction when
        // available (e.g. Codex `thread/compact/start`) so the underlying
        // thread_id and runtime cache stay intact.
        let kind = agents::provider(store, agent_id)?;
        if kind == "codex" {
            if let Some(codex_rt) = app.and_then(|h| h.try_state::<crate::codex::Runtime>()) {
                let runtime_conv = agents::binding(store, agent_id, conversation_id)?;
                match codex_rt.compact_thread(store, &runtime_conv) {
                    Ok(Some(native_post_tokens)) => {
                        connection
                            .execute(
                                "INSERT INTO context_governance_state(conversation_id, agent_id, last_compacted_sequence, last_compacted_at)
                                 VALUES(?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
                                 ON CONFLICT(conversation_id, agent_id) DO UPDATE SET
                                   last_compacted_sequence=excluded.last_compacted_sequence,
                                   last_compacted_at=excluded.last_compacted_at",
                                params![conversation_id, agent_id, current_seq],
                            )
                            .map_err(|e| e.to_string())?;
                        let notice = if pre_tokens > 0 && native_post_tokens > 0 {
                            format!(
                                "已通过 Codex 原生压缩整理上下文 · {} → {} tokens（会话上下文已连续保留）",
                                format_tokens(pre_tokens),
                                format_tokens(native_post_tokens)
                            )
                        } else {
                            "已通过 Codex 原生压缩整理上下文（会话上下文已连续保留）".to_owned()
                        };
                        connection
                            .execute(
                                "INSERT INTO codex_messages(conversation_id, item_id, role, text) VALUES(?1, ?2, 'system', ?3)",
                                params![conversation_id, format!("compact-{}", uuid::Uuid::new_v4()), notice],
                            )
                            .map_err(|e| e.to_string())?;
                        return Ok(CompactResult {
                            compacted: true,
                            pre_tokens,
                            post_tokens: native_post_tokens,
                            mode: "native_compact".to_owned(),
                            message: notice,
                        });
                    }
                    Err(err) if err.contains("仍在执行") => return Err(err),
                    Ok(None) | Err(_) => {
                        // Fall back to client-side rollover when no Codex thread exists yet
                        // or when the installed Codex CLI does not support native compaction.
                    }
                }
            }
        }

        let (max_seq, summary) = build_structured_summary(store, conversation_id, None)?;
        connection
            .execute(
                "INSERT INTO context_checkpoints(id, conversation_id, up_to_sequence, summary) VALUES(?1, ?2, ?3, ?4)",
                params![format!("cp-{}", uuid::Uuid::new_v4()), conversation_id, max_seq, summary],
            )
            .map_err(|e| e.to_string())?;

        // Build recent 4 turns verbatim for rollover handoff
        let mut stmt = connection
            .prepare(
                "SELECT role, agent, text FROM codex_messages
                 WHERE conversation_id=?1 AND role IN ('user','assistant')
                 ORDER BY sequence DESC LIMIT 4",
            )
            .map_err(|e| e.to_string())?;
        let mut recent = stmt
            .query_map([conversation_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        recent.reverse();
        let recent_text = recent
            .into_iter()
            .map(|(role, who, text)| {
                let label = if role == "user" {
                    "用户".to_owned()
                } else {
                    who.unwrap_or_else(|| "助手".to_owned())
                };
                format!("[{label}]\n{}", clip_str(&text, 1200))
            })
            .collect::<Vec<_>>()
            .join("\n\n");

        let handoff_context = format!(
            "【上下文无缝轮转背景（已自动整理历史，前端记录完整保留）】\n\n{summary}\n\n### 最近几轮原文\n{recent_text}"
        );
        let post_tokens = ((handoff_context.len() as f64) / 3.2).round() as i64;

        // Clear underlying thread_id so next turn starts a fresh runtime thread with handoff_context
        clear_runtime_thread_id(store, conversation_id, agent_id)?;
        if let Ok(mut guard) = rollover_map().lock() {
            guard.insert((conversation_id.to_owned(), agent_id.to_owned()), handoff_context);
        }

        // Record cooldown state
        connection
            .execute(
                "INSERT INTO context_governance_state(conversation_id, agent_id, last_compacted_sequence, last_compacted_at)
                 VALUES(?1, ?2, ?3, strftime('%Y-%m-%dT%H:%M:%fZ','now'))
                 ON CONFLICT(conversation_id, agent_id) DO UPDATE SET
                   last_compacted_sequence=excluded.last_compacted_sequence,
                   last_compacted_at=excluded.last_compacted_at",
                params![conversation_id, agent_id, current_seq],
            )
            .map_err(|e| e.to_string())?;

        let notice = if pre_tokens > 0 {
            format!(
                "已整理上下文 · {} → {} tokens（历史记录已保留）",
                format_tokens(pre_tokens),
                format_tokens(post_tokens)
            )
        } else {
            format!(
                "已整理上下文 · 生成阶段摘要并轮转底层会话（约 {} tokens，历史记录已保留）",
                format_tokens(post_tokens)
            )
        };
        connection
            .execute(
                "INSERT INTO codex_messages(conversation_id, item_id, role, text) VALUES(?1, ?2, 'system', ?3)",
                params![conversation_id, format!("compact-{}", uuid::Uuid::new_v4()), notice],
            )
            .map_err(|e| e.to_string())?;

        Ok(CompactResult {
            compacted: true,
            pre_tokens,
            post_tokens,
            mode: "rollover".to_owned(),
            message: notice,
        })
    })();

    if let Ok(mut guard) = compacting_map().lock() {
        guard.remove(conversation_id);
    }
    crate::events::emit_conversation_sync(conversation_id);
    result
}

pub fn check_auto_compact_before_send(
    app: Option<&tauri::AppHandle>,
    store: &Store,
    conversation_id: &str,
    agent_id: &str,
) -> Result<Option<CompactResult>, String> {
    if !get_auto_compact(store).unwrap_or(true) {
        return Ok(None);
    }
    let mut sessions = serde_json::Map::new();
    if let Some(handle) = app {
        if let Ok(sess) = agents::session(handle, store, agent_id, conversation_id) {
            sessions.insert(agent_id.to_owned(), sess);
        }
    }
    let codex_rt = app.and_then(|h| h.try_state::<crate::codex::Runtime>());
    let ctx_usage = crate::usage::conversation_context(
        store,
        conversation_id,
        &[agent_id.to_owned()],
        &sessions,
        codex_rt.as_deref(),
    )?;
    let percent = ctx_usage
        .get(agent_id)
        .and_then(|v| v.get("percent"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if percent >= AUTO_COMPACT_THRESHOLD_PERCENT {
        // Cooldown prevents repeated auto-compact loops, but should never block
        // the user from sending the next message.
        let connection = store.connect()?;
        if is_in_cooldown(&connection, conversation_id, agent_id)? {
            return Ok(None);
        }
        let res = compact_or_rollover(app, store, conversation_id, agent_id, false)?;
        return Ok(Some(res));
    }
    Ok(None)
}

pub fn fork_conversation(
    store: &Store,
    agent: &str,
    project_id: Option<&str>,
    group_id: Option<&str>,
    session_id: Option<&str>,
    up_to_message_id: Option<&str>,
) -> Result<Value, String> {
    let source_conv = if let Some(g) = group_id {
        g.to_owned()
    } else if let (Some(_p), Some(s)) = (project_id, session_id) {
        s.to_owned()
    } else if let Some(s) = session_id {
        s.to_owned()
    } else {
        agents::private_conversation(store, agent, project_id)?
    };

    let connection = store.connect()?;
    let up_to_seq: Option<i64> = if let Some(msg_id) = up_to_message_id {
        connection
            .query_row(
                "SELECT sequence FROM codex_messages WHERE conversation_id=?1 AND item_id=?2",
                params![source_conv, msg_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
    } else {
        None
    };

    let (_, summary) = build_structured_summary(store, &source_conv, up_to_seq)?;
    let seed_msg = format!("【从历史会话分叉的上下文摘要】\n\n{summary}");

    if let Some(g) = group_id {
        let new_session = store.create_group_session(g, "分叉会话")?;
        let new_id = new_session.id.clone();
        connection
            .execute(
                "INSERT INTO codex_messages(conversation_id, item_id, role, text) VALUES(?1, ?2, 'system', ?3)",
                params![new_id, format!("fork-seed-{}", uuid::Uuid::new_v4()), seed_msg],
            )
            .map_err(|e| e.to_string())?;
        if let Ok(mut guard) = rollover_map().lock() {
            guard.insert((new_id.clone(), agent.to_owned()), seed_msg);
        }
        return Ok(json!({
            "kind": "group",
            "group_id": g,
            "session_id": new_id,
        }));
    }

    if let Some(p) = project_id {
        let new_session = store.create_project_session(p, "分叉会话")?;
        let new_id = new_session.id.clone();
        connection
            .execute(
                "INSERT INTO codex_messages(conversation_id, item_id, role, text) VALUES(?1, ?2, 'system', ?3)",
                params![new_id, format!("fork-seed-{}", uuid::Uuid::new_v4()), seed_msg],
            )
            .map_err(|e| e.to_string())?;
        if let Ok(mut guard) = rollover_map().lock() {
            guard.insert((new_id.clone(), agent.to_owned()), seed_msg);
        }
        return Ok(json!({
            "kind": "project",
            "project_id": p,
            "session_id": new_id,
            "agent": agent,
        }));
    }

    let new_session = store.create_private_session(agent, "分叉会话")?;
    let new_id = new_session.id.clone();
    connection
        .execute(
            "INSERT INTO codex_messages(conversation_id, item_id, role, text) VALUES(?1, ?2, 'system', ?3)",
            params![new_id, format!("fork-seed-{}", uuid::Uuid::new_v4()), seed_msg],
        )
        .map_err(|e| e.to_string())?;
    if let Ok(mut guard) = rollover_map().lock() {
        guard.insert((new_id.clone(), agent.to_owned()), seed_msg);
    }
    Ok(json!({
        "kind": "private",
        "session_id": new_id,
        "agent": agent,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_compact_setting_defaults_true_and_toggles() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("test.sqlite")).unwrap();
        assert!(get_auto_compact(&store).unwrap());
        set_auto_compact(&store, false).unwrap();
        assert!(!get_auto_compact(&store).unwrap());
    }

    #[test]
    fn checkpoint_and_cooldown_prevent_repeat_compact_loop() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("test.sqlite")).unwrap();
        let conn = store.connect().unwrap();
        let conv = "conv-test";
        conn.execute(
            "INSERT INTO conversations(id, workspace_path) VALUES(?1, ?2)",
            params![conv, dir.path().to_str().unwrap()],
        )
        .unwrap();
        for i in 1..=12 {
            let role = if i % 2 == 1 { "user" } else { "assistant" };
            conn.execute(
                "INSERT INTO codex_messages(conversation_id, item_id, role, text, agent) VALUES(?1, ?2, ?3, ?4, 'codex')",
                params![conv, format!("m-{i}"), role, format!("Message {i} touching src/lib.rs")],
            )
            .unwrap();
        }
        let cp = ensure_checkpoint(&store, conv).unwrap();
        assert!(cp.is_some());
        assert!(cp.unwrap().contains("src/lib.rs"));

        // First manual compact succeeds and records cooldown state
        let res = compact_or_rollover(None, &store, conv, "codex", true).unwrap();
        assert!(res.compacted);

        // Immediate auto compact without 3 new assistant turns hits cooldown
        let err = compact_or_rollover(None, &store, conv, "codex", false).unwrap_err();
        assert!(err.contains("冷却保护"));
    }

    #[test]
    fn gemini_rollover_resets_stale_usage_and_cooldown_does_not_block_send() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("test.sqlite")).unwrap();
        let conn = store.connect().unwrap();
        let conv = "conv-gemini-rollover";
        conn.execute(
            "INSERT OR IGNORE INTO agents(id, display_name, provider_kind, runtime_kind, registration_state, availability, enabled)
             VALUES('gemini', 'Gemini', 'gemini', 'gemini-acp', 'active', 'ready', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversations(id, workspace_path) VALUES(?1, ?2)",
            params![conv, dir.path().to_str().unwrap()],
        )
        .unwrap();
        for i in 1..=6 {
            let role = if i % 2 == 1 { "user" } else { "assistant" };
            conn.execute(
                "INSERT INTO codex_messages(conversation_id, item_id, role, text, agent) VALUES(?1, ?2, ?3, ?4, 'gemini')",
                params![conv, format!("gm-{i}"), role, format!("Gemini turn {i}")],
            )
            .unwrap();
        }
        // Record a pre-compaction usage row exceeding 80% of Gemini's 1M context window
        conn.execute(
            "INSERT INTO usage_records(id, agent_id, provider_kind, model, conversation_id, scope_kind, input_tokens, output_tokens, cached_tokens, cost_usd, status, created_at)
             VALUES('u-pre', 'gemini', 'gemini', 'gemini-3-pro', ?1, 'private', 100000, 10000, 800000, 0.5, 'completed', unixepoch() - 60)",
            params![conv],
        )
        .unwrap();

        // First send triggers auto-compact rollover
        let first = check_auto_compact_before_send(None, &store, conv, "gemini")
            .unwrap()
            .expect("should auto-compact when usage >= 80%");
        assert!(first.compacted);
        assert_eq!(first.mode, "rollover");

        // After rollover, stale pre-compaction usage row is ignored (uses pending rollover estimate)
        let sessions = serde_json::Map::new();
        let ctx_after = crate::usage::conversation_context(
            &store,
            conv,
            &["gemini".to_owned()],
            &sessions,
            None,
        )
        .unwrap();
        let pct_after = ctx_after["gemini"]["percent"].as_f64().unwrap();
        assert!(pct_after < 5.0, "expected low percent after rollover, got {pct_after}");

        // Consume rollover context as if the turn started, then failed without new usage
        let _ = take_pending_rollover_context(conv, "gemini");
        let ctx_after_failed_turn = crate::usage::conversation_context(
            &store,
            conv,
            &["gemini".to_owned()],
            &sessions,
            None,
        )
        .unwrap();
        assert_eq!(ctx_after_failed_turn["gemini"]["percent"].as_f64().unwrap(), 0.0);

        // Even if a new post-compact usage record is still >= 80% during cooldown,
        // check_auto_compact_before_send skips auto-compact instead of blocking send.
        conn.execute(
            "INSERT INTO usage_records(id, agent_id, provider_kind, model, conversation_id, scope_kind, input_tokens, output_tokens, cached_tokens, cost_usd, status, created_at)
             VALUES('u-post', 'gemini', 'gemini', 'gemini-3-pro', ?1, 'private', 100000, 10000, 800000, 0.5, 'completed', unixepoch() + 60)",
            params![conv],
        )
        .unwrap();
        let second = check_auto_compact_before_send(None, &store, conv, "gemini").unwrap();
        assert!(second.is_none(), "cooldown should skip auto-compact without error");
    }

    #[test]
    fn structured_summary_strips_control_blocks_and_skips_greetings_and_headings() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("test.sqlite")).unwrap();
        let conn = store.connect().unwrap();
        let conv = "conv-summary-quality";
        conn.execute(
            "INSERT INTO conversations(id, workspace_path) VALUES(?1, ?2)",
            params![conv, dir.path().to_str().unwrap()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO codex_messages(conversation_id, item_id, role, text, agent) VALUES(?1, 'u1', 'user', '重构上下文构建器', 'codex')",
            [conv],
        )
        .unwrap();
        let reply = "# 排查报告\n---\n好的！\n收到。\n已将上下文输出改为时间正序并过滤历史控制块。\n补充说明：数据库原始记录保持不变。\n```agentcrew-dispatch\n{\"to\":\"deepseek\",\"instruction\":\"不要出现在摘要里\"}\n```";
        conn.execute(
            "INSERT INTO codex_messages(conversation_id, item_id, role, text, agent) VALUES(?1, 'a1', 'assistant', ?2, 'codex')",
            params![conv, reply],
        )
        .unwrap();

        let (_, summary) = build_structured_summary(&store, conv, None).unwrap();
        assert!(summary.contains("已将上下文输出改为时间正序并过滤历史控制块。"));
        assert!(!summary.contains("不要出现在摘要里"));
        assert!(!summary.contains("agentcrew-dispatch"));
        assert!(!summary.contains("- [codex] # 排查报告"));
        assert!(!summary.contains("- [codex] 好的"));
    }
}
