use super::store::{require_room_member, ApiError, RelayStore};
use crate::relay_protocol::{
    normalize_capabilities, validate_handle, CodePatchPayload, CompleteEnvelopeRequest,
    CreateRoomRequest, ExposedAgentSpec, JoinRoomRequest, LoginRequest, PublishEventRequest,
    RegisterRequest, RelayEnvelope, RoomEvent, RoomMemberView, RoomPeerAgent, RoomRosterResponse,
    SendEnvelopeRequest, UpdateRoomAgentsRequest, UserProfile, CAP_DISCUSS, CAP_READ_CODE,
    CAP_REVIEW, CAP_WRITE_CODE, MAX_PATCH_TEXT_BYTES,
};
use axum::{
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, Uri},
    routing::{get, post, put},
    Json, Router,
};
use rusqlite::{params, OptionalExtension, Row, TransactionBehavior};
use serde_json::{json, Value};
use std::collections::HashMap;

/// Maximum HTTP request body size accepted by the relay router (2 MB).
const MAX_RELAY_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Builds the stateless HTTP router shared by `agentcrew-relay` and tests.
pub fn build_router(store: RelayStore) -> Router {
    Router::new()
        .route("/relay/v1/health", get(health))
        .route("/relay/v1/auth/register", post(auth_register))
        .route("/relay/v1/auth/login", post(auth_login))
        .route("/relay/v1/auth/logout", post(auth_logout))
        .route("/relay/v1/auth/me", get(auth_me))
        .route("/relay/v1/rooms", post(rooms_create).get(rooms_list))
        .route("/relay/v1/rooms/join", post(rooms_join))
        .route("/relay/v1/rooms/{room_id}/agents", put(room_agents_put))
        .route("/relay/v1/rooms/{room_id}/roster", get(room_roster_get))
        .route(
            "/relay/v1/rooms/{room_id}/events",
            post(room_events_publish).get(room_events_list),
        )
        .route(
            "/relay/v1/rooms/{room_id}/envelopes",
            post(room_envelopes_send).get(room_envelopes_list),
        )
        .route(
            "/relay/v1/rooms/{room_id}/envelopes/claim",
            post(room_envelopes_claim),
        )
        .route(
            "/relay/v1/rooms/{room_id}/envelopes/{id}/complete",
            post(room_envelopes_complete),
        )
        .fallback(|| async { ApiError::not_found("接口不存在。") })
        .layer(DefaultBodyLimit::max(MAX_RELAY_BODY_BYTES))
        .with_state(store)
}

async fn run_db<T, F>(work: F) -> Result<Json<T>, ApiError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, ApiError> + Send + 'static,
{
    let value = tokio::task::spawn_blocking(work)
        .await
        .map_err(ApiError::internal)??;
    Ok(Json(value))
}

fn extract_bearer_token(headers: &HeaderMap) -> Result<String, ApiError> {
    let raw = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ApiError::unauthorized("缺少 Bearer 认证令牌。"))?;
    let token = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::unauthorized("Authorization 头格式无效。"))?;
    Ok(token.to_owned())
}

fn parse_query_map(uri: &Uri) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(query) = uri.query() {
        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            map.insert(percent_decode(k), percent_decode(v));
        }
    }
    map
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'+' {
            out.push(b' ');
            idx += 1;
        } else if bytes[idx] == b'%' && idx + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[idx + 1..idx + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    idx += 3;
                    continue;
                }
            }
            out.push(bytes[idx]);
            idx += 1;
        } else {
            out.push(bytes[idx]);
            idx += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "service": "agentcrew-relay" }))
}

async fn auth_register(
    State(store): State<RelayStore>,
    Json(req): Json<RegisterRequest>,
) -> Result<Json<crate::relay_protocol::AuthResponse>, ApiError> {
    run_db(move || store.register(req)).await
}

async fn auth_login(
    State(store): State<RelayStore>,
    Json(req): Json<LoginRequest>,
) -> Result<Json<crate::relay_protocol::AuthResponse>, ApiError> {
    run_db(move || store.login(req)).await
}

async fn auth_logout(
    State(store): State<RelayStore>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let token = extract_bearer_token(&headers)?;
    run_db(move || {
        store.logout(&token)?;
        Ok(json!({ "ok": true }))
    })
    .await
}

