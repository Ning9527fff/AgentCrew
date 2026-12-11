use crate::relay_protocol::{
    AuthResponse, CodePatchPayload, CompleteEnvelopeRequest, CreateRoomRequest, ExposedAgentSpec,
    JoinRoomRequest, LoginRequest, PublishEventRequest, RegisterRequest, RelayEnvelope, RoomEvent,
    RoomRosterResponse, RoomSummary, SendEnvelopeRequest, UpdateRoomAgentsRequest, UserProfile,
    CAP_DISCUSS, CAP_REVIEW, CAP_WRITE_CODE,
};
use crate::relay_server::{build_router, RelayStore};
use axum::{
    http::{Method, StatusCode},
    serve::Listener,
};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::sync::mpsc;

struct MemoryListener {
    rx: mpsc::Receiver<DuplexStream>,
}

impl Listener for MemoryListener {
    type Io = DuplexStream;
    type Addr = ();

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.rx.recv().await {
            Some(io) => (io, ()),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> tokio::io::Result<Self::Addr> {
        Ok(())
    }
}

struct TestApp {
    tx: mpsc::Sender<DuplexStream>,
    _server: tokio::task::JoinHandle<()>,
}

impl TestApp {
    fn new(store: RelayStore) -> Self {
        let (tx, rx) = mpsc::channel(32);
        let listener = MemoryListener { rx };
        let router = build_router(store);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self {
            tx,
            _server: server,
        }
    }

    async fn request_raw(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<Vec<u8>>,
    ) -> (StatusCode, Vec<u8>) {
        let (mut client, server_io) = tokio::io::duplex(2 * 1024 * 1024);
        self.tx.send(server_io).await.unwrap();

        let payload = body.unwrap_or_default();
        let mut req_head = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
            payload.len()
        );
        if let Some(tok) = token {
            req_head.push_str(&format!("Authorization: Bearer {tok}\r\n"));
        }
        if !payload.is_empty() {
            req_head.push_str("Content-Type: application/json\r\n");
        }
        req_head.push_str("\r\n");

        client.write_all(req_head.as_bytes()).await.unwrap();
        if !payload.is_empty() {
            client.write_all(&payload).await.unwrap();
        }
        client.flush().await.unwrap();

        let mut raw_resp = Vec::new();
        client.read_to_end(&mut raw_resp).await.unwrap();
        parse_http_response(&raw_resp)
    }

    async fn send_json<B: Serialize, R: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        payload: &B,
    ) -> R {
        let raw = serde_json::to_vec(payload).unwrap();
        let (status, bytes) = self.request_raw(method, path, token, Some(raw)).await;
        assert!(
            status.is_success(),
            "unexpected status {status}: {}",
            String::from_utf8_lossy(&bytes)
        );
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn get_json<R: DeserializeOwned>(&self, path: &str, token: Option<&str>) -> R {
        let (status, bytes) = self.request_raw(Method::GET, path, token, None).await;
        assert!(
            status.is_success(),
            "unexpected status {status}: {}",
            String::from_utf8_lossy(&bytes)
        );
        serde_json::from_slice(&bytes).unwrap()
    }
}

fn parse_http_response(raw: &[u8]) -> (StatusCode, Vec<u8>) {
    let split_at = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("missing HTTP header terminator");
    let head = std::str::from_utf8(&raw[..split_at]).unwrap();
    let body = &raw[split_at + 4..];
    let first_line = head.lines().next().unwrap();
    let code: u16 = first_line
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let is_chunked = head.lines().any(|line| {
        line.to_ascii_lowercase().starts_with("transfer-encoding:")
            && line.to_ascii_lowercase().contains("chunked")
    });
    if !is_chunked {
        return (StatusCode::from_u16(code).unwrap(), body.to_vec());
    }
    let mut decoded = Vec::new();
    let mut cursor = body;
    loop {
        let crlf = cursor
            .windows(2)
            .position(|w| w == b"\r\n")
            .expect("missing chunk size CRLF");
        let len_hex = std::str::from_utf8(&cursor[..crlf]).unwrap().trim();
        let chunk_len = usize::from_str_radix(len_hex, 16).unwrap();
        cursor = &cursor[crlf + 2..];
        if chunk_len == 0 {
            break;
        }
        decoded.extend_from_slice(&cursor[..chunk_len]);
        cursor = &cursor[chunk_len + 2..];
    }
    (StatusCode::from_u16(code).unwrap(), decoded)
}

