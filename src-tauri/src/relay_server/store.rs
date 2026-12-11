use crate::relay_protocol::{
    validate_handle, AuthResponse, CreateRoomRequest, JoinRoomRequest, LoginRequest,
    RegisterRequest, RoomSummary, UserProfile,
};
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Number of iterated SHA-256 rounds applied with a 16-byte per-user random salt.
const PASSWORD_HASH_ROUNDS: usize = 10_000;

/// Default Bearer session validity window (30 days in seconds).
const SESSION_TTL_SECS: i64 = 30 * 24 * 3600;

/// Maximum idle SQLite connections retained per RelayStore instance.
const MAX_IDLE_CONNECTIONS: usize = 8;

/// Unambiguous 32-character alphabet for 8-character room invite codes.
const INVITE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

pub(super) struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl ApiError {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "bad_request",
            message: message.into(),
        }
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: "unauthorized",
            message: message.into(),
        }
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: "forbidden",
            message: message.into(),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            code: "not_found",
            message: message.into(),
        }
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "conflict",
            message: message.into(),
        }
    }

    pub fn internal(error: impl std::fmt::Display) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "internal_error",
            message: format!("服务内部存储操作失败：{error}。"),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({
                "error": self.message,
                "code": self.code,
                "message": self.message,
            })),
        )
            .into_response()
    }
}

pub(super) struct PooledRelayConn {
    conn: Option<Connection>,
    pool: Arc<Mutex<Vec<Connection>>>,
}

impl Deref for PooledRelayConn {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        self.conn.as_ref().expect("relay connection already taken")
    }
}

impl DerefMut for PooledRelayConn {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.conn.as_mut().expect("relay connection already taken")
    }
}

impl Drop for PooledRelayConn {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            if !conn.is_autocommit() {
                return;
            }
            if let Ok(mut idle) = self.pool.lock() {
                if idle.len() < MAX_IDLE_CONNECTIONS {
                    idle.push(conn);
                }
            }
        }
    }
}

#[derive(Clone)]
pub struct RelayStore {
    path: PathBuf,
    pool: Arc<Mutex<Vec<Connection>>>,
}