async fn auth_me(
    State(store): State<RelayStore>,
    headers: HeaderMap,
) -> Result<Json<UserProfile>, ApiError> {
    let token = extract_bearer_token(&headers)?;
    run_db(move || store.authenticate(&token)).await
}

async fn rooms_create(
    State(store): State<RelayStore>,
    headers: HeaderMap,
    Json(req): Json<CreateRoomRequest>,
) -> Result<Json<crate::relay_protocol::RoomSummary>, ApiError> {
    let token = extract_bearer_token(&headers)?;
    run_db(move || {
        let user = store.authenticate(&token)?;
        store.create_room(&user, req)
    })
    .await
}

async fn rooms_list(
    State(store): State<RelayStore>,
    headers: HeaderMap,
) -> Result<Json<Vec<crate::relay_protocol::RoomSummary>>, ApiError> {
    let token = extract_bearer_token(&headers)?;
    run_db(move || {
        let user = store.authenticate(&token)?;
        store.list_rooms(&user)
    })
    .await
}

async fn rooms_join(
    State(store): State<RelayStore>,
    headers: HeaderMap,
    Json(req): Json<JoinRoomRequest>,
) -> Result<Json<crate::relay_protocol::RoomSummary>, ApiError> {
    let token = extract_bearer_token(&headers)?;
    run_db(move || {
        let user = store.authenticate(&token)?;
        store.join_room(&user, req)
    })
    .await
}

fn validate_agent_id(raw: &str) -> Result<String, ApiError> {
    let id = raw.trim();
    let len = id.chars().count();
    if !(1..=64).contains(&len) {
        return Err(ApiError::bad_request(
            "Agent 标识长度需在 1–64 个字符之间。",
        ));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        return Err(ApiError::bad_request(
            "Agent 标识仅支持字母、数字及 - _ . : 字符。",
        ));
    }
    Ok(id.to_owned())
}

async fn room_agents_put(
    State(store): State<RelayStore>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<UpdateRoomAgentsRequest>,
) -> Result<Json<Vec<RoomPeerAgent>>, ApiError> {
    let token = extract_bearer_token(&headers)?;
    run_db(move || {
        let user = store.authenticate(&token)?;
        // Phase 1: validate exposed agent definitions before opening a write transaction.
        let mut prepared: Vec<ExposedAgentSpec> = Vec::with_capacity(req.agents.len());
        for spec in req.agents {
            let agent_id = validate_agent_id(&spec.agent_id)?;
            if prepared.iter().any(|p| p.agent_id == agent_id) {
                return Err(ApiError::bad_request(format!(
                    "重复的暴露 Agent 标识：{agent_id}。"
                )));
            }
            let capabilities =
                normalize_capabilities(&spec.capabilities).map_err(ApiError::bad_request)?;
            let provider_kind = spec.provider_kind.trim();
            if provider_kind.is_empty() {
                return Err(ApiError::bad_request("Agent 提供方类型不能为空。"));
            }
            let display_name = if spec.display_name.trim().is_empty() {
                agent_id.clone()
            } else {
                spec.display_name.trim().to_owned()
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
                agent_id,
                display_name,
                provider_kind: provider_kind.to_owned(),
                model_hint,
                capabilities,
                availability,
            });
        }

        let mut conn = store.connect()?;
        require_room_member(&conn, &room_id, &user.user_id)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(ApiError::internal)?;
        tx.execute(
            "DELETE FROM relay_room_agents WHERE room_id = ?1 AND user_id = ?2",
            params![&room_id, &user.user_id],
        )
        .map_err(ApiError::internal)?;
        for item in &prepared {
            let caps_json =
                serde_json::to_string(&item.capabilities).map_err(ApiError::internal)?;
            tx.execute(
                "INSERT INTO relay_room_agents(
                    room_id, user_id, agent_id, display_name, provider_kind,
                    model_hint, capabilities_json, availability
                 ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    &room_id,
                    &user.user_id,
                    &item.agent_id,
                    &item.display_name,
                    &item.provider_kind,
                    &item.model_hint,
                    &caps_json,
                    &item.availability,
                ],
            )
            .map_err(ApiError::internal)?;
        }
        tx.commit().map_err(ApiError::internal)?;
        query_room_agents(&conn, &room_id, Some(&user.user_id))
    })
    .await
}

