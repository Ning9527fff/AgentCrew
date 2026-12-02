CREATE TABLE api_agent_configs (
    agent_id TEXT PRIMARY KEY NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    protocol TEXT NOT NULL DEFAULT 'openai-chat',
    base_url TEXT NOT NULL,
    api_key TEXT NOT NULL DEFAULT '',
    default_model TEXT NOT NULL DEFAULT '',
    models_json TEXT NOT NULL DEFAULT '[]',
    system_prompt TEXT NOT NULL DEFAULT '',
    temperature REAL,
    max_context_tokens INTEGER NOT NULL DEFAULT 128000,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE TABLE api_sessions (
    conversation_id TEXT PRIMARY KEY NOT NULL REFERENCES conversations(id),
    thread_id TEXT NOT NULL UNIQUE,
    turn_id TEXT,
    model TEXT NOT NULL,
    runtime_version TEXT NOT NULL,
    workspace_path TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'idle',
    error TEXT
);

PRAGMA user_version=31;
