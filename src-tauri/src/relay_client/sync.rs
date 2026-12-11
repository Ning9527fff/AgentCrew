use super::http::RelayTransport;
use super::ideas::apply_parsed_ideas_in_tx;
use super::store::{
    collect_outbound_messages, load_group_status, require_active_account, upsert_group_idea_in_tx,
    upsert_shared_doc_in_tx,
};
use crate::relay_protocol::{PublishEventRequest, RoomEvent};
use crate::storage::Store;
use rusqlite::{params, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

type CursorKey = (PathBuf, String, String);

/// Summary returned after one bidirectional room synchronization pass.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelaySyncSummary {
    pub group_id: String,
    pub room_id: String,
    pub published_messages: usize,
    pub pulled_events: usize,
    pub last_event_seq: i64,
}

fn published_cursors() -> &'static Mutex<HashMap<CursorKey, i64>> {
    static CURSORS: OnceLock<Mutex<HashMap<CursorKey, i64>>> = OnceLock::new();
    CURSORS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Publishes new local group messages to the bound Relay room and ingests
/// remote incremental events idempotently into SQLite.
pub(super) async fn sync_group_once(
    store: &Store,
    transport: &RelayTransport,
    raw_group_id: &str,
) -> Result<RelaySyncSummary, String> {
    let group_id = store.parent_group_id(raw_group_id.trim())?;
    let binding = load_group_status(store, &group_id)?
        .ok_or_else(|| "该群聊尚未绑定共享协作房间。".to_owned())?;
    let (my_handle, token) = require_active_account(store, &binding.server_url)?;

    let cursor_key = (
        store.path.clone(),
        group_id.clone(),
        binding.room_id.clone(),
    );
    let after_local_seq = {
        let map = published_cursors().lock().map_err(|e| e.to_string())?;
        map.get(&cursor_key).copied().unwrap_or(0)
    };

    let (pending_outbound, session_active) =
        collect_outbound_messages(store, &group_id, after_local_seq)?;
    let mut published = 0usize;
    let mut advanced_local_seq = after_local_seq;
    for (seq, item_id, role, agent, text) in pending_outbound {
        if session_active && role == "assistant" {
            break;
        }
        transport
            .publish_room_event(
                &binding.server_url,
                &token,
                &binding.room_id,
                &PublishEventRequest {
                    event_type: "chat_message".into(),
                    client_event_id: Some(item_id.clone()),
                    payload: json!({ "role": role, "agent": agent, "text": text }),
                },
            )
            .await?;
        if role == "assistant" {
            let idea_events = {
                let mut conn = store.connect()?;
                let tx = conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|e| e.to_string())?;
                let author = format!("@{my_handle}/{agent}");
                let evs = apply_parsed_ideas_in_tx(&tx, &group_id, &author, &text)?;
                tx.commit().map_err(|e| e.to_string())?;
                evs
            };
            for (idx, (event_type, payload)) in idea_events.into_iter().enumerate() {
                let _ = transport
                    .publish_room_event(
                        &binding.server_url,
                        &token,
                        &binding.room_id,
                        &PublishEventRequest {
                            event_type,
                            client_event_id: Some(format!("idea:{item_id}:{idx}")),
                            payload,
                        },
                    )
                    .await;
            }
        }
        advanced_local_seq = seq;
        published += 1;
    }
    if advanced_local_seq > after_local_seq {
        let mut map = published_cursors().lock().map_err(|e| e.to_string())?;
        map.insert(cursor_key, advanced_local_seq);
    }

    let events = transport
        .list_room_events(
            &binding.server_url,
            &token,
            &binding.room_id,
            binding.last_event_seq,
            200,
        )
        .await?;
    let next_seq = apply_room_events(
        store,
        &group_id,
        &binding.room_id,
        &my_handle,
        binding.last_event_seq,
        &events,
    )?;
    if !events.is_empty() {
        crate::events::emit_conversation_sync(&group_id);
    }

    Ok(RelaySyncSummary {
        group_id,
        room_id: binding.room_id,
        published_messages: published,
        pulled_events: events.len(),
        last_event_seq: next_seq,
    })
}

fn apply_room_events(
    store: &Store,
    group_id: &str,
    room_id: &str,
    my_handle: &str,
    prev_seq: i64,
    events: &[RoomEvent],
) -> Result<i64, String> {
    if events.is_empty() {
        return Ok(prev_seq);
    }
    let mut conn = store.connect()?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let mut max_seq = prev_seq;
    for ev in events {
        apply_single_event(&tx, group_id, room_id, my_handle, ev)?;
        if ev.seq > max_seq {
            max_seq = ev.seq;
        }
    }
    tx.execute(
        "UPDATE relay_shared_groups
         SET last_event_seq = MAX(last_event_seq, ?1),
             updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
         WHERE group_id = ?2",
        params![max_seq, group_id],
    )
    .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(max_seq)
}

fn apply_single_event(
    tx: &Transaction<'_>,
    group_id: &str,
    room_id: &str,
    my_handle: &str,
    ev: &RoomEvent,
) -> Result<(), String> {
    match ev.event_type.as_str() {
        "chat_message" if ev.actor_handle != my_handle => {
            let text = str_field(&ev.payload, "text");
            if text.is_empty() {
                return Ok(());
            }
            let raw_role = str_field(&ev.payload, "role");
            let role = if raw_role == "assistant" {
                "assistant"
            } else {
                "user"
            };
            let raw_agent = str_field(&ev.payload, "agent");
            let (agent_col, body) = if role == "assistant" {
                let addr = if raw_agent.starts_with('@') {
                    raw_agent.to_owned()
                } else if raw_agent.is_empty() {
                    format!("@{}/assistant", ev.actor_handle)
                } else {
                    format!("@{}/{raw_agent}", ev.actor_handle)
                };
                (addr, text.to_owned())
            } else {
                (
                    format!("@{}", ev.actor_handle),
                    format!("[@{}] {text}", ev.actor_handle),
                )
            };
            let item_id = format!("remote:{room_id}:{}", ev.seq);
            tx.execute(
                "INSERT OR IGNORE INTO codex_messages(conversation_id, item_id, role, text, agent)
                 VALUES(?1, ?2, ?3, ?4, ?5)",
                params![group_id, item_id, role, body, agent_col],
            )
            .map_err(|e| e.to_string())?;
        }
        "shared_doc_upsert" => {
            upsert_shared_doc_in_tx(tx, group_id, &ev.actor_handle, &ev.payload)?;
        }
        "idea_upsert" => {
            upsert_group_idea_in_tx(tx, group_id, &ev.actor_handle, &ev.payload)?;
        }
        "idea_delete" => {
            let id = str_field(&ev.payload, "id");
            if !id.is_empty() {
                tx.execute(
                    "DELETE FROM group_ideas WHERE id = ?1 AND group_id = ?2",
                    params![id, group_id],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
}
