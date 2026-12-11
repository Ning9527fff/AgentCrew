use crate::relay_protocol::{
    normalize_capabilities, ExposedAgentSpec, RelayEnvelope, RoomPeerAgent, CAP_DISCUSS,
    CAP_READ_CODE, CAP_REVIEW, CAP_WRITE_CODE,
};
use crate::storage::Store;
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use url::Url;

/// Account summary returned to the frontend without exposing `auth_token`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayAccountView {
    pub server_url: String,
    pub user_id: String,
    pub handle: String,
    pub display_name: String,
    pub active: bool,
}

/// Shared room binding and cached peer roster associated with a local group.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SharedGroupStatus {
    pub group_id: String,
    pub server_url: String,
    pub room_id: String,
    pub room_name: String,
    pub room_mode: String,
    pub invite_code: String,
    pub creator_handle: String,
    pub is_creator: bool,
    pub exposed_agents: Vec<ExposedAgentSpec>,
    pub peers: Vec<RoomPeerAgent>,
    pub last_event_seq: i64,
}

/// Validates that `raw` is a clean `http://` or `https://` endpoint URL and strips trailing slashes.
pub fn normalize_server_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Relay 服务地址不能为空。".into());
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| "Relay 服务地址格式无效，请填写 http:// 或 https:// 地址。".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("Relay 服务地址仅支持 http:// 或 https:// 协议。".into());
    }
    if parsed.host_str().unwrap_or("").is_empty() {
        return Err("Relay 服务地址缺少有效主机名。".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Relay 服务地址不能内嵌账号或密码。".into());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("Relay 服务地址不能包含查询参数或锚点。".into());
    }
    Ok(parsed.as_str().trim_end_matches('/').to_owned())
}

/// Validates exposed agent specs against locally active agents and the capability allowlist.
pub(super) fn prepare_exposed_agents(
    store: &Store,
    specs: &[ExposedAgentSpec],
) -> Result<Vec<ExposedAgentSpec>, String> {
    let mut prepared: Vec<ExposedAgentSpec> = Vec::with_capacity(specs.len());
    for spec in specs {
        let agent_id = spec.agent_id.trim();
        if agent_id.is_empty() {
            return Err("暴露的 Agent 标识不能为空。".into());
        }
        if prepared.iter().any(|item| item.agent_id == agent_id) {
            return Err(format!("同一房间内不能重复配置 Agent：{agent_id}。"));
        }
        let local_provider = crate::agents::ensure_enabled(store, agent_id)?;
        let capabilities = normalize_capabilities(&spec.capabilities)?;
        let display_name = if spec.display_name.trim().is_empty() {
            crate::agents::label(store, agent_id).unwrap_or_else(|_| agent_id.to_owned())
        } else {
            spec.display_name.trim().to_owned()
        };
        let provider_kind = if spec.provider_kind.trim().is_empty() {
            local_provider
        } else {
            spec.provider_kind.trim().to_owned()
        };
        let availability = if spec.availability.trim().is_empty() {
            "online".to_owned()
        } else {
            spec.availability.trim().to_owned()
        };
        let model_hint = spec
            .model_hint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        prepared.push(ExposedAgentSpec {
            agent_id: agent_id.to_owned(),
            display_name,
            provider_kind,
            model_hint,
            capabilities,
            availability,
        });
    }
    Ok(prepared)
}