fn query_room_agents(
    conn: &rusqlite::Connection,
    room_id: &str,
    only_user_id: Option<&str>,
) -> Result<Vec<RoomPeerAgent>, ApiError> {
    let mut stmt = conn
        .prepare(
            "SELECT u.handle, u.display_name, a.agent_id, a.display_name,
                    a.provider_kind, a.model_hint, a.capabilities_json,
                    a.availability, a.updated_at
             FROM relay_room_agents a
             JOIN relay_room_members m ON m.room_id = a.room_id AND m.user_id = a.user_id
             JOIN relay_users u ON u.user_id = a.user_id
             WHERE a.room_id = ?1 AND (?2 IS NULL OR a.user_id = ?2)
             ORDER BY u.handle ASC, a.agent_id ASC",
        )
        .map_err(ApiError::internal)?;
    let rows = stmt
        .query_map(params![room_id, only_user_id], |r| {
            let handle: String = r.get(0)?;
            let agent_id: String = r.get(2)?;
            let caps_raw: String = r.get(6)?;
            let capabilities: Vec<String> = serde_json::from_str(&caps_raw).unwrap_or_default();
            Ok(RoomPeerAgent {
                address: format!("@{handle}/{agent_id}"),
                handle,
                user_display_name: r.get(1)?,
                agent_id,
                agent_display_name: r.get(3)?,
                provider_kind: r.get(4)?,
                model_hint: r.get(5)?,
                capabilities,
                availability: r.get(7)?,
                updated_at: r.get(8)?,
            })
        })
        .map_err(ApiError::internal)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item.map_err(ApiError::internal)?);
    }
    Ok(out)
}

async fn room_roster_get(
    State(store): State<RelayStore>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<RoomRosterResponse>, ApiError> {
    let token = extract_bearer_token(&headers)?;
    run_db(move || {
        let user = store.authenticate(&token)?;
        let conn = store.connect()?;
        require_room_member(&conn, &room_id, &user.user_id)?;
        let mut stmt = conn
            .prepare(
                "SELECT u.user_id, u.handle, u.display_name, m.role, m.joined_at
                 FROM relay_room_members m
                 JOIN relay_users u ON u.user_id = m.user_id
                 WHERE m.room_id = ?1
                 ORDER BY m.joined_at ASC, u.handle ASC",
            )
            .map_err(ApiError::internal)?;
        let rows = stmt
            .query_map(params![&room_id], |r| {
                Ok(RoomMemberView {
                    user_id: r.get(0)?,
                    handle: r.get(1)?,
                    display_name: r.get(2)?,
                    role: r.get(3)?,
                    joined_at: r.get(4)?,
                })
            })
            .map_err(ApiError::internal)?;
        let mut members = Vec::new();
        for item in rows {
            members.push(item.map_err(ApiError::internal)?);
        }
        let agents = query_room_agents(&conn, &room_id, None)?;
        Ok(RoomRosterResponse {
            room_id,
            members,
            agents,
        })
    })
    .await
}

async fn room_events_publish(
    State(store): State<RelayStore>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<PublishEventRequest>,
) -> Result<Json<RoomEvent>, ApiError> {
    let token = extract_bearer_token(&headers)?;
    run_db(move || {
        let user = store.authenticate(&token)?;
        let event_type = req.event_type.trim().to_owned();
        if event_type.is_empty() {
            return Err(ApiError::bad_request("事件类型不能为空。"));
        }
        let client_event_id = req
            .client_event_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let payload_json = serde_json::to_string(&req.payload).map_err(ApiError::internal)?;

        let mut conn = store.connect()?;
        let role = require_room_member(&conn, &room_id, &user.user_id)?;
        if event_type == "shared_doc_upsert" && role != "creator" {
            return Err(ApiError::forbidden("仅房间创建者可发布公共文档更新事件。"));
        }
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(ApiError::internal)?;
        if let Some(ref cid) = client_event_id {
            let existing = tx
                .query_row(
                    "SELECT seq, room_id, event_type, actor_handle, client_event_id, payload_json, created_at
                     FROM relay_events WHERE room_id = ?1 AND client_event_id = ?2",
                    params![&room_id, cid],
                    map_event_row,
                )
                .optional()
                .map_err(ApiError::internal)?;
            if let Some(ev) = existing {
                return Ok(ev);
            }
        }
        let seq: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM relay_events WHERE room_id = ?1",
                params![&room_id],
                |r| r.get(0),
            )
            .map_err(ApiError::internal)?;
        tx.execute(
            "INSERT INTO relay_events(room_id, seq, event_type, actor_handle, client_event_id, payload_json)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![&room_id, seq, &event_type, &user.handle, &client_event_id, &payload_json],
        )
        .map_err(ApiError::internal)?;
        let event = tx
            .query_row(
                "SELECT seq, room_id, event_type, actor_handle, client_event_id, payload_json, created_at
                 FROM relay_events WHERE room_id = ?1 AND seq = ?2",
                params![&room_id, seq],
                map_event_row,
            )
            .map_err(ApiError::internal)?;
        tx.commit().map_err(ApiError::internal)?;
        Ok(event)
    })
    .await
}

