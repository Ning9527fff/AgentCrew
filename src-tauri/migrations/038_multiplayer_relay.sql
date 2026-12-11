-- Relay Server account credentials and active login state per endpoint.
CREATE TABLE relay_accounts (
    server_url TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL,
    handle TEXT NOT NULL,
    display_name TEXT NOT NULL,
    auth_token TEXT NOT NULL DEFAULT '',
    active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0, 1)),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- One-to-one mapping between a local collaboration group and a remote Relay room.
CREATE TABLE relay_shared_groups (
    group_id TEXT PRIMARY KEY NOT NULL REFERENCES chat_groups(conversation_id) ON DELETE CASCADE,
    server_url TEXT NOT NULL,
    room_id TEXT NOT NULL,
    room_name TEXT NOT NULL,
    room_mode TEXT NOT NULL DEFAULT 'collaboration',
    invite_code TEXT NOT NULL DEFAULT '',
    creator_handle TEXT NOT NULL DEFAULT '',
    is_creator INTEGER NOT NULL DEFAULT 0 CHECK(is_creator IN (0, 1)),
    exposed_agents_json TEXT NOT NULL DEFAULT '[]',
    last_event_seq INTEGER NOT NULL DEFAULT 0 CHECK(last_event_seq >= 0),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    UNIQUE(server_url, room_id)
);
CREATE INDEX idx_relay_shared_groups_server ON relay_shared_groups(server_url, room_id);

-- Cached @<handle>/<agent_id> peer roster scoped strictly to each shared group room.
CREATE TABLE relay_room_peers (
    group_id TEXT NOT NULL REFERENCES chat_groups(conversation_id) ON DELETE CASCADE,
    address TEXT NOT NULL,
    handle TEXT NOT NULL,
    user_display_name TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    agent_display_name TEXT NOT NULL,
    provider_kind TEXT NOT NULL,
    model_hint TEXT,
    capabilities_json TEXT NOT NULL DEFAULT '[]',
    availability TEXT NOT NULL DEFAULT 'online',
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    PRIMARY KEY (group_id, handle, agent_id)
);
CREATE INDEX idx_relay_room_peers_address ON relay_room_peers(group_id, address);

-- Shared group knowledge Wiki entries and structured agentRecord outlines.
CREATE TABLE group_shared_docs (
    group_id TEXT NOT NULL REFERENCES chat_groups(conversation_id) ON DELETE CASCADE,
    doc_kind TEXT NOT NULL CHECK(doc_kind IN ('wiki', 'agent_record')),
    slug TEXT NOT NULL,
    title TEXT NOT NULL,
    content TEXT NOT NULL DEFAULT '',
    version INTEGER NOT NULL DEFAULT 1 CHECK(version >= 1),
    updated_by TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    PRIMARY KEY (group_id, doc_kind, slug)
);

-- Collaborative team Idea board maintained by humans and the lead brain Agent.
CREATE TABLE group_ideas (
    id TEXT PRIMARY KEY NOT NULL,
    group_id TEXT NOT NULL REFERENCES chat_groups(conversation_id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'inbox' CHECK(status IN ('inbox', 'discussing', 'scheduled', 'archived')),
    author_label TEXT NOT NULL DEFAULT '',
    linked_outline_slug TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX idx_group_ideas_group ON group_ideas(group_id, status, updated_at DESC);

-- Inbound tributary Git patches awaiting dry-run confluence check and mainstream merge.
CREATE TABLE relay_patch_streams (
    id TEXT PRIMARY KEY NOT NULL,
    group_id TEXT NOT NULL REFERENCES chat_groups(conversation_id) ON DELETE CASCADE,
    room_id TEXT NOT NULL,
    envelope_id TEXT,
    from_handle TEXT NOT NULL,
    from_agent TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    base_head TEXT NOT NULL DEFAULT '',
    files_json TEXT NOT NULL DEFAULT '[]',
    patch_text TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending_review' CHECK(status IN ('pending_review', 'clean', 'conflict', 'merged', 'rejected')),
    check_detail TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX idx_relay_patch_streams_group ON relay_patch_streams(group_id, status, created_at DESC);

-- Creator-side governance Subagent runs and remote dispatch execution records.
CREATE TABLE subagent_runs (
    id TEXT PRIMARY KEY NOT NULL,
    group_id TEXT NOT NULL REFERENCES chat_groups(conversation_id) ON DELETE CASCADE,
    parent_id TEXT,
    run_kind TEXT NOT NULL CHECK(run_kind IN ('context_extractor', 'wiki_maintainer', 'remote_dispatch')),
    title TEXT NOT NULL,
    owner_label TEXT NOT NULL DEFAULT '',
    agent_label TEXT NOT NULL DEFAULT '',
    mode TEXT NOT NULL DEFAULT 'discuss',
    status TEXT NOT NULL CHECK(status IN ('queued', 'running', 'completed', 'failed', 'interrupted', 'cancelled')),
    envelope_id TEXT,
    context_preview TEXT NOT NULL DEFAULT '',
    summary TEXT,
    error TEXT,
    started_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    finished_at TEXT,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX idx_subagent_runs_group ON subagent_runs(group_id, started_at DESC);
CREATE INDEX idx_subagent_runs_status ON subagent_runs(status);

PRAGMA user_version = 38;
