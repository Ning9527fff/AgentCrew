use super::commands::{
    envelope_list_with, group_status_with, login_with, logout_with, register_with,
    room_create_with, room_join_with, room_update_agents_with,
};
use super::dispatch::{
    capture_tributary_patch, capture_workspace_tree, claim_and_validate_envelopes_with,
    complete_claimed_envelope_with, dispatch_remote_envelope_with, RemoteDispatchInput,
};
use super::evolution::build_evolution_snapshot;
use super::governance::{
    build_group_shared_context, list_shared_docs, run_creator_subagent_with, shared_doc_upsert_with,
};
use super::http::RelayTransport;
use super::ideas::{
    idea_delete_with, idea_upsert_with, list_group_ideas, parse_idea_blocks, IdeaBlockAction,
};
use super::patches::{
    apply_patch_stream, check_patch_stream, list_patch_streams, reject_patch_stream,
    validate_patch_safety,
};
use super::store::{list_accounts, normalize_server_url, require_active_account, run_relay_git};
use super::sync::sync_group_once;
use crate::relay_protocol::{
    ExposedAgentSpec, PublishEventRequest, CAP_DISCUSS, CAP_READ_CODE, CAP_REVIEW, CAP_WRITE_CODE,
    MAX_PATCH_TEXT_BYTES,
};
use crate::relay_server::{build_router, RelayStore};
use crate::storage::Store;
use axum::serve::Listener;
use tokio::io::DuplexStream;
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

struct MemoryRelayHarness {
    transport: RelayTransport,
    _server: tokio::task::JoinHandle<()>,
}

impl MemoryRelayHarness {
    fn start(relay_store: RelayStore) -> Self {
        let (tx, rx) = mpsc::channel(32);
        let router = build_router(relay_store);
        let server = tokio::spawn(async move {
            let _ = axum::serve(MemoryListener { rx }, router).await;
        });
        Self {
            transport: RelayTransport::in_memory(tx),
            _server: server,
        }
    }
}

fn enable_claude_agent(store: &Store) {
    let conn = store.connect().unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO agents(
            id, display_name, provider_kind, runtime_kind,
            registration_state, availability, enabled
         ) VALUES('claude', 'Claude Code', 'claude', 'claude-code-cli', 'active', 'ready', 1)",
        [],
    )
    .unwrap();
}

#[test]
fn migration_038_sets_schema_version_38_and_creates_relay_tables() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path().join("client.sqlite")).unwrap();
    let conn = store.connect().unwrap();
    let version: u32 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 39);

    for table in [
        "relay_accounts",
        "relay_shared_groups",
        "relay_room_peers",
        "group_shared_docs",
        "group_ideas",
        "relay_patch_streams",
        "subagent_runs",
    ] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1, "expected table {table} to exist");
    }
    drop(conn);
    drop(store);

    // Verify upgrading an existing v37 database creates a v37 backup and advances to v38.
    let upgrade_path = temp.path().join("upgrade_from_37.sqlite");
    {
        let raw = rusqlite::Connection::open(&upgrade_path).unwrap();
        for sql in &crate::storage::MIGRATIONS[..37] {
            raw.execute_batch(sql).unwrap();
        }
        let before: u32 = raw
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(before, 37);
    }
    let upgraded = Store::open(upgrade_path).unwrap();
    let after: u32 = upgraded
        .connect()
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(after, 39);
    assert!(std::fs::read_dir(temp.path()).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .contains("v37-")));
}

#[test]
fn server_url_validation_rejects_unsafe_schemes_and_account_view_omits_auth_token() {
    assert_eq!(
        normalize_server_url("  http://127.0.0.1:8787/ ").unwrap(),
        "http://127.0.0.1:8787"
    );
    assert_eq!(
        normalize_server_url("https://relay.example.com/team/").unwrap(),
        "https://relay.example.com/team"
    );
    assert!(normalize_server_url("").is_err());
    assert!(normalize_server_url("   ").is_err());
    assert!(normalize_server_url("file:///etc/passwd").is_err());
    assert!(normalize_server_url("ftp://127.0.0.1:21").is_err());
    assert!(normalize_server_url("http://user:secret@127.0.0.1:8787").is_err());
}

#[tokio::test]
async fn alice_and_bob_clients_isolate_alpha_and_beta_room_rosters_without_leaking_tokens() {
    let temp = tempfile::tempdir().unwrap();
    let relay_store = RelayStore::open(temp.path().join("relay.sqlite")).unwrap();
    let harness = MemoryRelayHarness::start(relay_store);
    let server_url = "http://127.0.0.1:8787/";

    let alice_store = Store::open(temp.path().join("alice.sqlite")).unwrap();
    let bob_store = Store::open(temp.path().join("bob.sqlite")).unwrap();
    enable_claude_agent(&alice_store);
    enable_claude_agent(&bob_store);

    let alice_groups = temp.path().join("alice_groups");
    let bob_groups = temp.path().join("bob_groups");

    // Register Alice and Bob and verify serialized account JSON never exposes `auth_token`.
    let alice_acc = register_with(
        &alice_store,
        &harness.transport,
        server_url,
        "alice",
        "Alice",
        "alice-pass-123",
    )
    .await
    .unwrap();
    assert_eq!(alice_acc.server_url, "http://127.0.0.1:8787");
    assert_eq!(alice_acc.handle, "alice");
    assert!(alice_acc.active);
    let alice_json = serde_json::to_string(&alice_acc).unwrap();
    assert!(!alice_json.contains("auth_token"));
    assert!(!alice_json.contains("acr_"));

    let bob_acc = register_with(
        &bob_store,
        &harness.transport,
        server_url,
        "bob",
        "Bob",
        "bob-pass-456",
    )
    .await
    .unwrap();
    assert_eq!(bob_acc.handle, "bob");

    // Verify logout scrubs local token and re-login restores active state.
    logout_with(&bob_store, &harness.transport, server_url)
        .await
        .unwrap();
    assert!(!list_accounts(&bob_store).unwrap()[0].active);
    let bob_relogin = login_with(
        &bob_store,
        &harness.transport,
        server_url,
        "bob",
        "bob-pass-456",
    )
    .await
    .unwrap();
    assert!(bob_relogin.active);

    // Reject invalid server_url in client commands before touching transport.
    assert!(register_with(
        &alice_store,
        &harness.transport,
        "file:///tmp/bad",
        "eve",
        "Eve",
        "eve-pass-789",
    )
    .await
    .is_err());

    // Alice creates Alpha room exposing @alice/codex [write_code, review]
    // and Beta room exposing @alice/claude [discuss].
    let alpha_alice = room_create_with(
        &alice_store,
        &harness.transport,
        server_url,
        "协作项目 Alpha",
        "collaboration",
        None,
        vec![ExposedAgentSpec {
            agent_id: "codex".into(),
            display_name: "Alice Codex".into(),
            provider_kind: "codex".into(),
            model_hint: Some("gpt-5".into()),
            capabilities: vec![CAP_WRITE_CODE.into(), CAP_REVIEW.into()],
            availability: "online".into(),
        }],
        Some(&alice_groups),
    )
    .await
    .unwrap();
    assert!(alpha_alice.is_creator);
    assert_eq!(alpha_alice.peers.len(), 1);
    assert_eq!(alpha_alice.peers[0].address, "@alice/codex");

    let beta_alice = room_create_with(
        &alice_store,
        &harness.transport,
        server_url,
        "头脑风暴组 Beta",
        "brainstorm",
        None,
        vec![ExposedAgentSpec {
            agent_id: "claude".into(),
            display_name: "Alice Claude".into(),
            provider_kind: "claude".into(),
            model_hint: None,
            capabilities: vec![CAP_DISCUSS.into()],
            availability: "online".into(),
        }],
        Some(&alice_groups),
    )
    .await
    .unwrap();
    assert_ne!(alpha_alice.group_id, beta_alice.group_id);
    assert_ne!(alpha_alice.room_id, beta_alice.room_id);

    // Bob joins Alpha with invite_code and exposes @bob/claude [discuss, read_code].
    let alpha_bob = room_join_with(
        &bob_store,
        &harness.transport,
        server_url,
        &alpha_alice.invite_code,
        None,
        vec![ExposedAgentSpec {
            agent_id: "claude".into(),
            display_name: "Bob Claude".into(),
            provider_kind: "claude".into(),
            model_hint: Some("claude-sonnet".into()),
            capabilities: vec![CAP_DISCUSS.into(), CAP_READ_CODE.into()],
            availability: "online".into(),
        }],
        Some(&bob_groups),
    )
    .await
    .unwrap();
    assert!(!alpha_bob.is_creator);
    let alpha_bob_addrs: Vec<&str> = alpha_bob.peers.iter().map(|p| p.address.as_str()).collect();
    assert_eq!(alpha_bob_addrs, vec!["@alice/codex", "@bob/claude"]);

    // Alice refreshes Alpha and Beta group status: Alpha sees both @alice/codex and @bob/claude,
    // while Beta remains strictly isolated with only @alice/claude.
    let alpha_refreshed =
        group_status_with(&alice_store, &harness.transport, &alpha_alice.group_id)
            .await
            .unwrap()
            .unwrap();
    let alpha_addrs: Vec<&str> = alpha_refreshed
        .peers
        .iter()
        .map(|p| p.address.as_str())
        .collect();
    assert_eq!(alpha_addrs, vec!["@alice/codex", "@bob/claude"]);

    let beta_refreshed = group_status_with(&alice_store, &harness.transport, &beta_alice.group_id)
        .await
        .unwrap()
        .unwrap();
    let beta_addrs: Vec<&str> = beta_refreshed
        .peers
        .iter()
        .map(|p| p.address.as_str())
        .collect();
    assert_eq!(beta_addrs, vec!["@alice/claude"]);

    // Bob updates his exposed capabilities in Alpha; roster updates without touching Beta.
    let bob_updated = room_update_agents_with(
        &bob_store,
        &harness.transport,
        &alpha_bob.group_id,
        vec![ExposedAgentSpec {
            agent_id: "claude".into(),
            display_name: "Bob Claude".into(),
            provider_kind: "claude".into(),
            model_hint: None,
            capabilities: vec![CAP_REVIEW.into()],
            availability: "online".into(),
        }],
    )
    .await
    .unwrap();
    let bob_peer = bob_updated
        .peers
        .iter()
        .find(|p| p.address == "@bob/claude")
        .unwrap();
    assert_eq!(bob_peer.capabilities, vec![CAP_REVIEW.to_owned()]);
}