async fn room_events_list(
    State(store): State<RelayStore>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<Vec<RoomEvent>>, ApiError> {
    let token = extract_bearer_token(&headers)?;
    let query = parse_query_map(&uri);
    let after_seq = query
        .get("after_seq")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    let limit = query
        .get("limit")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(100)
        .clamp(1, 500);
    run_db(move || {
        let user = store.authenticate(&token)?;
        let conn = store.connect()?;
        require_room_member(&conn, &room_id, &user.user_id)?;
        let mut stmt = conn
            .prepare(
                "SELECT seq, room_id, event_type, actor_handle, client_event_id, payload_json, created_at
                 FROM relay_events
                 WHERE room_id = ?1 AND seq > ?2
                 ORDER BY seq ASC
                 LIMIT ?3",
            )
            .map_err(ApiError::internal)?;
        let rows = stmt
            .query_map(params![&room_id, after_seq, limit], map_event_row)
            .map_err(ApiError::internal)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item.map_err(ApiError::internal)?);
        }
        Ok(out)
    })
    .await
}

fn map_event_row(r: &Row<'_>) -> rusqlite::Result<RoomEvent> {
    let raw_payload: String = r.get(5)?;
    let payload: Value = serde_json::from_str(&raw_payload).unwrap_or(Value::Null);
    Ok(RoomEvent {
        seq: r.get(0)?,
        room_id: r.get(1)?,
        event_type: r.get(2)?,
        actor_handle: r.get(3)?,
        client_event_id: r.get(4)?,
        payload,
        created_at: r.get(6)?,
    })
}

fn validate_patch_payload(patch: Option<&CodePatchPayload>) -> Result<Option<String>, ApiError> {
    let Some(p) = patch else {
        return Ok(None);
    };
    if p.patch_text.len() > MAX_PATCH_TEXT_BYTES {
        return Err(ApiError::bad_request(
            "代码补丁体积超过 1 MB 上限，请改用远端分支协作。",
        ));
    }
    serde_json::to_string(p)
        .map(Some)
        .map_err(ApiError::internal)
}

