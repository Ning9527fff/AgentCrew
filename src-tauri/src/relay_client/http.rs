use super::store::normalize_server_url;
use crate::relay_protocol::{
    AuthResponse, CompleteEnvelopeRequest, CreateRoomRequest, JoinRoomRequest, LoginRequest,
    PublishEventRequest, RegisterRequest, RelayEnvelope, RoomEvent, RoomPeerAgent,
    RoomRosterResponse, RoomSummary, SendEnvelopeRequest, UpdateRoomAgentsRequest,
};
use reqwest::Method;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use std::sync::OnceLock;
use std::time::Duration;

/// Default connection timeout when reaching an independent `agentcrew-relay` process.
const CONNECT_TIMEOUT_SECS: u64 = 10;

/// Maximum total duration for a single Relay control-plane HTTP request.
const REQUEST_TIMEOUT_SECS: u64 = 30;

fn shared_http_client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
                .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
                .build()
                .map_err(|e| format!("初始化 HTTP 客户端失败：{e}。"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

#[derive(Clone)]
pub(super) enum RelayTransport {
    Reqwest(&'static reqwest::Client),
    #[cfg(test)]
    Memory(tokio::sync::mpsc::Sender<tokio::io::DuplexStream>),
}

impl RelayTransport {
    pub fn production() -> Result<Self, String> {
        Ok(Self::Reqwest(shared_http_client()?))
    }

    #[cfg(test)]
    pub fn in_memory(tx: tokio::sync::mpsc::Sender<tokio::io::DuplexStream>) -> Self {
        Self::Memory(tx)
    }

    async fn request_raw(
        &self,
        method: Method,
        server_url: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Vec<u8>>,
    ) -> Result<(u16, Vec<u8>), String> {
        let base = normalize_server_url(server_url)?;
        match self {
            Self::Reqwest(client) => {
                let url = format!("{base}{path}");
                let mut builder = client.request(method, &url);
                if let Some(tok) = token {
                    builder = builder.bearer_auth(tok);
                }
                if let Some(payload) = body {
                    builder = builder
                        .header("content-type", "application/json")
                        .body(payload);
                }
                let resp = builder
                    .send()
                    .await
                    .map_err(|_| "无法连接 Relay 服务，请检查服务地址与运行状态。".to_owned())?;
                let status = resp.status().as_u16();
                let bytes = resp
                    .bytes()
                    .await
                    .map_err(|_| "读取 Relay 服务响应失败。".to_owned())?
                    .to_vec();
                Ok((status, bytes))
            }
            #[cfg(test)]
            Self::Memory(tx) => memory_request(tx, method.as_str(), path, token, body).await,
        }
    }

    async fn send_json<B: Serialize, R: DeserializeOwned>(
        &self,
        method: Method,
        server_url: &str,
        path: &str,
        token: Option<&str>,
        body: Option<&B>,
    ) -> Result<R, String> {
        let encoded = match body {
            Some(b) => Some(serde_json::to_vec(b).map_err(|e| e.to_string())?),
            None => None,
        };
        let (status, bytes) = self
            .request_raw(method, server_url, path, token, encoded)
            .await?;
        if !(200..300).contains(&status) {
            return Err(extract_error_message(status, &bytes));
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| "解析 Relay 服务返回的 JSON 数据失败。".to_owned())
    }

    pub async fn register(
        &self,
        server_url: &str,
        req: &RegisterRequest,
    ) -> Result<AuthResponse, String> {
        self.send_json(
            Method::POST,
            server_url,
            "/relay/v1/auth/register",
            None,
            Some(req),
        )
        .await
    }

    pub async fn login(
        &self,
        server_url: &str,
        req: &LoginRequest,
    ) -> Result<AuthResponse, String> {
        self.send_json(
            Method::POST,
            server_url,
            "/relay/v1/auth/login",
            None,
            Some(req),
        )
        .await
    }

    pub async fn logout(&self, server_url: &str, token: &str) -> Result<(), String> {
        let _: Value = self
            .send_json::<(), Value>(
                Method::POST,
                server_url,
                "/relay/v1/auth/logout",
                Some(token),
                None,
            )
            .await?;
        Ok(())
    }

    pub async fn create_room(
        &self,
        server_url: &str,
        token: &str,
        req: &CreateRoomRequest,
    ) -> Result<RoomSummary, String> {
        self.send_json(
            Method::POST,
            server_url,
            "/relay/v1/rooms",
            Some(token),
            Some(req),
        )
        .await
    }

    pub async fn join_room(
        &self,
        server_url: &str,
        token: &str,
        req: &JoinRoomRequest,
    ) -> Result<RoomSummary, String> {
        self.send_json(
            Method::POST,
            server_url,
            "/relay/v1/rooms/join",
            Some(token),
            Some(req),
        )
        .await
    }
}

impl RelayTransport {
    pub async fn put_room_agents(
        &self,
        server_url: &str,
        token: &str,
        room_id: &str,
        req: &UpdateRoomAgentsRequest,
    ) -> Result<Vec<RoomPeerAgent>, String> {
        let safe_room_id = validate_room_segment(room_id)?;
        let path = format!("/relay/v1/rooms/{safe_room_id}/agents");
        self.send_json(Method::PUT, server_url, &path, Some(token), Some(req))
            .await
    }

    pub async fn get_room_roster(
        &self,
        server_url: &str,
        token: &str,
        room_id: &str,
    ) -> Result<RoomRosterResponse, String> {
        let safe_room_id = validate_room_segment(room_id)?;
        let path = format!("/relay/v1/rooms/{safe_room_id}/roster");
        self.send_json::<(), RoomRosterResponse>(Method::GET, server_url, &path, Some(token), None)
            .await
    }

    pub async fn publish_room_event(
        &self,
        server_url: &str,
        token: &str,
        room_id: &str,
        req: &PublishEventRequest,
    ) -> Result<RoomEvent, String> {
        let safe_room_id = validate_room_segment(room_id)?;
        let path = format!("/relay/v1/rooms/{safe_room_id}/events");
        self.send_json(Method::POST, server_url, &path, Some(token), Some(req))
            .await
    }

    pub async fn list_room_events(
        &self,
        server_url: &str,
        token: &str,
        room_id: &str,
        after_seq: i64,
        limit: i64,
    ) -> Result<Vec<RoomEvent>, String> {
        let safe_room_id = validate_room_segment(room_id)?;
        let path =
            format!("/relay/v1/rooms/{safe_room_id}/events?after_seq={after_seq}&limit={limit}");
        self.send_json::<(), Vec<RoomEvent>>(Method::GET, server_url, &path, Some(token), None)
            .await
    }

    pub async fn send_envelope(
        &self,
        server_url: &str,
        token: &str,
        room_id: &str,
        req: &SendEnvelopeRequest,
    ) -> Result<RelayEnvelope, String> {
        let safe_room_id = validate_room_segment(room_id)?;
        let path = format!("/relay/v1/rooms/{safe_room_id}/envelopes");
        self.send_json(Method::POST, server_url, &path, Some(token), Some(req))
            .await
    }

    pub async fn list_envelopes(
        &self,
        server_url: &str,
        token: &str,
        room_id: &str,
        status: Option<&str>,
    ) -> Result<Vec<RelayEnvelope>, String> {
        let safe_room_id = validate_room_segment(room_id)?;
        let path = match status.map(str::trim).filter(|s| !s.is_empty()) {
            Some(st) => {
                let safe_st = validate_room_segment(st)?;
                format!("/relay/v1/rooms/{safe_room_id}/envelopes?status={safe_st}&limit=200")
            }
            None => format!("/relay/v1/rooms/{safe_room_id}/envelopes?limit=200"),
        };
        self.send_json::<(), Vec<RelayEnvelope>>(Method::GET, server_url, &path, Some(token), None)
            .await
    }

    pub async fn claim_envelopes(
        &self,
        server_url: &str,
        token: &str,
        room_id: &str,
    ) -> Result<Vec<RelayEnvelope>, String> {
        let safe_room_id = validate_room_segment(room_id)?;
        let path = format!("/relay/v1/rooms/{safe_room_id}/envelopes/claim");
        self.send_json::<(), Vec<RelayEnvelope>>(Method::POST, server_url, &path, Some(token), None)
            .await
    }

    pub async fn complete_envelope(
        &self,
        server_url: &str,
        token: &str,
        room_id: &str,
        envelope_id: &str,
        req: &CompleteEnvelopeRequest,
    ) -> Result<RelayEnvelope, String> {
        let safe_room_id = validate_room_segment(room_id)?;
        let safe_env_id = validate_room_segment(envelope_id)?;
        let path = format!("/relay/v1/rooms/{safe_room_id}/envelopes/{safe_env_id}/complete");
        self.send_json(Method::POST, server_url, &path, Some(token), Some(req))
            .await
    }
}

fn validate_room_segment(room_id: &str) -> Result<&str, String> {
    let trimmed = room_id.trim();
    if trimmed.is_empty()
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err("协作房间标识无效。".into());
    }
    Ok(trimmed)
}

fn extract_error_message(status: u16, bytes: &[u8]) -> String {
    if let Ok(json) = serde_json::from_slice::<Value>(bytes) {
        if let Some(msg) = json
            .get("error")
            .or_else(|| json.get("message"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if msg.ends_with('。') || msg.ends_with('！') {
                return msg.to_owned();
            }
            return format!("{msg}。");
        }
    }
    format!("Relay 服务请求失败（HTTP {status}）。")
}

#[cfg(test)]
async fn memory_request(
    tx: &tokio::sync::mpsc::Sender<tokio::io::DuplexStream>,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Vec<u8>>,
) -> Result<(u16, Vec<u8>), String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (mut client, server_io) = tokio::io::duplex(2 * 1024 * 1024);
    tx.send(server_io)
        .await
        .map_err(|_| "内存测试 Relay 服务未运行。".to_owned())?;

    let payload = body.unwrap_or_default();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
        payload.len()
    );
    if let Some(tok) = token {
        head.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if !payload.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
    }
    head.push_str("\r\n");

    client
        .write_all(head.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    if !payload.is_empty() {
        client
            .write_all(&payload)
            .await
            .map_err(|e| e.to_string())?;
    }
    client.flush().await.map_err(|e| e.to_string())?;

    let mut raw_resp = Vec::new();
    client
        .read_to_end(&mut raw_resp)
        .await
        .map_err(|e| e.to_string())?;
    let split_at = raw_resp
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "内存测试 HTTP 响应缺少头部边界。".to_owned())?;
    let head_str = String::from_utf8_lossy(&raw_resp[..split_at]);
    let code = head_str
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| "内存测试 HTTP 状态码无效。".to_owned())?;
    Ok((code, raw_resp[split_at + 4..].to_vec()))
}