impl RelayStore {
    /// Opens or initializes the standalone SQLite store for `agentcrew-relay`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("无法创建 Relay 数据库目录：{e}"))?;
            }
        }
        let store = Self {
            path,
            pool: Arc::new(Mutex::new(Vec::new())),
        };
        let conn = store.connect().map_err(|e| e.message)?;
        conn.execute_batch(RELAY_SCHEMA_SQL)
            .map_err(|e| format!("初始化 Relay 数据库表结构失败：{e}"))?;
        Ok(store)
    }

    pub(super) fn connect(&self) -> Result<PooledRelayConn, ApiError> {
        let cached = self
            .pool
            .lock()
            .map_err(|e| ApiError::internal(e.to_string()))?
            .pop();
        if let Some(conn) = cached {
            return Ok(PooledRelayConn {
                conn: Some(conn),
                pool: self.pool.clone(),
            });
        }
        let conn = Connection::open(&self.path).map_err(ApiError::internal)?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
            .map_err(ApiError::internal)?;
        conn.pragma_update(None, "foreign_keys", true)
            .map_err(ApiError::internal)?;
        conn.busy_timeout(Duration::from_secs(10))
            .map_err(ApiError::internal)?;
        Ok(PooledRelayConn {
            conn: Some(conn),
            pool: self.pool.clone(),
        })
    }

    pub(super) fn register(&self, req: RegisterRequest) -> Result<AuthResponse, ApiError> {
        let handle = validate_handle(&req.handle).map_err(ApiError::bad_request)?;
        if req.password.chars().count() < 6 || req.password.len() > 256 {
            return Err(ApiError::bad_request("密码长度需在 6–256 个字符之间。"));
        }
        let trimmed_name = req.display_name.trim();
        let display_name = if trimmed_name.is_empty() {
            handle.clone()
        } else if trimmed_name.chars().count() > 64 {
            return Err(ApiError::bad_request("显示名称不能超过 64 个字符。"));
        } else {
            trimmed_name.to_owned()
        };

        let salt = random_salt_16();
        let salt_hex = hex_encode(&salt);
        let password_hash = derive_password_hash(&req.password, &salt);
        let user_id = uuid::Uuid::new_v4().to_string();
        let raw_token = generate_bearer_token();
        let token_hash = sha256_hex(&raw_token);
        let expires_at = now_epoch() + SESSION_TTL_SECS;

        let mut conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(ApiError::internal)?;
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM relay_users WHERE handle = ?1",
                params![&handle],
                |r| r.get(0),
            )
            .optional()
            .map_err(ApiError::internal)?;
        if exists.is_some() {
            return Err(ApiError::conflict("该账号标识已被注册。"));
        }
        tx.execute(
            "INSERT INTO relay_users(user_id, handle, display_name, password_salt, password_hash)
             VALUES(?1, ?2, ?3, ?4, ?5)",
            params![&user_id, &handle, &display_name, &salt_hex, &password_hash],
        )
        .map_err(ApiError::internal)?;
        tx.execute(
            "INSERT INTO relay_sessions(token_hash, user_id, expires_at) VALUES(?1, ?2, ?3)",
            params![&token_hash, &user_id, expires_at],
        )
        .map_err(ApiError::internal)?;
        tx.commit().map_err(ApiError::internal)?;

        Ok(AuthResponse {
            user_id,
            handle,
            display_name,
            auth_token: raw_token,
        })
    }

    pub(super) fn login(&self, req: LoginRequest) -> Result<AuthResponse, ApiError> {
        let handle = req.handle.trim().to_ascii_lowercase();
        let conn = self.connect()?;
        let row: Option<(String, String, String, String)> = conn
            .query_row(
                "SELECT user_id, display_name, password_salt, password_hash
                 FROM relay_users WHERE handle = ?1",
                params![&handle],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(ApiError::internal)?;
        let Some((user_id, display_name, salt_hex, expected_hash)) = row else {
            return Err(ApiError::unauthorized("账号或密码错误。"));
        };
        let salt = decode_salt_16(&salt_hex).ok_or_else(|| ApiError::internal("盐值格式损坏"))?;
        let candidate_hash = derive_password_hash(&req.password, &salt);
        if !constant_time_eq(candidate_hash.as_bytes(), expected_hash.as_bytes()) {
            return Err(ApiError::unauthorized("账号或密码错误。"));
        }

        let raw_token = generate_bearer_token();
        let token_hash = sha256_hex(&raw_token);
        let expires_at = now_epoch() + SESSION_TTL_SECS;
        conn.execute(
            "INSERT INTO relay_sessions(token_hash, user_id, expires_at) VALUES(?1, ?2, ?3)",
            params![&token_hash, &user_id, expires_at],
        )
        .map_err(ApiError::internal)?;

        Ok(AuthResponse {
            user_id,
            handle,
            display_name,
            auth_token: raw_token,
        })
    }

    pub(super) fn authenticate(&self, raw_token: &str) -> Result<UserProfile, ApiError> {
        let token_hash = sha256_hex(raw_token);
        let now = now_epoch();
        let conn = self.connect()?;
        let profile = conn
            .query_row(
                "SELECT u.user_id, u.handle, u.display_name
                 FROM relay_sessions s
                 JOIN relay_users u ON u.user_id = s.user_id
                 WHERE s.token_hash = ?1 AND s.expires_at > ?2",
                params![&token_hash, now],
                |r| {
                    Ok(UserProfile {
                        user_id: r.get(0)?,
                        handle: r.get(1)?,
                        display_name: r.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(ApiError::internal)?;
        profile.ok_or_else(|| ApiError::unauthorized("登录会话无效或已过期，请重新登录。"))
    }

    pub(super) fn logout(&self, raw_token: &str) -> Result<(), ApiError> {
        let token_hash = sha256_hex(raw_token);
        let conn = self.connect()?;
        let removed = conn
            .execute(
                "DELETE FROM relay_sessions WHERE token_hash = ?1",
                params![&token_hash],
            )
            .map_err(ApiError::internal)?;
        if removed == 0 {
            return Err(ApiError::unauthorized("登录会话无效或已注销。"));
        }
        Ok(())
    }

    pub(super) fn create_room(
        &self,
        user: &UserProfile,
        req: CreateRoomRequest,
    ) -> Result<RoomSummary, ApiError> {
        let name = req.name.trim();
        if name.is_empty() || name.chars().count() > 80 {
            return Err(ApiError::bad_request(
                "协作房间名称长度需在 1–80 个字符之间。",
            ));
        }
        let raw_mode = req.mode.trim();
        let mode = if raw_mode.is_empty() {
            "collaboration"
        } else {
            raw_mode
        };
        let room_id = uuid::Uuid::new_v4().to_string();

        let mut conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(ApiError::internal)?;
        let invite_code = allocate_unique_invite_code(&tx)?;
        tx.execute(
            "INSERT INTO relay_rooms(room_id, name, mode, creator_user_id, creator_handle, invite_code)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            params![&room_id, name, mode, &user.user_id, &user.handle, &invite_code],
        )
        .map_err(ApiError::internal)?;
        tx.execute(
            "INSERT INTO relay_room_members(room_id, user_id, role) VALUES(?1, ?2, 'creator')",
            params![&room_id, &user.user_id],
        )
        .map_err(ApiError::internal)?;
        tx.commit().map_err(ApiError::internal)?;

        Ok(RoomSummary {
            room_id,
            name: name.to_owned(),
            mode: mode.to_owned(),
            creator_handle: user.handle.clone(),
            invite_code,
            role: "creator".to_owned(),
            member_count: 1,
        })
    }

    pub(super) fn list_rooms(&self, user: &UserProfile) -> Result<Vec<RoomSummary>, ApiError> {
        let conn = self.connect()?;
        let mut stmt = conn
            .prepare(
                "SELECT r.room_id, r.name, r.mode, r.creator_handle, r.invite_code, m.role,
                        (SELECT COUNT(*) FROM relay_room_members c WHERE c.room_id = r.room_id)
                 FROM relay_room_members m
                 JOIN relay_rooms r ON r.room_id = m.room_id
                 WHERE m.user_id = ?1
                 ORDER BY m.joined_at ASC, r.room_id ASC",
            )
            .map_err(ApiError::internal)?;
        let rows = stmt
            .query_map(params![&user.user_id], |r| {
                Ok(RoomSummary {
                    room_id: r.get(0)?,
                    name: r.get(1)?,
                    mode: r.get(2)?,
                    creator_handle: r.get(3)?,
                    invite_code: r.get(4)?,
                    role: r.get(5)?,
                    member_count: r.get(6)?,
                })
            })
            .map_err(ApiError::internal)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item.map_err(ApiError::internal)?);
        }
        Ok(out)
    }

    pub(super) fn join_room(
        &self,
        user: &UserProfile,
        req: JoinRoomRequest,
    ) -> Result<RoomSummary, ApiError> {
        let code = req.invite_code.trim().to_ascii_uppercase();
        if code.is_empty() {
            return Err(ApiError::bad_request("邀请码不能为空。"));
        }
        let mut conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(ApiError::internal)?;
        let room_id: Option<String> = tx
            .query_row(
                "SELECT room_id FROM relay_rooms WHERE invite_code = ?1",
                params![&code],
                |r| r.get(0),
            )
            .optional()
            .map_err(ApiError::internal)?;
        let Some(room_id) = room_id else {
            return Err(ApiError::not_found("邀请码无效或协作房间不存在。"));
        };
        tx.execute(
            "INSERT OR IGNORE INTO relay_room_members(room_id, user_id, role)
             VALUES(?1, ?2, 'member')",
            params![&room_id, &user.user_id],
        )
        .map_err(ApiError::internal)?;
        let summary = tx
            .query_row(
                "SELECT r.room_id, r.name, r.mode, r.creator_handle, r.invite_code, m.role,
                        (SELECT COUNT(*) FROM relay_room_members c WHERE c.room_id = r.room_id)
                 FROM relay_rooms r
                 JOIN relay_room_members m ON m.room_id = r.room_id AND m.user_id = ?2
                 WHERE r.room_id = ?1",
                params![&room_id, &user.user_id],
                |r| {
                    Ok(RoomSummary {
                        room_id: r.get(0)?,
                        name: r.get(1)?,
                        mode: r.get(2)?,
                        creator_handle: r.get(3)?,
                        invite_code: r.get(4)?,
                        role: r.get(5)?,
                        member_count: r.get(6)?,
                    })
                },
            )
            .map_err(ApiError::internal)?;
        tx.commit().map_err(ApiError::internal)?;
        Ok(summary)
    }
}

pub(super) fn require_room_member(
    conn: &Connection,
    room_id: &str,
    user_id: &str,
) -> Result<String, ApiError> {
    conn.query_row(
        "SELECT role FROM relay_room_members WHERE room_id = ?1 AND user_id = ?2",
        params![room_id, user_id],
        |r| r.get(0),
    )
    .optional()
    .map_err(ApiError::internal)?
    .ok_or_else(|| ApiError::forbidden("无权访问该协作房间。"))
}

fn allocate_unique_invite_code(conn: &Connection) -> Result<String, ApiError> {
    for _ in 0..16 {
        let bytes = random_bytes_32();
        let code: String = bytes[..8]
            .iter()
            .map(|b| INVITE_ALPHABET[(b & 0x1f) as usize] as char)
            .collect();
        let taken: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM relay_rooms WHERE invite_code = ?1",
                params![&code],
                |r| r.get(0),
            )
            .optional()
            .map_err(ApiError::internal)?;
        if taken.is_none() {
            return Ok(code);
        }
    }
    Err(ApiError::internal("无法生成唯一房间邀请码"))
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn random_bytes_32() -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(uuid::Uuid::new_v4().as_bytes());
    hasher.update(uuid::Uuid::new_v4().as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn random_salt_16() -> [u8; 16] {
    let bytes = random_bytes_32();
    let mut salt = [0u8; 16];
    salt.copy_from_slice(&bytes[..16]);
    salt
}

fn generate_bearer_token() -> String {
    format!("acr_{}", hex_encode(&random_bytes_32()))
}

fn sha256_hex(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    hex_encode(&digest)
}

fn derive_password_hash(password: &str, salt: &[u8; 16]) -> String {
    let mut digest = {
        let mut hasher = Sha256::new();
        hasher.update(salt);
        hasher.update(password.as_bytes());
        hasher.finalize()
    };
    for _ in 1..PASSWORD_HASH_ROUNDS {
        let mut hasher = Sha256::new();
        hasher.update(salt);
        hasher.update(digest);
        digest = hasher.finalize();
    }
    hex_encode(&digest)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn decode_salt_16(hex: &str) -> Option<[u8; 16]> {
    if hex.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (idx, slot) in out.iter_mut().enumerate() {
        let slice = hex.get(idx * 2..idx * 2 + 2)?;
        *slot = u8::from_str_radix(slice, 16).ok()?;
    }
    Some(out)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

const RELAY_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS relay_users (
    user_id TEXT PRIMARY KEY,
    handle TEXT NOT NULL UNIQUE,
    display_name TEXT NOT NULL,
    password_salt TEXT NOT NULL,
    password_hash TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE TABLE IF NOT EXISTS relay_sessions (
    token_hash TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES relay_users(user_id) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE TABLE IF NOT EXISTS relay_rooms (
    room_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    mode TEXT NOT NULL,
    creator_user_id TEXT NOT NULL REFERENCES relay_users(user_id),
    creator_handle TEXT NOT NULL,
    invite_code TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE TABLE IF NOT EXISTS relay_room_members (
    room_id TEXT NOT NULL REFERENCES relay_rooms(room_id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES relay_users(user_id) ON DELETE CASCADE,
    role TEXT NOT NULL,
    joined_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    PRIMARY KEY (room_id, user_id)
);
CREATE TABLE IF NOT EXISTS relay_room_agents (
    room_id TEXT NOT NULL REFERENCES relay_rooms(room_id) ON DELETE CASCADE,
    user_id TEXT NOT NULL REFERENCES relay_users(user_id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL,
    display_name TEXT NOT NULL,
    provider_kind TEXT NOT NULL,
    model_hint TEXT,
    capabilities_json TEXT NOT NULL,
    availability TEXT NOT NULL,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    PRIMARY KEY (room_id, user_id, agent_id)
);
CREATE TABLE IF NOT EXISTS relay_events (
    room_id TEXT NOT NULL REFERENCES relay_rooms(room_id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    actor_handle TEXT NOT NULL,
    client_event_id TEXT,
    payload_json TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    PRIMARY KEY (room_id, seq)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_relay_events_room_client
    ON relay_events(room_id, client_event_id)
    WHERE client_event_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS relay_envelopes (
    id TEXT PRIMARY KEY,
    room_id TEXT NOT NULL REFERENCES relay_rooms(room_id) ON DELETE CASCADE,
    from_handle TEXT NOT NULL,
    from_agent TEXT,
    to_handle TEXT NOT NULL,
    to_agent TEXT NOT NULL,
    kind TEXT NOT NULL,
    mode TEXT NOT NULL,
    title TEXT NOT NULL,
    context_slice_json TEXT NOT NULL,
    reply_to_envelope_id TEXT,
    result_summary TEXT,
    patch_json TEXT,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX IF NOT EXISTS idx_relay_envelopes_room_claim
    ON relay_envelopes(room_id, to_handle, status, created_at);
";
