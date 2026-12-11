use super::http::RelayTransport;
use super::store::{load_group_status, require_active_account};
use crate::relay_protocol::PublishEventRequest;
use crate::storage::Store;
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Controlled status values allowed on collaborative Idea board cards.
const ALLOWED_IDEA_STATUSES: &[&str] = &["inbox", "discussing", "scheduled", "archived"];

/// Collaborative Idea board card scoped strictly to a single `group_id`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GroupIdea {
    pub id: String,
    pub group_id: String,
    pub title: String,
    pub summary: String,
    pub status: String,
    pub author_label: String,
    pub linked_outline_slug: Option<String>,
    pub updated_at: String,
}

/// Structured mutation parsed from a fenced ```` ```agentcrew-idea ```` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdeaBlockAction {
    pub action: String,
    pub id: Option<String>,
    pub title: Option<String>,
    pub summary: String,
    pub status: String,
    pub linked_outline_slug: Option<String>,
}

/// Extracts structured ```` ```agentcrew-idea ```` JSON blocks (single object, array, or NDJSON).
pub fn parse_idea_blocks(text: &str) -> Vec<IdeaBlockAction> {
    let mut blocks = Vec::new();
    let mut fence: Option<(u8, usize, bool)> = None;
    let mut buf = String::new();
    for raw in text.lines() {
        let t = raw.trim_start();
        match fence {
            None if !t.starts_with('>') => {
                if let Some(m @ (b'`' | b'~')) = t.as_bytes().first().copied() {
                    let w = t.bytes().take_while(|&b| b == m).count();
                    if w >= 3 && !(m == b'`' && t[w..].contains('`')) {
                        fence = Some((m, w, t[w..].trim().eq_ignore_ascii_case("agentcrew-idea")));
                        buf.clear();
                    }
                }
            }
            Some((om, ow, hit)) => {
                let w = t.bytes().take_while(|&b| b == om).count();
                if t.as_bytes().first().copied() == Some(om) && w >= ow && t[w..].trim().is_empty()
                {
                    fence = None;
                    if hit {
                        blocks.push(std::mem::take(&mut buf));
                    }
                } else if hit {
                    buf.push_str(raw);
                    buf.push('\n');
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for body in blocks.iter().map(|b| b.trim()).filter(|b| !b.is_empty()) {
        let mut vals = Vec::new();
        for item in serde_json::Deserializer::from_str(body).into_iter::<Value>() {
            match item {
                Ok(Value::Array(arr)) => vals.extend(arr),
                Ok(v @ Value::Object(_)) => vals.push(v),
                _ => break,
            }
        }
        if vals.is_empty() && !body.starts_with('[') {
            vals.extend(
                body.lines()
                    .filter_map(|l| serde_json::from_str(l.trim()).ok()),
            );
        }
        out.extend(vals.iter().filter_map(decode_idea_value));
    }
    out
}

fn opt_str(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn decode_idea_value(v: &Value) -> Option<IdeaBlockAction> {
    let act = v
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("upsert")
        .trim();
    let action = if act.is_empty()
        || matches!(
            act.to_ascii_lowercase().as_str(),
            "upsert" | "add" | "update"
        ) {
        "upsert".to_owned()
    } else if matches!(act.to_ascii_lowercase().as_str(), "delete" | "remove") {
        "delete".to_owned()
    } else {
        return None;
    };
    let (id, title) = (opt_str(v, "id"), opt_str(v, "title"));
    if (action == "upsert" && title.is_none())
        || (action == "delete" && id.is_none() && title.is_none())
    {
        return None;
    }
    let st = v.get("status").and_then(Value::as_str).unwrap_or("").trim();
    let status = if ALLOWED_IDEA_STATUSES.contains(&st) {
        st
    } else {
        "inbox"
    }
    .to_owned();
    let summary = v
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    Some(IdeaBlockAction {
        action,
        id,
        title,
        summary,
        status,
        linked_outline_slug: opt_str(v, "linked_outline_slug"),
    })
}

fn map_idea_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<GroupIdea> {
    Ok(GroupIdea {
        id: r.get(0)?,
        group_id: r.get(1)?,
        title: r.get(2)?,
        summary: r.get(3)?,
        status: r.get(4)?,
        author_label: r.get(5)?,
        linked_outline_slug: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

pub(super) fn list_group_ideas(store: &Store, raw_gid: &str) -> Result<Vec<GroupIdea>, String> {
    let gid = store.parent_group_id(raw_gid.trim())?;
    let conn = store.connect()?;
    let mut st = conn
        .prepare(
            "SELECT id, group_id, title, summary, status, author_label, linked_outline_slug, updated_at
             FROM group_ideas WHERE group_id = ?1 ORDER BY updated_at DESC, id ASC",
        )
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map([&gid], map_idea_row)
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn idea_upsert_with(
    store: &Store,
    transport: &RelayTransport,
    raw_gid: &str,
    id: Option<&str>,
    title: &str,
    summary: &str,
    status: &str,
    linked_outline_slug: Option<&str>,
) -> Result<GroupIdea, String> {
    let gid = store.parent_group_id(raw_gid.trim())?;
    let (title, status) = (title.trim(), status.trim());
    if title.is_empty() {
        return Err("Idea 标题不能为空。".into());
    }
    if !ALLOWED_IDEA_STATUSES.contains(&status) {
        return Err("Idea 状态仅支持 inbox、discussing、scheduled 或 archived。".into());
    }
    let binding = load_group_status(store, &gid)?;
    let acct = binding
        .as_ref()
        .and_then(|b| require_active_account(store, &b.server_url).ok());
    let author = acct
        .as_ref()
        .map(|(h, _)| format!("@{h}"))
        .unwrap_or_else(|| "local".into());
    let idea_id = id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("idea-{}", uuid::Uuid::new_v4()));
    let outline = linked_outline_slug.map(str::trim).filter(|s| !s.is_empty());
    let idea = {
        let conn = store.connect()?;
        if let Some(owner) = conn
            .query_row(
                "SELECT group_id FROM group_ideas WHERE id = ?1",
                [&idea_id],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
        {
            if owner != gid {
                return Err("目标 Idea 不属于当前协作群聊。".into());
            }
        }
        conn.execute(
            "INSERT INTO group_ideas(id, group_id, title, summary, status, author_label, linked_outline_slug)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                 title = excluded.title, summary = excluded.summary, status = excluded.status,
                 author_label = excluded.author_label, linked_outline_slug = excluded.linked_outline_slug,
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE group_ideas.group_id = excluded.group_id",
            params![idea_id, gid, title, summary.trim(), status, author, outline],
        )
        .map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT id, group_id, title, summary, status, author_label, linked_outline_slug, updated_at
             FROM group_ideas WHERE id = ?1 AND group_id = ?2",
            params![idea_id, gid],
            map_idea_row,
        )
        .map_err(|e| e.to_string())?
    };
    if let (Some(b), Some((_, tok))) = (binding, acct) {
        let payload = json!({
            "id": idea.id, "title": idea.title, "summary": idea.summary,
            "status": idea.status, "author_label": idea.author_label,
            "linked_outline_slug": idea.linked_outline_slug,
        });
        let req = PublishEventRequest {
            event_type: "idea_upsert".into(),
            client_event_id: None,
            payload,
        };
        let _ = transport
            .publish_room_event(&b.server_url, &tok, &b.room_id, &req)
            .await;
    }
    crate::events::emit_conversation_sync(&gid);
    Ok(idea)
}

pub(super) async fn idea_delete_with(
    store: &Store,
    transport: &RelayTransport,
    raw_gid: &str,
    id: &str,
) -> Result<(), String> {
    let gid = store.parent_group_id(raw_gid.trim())?;
    let id = id.trim();
    if id.is_empty() {
        return Err("Idea 标识不能为空。".into());
    }
    store
        .connect()?
        .execute(
            "DELETE FROM group_ideas WHERE id = ?1 AND group_id = ?2",
            params![id, gid],
        )
        .map_err(|e| e.to_string())?;
    if let Some(b) = load_group_status(store, &gid)? {
        if let Ok((_, tok)) = require_active_account(store, &b.server_url) {
            let req = PublishEventRequest {
                event_type: "idea_delete".into(),
                client_event_id: None,
                payload: json!({ "id": id }),
            };
            let _ = transport
                .publish_room_event(&b.server_url, &tok, &b.room_id, &req)
                .await;
        }
    }
    crate::events::emit_conversation_sync(&gid);
    Ok(())
}

/// Applies parsed `agentcrew-idea` actions inside an existing transaction and returns event payloads.
pub(super) fn apply_parsed_ideas_in_tx(
    tx: &Transaction<'_>,
    gid: &str,
    author: &str,
    text: &str,
) -> Result<Vec<(String, Value)>, String> {
    let mut events = Vec::new();
    for act in parse_idea_blocks(text) {
        if act.action == "delete" {
            if let Some(id) = act.id {
                tx.execute(
                    "DELETE FROM group_ideas WHERE id = ?1 AND group_id = ?2",
                    params![id, gid],
                )
                .map_err(|e| e.to_string())?;
                events.push(("idea_delete".into(), json!({ "id": id })));
            } else if let Some(t) = act.title {
                tx.execute(
                    "DELETE FROM group_ideas WHERE group_id = ?1 AND title = ?2",
                    params![gid, t],
                )
                .map_err(|e| e.to_string())?;
            }
            continue;
        }
        let Some(title) = act.title else { continue };
        let existing_id: Option<String> = match act.id.as_deref() {
            Some(explicit) => Some(explicit.to_owned()),
            None => tx
                .query_row(
                    "SELECT id FROM group_ideas WHERE group_id = ?1 AND title = ?2 LIMIT 1",
                    params![gid, title],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?,
        };
        let id = existing_id.unwrap_or_else(|| format!("idea-{}", uuid::Uuid::new_v4()));
        tx.execute(
            "INSERT INTO group_ideas(id, group_id, title, summary, status, author_label, linked_outline_slug)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                 title = excluded.title, summary = excluded.summary, status = excluded.status,
                 author_label = excluded.author_label,
                 linked_outline_slug = COALESCE(excluded.linked_outline_slug, group_ideas.linked_outline_slug),
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE group_ideas.group_id = excluded.group_id",
            params![id, gid, title, act.summary, act.status, author, act.linked_outline_slug],
        )
        .map_err(|e| e.to_string())?;
        events.push((
            "idea_upsert".into(),
            json!({ "id": id, "title": title, "summary": act.summary, "status": act.status, "author_label": author, "linked_outline_slug": act.linked_outline_slug }),
        ));
    }
    Ok(events)
}