#[tokio::test]
async fn auth_multi_room_isolation_and_envelope_capability_smoke_flow() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("relay-smoke.sqlite");
    let store = RelayStore::open(&db_path).unwrap();
    let app = TestApp::new(store);

    // 1. Auth lifecycle: register, wrong password rejection, login, logout, and hashed persistence.
    let alice_pass = "AliceStrongPass#2026";
    let bob_pass = "BobStrongPass#2026";
    let alice_reg: AuthResponse = app
        .send_json(
            Method::POST,
            "/relay/v1/auth/register",
            None,
            &RegisterRequest {
                handle: "alice".into(),
                display_name: "Alice".into(),
                password: alice_pass.into(),
            },
        )
        .await;
    let bob_reg: AuthResponse = app
        .send_json(
            Method::POST,
            "/relay/v1/auth/register",
            None,
            &RegisterRequest {
                handle: "bob".into(),
                display_name: "Bob".into(),
                password: bob_pass.into(),
            },
        )
        .await;

    let wrong_body = serde_json::to_vec(&LoginRequest {
        handle: "alice".into(),
        password: "WrongPassword!".into(),
    })
    .unwrap();
    let (wrong_status, _) = app
        .request_raw(Method::POST, "/relay/v1/auth/login", None, Some(wrong_body))
        .await;
    assert_eq!(wrong_status, StatusCode::UNAUTHORIZED);

    let alice_login: AuthResponse = app
        .send_json(
            Method::POST,
            "/relay/v1/auth/login",
            None,
            &LoginRequest {
                handle: "alice".into(),
                password: alice_pass.into(),
            },
        )
        .await;
    let me: UserProfile = app
        .get_json("/relay/v1/auth/me", Some(&alice_login.auth_token))
        .await;
    assert_eq!(me.handle, "alice");

    let (logout_status, _) = app
        .request_raw(
            Method::POST,
            "/relay/v1/auth/logout",
            Some(&alice_login.auth_token),
            None,
        )
        .await;
    assert_eq!(logout_status, StatusCode::OK);
    let (after_logout_status, _) = app
        .request_raw(
            Method::GET,
            "/relay/v1/auth/me",
            Some(&alice_login.auth_token),
            None,
        )
        .await;
    assert_eq!(after_logout_status, StatusCode::UNAUTHORIZED);

    {
        let raw_conn = rusqlite::Connection::open(&db_path).unwrap();
        let (salt, pw_hash): (String, String) = raw_conn
            .query_row(
                "SELECT password_salt, password_hash FROM relay_users WHERE handle = 'alice'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(salt.len(), 32);
        assert_ne!(pw_hash, alice_pass);
        let plain_tokens: i64 = raw_conn
            .query_row(
                "SELECT COUNT(*) FROM relay_sessions WHERE token_hash IN (?1, ?2)",
                [&alice_reg.auth_token, &bob_reg.auth_token],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(plain_tokens, 0);
    }

    // 2. Multi-room tenant isolation: Alice in Alpha & Beta, Bob only in Alpha.
    let alpha: RoomSummary = app
        .send_json(
            Method::POST,
            "/relay/v1/rooms",
            Some(&alice_reg.auth_token),
            &CreateRoomRequest {
                name: "Room Alpha".into(),
                mode: "development".into(),
            },
        )
        .await;
    let beta: RoomSummary = app
        .send_json(
            Method::POST,
            "/relay/v1/rooms",
            Some(&alice_reg.auth_token),
            &CreateRoomRequest {
                name: "Room Beta".into(),
                mode: "brainstorm".into(),
            },
        )
        .await;
    let joined_alpha: RoomSummary = app
        .send_json(
            Method::POST,
            "/relay/v1/rooms/join",
            Some(&bob_reg.auth_token),
            &JoinRoomRequest {
                invite_code: alpha.invite_code.clone(),
            },
        )
        .await;
    assert_eq!(joined_alpha.room_id, alpha.room_id);
    assert_eq!(joined_alpha.member_count, 2);

    for sub in ["roster", "events", "envelopes"] {
        let (st, _) = app
            .request_raw(
                Method::GET,
                &format!("/relay/v1/rooms/{}/{sub}", beta.room_id),
                Some(&bob_reg.auth_token),
                None,
            )
            .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }

    let _: Vec<crate::relay_protocol::RoomPeerAgent> = app
        .send_json(
            Method::PUT,
            &format!("/relay/v1/rooms/{}/agents", alpha.room_id),
            Some(&alice_reg.auth_token),
            &UpdateRoomAgentsRequest {
                agents: vec![ExposedAgentSpec {
                    agent_id: "codex".into(),
                    display_name: "Alice Codex".into(),
                    provider_kind: "codex".into(),
                    model_hint: Some("gpt-5".into()),
                    capabilities: vec![CAP_DISCUSS.into(), CAP_WRITE_CODE.into()],
                    availability: "online".into(),
                }],
            },
        )
        .await;
    let _: Vec<crate::relay_protocol::RoomPeerAgent> = app
        .send_json(
            Method::PUT,
            &format!("/relay/v1/rooms/{}/agents", beta.room_id),
            Some(&alice_reg.auth_token),
            &UpdateRoomAgentsRequest {
                agents: vec![ExposedAgentSpec {
                    agent_id: "claude".into(),
                    display_name: "Alice Claude".into(),
                    provider_kind: "claude".into(),
                    model_hint: None,
                    capabilities: vec![CAP_DISCUSS.into()],
                    availability: "online".into(),
                }],
            },
        )
        .await;
    let _: Vec<crate::relay_protocol::RoomPeerAgent> = app
        .send_json(
            Method::PUT,
            &format!("/relay/v1/rooms/{}/agents", alpha.room_id),
            Some(&bob_reg.auth_token),
            &UpdateRoomAgentsRequest {
                agents: vec![ExposedAgentSpec {
                    agent_id: "reviewer".into(),
                    display_name: "Bob Reviewer".into(),
                    provider_kind: "claude".into(),
                    model_hint: None,
                    capabilities: vec![CAP_DISCUSS.into(), CAP_REVIEW.into()],
                    availability: "online".into(),
                }],
            },
        )
        .await;

    let alpha_roster: RoomRosterResponse = app
        .get_json(
            &format!("/relay/v1/rooms/{}/roster", alpha.room_id),
            Some(&bob_reg.auth_token),
        )
        .await;
    let alpha_addrs: Vec<&str> = alpha_roster
        .agents
        .iter()
        .map(|a| a.address.as_str())
        .collect();
    assert_eq!(alpha_addrs, vec!["@alice/codex", "@bob/reviewer"]);

    let beta_roster: RoomRosterResponse = app
        .get_json(
            &format!("/relay/v1/rooms/{}/roster", beta.room_id),
            Some(&alice_reg.auth_token),
        )
        .await;
    assert_eq!(beta_roster.agents.len(), 1);
    assert_eq!(beta_roster.agents[0].address, "@alice/claude");

    let ev: RoomEvent = app
        .send_json(
            Method::POST,
            &format!("/relay/v1/rooms/{}/events", alpha.room_id),
            Some(&alice_reg.auth_token),
            &PublishEventRequest {
                event_type: "shared_doc_upsert".into(),
                client_event_id: Some("doc-1".into()),
                payload: json!({ "slug": "outline", "version": 1 }),
            },
        )
        .await;
    assert_eq!(ev.seq, 1);

    // 3. Capability enforcement, atomic claim, and CodePatchPayload completion.
    let mismatch_raw = serde_json::to_vec(&SendEnvelopeRequest {
        from_agent: Some("codex".into()),
        to_handle: "bob".into(),
        to_agent: "reviewer".into(),
        kind: "task".into(),
        mode: "write".into(),
        title: "Write code on read-only reviewer".into(),
        context_slice: json!({ "goal": "should fail" }),
        reply_to_envelope_id: None,
        patch: None,
    })
    .unwrap();
    let (mismatch_status, _) = app
        .request_raw(
            Method::POST,
            &format!("/relay/v1/rooms/{}/envelopes", alpha.room_id),
            Some(&alice_reg.auth_token),
            Some(mismatch_raw),
        )
        .await;
    assert_eq!(mismatch_status, StatusCode::BAD_REQUEST);

    let sent_env: RelayEnvelope = app
        .send_json(
            Method::POST,
            &format!("/relay/v1/rooms/{}/envelopes", alpha.room_id),
            Some(&bob_reg.auth_token),
            &SendEnvelopeRequest {
                from_agent: Some("reviewer".into()),
                to_handle: "alice".into(),
                to_agent: "codex".into(),
                kind: "task".into(),
                mode: "write".into(),
                title: "Implement tributary patch".into(),
                context_slice: json!({ "outline": "G1-T1" }),
                reply_to_envelope_id: None,
                patch: None,
            },
        )
        .await;
    assert_eq!(sent_env.status, "pending");

    let (claim_status, claim_bytes) = app
        .request_raw(
            Method::POST,
            &format!("/relay/v1/rooms/{}/envelopes/claim", alpha.room_id),
            Some(&alice_reg.auth_token),
            None,
        )
        .await;
    assert_eq!(claim_status, StatusCode::OK);
    let claimed: Vec<RelayEnvelope> = serde_json::from_slice(&claim_bytes).unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].status, "claimed");

    let (_, second_bytes) = app
        .request_raw(
            Method::POST,
            &format!("/relay/v1/rooms/{}/envelopes/claim", alpha.room_id),
            Some(&alice_reg.auth_token),
            None,
        )
        .await;
    let second_claim: Vec<RelayEnvelope> = serde_json::from_slice(&second_bytes).unwrap();
    assert!(second_claim.is_empty());

    let patch_payload = CodePatchPayload {
        base_head: "abb9b2122ddb80656968ff5f02ccf12222a15fa2".into(),
        files: vec!["src-tauri/src/relay_server/mod.rs".into()],
        patch_text: "--- a/mod.rs\n+++ b/mod.rs\n@@ -0,0 +1 @@\n+// tributary\n".into(),
    };
    let completed: RelayEnvelope = app
        .send_json(
            Method::POST,
            &format!(
                "/relay/v1/rooms/{}/envelopes/{}/complete",
                alpha.room_id, sent_env.id
            ),
            Some(&alice_reg.auth_token),
            &CompleteEnvelopeRequest {
                status: "completed".into(),
                result_summary: "已完成支流代码修改并附带补丁。".into(),
                patch: Some(patch_payload.clone()),
            },
        )
        .await;
    assert_eq!(completed.status, "completed");
    assert_eq!(completed.patch, Some(patch_payload));
}
