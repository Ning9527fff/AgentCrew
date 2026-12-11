use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Capability tag indicating the exposed agent may participate in group discussions.
pub const CAP_DISCUSS: &str = "discuss";

/// Capability tag indicating the exposed agent may inspect and analyze repository code.
pub const CAP_READ_CODE: &str = "read_code";

/// Capability tag indicating the exposed agent may modify code and produce patch streams.
pub const CAP_WRITE_CODE: &str = "write_code";

/// Capability tag indicating the exposed agent may review code changes or contracts.
pub const CAP_REVIEW: &str = "review";

/// Controlled allowlist of capabilities that a user can grant to an exposed room agent.
pub const ALLOWED_CAPABILITIES: &[&str] = &[CAP_DISCUSS, CAP_READ_CODE, CAP_WRITE_CODE, CAP_REVIEW];

/// Maximum byte size allowed for an inline unified Git patch payload (1 MB).
pub const MAX_PATCH_TEXT_BYTES: usize = 1024 * 1024;

/// Validates and normalizes a user handle (`2..=24` characters of `[a-z0-9_-]`)
/// used in `@<handle>/<agent_id>` addressing.
pub fn validate_handle(handle: &str) -> Result<String, String> {
    let normalized = handle.trim().to_ascii_lowercase();
    let len = normalized.chars().count();
    if !(2..=24).contains(&len) {
        return Err("账号标识（handle）长度需为 2–24 个字符。".into());
    }
    if !normalized
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err("账号标识仅支持小写字母、数字、连字符（-）或下划线（_）。".into());
    }
    Ok(normalized)
}

/// Validates and deduplicates declared agent capabilities against the controlled allowlist.
pub fn normalize_capabilities(caps: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for raw in caps {
        let cap = raw.trim();
        if cap.is_empty() {
            continue;
        }
        if !ALLOWED_CAPABILITIES.contains(&cap) {
            return Err(format!("不支持的 Agent 能力标签：{cap}。"));
        }
        if !out.iter().any(|existing| existing == cap) {
            out.push(cap.to_owned());
        }
    }
    if out.is_empty() {
        return Err("每个暴露的 Agent 至少需要勾选一项能力标签。".into());
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub handle: String,
    pub display_name: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub handle: String,
    pub password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthResponse {
    pub user_id: String,
    pub handle: String,
    pub display_name: String,
    pub auth_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserProfile {
    pub user_id: String,
    pub handle: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRoomRequest {
    pub name: String,
    pub mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JoinRoomRequest {
    pub invite_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomSummary {
    pub room_id: String,
    pub name: String,
    pub mode: String,
    pub creator_handle: String,
    pub invite_code: String,
    pub role: String,
    pub member_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExposedAgentSpec {
    pub agent_id: String,
    pub display_name: String,
    pub provider_kind: String,
    pub model_hint: Option<String>,
    pub capabilities: Vec<String>,
    pub availability: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateRoomAgentsRequest {
    pub agents: Vec<ExposedAgentSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoomPeerAgent {
    pub address: String,
    pub handle: String,
    pub user_display_name: String,
    pub agent_id: String,
    pub agent_display_name: String,
    pub provider_kind: String,
    pub model_hint: Option<String>,
    pub capabilities: Vec<String>,
    pub availability: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomMemberView {
    pub user_id: String,
    pub handle: String,
    pub display_name: String,
    pub role: String,
    pub joined_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomRosterResponse {
    pub room_id: String,
    pub members: Vec<RoomMemberView>,
    pub agents: Vec<RoomPeerAgent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishEventRequest {
    pub event_type: String,
    pub client_event_id: Option<String>,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomEvent {
    pub seq: i64,
    pub room_id: String,
    pub event_type: String,
    pub actor_handle: String,
    pub client_event_id: Option<String>,
    pub payload: Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodePatchPayload {
    pub base_head: String,
    pub files: Vec<String>,
    pub patch_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendEnvelopeRequest {
    #[serde(default)]
    pub from_agent: Option<String>,
    pub to_handle: String,
    pub to_agent: String,
    pub kind: String,
    pub mode: String,
    pub title: String,
    pub context_slice: Value,
    pub reply_to_envelope_id: Option<String>,
    pub patch: Option<CodePatchPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompleteEnvelopeRequest {
    pub status: String,
    pub result_summary: String,
    pub patch: Option<CodePatchPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayEnvelope {
    pub id: String,
    pub room_id: String,
    pub from_handle: String,
    pub from_agent: Option<String>,
    pub to_handle: String,
    pub to_agent: String,
    pub kind: String,
    pub mode: String,
    pub title: String,
    pub context_slice: Value,
    pub reply_to_envelope_id: Option<String>,
    pub result_summary: Option<String>,
    pub patch: Option<CodePatchPayload>,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}
