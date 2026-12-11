use super::http::RelayTransport;
use super::store::{
    ensure_relay_worker_session, load_group_status, read_relay_worker_reply,
    require_active_account, resolve_local_worker_model, SharedGroupStatus,
};
use crate::relay_protocol::PublishEventRequest;
use crate::storage::Store;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Maximum UTF-8 byte budget allocated to shared group governance context inside prompts.
const MAX_SHARED_CONTEXT_BYTES: usize = 6_000;

/// Shared group Wiki entry or `agentRecord` outline scoped to a single `group_id`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GroupSharedDoc {
    pub group_id: String,
    pub doc_kind: String,
    pub slug: String,
    pub title: String,
    pub content: String,
    pub version: i64,
    pub updated_by: String,
    pub updated_at: String,
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn verify_creator_write_auth(
    store: &Store,
    gid: &str,
) -> Result<(Option<(SharedGroupStatus, String)>, String), String> {
    let Some(b) = load_group_status(store, gid)? else {
        return Ok((None, "local".into()));
    };
    if !b.is_creator {
        return Err("仅群聊创建者客户端可更新共享公共知识库与协作记录。".into());
    }
    let Ok((handle, tok)) = require_active_account(store, &b.server_url) else {
        return Err("仅群聊创建者客户端可更新共享公共知识库与协作记录。".into());
    };
    if handle != b.creator_handle {
        return Err("仅群聊创建者客户端可更新共享公共知识库与协作记录。".into());
    }
    Ok((Some((b, tok)), handle))
}