async fn room_envelopes_send(
    State(store): State<RelayStore>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<SendEnvelopeRequest>,
) -> Result<Json<RelayEnvelope>, ApiError> {
    let token = extract_bearer_token(&headers)?;
    run_db(move || {
        let user = store.authenticate(&token)?;
        let to_handle = validate_handle(&req.to_handle).map_err(ApiError::bad_request)?;
        let to_agent = req.to_agent.trim().to_owned();
        let kind = req.kind.trim().to_owned();
        let mode = req.mode.trim().to_owned();
        let title = req.title.trim().to_owned();
        if to_agent.is_empty() || kind.is_empty() || mode.is_empty() || title.is_empty() {
            return Err(ApiError::bad_request(
                "目标 Agent、信封类型、执行模式与标题均不能为空。",
            ));
        }
        let patch_json = validate_patch_payload(req.patch.as_ref())?;
        let context_json = serde_json::to_string(&req.context_slice).map_err(ApiError::internal)?;
        let from_agent = req
            .from_agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let reply_to = req
            .reply_to_envelope_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let conn = store.connect()?;
        require_room_member(&conn, &room_id, &user.user_id)?;
        let caps_raw: Option<String> = conn
            .query_row(
                "SELECT a.capabilities_json
                 FROM relay_room_agents a
                 JOIN relay_users u ON u.user_id = a.user_id
                 JOIN relay_room_members m ON m.room_id = a.room_id AND m.user_id = a.user_id
                 WHERE a.room_id = ?1 AND u.handle = ?2 AND a.agent_id = ?3",
                params![&room_id, &to_handle, &to_agent],
                |r| r.get(0),
            )
            .optional()
            .map_err(ApiError::internal)?;
        let Some(caps_raw) = caps_raw else {
            return Err(ApiError::bad_request(format!(
                "目标 Agent @{to_handle}/{to_agent} 未在当前协作房间暴露。"
            )));
        };
        let caps: Vec<String> = serde_json::from_str(&caps_raw).unwrap_or_default();
        let allowed = if mode == "write" {
            caps.iter().any(|c| c == CAP_WRITE_CODE)
        } else if kind == "review" {
            caps.iter().any(|c| c == CAP_REVIEW)
        } else {
            caps.iter().any(|c| c == CAP_DISCUSS || c == CAP_READ_CODE)
        };
        if !allowed {
            return Err(ApiError::bad_request(format!(
                "目标 Agent @{to_handle}/{to_agent} 未声明该任务所需能力，职责不匹配。"
            )));
        }

        let id = uuid::Uuid::new_v4().to_string();
        conn.execute(
            "INSERT INTO relay_envelopes(
                id, room_id, from_handle, from_agent, to_handle, to_agent,
                kind, mode, title, context_slice_json, reply_to_envelope_id,
                patch_json, status
             ) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending')",
            params![
                &id,
                &room_id,
                &user.handle,
                &from_agent,
                &to_handle,
                &to_agent,
                &kind,
                &mode,
                &title,
                &context_json,
                &reply_to,
                &patch_json,
            ],
        )
        .map_err(ApiError::internal)?;
        fetch_envelope(&conn, &room_id, &id)
    })
    .await
}

async fn room_envelopes_list(
    State(store): State<RelayStore>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<Vec<RelayEnvelope>>, ApiError> {
    let token = extract_bearer_token(&headers)?;
    let query = parse_query_map(&uri);
    let status_filter = query
        .get("status")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let limit = query
        .get("limit")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(200)
        .clamp(1, 500);
    run_db(move || {
        let user = store.authenticate(&token)?;
        let conn = store.connect()?;
        require_room_member(&conn, &room_id, &user.user_id)?;
        let mut stmt = conn
            .prepare(
                "SELECT id, room_id, from_handle, from_agent, to_handle, to_agent,
                        kind, mode, title, context_slice_json, reply_to_envelope_id,
                        result_summary, patch_json, status, created_at, updated_at
                 FROM relay_envelopes
                 WHERE room_id = ?1 AND (?2 IS NULL OR status = ?2)
                 ORDER BY created_at ASC, rowid ASC
                 LIMIT ?3",
            )
            .map_err(ApiError::internal)?;
        let rows = stmt
            .query_map(params![&room_id, &status_filter, limit], map_envelope_row)
            .map_err(ApiError::internal)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item.map_err(ApiError::internal)?);
        }
        Ok(out)
    })
    .await
}