#[tokio::test]
async fn chat_broadcast_clean_slice_dispatch_secondary_guard_and_tributary_patch_roundtrip() {
    let temp = tempfile::tempdir().unwrap();
    let relay_store = RelayStore::open(temp.path().join("relay.sqlite")).unwrap();
    let harness = MemoryRelayHarness::start(relay_store);
    let server_url = "http://127.0.0.1:8787";

    let alice_store = Store::open(temp.path().join("alice.sqlite")).unwrap();
    let bob_store = Store::open(temp.path().join("bob.sqlite")).unwrap();
    enable_claude_agent(&alice_store);
    enable_claude_agent(&bob_store);

    register_with(
        &alice_store,
        &harness.transport,
        server_url,
        "alice",
        "Alice",
        "alice-pass-123",
    )
    .await
    .unwrap();
    register_with(
        &bob_store,
        &harness.transport,
        server_url,
        "bob",
        "Bob",
        "bob-pass-456",
    )
    .await
    .unwrap();

    let alpha_alice = room_create_with(
        &alice_store,
        &harness.transport,
        server_url,
        "河流协作项目",
        "collaboration",
        None,
        vec![ExposedAgentSpec {
            agent_id: "codex".into(),
            display_name: "Alice Codex".into(),
            provider_kind: "codex".into(),
            model_hint: None,
            capabilities: vec![CAP_WRITE_CODE.into(), CAP_DISCUSS.into()],
            availability: "online".into(),
        }],
        Some(&temp.path().join("alice_groups")),
    )
    .await
    .unwrap();

    let alpha_bob = room_join_with(
        &bob_store,
        &harness.transport,
        server_url,
        &alpha_alice.invite_code,
        None,
        vec![ExposedAgentSpec {
            agent_id: "claude".into(),
            display_name: "Bob Claude".into(),
            provider_kind: "claude".into(),
            model_hint: None,
            capabilities: vec![CAP_WRITE_CODE.into(), CAP_REVIEW.into()],
            availability: "online".into(),
        }],
        Some(&temp.path().join("bob_groups")),
    )
    .await
    .unwrap();

    // 1. Bidirectional chat sync + shared doc / idea mirroring + deduplication.
    {
        let conn = alice_store.connect().unwrap();
        conn.execute(
            "INSERT INTO codex_messages(conversation_id, item_id, role, text, agent)
             VALUES(?1, 'msg-noise-1', 'user', '大家中午吃什么？这段闲聊不应进切片', 'codex')",
            [&alpha_alice.group_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO codex_messages(conversation_id, item_id, role, text, agent)
             VALUES(?1, 'msg-reply-1', 'assistant', '我们先对齐接口规范。', 'codex')",
            [&alpha_alice.group_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO group_shared_docs(group_id, doc_kind, slug, title, content, version, updated_by)
             VALUES(?1, 'agent_record', 'outline-v1', '任务大纲 v1', '模块 A 由 @bob/claude 负责实现。', 2, 'alice')",
            [&alpha_alice.group_id],
        )
        .unwrap();
    }
    let alice_sync = sync_group_once(&alice_store, &harness.transport, &alpha_alice.group_id)
        .await
        .unwrap();
    assert_eq!(alice_sync.published_messages, 2);

    let (_, alice_token) = require_active_account(&alice_store, server_url).unwrap();
    harness
        .transport
        .publish_room_event(
            server_url,
            &alice_token,
            &alpha_alice.room_id,
            &PublishEventRequest {
                event_type: "shared_doc_upsert".into(),
                client_event_id: Some("doc-1".into()),
                payload: serde_json::json!({
                    "doc_kind": "agent_record",
                    "slug": "outline-v1",
                    "title": "任务大纲 v1",
                    "content": "模块 A 由 @bob/claude 负责实现。",
                    "version": 2,
                    "updated_by": "alice"
                }),
            },
        )
        .await
        .unwrap();
    harness
        .transport
        .publish_room_event(
            server_url,
            &alice_token,
            &alpha_alice.room_id,
            &PublishEventRequest {
                event_type: "idea_upsert".into(),
                client_event_id: Some("idea-1".into()),
                payload: serde_json::json!({
                    "id": "idea-river",
                    "title": "支流补丁预检",
                    "summary": "先落 pending_review 再预检",
                    "status": "discussing",
                    "author_label": "@alice"
                }),
            },
        )
        .await
        .unwrap();

    let bob_sync_1 = sync_group_once(&bob_store, &harness.transport, &alpha_bob.group_id)
        .await
        .unwrap();
    assert_eq!(bob_sync_1.pulled_events, 4);
    let bob_sync_2 = sync_group_once(&bob_store, &harness.transport, &alpha_bob.group_id)
        .await
        .unwrap();
    assert_eq!(bob_sync_2.pulled_events, 0);

    {
        let conn = bob_store.connect().unwrap();
        let remote_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM codex_messages WHERE conversation_id = ?1 AND item_id LIKE 'remote:%'",
                [&alpha_bob.group_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remote_count, 2);
        let doc_title: String = conn
            .query_row(
                "SELECT title FROM group_shared_docs WHERE group_id = ?1 AND slug = 'outline-v1'",
                [&alpha_bob.group_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(doc_title, "任务大纲 v1");
        let idea_status: String = conn
            .query_row(
                "SELECT status FROM group_ideas WHERE group_id = ?1 AND id = 'idea-river'",
                [&alpha_bob.group_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idea_status, "discussing");
    }

    // 2. Clean context-slice remote dispatch + subagent_runs tracking (no chat noise).
    let env_revoked = dispatch_remote_envelope_with(
        &alice_store,
        &harness.transport,
        RemoteDispatchInput {
            group_id: alpha_alice.group_id.clone(),
            to_handle: "bob".into(),
            to_agent: "claude".into(),
            kind: "task".into(),
            mode: "write".into(),
            title: "实现支流问候函数".into(),
            instruction: "请在 src/lib.rs 新增 greet 函数。".into(),
            from_agent: Some("codex".into()),
            reply_to_envelope_id: None,
        },
    )
    .await
    .unwrap();
    let slice_str = serde_json::to_string(&env_revoked.context_slice).unwrap();
    assert!(slice_str.contains("请在 src/lib.rs 新增 greet 函数。"));
    assert!(slice_str.contains("模块 A 由 @bob/claude 负责实现。"));
    assert!(!slice_str.contains("大家中午吃什么"));

    // 3A. Bob locally withdraws `write_code` before claiming -> secondary validation rejects as `failed`.
    bob_store
        .connect()
        .unwrap()
        .execute(
            "UPDATE relay_shared_groups SET exposed_agents_json = ?1 WHERE group_id = ?2",
            rusqlite::params![
                serde_json::to_string(&vec![ExposedAgentSpec {
                    agent_id: "claude".into(),
                    display_name: "Bob Claude".into(),
                    provider_kind: "claude".into(),
                    model_hint: None,
                    capabilities: vec![CAP_REVIEW.into()],
                    availability: "online".into(),
                }])
                .unwrap(),
                &alpha_bob.group_id,
            ],
        )
        .unwrap();
    let accepted_when_revoked =
        claim_and_validate_envelopes_with(&bob_store, &harness.transport, &alpha_bob.group_id)
            .await
            .unwrap();
    assert!(accepted_when_revoked.is_empty());
    let after_reject = envelope_list_with(&alice_store, &harness.transport, &alpha_alice.group_id)
        .await
        .unwrap();
    assert_eq!(after_reject[0].status, "failed");

    // 3B. Bob restores `write_code`, claims valid write envelope, modifies local Git repo,
    // captures tributary unified patch without touching real index, and Alice reconciles.
    room_update_agents_with(
        &bob_store,
        &harness.transport,
        &alpha_bob.group_id,
        vec![ExposedAgentSpec {
            agent_id: "claude".into(),
            display_name: "Bob Claude".into(),
            provider_kind: "claude".into(),
            model_hint: None,
            capabilities: vec![CAP_WRITE_CODE.into(), CAP_REVIEW.into()],
            availability: "online".into(),
        }],
    )
    .await
    .unwrap();

    let env_ok = dispatch_remote_envelope_with(
        &alice_store,
        &harness.transport,
        RemoteDispatchInput {
            group_id: alpha_alice.group_id.clone(),
            to_handle: "bob".into(),
            to_agent: "claude".into(),
            kind: "task".into(),
            mode: "write".into(),
            title: "提交支流补丁".into(),
            instruction: "修改 src/lib.rs 并新增 src/helper.rs。".into(),
            from_agent: Some("codex".into()),
            reply_to_envelope_id: None,
        },
    )
    .await
    .unwrap();

    let claimed =
        claim_and_validate_envelopes_with(&bob_store, &harness.transport, &alpha_bob.group_id)
            .await
            .unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].id, env_ok.id);

    let repo_dir = temp.path().join("bob_repo");
    std::fs::create_dir_all(repo_dir.join("src")).unwrap();
    run_relay_git(&repo_dir, None, &["init"]).unwrap();
    run_relay_git(
        &repo_dir,
        None,
        &["config", "user.email", "bob@example.com"],
    )
    .unwrap();
    run_relay_git(&repo_dir, None, &["config", "user.name", "Bob"]).unwrap();
    std::fs::write(repo_dir.join("src/lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    run_relay_git(&repo_dir, None, &["add", "."]).unwrap();
    run_relay_git(&repo_dir, None, &["commit", "-m", "init"]).unwrap();

    let repo_str = repo_dir.to_str().unwrap();
    let before_tree = capture_workspace_tree(repo_str).unwrap();
    std::fs::write(
        repo_dir.join("src/lib.rs"),
        "pub mod helper;\npub fn v() -> i32 { 2 }\n",
    )
    .unwrap();
    std::fs::write(
        repo_dir.join("src/helper.rs"),
        "pub fn greet() -> &'static str { \"hi\" }\n",
    )
    .unwrap();
    let after_tree = capture_workspace_tree(repo_str).unwrap();
    // Verify real staging area remained completely untouched.
    let staged_after =
        run_relay_git(&repo_dir, None, &["diff", "--cached", "--name-only"]).unwrap();
    assert!(staged_after.trim().is_empty());

    let patch = capture_tributary_patch(repo_str, &before_tree, &after_tree)
        .unwrap()
        .unwrap();
    assert_eq!(
        patch.files,
        vec!["src/helper.rs".to_owned(), "src/lib.rs".to_owned()]
    );
    assert!(patch.patch_text.contains("+pub fn greet()"));
    assert!(!patch.base_head.is_empty());

    complete_claimed_envelope_with(
        &bob_store,
        &harness.transport,
        &alpha_bob.group_id,
        &claimed[0],
        "completed",
        "已完成支流实现并生成统一补丁。",
        Some(patch),
    )
    .await
    .unwrap();

    let alice_envelopes =
        envelope_list_with(&alice_store, &harness.transport, &alpha_alice.group_id)
            .await
            .unwrap();
    assert_eq!(alice_envelopes.len(), 2);

    let alice_conn = alice_store.connect().unwrap();
    let (run_status, run_summary): (String, Option<String>) = alice_conn
        .query_row(
            "SELECT status, summary FROM subagent_runs WHERE id = ?1",
            [format!("remote-env-{}", env_ok.id)],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(run_status, "completed");
    assert_eq!(
        run_summary.as_deref(),
        Some("已完成支流实现并生成统一补丁。")
    );

    let (patch_status, patch_from, patch_body): (String, String, String) = alice_conn
        .query_row(
            "SELECT status, from_handle, patch_text FROM relay_patch_streams WHERE envelope_id = ?1",
            [&env_ok.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(patch_status, "pending_review");
    assert_eq!(patch_from, "bob");
    assert!(patch_body.contains("+pub fn greet()"));
}

#[test]
fn parse_idea_blocks_supports_single_object_array_and_ignores_quoted_fences() {
    let reply = r#"结论如下：
> ```agentcrew-idea
> {"action":"upsert","title":"引用中的伪块","summary":"忽略","status":"discussing"}
> ```

```agentcrew-idea
{"action":"upsert","title":"创建者端 Wiki 提炼","summary":"统一由创建者端广播镜像","status":"discussing","linked_outline_slug":"latest-outline"}
```

```agentcrew-idea
[
  {"action":"add","title":"支流补丁合并面板","summary":"先预检再合并","status":"scheduled"},
  {"action":"delete","id":"idea-obsolete"}
]
```"#;
    let parsed = parse_idea_blocks(reply);
    assert_eq!(
        parsed,
        vec![
            IdeaBlockAction {
                action: "upsert".into(),
                id: None,
                title: Some("创建者端 Wiki 提炼".into()),
                summary: "统一由创建者端广播镜像".into(),
                status: "discussing".into(),
                linked_outline_slug: Some("latest-outline".into()),
            },
            IdeaBlockAction {
                action: "upsert".into(),
                id: None,
                title: Some("支流补丁合并面板".into()),
                summary: "先预检再合并".into(),
                status: "scheduled".into(),
                linked_outline_slug: None,
            },
            IdeaBlockAction {
                action: "delete".into(),
                id: Some("idea-obsolete".into()),
                title: None,
                summary: String::new(),
                status: "inbox".into(),
                linked_outline_slug: None,
            },
        ]
    );
}

#[tokio::test]
async fn idea_board_creator_governance_subagents_and_shared_context_sync_and_isolate_rooms() {
    let temp = tempfile::tempdir().unwrap();
    let relay_store = RelayStore::open(temp.path().join("relay.sqlite")).unwrap();
    let harness = MemoryRelayHarness::start(relay_store);
    let server_url = "http://127.0.0.1:8787";

    let alice_store = Store::open(temp.path().join("alice.sqlite")).unwrap();
    let bob_store = Store::open(temp.path().join("bob.sqlite")).unwrap();
    enable_claude_agent(&alice_store);
    enable_claude_agent(&bob_store);

    register_with(
        &alice_store,
        &harness.transport,
        server_url,
        "alice",
        "Alice",
        "alice-pass-123",
    )
    .await
    .unwrap();
    register_with(
        &bob_store,
        &harness.transport,
        server_url,
        "bob",
        "Bob",
        "bob-pass-456",
    )
    .await
    .unwrap();

    let alpha_alice = room_create_with(
        &alice_store,
        &harness.transport,
        server_url,
        "共享治理房间 Alpha",
        "collaboration",
        None,
        vec![ExposedAgentSpec {
            agent_id: "codex".into(),
            display_name: "Alice Codex".into(),
            provider_kind: "codex".into(),
            model_hint: None,
            capabilities: vec![CAP_DISCUSS.into()],
            availability: "online".into(),
        }],
        Some(&temp.path().join("alice_groups")),
    )
    .await
    .unwrap();
    let beta_alice = room_create_with(
        &alice_store,
        &harness.transport,
        server_url,
        "独立房间 Beta",
        "brainstorm",
        None,
        vec![ExposedAgentSpec {
            agent_id: "claude".into(),
            display_name: "Alice Claude".into(),
            provider_kind: "claude".into(),
            model_hint: None,
            capabilities: vec![CAP_DISCUSS.into()],
            availability: "online".into(),
        }],
        Some(&temp.path().join("alice_groups")),
    )
    .await
    .unwrap();
    let alpha_bob = room_join_with(
        &bob_store,
        &harness.transport,
        server_url,
        &alpha_alice.invite_code,
        None,
        vec![ExposedAgentSpec {
            agent_id: "claude".into(),
            display_name: "Bob Claude".into(),
            provider_kind: "claude".into(),
            model_hint: None,
            capabilities: vec![CAP_DISCUSS.into()],
            availability: "online".into(),
        }],
        Some(&temp.path().join("bob_groups")),
    )
    .await
    .unwrap();

    // Criterion 3 (empty case): no shared docs or active ideas -> returns Ok(None).
    assert_eq!(
        build_group_shared_context(&alice_store, &alpha_alice.group_id).unwrap(),
        None
    );

    // Criterion 1: Idea CRUD + assistant `agentcrew-idea` block auto-ingestion + room isolation.
    let bob_idea = idea_upsert_with(
        &bob_store,
        &harness.transport,
        &alpha_bob.group_id,
        None,
        "统一错误码规范",
        "所有跨端信封错误统一中文句号结尾",
        "discussing",
        None,
    )
    .await
    .unwrap();
    assert_eq!(bob_idea.author_label, "@bob");

    alice_store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO codex_messages(conversation_id, item_id, role, text, agent)
             VALUES(?1, 'msg-brain-1', 'assistant', ?2, 'codex')",
            rusqlite::params![
                &alpha_alice.group_id,
                "我已收录新提案：\n```agentcrew-idea\n{\"action\":\"upsert\",\"title\":\"自动提炼任务切片\",\"summary\":\"按轮次生成 latest-outline\",\"status\":\"scheduled\"}\n```"
            ],
        )
        .unwrap();

    sync_group_once(&alice_store, &harness.transport, &alpha_alice.group_id)
        .await
        .unwrap();
    sync_group_once(&bob_store, &harness.transport, &alpha_bob.group_id)
        .await
        .unwrap();

    let alice_ideas = list_group_ideas(&alice_store, &alpha_alice.group_id).unwrap();
    let bob_ideas = list_group_ideas(&bob_store, &alpha_bob.group_id).unwrap();
    assert_eq!(alice_ideas.len(), 2);
    assert_eq!(bob_ideas.len(), 2);
    assert!(list_group_ideas(&alice_store, &beta_alice.group_id)
        .unwrap()
        .is_empty());

    let updated_idea = idea_upsert_with(
        &alice_store,
        &harness.transport,
        &alpha_alice.group_id,
        Some(&bob_idea.id),
        "统一错误码规范 v2",
        "已排入本轮大纲",
        "scheduled",
        Some("latest-outline"),
    )
    .await
    .unwrap();
    assert_eq!(updated_idea.status, "scheduled");
    sync_group_once(&bob_store, &harness.transport, &alpha_bob.group_id)
        .await
        .unwrap();
    assert!(list_group_ideas(&bob_store, &alpha_bob.group_id)
        .unwrap()
        .iter()
        .any(|i| i.id == bob_idea.id && i.title == "统一错误码规范 v2"));

    // Criterion 2: Non-creator and switched-handle boundary are rejected; creator runs both subagents.
    let non_creator_err = shared_doc_upsert_with(
        &bob_store,
        &harness.transport,
        &alpha_bob.group_id,
        "wiki",
        "rogue-doc",
        "越权写入",
        "不应成功",
    )
    .await
    .unwrap_err();
    assert_eq!(
        non_creator_err,
        "仅群聊创建者客户端可更新共享公共知识库与协作记录。"
    );
    assert!(run_creator_subagent_with(
        None,
        &bob_store,
        &harness.transport,
        &alpha_bob.group_id,
        "context_extractor",
        None,
        None,
    )
    .await
    .is_err());

    // Single-machine account switch guard: if active handle != creator_handle, write is denied.
    login_with(
        &alice_store,
        &harness.transport,
        server_url,
        "bob",
        "bob-pass-456",
    )
    .await
    .unwrap();
    assert_eq!(
        shared_doc_upsert_with(
            &alice_store,
            &harness.transport,
            &alpha_alice.group_id,
            "wiki",
            "switched-account",
            "切号写入",
            "应被拒绝",
        )
        .await
        .unwrap_err(),
        "仅群聊创建者客户端可更新共享公共知识库与协作记录。"
    );
    login_with(
        &alice_store,
        &harness.transport,
        server_url,
        "alice",
        "alice-pass-123",
    )
    .await
    .unwrap();

    let outline_doc = run_creator_subagent_with(
        None,
        &alice_store,
        &harness.transport,
        &alpha_alice.group_id,
        "context_extractor",
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(outline_doc.doc_kind, "agent_record");
    assert_eq!(outline_doc.slug, "latest-outline");

    let wiki_doc = run_creator_subagent_with(
        None,
        &alice_store,
        &harness.transport,
        &alpha_alice.group_id,
        "wiki_maintainer",
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(wiki_doc.doc_kind, "wiki");
    assert_eq!(wiki_doc.slug, "team-consensus");

    let gov_runs: i64 = alice_store
        .connect()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM subagent_runs
             WHERE group_id = ?1
               AND run_kind IN ('context_extractor', 'wiki_maintainer')
               AND status = 'completed'",
            [&alpha_alice.group_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(gov_runs, 2);

    sync_group_once(&bob_store, &harness.transport, &alpha_bob.group_id)
        .await
        .unwrap();
    let bob_docs = list_shared_docs(&bob_store, &alpha_bob.group_id, None).unwrap();
    assert_eq!(bob_docs.len(), 2);
    assert!(list_shared_docs(&alice_store, &beta_alice.group_id, None)
        .unwrap()
        .is_empty());

    // Criterion 3 (populated case): shared docs + active ideas render into bounded prompt context.
    let shared_ctx = build_group_shared_context(&bob_store, &alpha_bob.group_id)
        .unwrap()
        .unwrap();
    assert!(shared_ctx.contains("任务大纲与分工切片"));
    assert!(shared_ctx.contains("群公共知识共识"));
    assert!(shared_ctx.contains("统一错误码规范 v2"));
    assert!(shared_ctx.len() <= 6_000);

    // Delete idea on Bob and verify mirroring to Alice.
    idea_delete_with(
        &bob_store,
        &harness.transport,
        &alpha_bob.group_id,
        &bob_idea.id,
    )
    .await
    .unwrap();
    sync_group_once(&alice_store, &harness.transport, &alpha_alice.group_id)
        .await
        .unwrap();
    assert_eq!(
        list_group_ideas(&alice_store, &alpha_alice.group_id)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn validate_patch_safety_rejects_traversal_git_dir_symlinks_and_oversized_payloads() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("mainstream_repo");
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(outside.join("secret.txt"), "top-secret\n").unwrap();

    let valid_patch = "diff --git a/src/main.rs b/src/main.rs\n\
        --- a/src/main.rs\n\
        +++ b/src/main.rs\n\
        @@ -1 +1 @@\n\
        -fn main() {}\n\
        +fn main() { println!(\"ok\"); }\n";
    validate_patch_safety(&repo, &["src/main.rs".into()], valid_patch).unwrap();

    // Reject traversal (`../`), absolute paths, backslashes, `.git/`, symlink file modes, and >1MB.
    assert!(validate_patch_safety(&repo, &["../outside/secret.txt".into()], valid_patch).is_err());
    assert!(validate_patch_safety(&repo, &["/etc/passwd".into()], valid_patch).is_err());
    assert!(validate_patch_safety(&repo, &["src\\main.rs".into()], valid_patch).is_err());
    assert!(validate_patch_safety(&repo, &[".git/config".into()], valid_patch).is_err());

    for bad_patch in [
        "diff --git a/../outside/secret.txt b/../outside/secret.txt\n--- a/../outside/secret.txt\n+++ b/../outside/secret.txt\n@@ -1 +1 @@\n-top-secret\n+pwned\n",
        "diff --git a/.git/config b/.git/config\n--- /dev/null\n+++ b/.git/config\n@@ -0,0 +1 @@\n+[core]\n",
        "diff --git a/.GIT/hooks/pre-commit b/.GIT/hooks/pre-commit\n--- /dev/null\n+++ b/.GIT/hooks/pre-commit\n@@ -0,0 +1 @@\n+echo pwn\n",
        "diff --git a/src/main.rs b/src/main.rs\nsimilarity index 100%\nrename from src/main.rs\nrename to ../outside/escaped.rs\n",
        "diff --git a/src/evil_link b/src/evil_link\nnew file mode 120000\n--- /dev/null\n+++ b/src/evil_link\n@@ -0,0 +1 @@\n+..\n",
    ] {
        assert!(validate_patch_safety(&repo, &[], bad_patch).is_err());
    }

    let oversized = format!("{valid_patch}{}", " ".repeat(MAX_PATCH_TEXT_BYTES));
    assert!(validate_patch_safety(&repo, &["src/main.rs".into()], &oversized).is_err());

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(outside.join("secret.txt"), repo.join("src/link_file.rs")).unwrap();
        symlink(&outside, repo.join("src/link_dir")).unwrap();
        let link_file_patch = "diff --git a/src/link_file.rs b/src/link_file.rs\n\
            --- a/src/link_file.rs\n\
            +++ b/src/link_file.rs\n\
            @@ -1 +1 @@\n\
            -top-secret\n\
            +overwritten\n";
        let link_dir_patch = "diff --git a/src/link_dir/pwn.txt b/src/link_dir/pwn.txt\n\
            new file mode 100644\n\
            --- /dev/null\n\
            +++ b/src/link_dir/pwn.txt\n\
            @@ -0,0 +1 @@\n\
            +escaped\n";
        assert!(validate_patch_safety(&repo, &[], link_file_patch).is_err());
        assert!(validate_patch_safety(&repo, &[], link_dir_patch).is_err());
    }

    assert_eq!(
        std::fs::read_to_string(repo.join("src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("secret.txt")).unwrap(),
        "top-secret\n"
    );
}

#[test]
fn patch_stream_confluence_precheck_clean_merge_conflict_protection_and_busy_guard() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path().join("mainstream.sqlite")).unwrap();
    enable_claude_agent(&store);

    let repo_dir = temp.path().join("project_repo");
    std::fs::create_dir_all(repo_dir.join("src")).unwrap();
    run_relay_git(&repo_dir, None, &["init"]).unwrap();
    run_relay_git(
        &repo_dir,
        None,
        &["config", "user.email", "alice@example.com"],
    )
    .unwrap();
    run_relay_git(&repo_dir, None, &["config", "user.name", "Alice"]).unwrap();
    std::fs::write(repo_dir.join("src/lib.rs"), "pub fn count() -> i32 { 1 }\n").unwrap();
    run_relay_git(&repo_dir, None, &["add", "."]).unwrap();
    run_relay_git(&repo_dir, None, &["commit", "-m", "init"]).unwrap();

    // Capture a clean tributary patch (1 -> 2 + new file) and revert working tree back to v1.
    let repo_str = repo_dir.to_str().unwrap();
    let base_tree = capture_workspace_tree(repo_str).unwrap();
    std::fs::write(
        repo_dir.join("src/lib.rs"),
        "pub mod extra;\npub fn count() -> i32 { 2 }\n",
    )
    .unwrap();
    std::fs::write(
        repo_dir.join("src/extra.rs"),
        "pub fn tag() -> &'static str { \"river\" }\n",
    )
    .unwrap();
    let clean_tree = capture_workspace_tree(repo_str).unwrap();
    let clean_payload = capture_tributary_patch(repo_str, &base_tree, &clean_tree)
        .unwrap()
        .unwrap();
    std::fs::remove_file(repo_dir.join("src/extra.rs")).unwrap();
    std::fs::write(repo_dir.join("src/lib.rs"), "pub fn count() -> i32 { 1 }\n").unwrap();

    let project = store.add_project(repo_str).unwrap();
    let group = store
        .create_group_in(
            "主干汇流群",
            vec!["claude".into()],
            Some(project.id.clone()),
            &temp.path().join("groups"),
        )
        .unwrap();

    let conflict_patch = "diff --git a/src/lib.rs b/src/lib.rs\n\
        --- a/src/lib.rs\n\
        +++ b/src/lib.rs\n\
        @@ -1 +1 @@\n\
        -pub fn count() -> i32 { 999 }\n\
        +pub fn count() -> i32 { 1000 }\n";
    let malicious_patch = "diff --git a/../escape.txt b/../escape.txt\n\
        --- /dev/null\n\
        +++ b/../escape.txt\n\
        @@ -0,0 +1 @@\n\
        +bad\n";

    {
        let conn = store.connect().unwrap();
        for (id, title, files_json, text) in [
            (
                "patch-clean",
                "实现计数升级",
                serde_json::to_string(&clean_payload.files).unwrap(),
                clean_payload.patch_text.as_str(),
            ),
            (
                "patch-conflict-check",
                "旧基线冲突补丁",
                "[\"src/lib.rs\"]".to_owned(),
                conflict_patch,
            ),
            (
                "patch-conflict-apply",
                "直连汇入冲突补丁",
                "[\"src/lib.rs\"]".to_owned(),
                conflict_patch,
            ),
            (
                "patch-malicious",
                "路径穿越补丁",
                "[\"../escape.txt\"]".to_owned(),
                malicious_patch,
            ),
        ] {
            conn.execute(
                "INSERT INTO relay_patch_streams(
                    id, group_id, room_id, envelope_id, from_handle, from_agent,
                    title, base_head, files_json, patch_text, status
                 ) VALUES(?1, ?2, 'room-1', 'env-1', 'bob', 'claude', ?3, ?4, ?5, ?6, 'pending_review')",
                rusqlite::params![id, group.id, title, clean_payload.base_head, files_json, text],
            )
            .unwrap();
        }
    }

    assert_eq!(list_patch_streams(&store, &group.id).unwrap().len(), 4);

    // Malicious patch stream is rejected by both check and apply without touching disk.
    assert!(check_patch_stream(&store, "patch-malicious").is_err());
    assert!(apply_patch_stream(&store, "patch-malicious").is_err());
    assert!(!temp.path().join("escape.txt").exists());

    // Dry-run check marks `clean` without modifying disk files.
    let checked_clean = check_patch_stream(&store, "patch-clean").unwrap();
    assert_eq!(checked_clean.status, "clean");
    assert_eq!(checked_clean.conflict_detail, None);
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("src/lib.rs")).unwrap(),
        "pub fn count() -> i32 { 1 }\n"
    );

    // Busy dev_workflow writer blocks `apply_patch_stream`.
    {
        let conn = store.connect().unwrap();
        conn.execute(
            "INSERT INTO dev_projects(project_id) VALUES(?1)",
            [&project.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversations(id, project_id, workspace_path) VALUES('dev-sess-1', NULL, ?1)",
            [&project.primary_root],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO dev_sessions(conversation_id, project_id, name, role_mode, architect_agent, architect_model)
             VALUES('dev-sess-1', ?1, '主干开发', 'single', 'claude', 'claude-sonnet')",
            [&project.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO dev_contracts(id, session_id, project_id, code, title, contract_rel_path, status)
             VALUES('c-busy', 'dev-sess-1', ?1, 'T1', '写入中', '.agents/agentRecord/t-T1.md', 'running_coder')",
            [&project.id],
        )
        .unwrap();
    }
    assert!(apply_patch_stream(&store, "patch-clean").is_err());
    store
        .connect()
        .unwrap()
        .execute(
            "UPDATE dev_contracts SET status = 'completed' WHERE id = 'c-busy'",
            [],
        )
        .unwrap();

    // Clean merge updates working tree, leaves Git staging area empty, and writes `patch-confluence-log`.
    let merged = apply_patch_stream(&store, "patch-clean").unwrap();
    assert_eq!(merged.status, "merged");
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("src/lib.rs")).unwrap(),
        "pub mod extra;\npub fn count() -> i32 { 2 }\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("src/extra.rs")).unwrap(),
        "pub fn tag() -> &'static str { \"river\" }\n"
    );
    let staged = run_relay_git(&repo_dir, None, &["diff", "--cached", "--name-only"]).unwrap();
    assert!(staged.trim().is_empty());

    let docs = list_shared_docs(&store, &group.id, Some("agent_record")).unwrap();
    let log_doc = docs
        .iter()
        .find(|d| d.slug == "patch-confluence-log")
        .unwrap();
    assert!(log_doc
        .content
        .contains("支流 @bob/claude 补丁《实现计数升级》已汇入主干"));

    // Conflicting patch is marked `conflict` with detail by both check and apply without corrupting files.
    let checked_conflict = check_patch_stream(&store, "patch-conflict-check").unwrap();
    assert_eq!(checked_conflict.status, "conflict");
    assert!(checked_conflict
        .conflict_detail
        .as_deref()
        .is_some_and(|d| !d.is_empty()));

    assert!(apply_patch_stream(&store, "patch-conflict-apply").is_err());
    let after_failed_apply = list_patch_streams(&store, &group.id)
        .unwrap()
        .into_iter()
        .find(|p| p.id == "patch-conflict-apply")
        .unwrap();
    assert_eq!(after_failed_apply.status, "conflict");
    assert!(after_failed_apply.conflict_detail.is_some());
    assert_eq!(
        std::fs::read_to_string(repo_dir.join("src/lib.rs")).unwrap(),
        "pub mod extra;\npub fn count() -> i32 { 2 }\n"
    );

    let rejected = reject_patch_stream(
        &store,
        "patch-conflict-check",
        Some("与主干计数实现冲突，请基于最新主干重切补丁。".into()),
    )
    .unwrap();
    assert_eq!(rejected.status, "rejected");
    assert_eq!(
        rejected.conflict_detail.as_deref(),
        Some("与主干计数实现冲突，请基于最新主干重切补丁。")
    );
}

#[test]
fn build_evolution_snapshot_aggregates_delegations_contracts_governance_and_patch_statuses() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path().join("evolution.sqlite")).unwrap();
    enable_claude_agent(&store);

    let repo_dir = temp.path().join("evo_repo");
    std::fs::create_dir_all(&repo_dir).unwrap();
    let project = store.add_project(repo_dir.to_str().unwrap()).unwrap();
    let group = store
        .create_group_in(
            "演进聚合群",
            vec!["claude".into()],
            Some(project.id.clone()),
            &temp.path().join("groups"),
        )
        .unwrap();

    {
        let conn = store.connect().unwrap();
        conn.execute(
            "INSERT INTO delegated_tasks(
                id, parent_conversation_id, lead_agent, lead_model, worker_agent, worker_model,
                worker_conversation_id, instruction, mode, status, created_at
             ) VALUES('del-1', ?1, 'claude', 'sonnet', 'claude', 'haiku', 'w-1', '排查接口耗时\n补充日志', 'read', 'running', '2026-12-11T08:00:01.000Z')",
            [&group.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO delegated_tasks(
                id, parent_conversation_id, lead_agent, lead_model, worker_agent, worker_model,
                worker_conversation_id, instruction, mode, status, summary, created_at, finished_at
             ) VALUES('del-2', ?1, 'claude', 'sonnet', 'claude', '', 'w-2', '核对数据库索引', 'read', 'completed', '索引正常。', '2026-12-11T08:00:02.000Z', '2026-12-11T08:00:05.000Z')",
            [&group.id],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO dev_projects(project_id) VALUES(?1)",
            [&project.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO dev_sessions(conversation_id, project_id, group_id, name, role_mode, architect_agent, architect_model, coder_agent, coder_model)
             VALUES(?1, ?2, ?1, '演进开发会话', 'dual', 'claude', 'opus', 'claude', 'sonnet')",
            rusqlite::params![group.id, project.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO dev_contracts(id, session_id, project_id, code, title, contract_rel_path, status, created_at, updated_at)
             VALUES('con-1', ?1, ?2, 'T1', '聚合查询实现', 'contracts/T1.md', 'running_coder', '2026-12-11T08:00:03.000Z', '2026-12-11T08:00:04.000Z')",
            rusqlite::params![group.id, project.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO dev_contracts(id, session_id, project_id, code, title, contract_rel_path, status, rework_count, last_verdict, note, created_at, updated_at)
             VALUES('con-2', ?1, ?2, 'T2', '协议收敛', 'contracts/T2.md', 'completed', 1, 'approved', '契约验收通过。', '2026-12-11T08:00:04.000Z', '2026-12-11T08:00:09.000Z')",
            rusqlite::params![group.id, project.id],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO subagent_runs(id, group_id, run_kind, title, owner_label, agent_label, mode, status, context_preview, summary, started_at, finished_at)
             VALUES('gov-1', ?1, 'wiki_maintainer', '群公共知识共识', '@alice', 'local-synthesizer', 'discuss', 'completed', '共识摘要', '已沉淀 v1。', '2026-12-11T08:00:05.000Z', '2026-12-11T08:00:06.000Z')",
            [&group.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO subagent_runs(id, group_id, run_kind, title, owner_label, agent_label, mode, status, envelope_id, context_preview, started_at)
             VALUES('remote-env-e1', ?1, 'remote_dispatch', '远端切片改造', '@bob', '@bob/claude', 'write', 'running', 'e1', '修改支流模块', '2026-12-11T08:00:07.000Z')",
            [&group.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO relay_patch_streams(id, group_id, room_id, envelope_id, from_handle, from_agent, title, patch_text, status)
             VALUES('patch-e1', ?1, 'room-1', 'e1', 'bob', 'claude', '远端切片改造', 'diff --git a/a.rs b/a.rs', 'clean')",
            [&group.id],
        )
        .unwrap();
    }

    let snap = build_evolution_snapshot(&store, &group.id).unwrap();
    assert_eq!(snap.conversation_id, group.id);
    assert_eq!(snap.total_count, 6);
    assert_eq!(snap.active_count, 3);
    let ids: Vec<&str> = snap.nodes.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["del-1", "del-2", "con-1", "con-2", "gov-1", "remote-env-e1"]
    );
    assert_eq!(snap.nodes[0].kind, "delegation");
    assert_eq!(snap.nodes[0].owner_label, "本机");
    assert_eq!(snap.nodes[0].title, "排查接口耗时");
    assert_eq!(snap.nodes[3].kind, "dev_contract");
    assert_eq!(
        snap.nodes[3].summary.as_deref(),
        Some("[approved] 契约验收通过。")
    );
    assert!(snap.nodes[3].context_preview.contains("返工 1 次"));
    assert_eq!(snap.nodes[4].patch_status, None);
    assert_eq!(snap.nodes[5].patch_status.as_deref(), Some("clean"));
}

#[tokio::test]
async fn alice_bob_carol_end_to_end_room_isolation_river_patch_confluence_and_evolution_view() {
    let temp = tempfile::tempdir().unwrap();
    let relay_store = RelayStore::open(temp.path().join("relay.sqlite")).unwrap();
    let harness = MemoryRelayHarness::start(relay_store);
    let server = "http://127.0.0.1:8787";

    let alice_store = Store::open(temp.path().join("alice.sqlite")).unwrap();
    let bob_store = Store::open(temp.path().join("bob.sqlite")).unwrap();
    let carol_store = Store::open(temp.path().join("carol.sqlite")).unwrap();
    for s in [&alice_store, &bob_store, &carol_store] {
        enable_claude_agent(s);
    }

    // Initialize independent mainstream (Alice) and tributary (Bob) Git repositories with identical base commit.
    let alice_repo = temp.path().join("alice_mainstream_repo");
    let bob_repo = temp.path().join("bob_tributary_repo");
    for (repo, email, name) in [
        (&alice_repo, "alice@example.com", "Alice"),
        (&bob_repo, "bob@example.com", "Bob"),
    ] {
        std::fs::create_dir_all(repo.join("src")).unwrap();
        run_relay_git(repo, None, &["init"]).unwrap();
        run_relay_git(repo, None, &["config", "user.email", email]).unwrap();
        run_relay_git(repo, None, &["config", "user.name", name]).unwrap();
        std::fs::write(
            repo.join("src/river.rs"),
            "pub fn flow() -> &'static str { \"v1\" }\n",
        )
        .unwrap();
        run_relay_git(repo, None, &["add", "."]).unwrap();
        run_relay_git(repo, None, &["commit", "-m", "base v1"]).unwrap();
    }

    let alice_proj = alice_store
        .add_project(alice_repo.to_str().unwrap())
        .unwrap();
    let bob_proj = bob_store.add_project(bob_repo.to_str().unwrap()).unwrap();
    let alice_alpha_grp = alice_store
        .create_group_in(
            "Alpha 主干群",
            vec!["claude".into()],
            Some(alice_proj.id.clone()),
            &temp.path().join("alice_groups"),
        )
        .unwrap();
    let bob_alpha_grp = bob_store
        .create_group_in(
            "Alpha 支流群",
            vec!["claude".into()],
            Some(bob_proj.id.clone()),
            &temp.path().join("bob_groups"),
        )
        .unwrap();

    register_with(
        &alice_store,
        &harness.transport,
        server,
        "alice",
        "Alice",
        "pass-alice-123",
    )
    .await
    .unwrap();
    register_with(
        &bob_store,
        &harness.transport,
        server,
        "bob",
        "Bob",
        "pass-bob-12345",
    )
    .await
    .unwrap();
    register_with(
        &carol_store,
        &harness.transport,
        server,
        "carol",
        "Carol",
        "pass-carol-123",
    )
    .await
    .unwrap();

    let claude_spec = |caps: &[&str]| ExposedAgentSpec {
        agent_id: "claude".into(),
        display_name: "Claude Code".into(),
        provider_kind: "claude".into(),
        model_hint: None,
        capabilities: caps.iter().map(|c| (*c).to_owned()).collect(),
        availability: "online".into(),
    };

    // Room Alpha: Alice (creator) + Bob (tributary). Room Beta: Carol (creator) + Alice (member).
    let alpha_created = room_create_with(
        &alice_store,
        &harness.transport,
        server,
        "Room Alpha",
        "collaboration",
        Some(&alice_alpha_grp.id),
        vec![claude_spec(&[CAP_DISCUSS, CAP_READ_CODE, CAP_REVIEW])],
        Some(&temp.path().join("alice_groups")),
    )
    .await
    .unwrap();
    room_join_with(
        &bob_store,
        &harness.transport,
        server,
        &alpha_created.invite_code,
        Some(&bob_alpha_grp.id),
        vec![claude_spec(&[CAP_DISCUSS, CAP_READ_CODE, CAP_WRITE_CODE])],
        Some(&temp.path().join("bob_groups")),
    )
    .await
    .unwrap();

    let beta_created = room_create_with(
        &carol_store,
        &harness.transport,
        server,
        "Room Beta",
        "collaboration",
        None,
        vec![claude_spec(&[CAP_DISCUSS])],
        Some(&temp.path().join("carol_groups")),
    )
    .await
    .unwrap();
    let alice_beta = room_join_with(
        &alice_store,
        &harness.transport,
        server,
        &beta_created.invite_code,
        None,
        vec![claude_spec(&[CAP_DISCUSS])],
        Some(&temp.path().join("alice_groups")),
    )
    .await
    .unwrap();

    // 1. Verify Room Alpha and Room Beta member rosters are strictly isolated.
    let alpha_roster = group_status_with(&alice_store, &harness.transport, &alice_alpha_grp.id)
        .await
        .unwrap()
        .unwrap();
    let beta_roster = group_status_with(&carol_store, &harness.transport, &beta_created.group_id)
        .await
        .unwrap()
        .unwrap();
    assert!(alpha_roster.peers.iter().all(|p| p.handle != "carol"));
    assert_eq!(alpha_roster.peers.len(), 2);
    assert!(beta_roster.peers.iter().all(|p| p.handle != "bob"));
    assert_eq!(beta_roster.peers.len(), 2);

    // 2. Brainstorming chat + `agentcrew-idea` block sync in Room Alpha vs isolated Room Beta.
    alice_store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO codex_messages(conversation_id, item_id, role, text, agent)
             VALUES(?1, 'alpha-idea-msg', 'assistant', ?2, 'claude')",
            rusqlite::params![
                alice_alpha_grp.id,
                "我整理了支流分工方案：\n```agentcrew-idea\n{\"action\":\"add\",\"title\":\"河流支流 v2 改造\",\"summary\":\"由 Bob 在独立支流仓库实现 flow v2 并回传补丁\",\"status\":\"scheduled\"}\n```"
            ],
        )
        .unwrap();
    idea_upsert_with(
        &carol_store,
        &harness.transport,
        &beta_created.group_id,
        None,
        "Beta 专属路线图",
        "仅限 Room Beta 内部可见",
        "discussing",
        None,
    )
    .await
    .unwrap();

    sync_group_once(&alice_store, &harness.transport, &alice_alpha_grp.id)
        .await
        .unwrap();
    sync_group_once(&bob_store, &harness.transport, &bob_alpha_grp.id)
        .await
        .unwrap();
    sync_group_once(&carol_store, &harness.transport, &beta_created.group_id)
        .await
        .unwrap();
    sync_group_once(&alice_store, &harness.transport, &alice_beta.group_id)
        .await
        .unwrap();

    let bob_ideas = list_group_ideas(&bob_store, &bob_alpha_grp.id).unwrap();
    assert_eq!(bob_ideas.len(), 1);
    assert_eq!(bob_ideas[0].title, "河流支流 v2 改造");
    let carol_ideas = list_group_ideas(&carol_store, &beta_created.group_id).unwrap();
    assert_eq!(carol_ideas.len(), 1);
    assert_eq!(carol_ideas[0].title, "Beta 专属路线图");

    // 3. Alice runs creator `context_extractor` Subagent and broadcasts shared outline to Bob.
    let outline_doc = run_creator_subagent_with(
        None,
        &alice_store,
        &harness.transport,
        &alice_alpha_grp.id,
        "context_extractor",
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(outline_doc.slug, "latest-outline");
    assert!(outline_doc.content.contains("河流支流 v2 改造"));

    sync_group_once(&bob_store, &harness.transport, &bob_alpha_grp.id)
        .await
        .unwrap();
    sync_group_once(&carol_store, &harness.transport, &beta_created.group_id)
        .await
        .unwrap();
    let bob_docs = list_shared_docs(&bob_store, &bob_alpha_grp.id, Some("agent_record")).unwrap();
    assert_eq!(bob_docs.len(), 1);
    assert!(bob_docs[0].content.contains("河流支流 v2 改造"));
    assert!(list_shared_docs(&carol_store, &beta_created.group_id, None)
        .unwrap()
        .is_empty());

    // 4. Alice dispatches a clean-sliced `write` task to `@bob/claude`; Bob edits tributary repo and sends patch.
    let env = dispatch_remote_envelope_with(
        &alice_store,
        &harness.transport,
        RemoteDispatchInput {
            group_id: alice_alpha_grp.id.clone(),
            to_handle: "bob".into(),
            to_agent: "claude".into(),
            kind: "task".into(),
            mode: "write".into(),
            title: "升级 river::flow 至 v2".into(),
            instruction: "请将 src/river.rs 升级为 v2 并新增支流辅助模块。".into(),
            from_agent: Some("claude".into()),
            reply_to_envelope_id: None,
        },
    )
    .await
    .unwrap();
    assert!(!env.context_slice["shared_records"]
        .as_array()
        .unwrap()
        .is_empty());

    let mid_snap = build_evolution_snapshot(&alice_store, &alice_alpha_grp.id).unwrap();
    assert_eq!(mid_snap.total_count, 2);
    assert_eq!(mid_snap.active_count, 1);

    let claimed =
        claim_and_validate_envelopes_with(&bob_store, &harness.transport, &bob_alpha_grp.id)
            .await
            .unwrap();
    assert_eq!(claimed.len(), 1);

    let bob_repo_str = bob_repo.to_str().unwrap();
    let before_tree = capture_workspace_tree(bob_repo_str).unwrap();
    std::fs::write(
        bob_repo.join("src/river.rs"),
        "pub mod tributary;\npub fn flow() -> &'static str { \"v2\" }\n",
    )
    .unwrap();
    std::fs::write(
        bob_repo.join("src/tributary.rs"),
        "pub fn source() -> &'static str { \"bob\" }\n",
    )
    .unwrap();
    let after_tree = capture_workspace_tree(bob_repo_str).unwrap();
    let patch_payload = capture_tributary_patch(bob_repo_str, &before_tree, &after_tree)
        .unwrap()
        .unwrap();

    complete_claimed_envelope_with(
        &bob_store,
        &harness.transport,
        &bob_alpha_grp.id,
        &claimed[0],
        "completed",
        "已在支流完成 river v2 升级并生成补丁。",
        Some(patch_payload),
    )
    .await
    .unwrap();

    // 5. Alice pulls receipt + patch stream, runs `check_patch_stream` (`clean`) & `apply_patch_stream` (`merged`), and inspects evolution view.
    envelope_list_with(&alice_store, &harness.transport, &alice_alpha_grp.id)
        .await
        .unwrap();
    let patches = list_patch_streams(&alice_store, &alice_alpha_grp.id).unwrap();
    assert_eq!(patches.len(), 1);
    assert_eq!(patches[0].status, "pending_review");

    let checked = check_patch_stream(&alice_store, &patches[0].id).unwrap();
    assert_eq!(checked.status, "clean");
    let merged = apply_patch_stream(&alice_store, &patches[0].id).unwrap();
    assert_eq!(merged.status, "merged");

    assert_eq!(
        std::fs::read_to_string(alice_repo.join("src/river.rs")).unwrap(),
        "pub mod tributary;\npub fn flow() -> &'static str { \"v2\" }\n"
    );
    assert_eq!(
        std::fs::read_to_string(alice_repo.join("src/tributary.rs")).unwrap(),
        "pub fn source() -> &'static str { \"bob\" }\n"
    );
    assert!(
        run_relay_git(&alice_repo, None, &["diff", "--cached", "--name-only"])
            .unwrap()
            .trim()
            .is_empty()
    );

    let final_snap = build_evolution_snapshot(&alice_store, &alice_alpha_grp.id).unwrap();
    assert_eq!(final_snap.total_count, 2);
    assert_eq!(final_snap.active_count, 0);
    assert_eq!(final_snap.nodes[0].kind, "context_extractor");
    assert_eq!(final_snap.nodes[0].status, "completed");
    assert_eq!(final_snap.nodes[0].patch_status, None);
    let remote_node = final_snap
        .nodes
        .iter()
        .find(|n| n.id == format!("remote-env-{}", env.id))
        .unwrap();
    assert_eq!(remote_node.kind, "remote_dispatch");
    assert_eq!(remote_node.owner_label, "@bob");
    assert_eq!(remote_node.agent_label, "@bob/claude");
    assert_eq!(remote_node.mode, "write");
    assert_eq!(remote_node.status, "completed");
    assert_eq!(remote_node.patch_status.as_deref(), Some("merged"));
    assert_eq!(
        remote_node.summary.as_deref(),
        Some("已在支流完成 river v2 升级并生成补丁。")
    );
}

#[tokio::test]
async fn alice_antigravity_and_bob_trae_share_room_roster_and_complete_clean_slice_roundtrip() {
    let temp = tempfile::tempdir().unwrap();
    let relay_store = RelayStore::open(temp.path().join("relay.sqlite")).unwrap();
    let harness = MemoryRelayHarness::start(relay_store);
    let server = "http://127.0.0.1:8787";

    let alice_store = Store::open(temp.path().join("alice.sqlite")).unwrap();
    let bob_store = Store::open(temp.path().join("bob.sqlite")).unwrap();

    // Simulate auto-discovered active `antigravity` on Alice and `trae` on Bob.
    alice_store
        .connect()
        .unwrap()
        .execute(
            "INSERT OR REPLACE INTO agents(
                id, display_name, provider_kind, runtime_kind,
                registration_state, availability, enabled, source
             ) VALUES('antigravity', 'Antigravity', 'antigravity', 'antigravity-acp', 'active', 'ready', 1, 'auto')",
            [],
        )
        .unwrap();
    bob_store
        .connect()
        .unwrap()
        .execute(
            "INSERT OR REPLACE INTO agents(
                id, display_name, provider_kind, runtime_kind,
                registration_state, availability, enabled, source
             ) VALUES('trae', 'Trae', 'trae', 'trae-agent', 'active', 'ready', 1, 'auto')",
            [],
        )
        .unwrap();

    // Initialize mainstream (Alice) and tributary (Bob) Git repositories with identical base commit.
    let alice_repo = temp.path().join("alice_ag_repo");
    let bob_repo = temp.path().join("bob_trae_repo");
    for (repo, email, name) in [
        (&alice_repo, "alice@example.com", "Alice"),
        (&bob_repo, "bob@example.com", "Bob"),
    ] {
        std::fs::create_dir_all(repo.join("src")).unwrap();
        run_relay_git(repo, None, &["init"]).unwrap();
        run_relay_git(repo, None, &["config", "user.email", email]).unwrap();
        run_relay_git(repo, None, &["config", "user.name", name]).unwrap();
        std::fs::write(
            repo.join("src/engine.rs"),
            "pub fn runtime() -> &'static str { \"v1\" }\n",
        )
        .unwrap();
        run_relay_git(repo, None, &["add", "."]).unwrap();
        run_relay_git(repo, None, &["commit", "-m", "base engine v1"]).unwrap();
    }

    let alice_proj = alice_store
        .add_project(alice_repo.to_str().unwrap())
        .unwrap();
    let bob_proj = bob_store.add_project(bob_repo.to_str().unwrap()).unwrap();
    let alice_grp = alice_store
        .create_group_in(
            "反重力与Trae共享群",
            vec!["antigravity".into()],
            Some(alice_proj.id),
            &temp.path().join("alice_groups"),
        )
        .unwrap();
    let bob_grp = bob_store
        .create_group_in(
            "反重力与Trae支流群",
            vec!["trae".into()],
            Some(bob_proj.id),
            &temp.path().join("bob_groups"),
        )
        .unwrap();

    // Seed noisy private chat history in Alice's local group to verify clean-slice isolation.
    alice_store
        .connect()
        .unwrap()
        .execute(
            "INSERT INTO codex_messages(conversation_id, item_id, role, text, agent)
             VALUES(?1, 'local-noise-1', 'assistant', 'LOCAL_SECRET_TRANSCRIPT_DO_NOT_LEAK', 'antigravity')",
            [&alice_grp.id],
        )
        .unwrap();

    register_with(
        &alice_store,
        &harness.transport,
        server,
        "alice",
        "Alice",
        "pass-alice-123",
    )
    .await
    .unwrap();
    register_with(
        &bob_store,
        &harness.transport,
        server,
        "bob",
        "Bob",
        "pass-bob-12345",
    )
    .await
    .unwrap();

    // 1. Alice creates the room exposing `@alice/antigravity`; Bob joins exposing `@bob/trae`.
    let created = room_create_with(
        &alice_store,
        &harness.transport,
        server,
        "Antigravity x Trae Room",
        "collaboration",
        Some(&alice_grp.id),
        vec![ExposedAgentSpec {
            agent_id: "antigravity".into(),
            display_name: String::new(),
            provider_kind: String::new(),
            model_hint: Some("gemini-2.5-pro".into()),
            capabilities: vec![
                CAP_DISCUSS.into(),
                CAP_READ_CODE.into(),
                CAP_REVIEW.into(),
            ],
            availability: "online".into(),
        }],
        Some(&temp.path().join("alice_groups")),
    )
    .await
    .unwrap();
    room_join_with(
        &bob_store,
        &harness.transport,
        server,
        &created.invite_code,
        Some(&bob_grp.id),
        vec![ExposedAgentSpec {
            agent_id: "trae".into(),
            display_name: String::new(),
            provider_kind: String::new(),
            model_hint: Some("claude-sonnet-4-20250514".into()),
            capabilities: vec![
                CAP_DISCUSS.into(),
                CAP_READ_CODE.into(),
                CAP_WRITE_CODE.into(),
            ],
            availability: "online".into(),
        }],
        Some(&temp.path().join("bob_groups")),
    )
    .await
    .unwrap();

    // 2. Both sides see `@alice/antigravity` and `@bob/trae` in the shared room roster.
    for (store, group_id) in [(&alice_store, &alice_grp.id), (&bob_store, &bob_grp.id)] {
        let status = group_status_with(store, &harness.transport, group_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.peers.len(), 2);
        let ag_peer = status
            .peers
            .iter()
            .find(|p| p.address == "@alice/antigravity")
            .unwrap();
        assert_eq!(ag_peer.provider_kind, "antigravity");
        assert_eq!(ag_peer.agent_display_name, "Antigravity");
        let trae_peer = status
            .peers
            .iter()
            .find(|p| p.address == "@bob/trae")
            .unwrap();
        assert_eq!(trae_peer.provider_kind, "trae");
        assert_eq!(trae_peer.agent_display_name, "Trae");
    }

    // 3. Alice dispatches a clean-sliced `write` task from `antigravity` to `@bob/trae`.
    let write_env = dispatch_remote_envelope_with(
        &alice_store,
        &harness.transport,
        RemoteDispatchInput {
            group_id: alice_grp.id.clone(),
            to_handle: "bob".into(),
            to_agent: "trae".into(),
            kind: "task".into(),
            mode: "write".into(),
            title: "为 engine.rs 增加无感知接入版本标记".into(),
            instruction: "请将 src/engine.rs 的返回值升级为 v2-seamless。".into(),
            from_agent: Some("antigravity".into()),
            reply_to_envelope_id: None,
        },
    )
    .await
    .unwrap();
    let slice_dump = serde_json::to_string(&write_env.context_slice).unwrap();
    assert!(!slice_dump.contains("LOCAL_SECRET_TRANSCRIPT_DO_NOT_LEAK"));

    let bob_claimed = claim_and_validate_envelopes_with(&bob_store, &harness.transport, &bob_grp.id)
        .await
        .unwrap();
    assert_eq!(bob_claimed.len(), 1);
    assert_eq!(bob_claimed[0].to_agent, "trae");
    assert_eq!(bob_claimed[0].from_agent.as_deref(), Some("antigravity"));

    let bob_repo_str = bob_repo.to_str().unwrap();
    let before_tree = capture_workspace_tree(bob_repo_str).unwrap();
    std::fs::write(
        bob_repo.join("src/engine.rs"),
        "pub fn runtime() -> &'static str { \"v2-seamless\" }\n",
    )
    .unwrap();
    let after_tree = capture_workspace_tree(bob_repo_str).unwrap();
    let patch_payload = capture_tributary_patch(bob_repo_str, &before_tree, &after_tree)
        .unwrap()
        .unwrap();

    complete_claimed_envelope_with(
        &bob_store,
        &harness.transport,
        &bob_grp.id,
        &bob_claimed[0],
        "completed",
        "Trae 已完成 engine v2-seamless 修改并回传补丁。",
        Some(patch_payload),
    )
    .await
    .unwrap();

    // Alice pulls receipt + patch, verifies clean check & merge, and checks evolution snapshot.
    let alice_envelopes = envelope_list_with(&alice_store, &harness.transport, &alice_grp.id)
        .await
        .unwrap();
    let updated_write = alice_envelopes
        .iter()
        .find(|e| e.id == write_env.id)
        .unwrap();
    assert_eq!(updated_write.status, "completed");
    assert_eq!(
        updated_write.result_summary.as_deref(),
        Some("Trae 已完成 engine v2-seamless 修改并回传补丁。")
    );

    let patches = list_patch_streams(&alice_store, &alice_grp.id).unwrap();
    assert_eq!(patches.len(), 1);
    assert_eq!(check_patch_stream(&alice_store, &patches[0].id).unwrap().status, "clean");
    assert_eq!(apply_patch_stream(&alice_store, &patches[0].id).unwrap().status, "merged");
    assert_eq!(
        std::fs::read_to_string(alice_repo.join("src/engine.rs")).unwrap(),
        "pub fn runtime() -> &'static str { \"v2-seamless\" }\n"
    );

    let snap = build_evolution_snapshot(&alice_store, &alice_grp.id).unwrap();
    let trae_node = snap
        .nodes
        .iter()
        .find(|n| n.id == format!("remote-env-{}", write_env.id))
        .unwrap();
    assert_eq!(trae_node.agent_label, "@bob/trae");
    assert_eq!(trae_node.status, "completed");
    assert_eq!(trae_node.patch_status.as_deref(), Some("merged"));

    // 4. Bob dispatches a `read_only` review task from `trae` back to `@alice/antigravity` and closes receipt loop.
    let review_env = dispatch_remote_envelope_with(
        &bob_store,
        &harness.transport,
        RemoteDispatchInput {
            group_id: bob_grp.id.clone(),
            to_handle: "alice".into(),
            to_agent: "antigravity".into(),
            kind: "task".into(),
            mode: "read_only".into(),
            title: "复核 engine v2-seamless 合入状态".into(),
            instruction: "请只读确认主干 src/engine.rs 的对外签名稳定。".into(),
            from_agent: Some("trae".into()),
            reply_to_envelope_id: Some(write_env.id.clone()),
        },
    )
    .await
    .unwrap();

    let alice_claimed =
        claim_and_validate_envelopes_with(&alice_store, &harness.transport, &alice_grp.id)
            .await
            .unwrap();
    assert_eq!(alice_claimed.len(), 1);
    assert_eq!(alice_claimed[0].to_agent, "antigravity");

    complete_claimed_envelope_with(
        &alice_store,
        &harness.transport,
        &alice_grp.id,
        &alice_claimed[0],
        "completed",
        "Antigravity 复核通过：对外签名保持一致。",
        None,
    )
    .await
    .unwrap();

    let bob_envelopes = envelope_list_with(&bob_store, &harness.transport, &bob_grp.id)
        .await
        .unwrap();
    let updated_review = bob_envelopes
        .iter()
        .find(|e| e.id == review_env.id)
        .unwrap();
    assert_eq!(updated_review.status, "completed");
    assert_eq!(
        updated_review.result_summary.as_deref(),
        Some("Antigravity 复核通过：对外签名保持一致。")
    );
}