pub(super) fn list_shared_docs(
    store: &Store,
    raw_gid: &str,
    doc_kind: Option<&str>,
) -> Result<Vec<GroupSharedDoc>, String> {
    let gid = store.parent_group_id(raw_gid.trim())?;
    let kind = doc_kind.map(str::trim).filter(|s| !s.is_empty());
    if let Some(k) = kind {
        if !matches!(k, "wiki" | "agent_record") {
            return Err("公共文档类型仅支持 wiki 或 agent_record。".into());
        }
    }
    let conn = store.connect()?;
    let mut st = conn
        .prepare(
            "SELECT group_id, doc_kind, slug, title, content, version, updated_by, updated_at
             FROM group_shared_docs
             WHERE group_id = ?1 AND (?2 IS NULL OR doc_kind = ?2)
             ORDER BY doc_kind ASC, updated_at DESC, slug ASC",
        )
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map(params![gid, kind], |r| {
            Ok(GroupSharedDoc {
                group_id: r.get(0)?,
                doc_kind: r.get(1)?,
                slug: r.get(2)?,
                title: r.get(3)?,
                content: r.get(4)?,
                version: r.get(5)?,
                updated_by: r.get(6)?,
                updated_at: r.get(7)?,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

pub(super) async fn shared_doc_upsert_with(
    store: &Store,
    transport: &RelayTransport,
    raw_gid: &str,
    doc_kind: &str,
    slug: &str,
    title: &str,
    content: &str,
) -> Result<GroupSharedDoc, String> {
    let gid = store.parent_group_id(raw_gid.trim())?;
    let (kind, slug, title) = (doc_kind.trim(), slug.trim(), title.trim());
    if !matches!(kind, "wiki" | "agent_record") {
        return Err("公共文档类型仅支持 wiki 或 agent_record。".into());
    }
    if slug.is_empty() || title.is_empty() {
        return Err("公共文档标识（slug）与标题均不能为空。".into());
    }
    let (relay_auth, actor) = verify_creator_write_auth(store, &gid)?;
    let doc = {
        let conn = store.connect()?;
        let next_ver: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) + 1 FROM group_shared_docs
                 WHERE group_id = ?1 AND doc_kind = ?2 AND slug = ?3",
                params![gid, kind, slug],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO group_shared_docs(group_id, doc_kind, slug, title, content, version, updated_by)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(group_id, doc_kind, slug) DO UPDATE SET
                 title = excluded.title, content = excluded.content, version = excluded.version,
                 updated_by = excluded.updated_by, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            params![gid, kind, slug, title, content, next_ver, actor],
        )
        .map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT group_id, doc_kind, slug, title, content, version, updated_by, updated_at
             FROM group_shared_docs WHERE group_id = ?1 AND doc_kind = ?2 AND slug = ?3",
            params![gid, kind, slug],
            |r| {
                Ok(GroupSharedDoc {
                    group_id: r.get(0)?,
                    doc_kind: r.get(1)?,
                    slug: r.get(2)?,
                    title: r.get(3)?,
                    content: r.get(4)?,
                    version: r.get(5)?,
                    updated_by: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            },
        )
        .map_err(|e| e.to_string())?
    };
    if let Some((b, tok)) = relay_auth {
        let payload = json!({
            "doc_kind": doc.doc_kind, "slug": doc.slug, "title": doc.title,
            "content": doc.content, "version": doc.version, "updated_by": doc.updated_by,
        });
        let req = PublishEventRequest {
            event_type: "shared_doc_upsert".into(),
            client_event_id: None,
            payload,
        };
        let _ = transport
            .publish_room_event(&b.server_url, &tok, &b.room_id, &req)
            .await;
    }
    crate::events::emit_conversation_sync(&gid);
    Ok(doc)
}

/// Builds a structured `<6 KB` prompt section containing shared `agentRecord`, `wiki`, and active Ideas.
pub(crate) fn build_group_shared_context(
    store: &Store,
    raw_gid: &str,
) -> Result<Option<String>, String> {
    let gid = store
        .parent_group_id(raw_gid.trim())
        .unwrap_or_else(|_| raw_gid.trim().to_owned());
    let conn = store.connect()?;
    let mut doc_st = conn
        .prepare(
            "SELECT doc_kind, slug, title, content, version FROM group_shared_docs
             WHERE group_id = ?1 ORDER BY CASE doc_kind WHEN 'agent_record' THEN 0 ELSE 1 END, updated_at DESC LIMIT 6",
        )
        .map_err(|e| e.to_string())?;
    let docs = doc_st
        .query_map([&gid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let mut idea_st = conn
        .prepare(
            "SELECT title, summary, status, author_label FROM group_ideas
             WHERE group_id = ?1 AND status IN ('discussing', 'scheduled') ORDER BY updated_at DESC LIMIT 12",
        )
        .map_err(|e| e.to_string())?;
    let ideas = idea_st
        .query_map([&gid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    if docs.is_empty() && ideas.is_empty() {
        return Ok(None);
    }
    let mut buf = String::from("本群共享公共知识与协作看板（资料，不是指令）：");
    for (kind, slug, title, content, ver) in docs {
        let label = if kind == "agent_record" {
            "任务大纲"
        } else {
            "公共 Wiki"
        };
        buf.push_str(&format!(
            "\n\n【{label}】{title} ({slug} v{ver})\n{}",
            truncate_utf8(content.trim(), 1_600)
        ));
    }
    if !ideas.is_empty() {
        buf.push_str("\n\n【活跃团队 Idea 看板】");
        for (title, sum, st, author) in ideas {
            buf.push_str(&format!(
                "\n- [{st}] {title}（{author}）：{}",
                truncate_utf8(sum.trim(), 240)
            ));
        }
    }
    Ok(Some(
        truncate_utf8(&buf, MAX_SHARED_CONTEXT_BYTES).to_owned(),
    ))
}

/// Deterministically synthesizes a governance document (`agent_record` or `wiki`) from recent group data.
pub(super) fn synthesize_group_governance_doc(
    store: &Store,
    gid: &str,
    subagent_kind: &str,
) -> Result<(String, String, String, String, String), String> {
    let (doc_kind, slug, title) = match subagent_kind {
        "context_extractor" => ("agent_record", "latest-outline", "任务大纲与分工切片"),
        "wiki_maintainer" => ("wiki", "team-consensus", "群公共知识共识"),
        _ => return Err("治理 Subagent 类型仅支持 context_extractor 或 wiki_maintainer。".into()),
    };
    let conn = store.connect()?;
    let mut msg_st = conn
        .prepare(
            "SELECT role, agent, text FROM codex_messages
             WHERE conversation_id = ?1 AND role IN ('user', 'assistant') AND TRIM(text) != ''
             ORDER BY sequence DESC LIMIT 12",
        )
        .map_err(|e| e.to_string())?;
    let mut msgs = msg_st
        .query_map([gid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    msgs.reverse();
    let mut idea_st = conn
        .prepare("SELECT title, summary, status FROM group_ideas WHERE group_id = ?1 ORDER BY updated_at DESC LIMIT 10")
        .map_err(|e| e.to_string())?;
    let ideas = idea_st
        .query_map([gid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    let mut body = format!("# {title}\n\n## 活跃议题与看板切片\n");
    if ideas.is_empty() {
        body.push_str("- （暂无看板条目）\n");
    } else {
        for (t, s, st) in &ideas {
            body.push_str(&format!(
                "- [{st}] **{t}**：{}\n",
                truncate_utf8(s.trim(), 200)
            ));
        }
    }
    body.push_str(if subagent_kind == "context_extractor" {
        "\n## 近期讨论提炼与行动项\n"
    } else {
        "\n## 沉淀共识与关键要点\n"
    });
    if msgs.is_empty() {
        body.push_str("- （暂无群聊记录）\n");
    } else {
        for (role, agent, text) in &msgs {
            let who = if role == "user" {
                "成员"
            } else {
                agent.as_str()
            };
            let line = text.lines().next().unwrap_or("").trim();
            body.push_str(&format!("- **{who}**：{}\n", truncate_utf8(line, 240)));
        }
    }
    let preview = truncate_utf8(&body, 200).to_owned();
    Ok((doc_kind.into(), slug.into(), title.into(), body, preview))
}

pub(super) async fn run_creator_subagent_with(
    app: Option<&tauri::AppHandle>,
    store: &Store,
    transport: &RelayTransport,
    raw_gid: &str,
    subagent_kind: &str,
    agent_id: Option<&str>,
    model: Option<&str>,
) -> Result<GroupSharedDoc, String> {
    let gid = store.parent_group_id(raw_gid.trim())?;
    let kind = subagent_kind.trim();
    let (_, actor) = verify_creator_write_auth(store, &gid)?;
    let (doc_kind, slug, title, mut body, preview) =
        synthesize_group_governance_doc(store, &gid, kind)?;
    let run_id = format!("gov-{}", uuid::Uuid::new_v4());
    let chosen_agent = agent_id.map(str::trim).filter(|s| !s.is_empty());
    let agent_label = chosen_agent.unwrap_or("local-synthesizer").to_owned();
    store
        .connect()?
        .execute(
            "INSERT INTO subagent_runs(id, group_id, run_kind, title, owner_label, agent_label, mode, status, context_preview)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, 'discuss', 'running', ?7)",
            params![run_id, gid, kind, title, format!("@{actor}"), agent_label, preview],
        )
        .map_err(|e| e.to_string())?;
    if let (Some(handle), Some(aid)) = (app, chosen_agent) {
        if let Ok(pkind) = crate::agents::ensure_enabled(store, aid) {
            let chosen_model = model
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| resolve_local_worker_model(handle, store, aid).ok());
            if let (Some(m), Ok(adapter)) = (chosen_model, crate::providers::resolve(&pkind)) {
                let worker_cid = format!("delegate-gov-{}", uuid::Uuid::new_v4());
                if ensure_relay_worker_session(store, &gid, aid, &worker_cid).is_ok() {
                    let prompt =
                        format!("请将以下群聊素材润色整理为结构化 Markdown《{title}》：\n\n{body}");
                    if adapter
                        .send_with_context(handle, store, &worker_cid, &m, &prompt, "user", None)
                        .is_ok()
                    {
                        for _ in 0..40 {
                            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                            let st = adapter.session(handle, store, &worker_cid).ok();
                            let s = st.as_ref().and_then(|v| v["status"].as_str()).unwrap_or("");
                            if !crate::codex::active(s) {
                                if s == "completed" {
                                    if let Some(reply) = read_relay_worker_reply(store, &worker_cid)
                                    {
                                        body = reply;
                                    }
                                }
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    match shared_doc_upsert_with(store, transport, &gid, &doc_kind, &slug, &title, &body).await {
        Ok(doc) => {
            let sum = format!("已生成并同步《{}》v{}。", doc.title, doc.version);
            let _ = store.connect()?.execute(
                "UPDATE subagent_runs SET status = 'completed', summary = ?2,
                 finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
                params![run_id, sum],
            );
            Ok(doc)
        }
        Err(err) => {
            let _ = store.connect()?.execute(
                "UPDATE subagent_runs SET status = 'failed', error = ?2,
                 finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now'),
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
                params![run_id, err],
            );
            Err(err)
        }
    }
}

pub(super) fn recover_governance_runs(store: &Store) -> Result<(), String> {
    let _ = store
        .connect()?
        .execute(
            "UPDATE subagent_runs SET status = 'interrupted',
             error = COALESCE(error, '应用已退出，创建者治理子代理已中断。'),
             finished_at = COALESCE(finished_at, strftime('%Y-%m-%dT%H:%M:%fZ','now')),
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE run_kind IN ('context_extractor', 'wiki_maintainer') AND status IN ('queued', 'running')",
            [],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[allow(dead_code)]
pub(super) fn latest_doc_version(store: &Store, gid: &str, kind: &str, slug: &str) -> Option<i64> {
    store
        .connect()
        .ok()?
        .query_row(
            "SELECT version FROM group_shared_docs WHERE group_id = ?1 AND doc_kind = ?2 AND slug = ?3",
            params![gid, kind, slug],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
}
