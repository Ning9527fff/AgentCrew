CREATE TABLE dev_projects (
    project_id TEXT PRIMARY KEY NOT NULL REFERENCES projects(id),
    tier TEXT NOT NULL DEFAULT 'standard' CHECK(tier IN ('light','standard','strict')),
    workflow_status TEXT NOT NULL DEFAULT 'bootstrapping' CHECK(workflow_status IN ('bootstrapping','ready')),
    scan_summary_json TEXT NOT NULL DEFAULT '{}',
    workflow_config_json TEXT NOT NULL DEFAULT '{}',
    archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN (0,1)),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- A dev session is a plain conversation; it is registered here and never in project_sessions.
CREATE TABLE dev_sessions (
    conversation_id TEXT PRIMARY KEY NOT NULL REFERENCES conversations(id),
    project_id TEXT NOT NULL REFERENCES dev_projects(project_id),
    group_id TEXT REFERENCES chat_groups(conversation_id) ON DELETE SET NULL,
    name TEXT NOT NULL,
    archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN (0,1)),
    tier_override TEXT CHECK(tier_override IS NULL OR tier_override IN ('light','standard','strict')),
    role_mode TEXT NOT NULL DEFAULT 'triple' CHECK(role_mode IN ('single','dual','triple')),
    architect_agent TEXT NOT NULL,
    architect_model TEXT NOT NULL,
    architect_effort TEXT,
    coder_agent TEXT,
    coder_model TEXT,
    coder_effort TEXT,
    reviewer_agent TEXT,
    reviewer_model TEXT,
    reviewer_effort TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    CHECK(
        (role_mode = 'single'
            AND coder_agent IS NULL AND coder_model IS NULL AND coder_effort IS NULL
            AND reviewer_agent IS NULL AND reviewer_model IS NULL AND reviewer_effort IS NULL)
        OR (role_mode = 'dual'
            AND coder_agent IS NOT NULL AND coder_model IS NOT NULL
            AND reviewer_agent IS NULL AND reviewer_model IS NULL AND reviewer_effort IS NULL)
        OR (role_mode = 'triple'
            AND coder_agent IS NOT NULL AND coder_model IS NOT NULL
            AND reviewer_agent IS NOT NULL AND reviewer_model IS NOT NULL)
    )
);
CREATE INDEX dev_sessions_project ON dev_sessions(project_id, created_at);

-- rel_path is relative to .agentcrew/workflow/ and always uses '/' as the separator.
CREATE TABLE dev_workflow_artifacts (
    project_id TEXT NOT NULL REFERENCES dev_projects(project_id),
    rel_path TEXT NOT NULL,
    session_id TEXT,
    kind TEXT NOT NULL CHECK(kind IN ('norm','adr','contract','report','other')),
    content TEXT NOT NULL,
    sha256 TEXT NOT NULL,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    PRIMARY KEY(project_id, rel_path)
);
PRAGMA user_version = 36;