pub(super) fn list_accounts(store: &Store) -> Result<Vec<RelayAccountView>, String> {
    let conn = store.connect()?;
    let mut stmt = conn
        .prepare(
            "SELECT server_url, user_id, handle, display_name, active
             FROM relay_accounts
             ORDER BY active DESC, updated_at DESC, server_url ASC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok(RelayAccountView {
                server_url: r.get(0)?,
                user_id: r.get(1)?,
                handle: r.get(2)?,
                display_name: r.get(3)?,
                active: r.get::<_, i64>(4)? != 0,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

pub(super) fn save_account(
    store: &Store,
    server_url: &str,
    user_id: &str,
    handle: &str,
    display_name: &str,
    auth_token: &str,
) -> Result<RelayAccountView, String> {
    let conn = store.connect()?;
    conn.execute(
        "INSERT INTO relay_accounts(server_url, user_id, handle, display_name, auth_token, active)
         VALUES(?1, ?2, ?3, ?4, ?5, 1)
         ON CONFLICT(server_url) DO UPDATE SET
             user_id = excluded.user_id,
             handle = excluded.handle,
             display_name = excluded.display_name,
             auth_token = excluded.auth_token,
             active = 1,
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
        params![server_url, user_id, handle, display_name, auth_token],
    )
    .map_err(|e| e.to_string())?;
    Ok(RelayAccountView {
        server_url: server_url.to_owned(),
        user_id: user_id.to_owned(),
        handle: handle.to_owned(),
        display_name: display_name.to_owned(),
        active: true,
    })
}

pub(super) fn require_active_token(store: &Store, server_url: &str) -> Result<String, String> {
    let conn = store.connect()?;
    let token: Option<String> = conn
        .query_row(
            "SELECT auth_token FROM relay_accounts WHERE server_url = ?1 AND active = 1",
            [server_url],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    token
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| "尚未登录该 Relay 服务，请先注册或登录账号。".into())
}

pub(super) fn clear_account_token(
    store: &Store,
    server_url: &str,
) -> Result<Option<String>, String> {
    let mut conn = store.connect()?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let prev_token: Option<String> = tx
        .query_row(
            "SELECT auth_token FROM relay_accounts WHERE server_url = ?1",
            [server_url],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    tx.execute(
        "UPDATE relay_accounts
         SET auth_token = '', active = 0, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE server_url = ?1",
        [server_url],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(prev_token.filter(|t| !t.trim().is_empty()))
}

pub(super) fn precheck_local_group(
    store: &Store,
    local_group_id: Option<&str>,
    server_url: &str,
    creating_new_room: bool,
) -> Result<Option<String>, String> {
    let Some(raw) = local_group_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let group_id = store.parent_group_id(raw)?;
    let conn = store.connect()?;
    let existing: Option<(String, String)> = conn
        .query_row(
            "SELECT server_url, room_id FROM relay_shared_groups WHERE group_id = ?1",
            [&group_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if let Some((bound_url, _bound_room)) = existing {
        if creating_new_room || bound_url != server_url {
            return Err("所选本地群聊已绑定其他共享协作房间，请另选群聊或留空自动新建。".into());
        }
    }
    Ok(Some(group_id))
}

pub(super) fn ensure_local_group_for_room(
    store: &Store,
    target_group_id: Option<String>,
    server_url: &str,
    room_id: &str,
    room_name: &str,
    exposed_agents: &[ExposedAgentSpec],
    groups_dir: Option<&Path>,
) -> Result<String, String> {
    let existing_for_room: Option<String> = store
        .connect()?
        .query_row(
            "SELECT group_id FROM relay_shared_groups WHERE server_url = ?1 AND room_id = ?2",
            params![server_url, room_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    if let Some(existing_gid) = existing_for_room {
        if let Some(target) = &target_group_id {
            if target != &existing_gid {
                return Err("该远端协作房间已绑定到本机另一群聊。".into());
            }
        }
        return Ok(existing_gid);
    }
    if let Some(gid) = target_group_id {
        let bound_room: Option<String> = store
            .connect()?
            .query_row(
                "SELECT room_id FROM relay_shared_groups WHERE group_id = ?1",
                [&gid],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some(other_room) = bound_room {
            if other_room != room_id {
                return Err("所选本地群聊已绑定其他共享协作房间。".into());
            }
        }
        return Ok(gid);
    }

    let mut members: Vec<String> = exposed_agents.iter().map(|a| a.agent_id.clone()).collect();
    if members.is_empty() {
        members = crate::agents::list(store)?
            .into_iter()
            .filter(|a| {
                a.enabled
                    && a.registration_state == "active"
                    && crate::agents::supported(&a.provider_kind)
            })
            .take(8)
            .map(|a| a.id)
            .collect();
    }
    if members.is_empty() {
        return Err("本机尚无已启用的可用 Agent，请先在设置中启用至少一个 Agent。".into());
    }
    let trimmed_name = room_name.trim();
    let group_name: String = if trimmed_name.is_empty() {
        "共享协作群".to_owned()
    } else {
        trimmed_name.chars().take(40).collect()
    };
    let parent_dir = match groups_dir {
        Some(dir) => dir.to_path_buf(),
        None => store.chat_workspace_parent()?.join("groups"),
    };
    Ok(store
        .create_group_in(&group_name, members, None, &parent_dir)?
        .id)
}

pub(super) fn persist_room_binding(
    store: &Store,
    group_id: &str,
    server_url: &str,
    room_id: &str,
    room_name: &str,
    room_mode: &str,
    invite_code: &str,
    creator_handle: &str,
    is_creator: bool,
    exposed_agents: &[ExposedAgentSpec],
    peers: &[RoomPeerAgent],
) -> Result<SharedGroupStatus, String> {
    let exposed_json = serde_json::to_string(exposed_agents).map_err(|e| e.to_string())?;
    let mut conn = store.connect()?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    tx.execute(
        "INSERT INTO relay_shared_groups(
            group_id, server_url, room_id, room_name, room_mode,
            invite_code, creator_handle, is_creator, exposed_agents_json
         ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(group_id) DO UPDATE SET
            server_url = excluded.server_url,
            room_id = excluded.room_id,
            room_name = excluded.room_name,
            room_mode = excluded.room_mode,
            invite_code = excluded.invite_code,
            creator_handle = excluded.creator_handle,
            is_creator = excluded.is_creator,
            exposed_agents_json = excluded.exposed_agents_json,
            updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
        params![
            group_id,
            server_url,
            room_id,
            room_name,
            room_mode,
            invite_code,
            creator_handle,
            i64::from(is_creator),
            exposed_json,
        ],
    )
    .map_err(|e| e.to_string())?;
    write_peers_in_tx(&tx, group_id, peers)?;
    let last_event_seq: i64 = tx
        .query_row(
            "SELECT last_event_seq FROM relay_shared_groups WHERE group_id = ?1",
            [group_id],
            |r| r.get(0),
        )
        .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(SharedGroupStatus {
        group_id: group_id.to_owned(),
        server_url: server_url.to_owned(),
        room_id: room_id.to_owned(),
        room_name: room_name.to_owned(),
        room_mode: room_mode.to_owned(),
        invite_code: invite_code.to_owned(),
        creator_handle: creator_handle.to_owned(),
        is_creator,
        exposed_agents: exposed_agents.to_vec(),
        peers: peers.to_vec(),
        last_event_seq,
    })
}

fn write_peers_in_tx(
    tx: &rusqlite::Transaction<'_>,
    group_id: &str,
    peers: &[RoomPeerAgent],
) -> Result<(), String> {
    tx.execute(
        "DELETE FROM relay_room_peers WHERE group_id = ?1",
        [group_id],
    )
    .map_err(|e| e.to_string())?;
    for peer in peers {
        let caps_json = serde_json::to_string(&peer.capabilities).map_err(|e| e.to_string())?;
        tx.execute(
            "INSERT INTO relay_room_peers(
                group_id, address, handle, user_display_name, agent_id,
                agent_display_name, provider_kind, model_hint,
                capabilities_json, availability, updated_at
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                group_id,
                peer.address,
                peer.handle,
                peer.user_display_name,
                peer.agent_id,
                peer.agent_display_name,
                peer.provider_kind,
                peer.model_hint,
                caps_json,
                peer.availability,
                peer.updated_at,
            ],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub(super) fn update_exposed_and_peers(
    store: &Store,
    group_id: &str,
    exposed_agents: &[ExposedAgentSpec],
    peers: &[RoomPeerAgent],
) -> Result<SharedGroupStatus, String> {
    let exposed_json = serde_json::to_string(exposed_agents).map_err(|e| e.to_string())?;
    let mut conn = store.connect()?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let changed = tx
        .execute(
            "UPDATE relay_shared_groups
             SET exposed_agents_json = ?1, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE group_id = ?2",
            params![exposed_json, group_id],
        )
        .map_err(|e| e.to_string())?;
    if changed == 0 {
        return Err("该群聊尚未绑定共享协作房间。".into());
    }
    write_peers_in_tx(&tx, group_id, peers)?;
    tx.commit().map_err(|e| e.to_string())?;
    load_group_status(store, group_id)?.ok_or_else(|| "读取共享房间状态失败。".into())
}

pub(super) fn refresh_cached_peers(
    store: &Store,
    group_id: &str,
    peers: &[RoomPeerAgent],
) -> Result<(), String> {
    let mut conn = store.connect()?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    write_peers_in_tx(&tx, group_id, peers)?;
    tx.commit().map_err(|e| e.to_string())
}

pub(super) fn load_group_status(
    store: &Store,
    raw_group_id: &str,
) -> Result<Option<SharedGroupStatus>, String> {
    let trimmed = raw_group_id.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let group_id = store
        .parent_group_id(trimmed)
        .unwrap_or_else(|_| trimmed.to_owned());
    let conn = store.connect()?;
    let row = conn
        .query_row(
            "SELECT server_url, room_id, room_name, room_mode, invite_code,
                    creator_handle, is_creator, exposed_agents_json, last_event_seq
             FROM relay_shared_groups
             WHERE group_id = ?1",
            [&group_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)? != 0,
                    r.get::<_, String>(7)?,
                    r.get::<_, i64>(8)?,
                ))
            },
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let Some((
        server_url,
        room_id,
        room_name,
        room_mode,
        invite_code,
        creator_handle,
        is_creator,
        exposed_raw,
        last_event_seq,
    )) = row
    else {
        return Ok(None);
    };
    let exposed_agents: Vec<ExposedAgentSpec> =
        serde_json::from_str(&exposed_raw).unwrap_or_default();
    let mut stmt = conn
        .prepare(
            "SELECT address, handle, user_display_name, agent_id, agent_display_name,
                    provider_kind, model_hint, capabilities_json, availability, updated_at
             FROM relay_room_peers
             WHERE group_id = ?1
             ORDER BY handle ASC, agent_id ASC",
        )
        .map_err(|e| e.to_string())?;
    let peers = stmt
        .query_map([&group_id], |r| {
            let caps_raw: String = r.get(7)?;
            Ok(RoomPeerAgent {
                address: r.get(0)?,
                handle: r.get(1)?,
                user_display_name: r.get(2)?,
                agent_id: r.get(3)?,
                agent_display_name: r.get(4)?,
                provider_kind: r.get(5)?,
                model_hint: r.get(6)?,
                capabilities: serde_json::from_str(&caps_raw).unwrap_or_default(),
                availability: r.get(8)?,
                updated_at: r.get(9)?,
            })
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;

    Ok(Some(SharedGroupStatus {
        group_id,
        server_url,
        room_id,
        room_name,
        room_mode,
        invite_code,
        creator_handle,
        is_creator,
        exposed_agents,
        peers,
        last_event_seq,
    }))
}

pub(super) fn require_active_account(
    store: &Store,
    server_url: &str,
) -> Result<(String, String), String> {
    let conn = store.connect()?;
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT handle, auth_token FROM relay_accounts WHERE server_url = ?1 AND active = 1",
            [server_url],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    row.filter(|(_, t)| !t.trim().is_empty())
        .ok_or_else(|| "尚未登录该 Relay 服务，请先注册或登录账号。".into())
}

pub(super) fn list_active_shared_groups(store: &Store) -> Result<Vec<String>, String> {
    let conn = store.connect()?;
    let mut stmt = conn
        .prepare(
            "SELECT g.group_id
             FROM relay_shared_groups g
             JOIN relay_accounts a ON a.server_url = g.server_url
             WHERE a.active = 1 AND a.auth_token != ''
             ORDER BY g.updated_at DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

pub(super) fn collect_outbound_messages(
    store: &Store,
    group_id: &str,
    after_seq: i64,
) -> Result<(Vec<(i64, String, String, String, String)>, bool), String> {
    let conn = store.connect()?;
    let active = crate::providers::has_active_session_for_conversation(&conn, group_id)?;
    let mut stmt = conn
        .prepare(
            "SELECT sequence, item_id, role, agent, text
             FROM codex_messages
             WHERE conversation_id = ?1
               AND sequence > ?2
               AND role IN ('user', 'assistant')
               AND item_id NOT LIKE 'remote:%'
               AND TRIM(text) != ''
             ORDER BY sequence ASC
             LIMIT 100",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![group_id, after_seq], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok((rows, active))
}

pub(super) fn upsert_shared_doc_in_tx(
    tx: &rusqlite::Transaction<'_>,
    group_id: &str,
    actor: &str,
    p: &Value,
) -> Result<(), String> {
    let kind = p
        .get("doc_kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let slug = p.get("slug").and_then(Value::as_str).unwrap_or("").trim();
    let title = p.get("title").and_then(Value::as_str).unwrap_or("").trim();
    if !matches!(kind, "wiki" | "agent_record") || slug.is_empty() || title.is_empty() {
        return Ok(());
    }
    let content = p.get("content").and_then(Value::as_str).unwrap_or("");
    let version = p.get("version").and_then(Value::as_i64).unwrap_or(1).max(1);
    let updated_by = p
        .get("updated_by")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(actor);
    tx.execute(
        "INSERT INTO group_shared_docs(group_id, doc_kind, slug, title, content, version, updated_by)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(group_id, doc_kind, slug) DO UPDATE SET
             title = excluded.title,
             content = excluded.content,
             version = excluded.version,
             updated_by = excluded.updated_by,
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE excluded.version >= group_shared_docs.version",
        params![group_id, kind, slug, title, content, version, updated_by],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn upsert_group_idea_in_tx(
    tx: &rusqlite::Transaction<'_>,
    group_id: &str,
    actor: &str,
    p: &Value,
) -> Result<(), String> {
    let id = p.get("id").and_then(Value::as_str).unwrap_or("").trim();
    let title = p.get("title").and_then(Value::as_str).unwrap_or("").trim();
    if id.is_empty() || title.is_empty() {
        return Ok(());
    }
    let summary = p.get("summary").and_then(Value::as_str).unwrap_or("");
    let raw_status = p.get("status").and_then(Value::as_str).unwrap_or("").trim();
    let status = if matches!(
        raw_status,
        "inbox" | "discussing" | "scheduled" | "archived"
    ) {
        raw_status
    } else {
        "inbox"
    };
    let author = p
        .get("author_label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(actor);
    let outline = p
        .get("linked_outline_slug")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    tx.execute(
        "INSERT INTO group_ideas(id, group_id, title, summary, status, author_label, linked_outline_slug)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(id) DO UPDATE SET
             title = excluded.title,
             summary = excluded.summary,
             status = excluded.status,
             author_label = excluded.author_label,
             linked_outline_slug = excluded.linked_outline_slug,
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE group_ideas.group_id = excluded.group_id",
        params![id, group_id, title, summary, status, author, outline],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn load_shared_doc_summaries(
    store: &Store,
    group_id: &str,
) -> Result<Vec<Value>, String> {
    let conn = store.connect()?;
    let mut stmt = conn
        .prepare(
            "SELECT doc_kind, slug, title, content, version
             FROM group_shared_docs
             WHERE group_id = ?1
             ORDER BY doc_kind ASC, updated_at DESC
             LIMIT 20",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([group_id], |r| {
            let content: String = r.get(3)?;
            let summary: String = content.chars().take(1200).collect();
            Ok(json!({
                "doc_kind": r.get::<_, String>(0)?,
                "slug": r.get::<_, String>(1)?,
                "title": r.get::<_, String>(2)?,
                "summary": summary,
                "version": r.get::<_, i64>(4)?,
            }))
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())
}

pub(super) fn record_outbound_subagent_run(
    store: &Store,
    group_id: &str,
    env: &RelayEnvelope,
    preview: &str,
) -> Result<(), String> {
    let run_id = format!("remote-env-{}", env.id);
    let owner = format!("@{}", env.to_handle);
    let agent = format!("@{}/{}", env.to_handle, env.to_agent);
    store
        .connect()?
        .execute(
            "INSERT INTO subagent_runs(
                id, group_id, run_kind, title, owner_label, agent_label,
                mode, status, envelope_id, context_preview
             ) VALUES(?1, ?2, 'remote_dispatch', ?3, ?4, ?5, ?6, 'queued', ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
                status = excluded.status,
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            params![run_id, group_id, env.title, owner, agent, env.mode, env.id, preview],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn upsert_inbound_subagent_run(
    store: &Store,
    group_id: &str,
    env: &RelayEnvelope,
    status: &str,
    summary: Option<&str>,
    error: Option<&str>,
) -> Result<(), String> {
    let run_id = format!("remote-claim-{}", env.id);
    let owner = format!("@{}", env.to_handle);
    let agent = format!("@{}/{}", env.to_handle, env.to_agent);
    let preview: String = env
        .context_slice
        .get("instruction")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(200)
        .collect();
    let terminal = i64::from(matches!(
        status,
        "completed" | "failed" | "interrupted" | "cancelled"
    ));
    store
        .connect()?
        .execute(
            "INSERT INTO subagent_runs(
                id, group_id, run_kind, title, owner_label, agent_label,
                mode, status, envelope_id, context_preview, summary, error,
                finished_at
             ) VALUES(
                ?1, ?2, 'remote_dispatch', ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11,
                CASE WHEN ?12 != 0 THEN strftime('%Y-%m-%dT%H:%M:%fZ','now') ELSE NULL END
             )
             ON CONFLICT(id) DO UPDATE SET
                status = excluded.status,
                summary = COALESCE(excluded.summary, subagent_runs.summary),
                error = COALESCE(excluded.error, subagent_runs.error),
                finished_at = COALESCE(subagent_runs.finished_at, excluded.finished_at),
                updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')",
            params![
                run_id, group_id, env.title, owner, agent, env.mode, status, env.id, preview,
                summary, error, terminal
            ],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn reconcile_completed_envelopes(
    store: &Store,
    group_id: &str,
    room_id: &str,
    my_handle: &str,
    envelopes: &[RelayEnvelope],
) -> Result<usize, String> {
    let mut conn = store.connect()?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let mut changed = 0usize;
    for env in envelopes.iter().filter(|e| e.from_handle == my_handle) {
        let run_id = format!("remote-env-{}", env.id);
        match env.status.as_str() {
            "claimed" => {
                changed += tx
                    .execute(
                        "UPDATE subagent_runs
                         SET status = 'running', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                         WHERE id = ?1 AND status = 'queued'",
                        [&run_id],
                    )
                    .map_err(|e| e.to_string())?;
            }
            "completed" | "failed" | "objection" => {
                let run_st = if env.status == "completed" {
                    "completed"
                } else {
                    "failed"
                };
                let (sum, err) = if env.status == "completed" {
                    (env.result_summary.as_deref(), None)
                } else {
                    (None, env.result_summary.as_deref())
                };
                changed += tx
                    .execute(
                        "UPDATE subagent_runs
                         SET status = ?2,
                             summary = COALESCE(?3, summary),
                             error = COALESCE(?4, error),
                             finished_at = COALESCE(finished_at, strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                         WHERE id = ?1 AND status != ?2",
                        params![run_id, run_st, sum, err],
                    )
                    .map_err(|e| e.to_string())?;
                if env.status == "completed" {
                    if let Some(ref patch) = env.patch {
                        let patch_id = format!("patch-{}", env.id);
                        let files_json =
                            serde_json::to_string(&patch.files).map_err(|e| e.to_string())?;
                        changed += tx
                            .execute(
                                "INSERT OR IGNORE INTO relay_patch_streams(
                                    id, group_id, room_id, envelope_id, from_handle,
                                    from_agent, title, base_head, files_json, patch_text, status
                                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending_review')",
                                params![
                                    patch_id,
                                    group_id,
                                    room_id,
                                    env.id,
                                    env.to_handle,
                                    env.to_agent,
                                    env.title,
                                    patch.base_head,
                                    files_json,
                                    patch.patch_text,
                                ],
                            )
                            .map_err(|e| e.to_string())?;
                    }
                }
            }
            _ => {}
        }
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(changed)
}

pub(super) fn run_relay_git(
    root: &Path,
    index_path: Option<&Path>,
    args: &[&str],
) -> Result<String, String> {
    if !root.exists() {
        return Err(format!("工作目录不存在：{}。", root.display()));
    }
    let mut cmd = Command::new("git");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(index) = index_path {
        cmd.env("GIT_INDEX_FILE", index);
    }
    let out = cmd
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotepath=false",
        ])
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|e| format!("无法执行 git：{e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(if detail.is_empty() {
            format!("git {} 执行失败。", args.first().copied().unwrap_or(""))
        } else {
            detail
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub(super) fn ensure_relay_worker_session(
    store: &Store,
    group_id: &str,
    worker_agent: &str,
    worker_cid: &str,
) -> Result<String, String> {
    let root = store.conversation_root(group_id)?;
    let conn = store.connect()?;
    let project_id: Option<String> = conn
        .query_row(
            "SELECT project_id FROM chat_groups WHERE conversation_id = ?1",
            [group_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .flatten();
    conn.execute(
        "INSERT OR IGNORE INTO conversations(id, project_id, workspace_path) VALUES(?1, ?2, ?3)",
        params![worker_cid, project_id, root],
    )
    .map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT OR IGNORE INTO agent_sessions(agent_id, conversation_id, runtime_conversation_id)
         VALUES(?1, ?2, ?2)",
        params![worker_agent, worker_cid],
    )
    .map_err(|e| e.to_string())?;
    Ok(root)
}

pub(super) fn resolve_local_worker_model(
    app: &tauri::AppHandle,
    store: &Store,
    worker_agent: &str,
) -> Result<String, String> {
    if let Ok(Some(def)) = crate::model_defaults::resolve_for(store, "private", worker_agent) {
        if !def.model.trim().is_empty() {
            return Ok(def.model);
        }
    }
    let kind = crate::agents::provider(store, worker_agent)?;
    if let Ok(table) = crate::agents::session_table(&kind) {
        if let Ok(Some(recent)) = store
            .connect()?
            .query_row(
                &format!("SELECT model FROM {table} WHERE model != '' ORDER BY rowid DESC LIMIT 1"),
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
        {
            if !recent.trim().is_empty() {
                return Ok(recent);
            }
        }
    }
    if let Ok(adapter) = crate::providers::resolve(&kind) {
        if let Ok(probe) = adapter.probe(app, store) {
            if let Some(models) = probe.get("models").and_then(Value::as_array) {
                if let Some(name) = models
                    .iter()
                    .find(|m| m.get("isDefault").and_then(Value::as_bool) == Some(true))
                    .or_else(|| models.first())
                    .and_then(|m| m.get("model"))
                    .and_then(Value::as_str)
                {
                    return Ok(name.to_owned());
                }
            }
        }
    }
    Err(format!("本机 Agent {worker_agent} 尚未配置可用模型。"))
}

pub(super) fn read_relay_worker_reply(store: &Store, worker_cid: &str) -> Option<String> {
    let conn = store.connect().ok()?;
    let mut stmt = conn
        .prepare(
            "SELECT text FROM codex_messages
             WHERE conversation_id = ?1 AND role = 'assistant' AND TRIM(COALESCE(text, '')) != ''
             ORDER BY sequence DESC LIMIT 3",
        )
        .ok()?;
    let mut parts = stmt
        .query_map([worker_cid], |r| r.get::<_, String>(0))
        .ok()?
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    if parts.is_empty() {
        return None;
    }
    parts.reverse();
    Some(parts.join("\n\n"))
}

pub(super) fn append_group_assistant_reply(
    store: &Store,
    group_id: &str,
    envelope_id: &str,
    agent_id: &str,
    text: &str,
) -> Result<(), String> {
    if text.trim().is_empty() {
        return Ok(());
    }
    let item_id = format!("relay-reply-{envelope_id}");
    store
        .connect()?
        .execute(
            "INSERT OR IGNORE INTO codex_messages(conversation_id, item_id, role, text, agent)
             VALUES(?1, ?2, 'assistant', ?3, ?4)",
            params![group_id, item_id, text, agent_id],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

pub(super) fn is_globally_paused(store: &Store) -> bool {
    store
        .connect()
        .ok()
        .and_then(|c| {
            c.query_row("SELECT paused FROM app_controls WHERE id = 1", [], |r| {
                r.get::<_, bool>(0)
            })
            .ok()
        })
        .unwrap_or(false)
}

pub(super) fn recover_local_claims(store: &Store) -> Result<(), String> {
    store
        .connect()?
        .execute(
            "UPDATE subagent_runs
             SET status = 'interrupted',
                 error = COALESCE(error, '应用已退出，远端委派子任务已中断。'),
                 finished_at = COALESCE(finished_at, strftime('%Y-%m-%dT%H:%M:%fZ','now')),
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE id LIKE 'remote-claim-%' AND status IN ('queued', 'running')",
            [],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

struct TempIndexGuard(PathBuf);

impl Drop for TempIndexGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("lock"));
    }
}

/// Captures a side-effect-free Git tree hash using a temporary `GIT_INDEX_FILE`.
pub fn capture_workspace_tree(workspace_root: &str) -> Result<String, String> {
    let top = run_relay_git(
        Path::new(workspace_root.trim()),
        None,
        &["rev-parse", "--show-toplevel"],
    )?;
    let repo_root = PathBuf::from(top.trim());
    let temp_index =
        std::env::temp_dir().join(format!("agentcrew-relay-idx-{}", uuid::Uuid::new_v4()));
    let _guard = TempIndexGuard(temp_index.clone());
    let _ = run_relay_git(&repo_root, Some(&temp_index), &["read-tree", "HEAD"]);
    run_relay_git(&repo_root, Some(&temp_index), &["add", "-A"])?;
    let tree = run_relay_git(&repo_root, Some(&temp_index), &["write-tree"])?;
    let trimmed = tree.trim().to_owned();
    if trimmed.is_empty() {
        return Err("无法生成支流工作区树快照。".into());
    }
    Ok(trimmed)
}

pub(super) fn verify_local_exposure(
    store: &Store,
    exposed: &[ExposedAgentSpec],
    env: &RelayEnvelope,
) -> Result<(), String> {
    crate::agents::ensure_enabled(store, &env.to_agent)
        .map_err(|_| format!("本机 Agent {} 未启用，已拒绝远端任务。", env.to_agent))?;
    let Some(spec) = exposed.iter().find(|a| a.agent_id == env.to_agent) else {
        return Err(format!(
            "本机已撤回 Agent {} 在当前房间的暴露授权，拒绝执行。",
            env.to_agent
        ));
    };
    let ok = if env.mode == "write" {
        spec.capabilities.iter().any(|c| c == CAP_WRITE_CODE)
    } else if env.kind == "review" {
        spec.capabilities.iter().any(|c| c == CAP_REVIEW)
    } else {
        spec.capabilities
            .iter()
            .any(|c| c == CAP_DISCUSS || c == CAP_READ_CODE)
    };
    if !ok {
        return Err(format!(
            "本机 Agent {} 未授权当前任务所需能力（mode={}，kind={}），已拒绝执行。",
            env.to_agent, env.mode, env.kind
        ));
    }
    Ok(())
}