async fn room_envelopes_claim(
    State(store): State<RelayStore>,
    Path(room_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<RelayEnvelope>>, ApiError> {
    let token = extract_bearer_token(&headers)?;
    run_db(move || {
        let user = store.authenticate(&token)?;
        let mut conn = store.connect()?;
        require_room_member(&conn, &room_id, &user.user_id)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(ApiError::internal)?;
        let pending_ids: Vec<String> = {
            let mut stmt = tx
                .prepare(
                    "SELECT id FROM relay_envelopes
                     WHERE room_id = ?1 AND to_handle = ?2 AND status = 'pending'
                     ORDER BY created_at ASC, rowid ASC
                     LIMIT 50",
                )
                .map_err(ApiError::internal)?;
            let rows = stmt
                .query_map(params![&room_id, &user.handle], |r| r.get(0))
                .map_err(ApiError::internal)?;
            let mut ids = Vec::new();
            for item in rows {
                ids.push(item.map_err(ApiError::internal)?);
            }
            ids
        };
        let mut claimed = Vec::with_capacity(pending_ids.len());
        for id in &pending_ids {
            tx.execute(
                "UPDATE relay_envelopes
                 SET status = 'claimed', updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
                 WHERE room_id = ?1 AND id = ?2 AND status = 'pending'",
                params![&room_id, id],
            )
            .map_err(ApiError::internal)?;
            claimed.push(fetch_envelope(&tx, &room_id, id)?);
        }
        tx.commit().map_err(ApiError::internal)?;
        Ok(claimed)
    })
    .await
}

async fn room_envelopes_complete(
    State(store): State<RelayStore>,
    Path((room_id, id)): Path<(String, String)>,
    headers: HeaderMap,
    Json(req): Json<CompleteEnvelopeRequest>,
) -> Result<Json<RelayEnvelope>, ApiError> {
    let token = extract_bearer_token(&headers)?;
    run_db(move || {
        let user = store.authenticate(&token)?;
        let next_status = req.status.trim();
        if !matches!(next_status, "completed" | "failed" | "objection") {
            return Err(ApiError::bad_request(
                "信封完成状态仅支持 completed、failed 或 objection。",
            ));
        }
        let patch_json = validate_patch_payload(req.patch.as_ref())?;
        let summary = req.result_summary.trim().to_owned();

        let mut conn = store.connect()?;
        require_room_member(&conn, &room_id, &user.user_id)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(ApiError::internal)?;
        let existing = tx
            .query_row(
                "SELECT to_handle, status FROM relay_envelopes WHERE room_id = ?1 AND id = ?2",
                params![&room_id, &id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(ApiError::internal)?;
        let Some((to_handle, current_status)) = existing else {
            return Err(ApiError::not_found("目标信封不存在。"));
        };
        if to_handle != user.handle {
            return Err(ApiError::forbidden("仅目标接收方可以回填该信封结果。"));
        }
        if current_status != "claimed" {
            return Err(ApiError::conflict(
                "仅处于已认领（claimed）状态的信封可回填完成结果。",
            ));
        }
        tx.execute(
            "UPDATE relay_envelopes
             SET status = ?1,
                 result_summary = ?2,
                 patch_json = COALESCE(?3, patch_json),
                 updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
             WHERE room_id = ?4 AND id = ?5",
            params![next_status, &summary, &patch_json, &room_id, &id],
        )
        .map_err(ApiError::internal)?;
        let updated = fetch_envelope(&tx, &room_id, &id)?;
        tx.commit().map_err(ApiError::internal)?;
        Ok(updated)
    })
    .await
}

fn fetch_envelope(
    conn: &rusqlite::Connection,
    room_id: &str,
    id: &str,
) -> Result<RelayEnvelope, ApiError> {
    conn.query_row(
        "SELECT id, room_id, from_handle, from_agent, to_handle, to_agent,
                kind, mode, title, context_slice_json, reply_to_envelope_id,
                result_summary, patch_json, status, created_at, updated_at
         FROM relay_envelopes
         WHERE room_id = ?1 AND id = ?2",
        params![room_id, id],
        map_envelope_row,
    )
    .map_err(ApiError::internal)
}

fn map_envelope_row(r: &Row<'_>) -> rusqlite::Result<RelayEnvelope> {
    let raw_ctx: String = r.get(9)?;
    let context_slice: Value = serde_json::from_str(&raw_ctx).unwrap_or(Value::Null);
    let raw_patch: Option<String> = r.get(12)?;
    let patch: Option<CodePatchPayload> = raw_patch.and_then(|s| serde_json::from_str(&s).ok());
    Ok(RelayEnvelope {
        id: r.get(0)?,
        room_id: r.get(1)?,
        from_handle: r.get(2)?,
        from_agent: r.get(3)?,
        to_handle: r.get(4)?,
        to_agent: r.get(5)?,
        kind: r.get(6)?,
        mode: r.get(7)?,
        title: r.get(8)?,
        context_slice,
        reply_to_envelope_id: r.get(10)?,
        result_summary: r.get(11)?,
        patch,
        status: r.get(13)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
    })
}
