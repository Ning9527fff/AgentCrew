-- One task contract of a dev session and the state of its orchestration.
CREATE TABLE dev_contracts (
    id TEXT PRIMARY KEY NOT NULL,
    session_id TEXT NOT NULL REFERENCES dev_sessions(conversation_id),
    project_id TEXT NOT NULL REFERENCES dev_projects(project_id),
    code TEXT NOT NULL,
    title TEXT NOT NULL,
    contract_rel_path TEXT NOT NULL,
    allowed_paths_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL CHECK(status IN (
        'draft','queued_coder','running_coder','objection','blocked',
        'queued_reviewer','running_reviewer','changes_requested',
        'approved','completed','escalated_to_architect','interrupted','cancelled')),
    rework_count INTEGER NOT NULL DEFAULT 0 CHECK(rework_count >= 0),
    max_reworks INTEGER NOT NULL DEFAULT 2 CHECK(max_reworks >= 0),
    coder_conversation_id TEXT REFERENCES conversations(id),
    reviewer_conversation_id TEXT REFERENCES conversations(id),
    -- Highest message sequence of the role's conversation before the running turn was sent.
    turn_start_sequence INTEGER,
    baseline_tree TEXT,
    latest_tree TEXT,
    review_before_tree TEXT,
    review_after_tree TEXT,
    violations_json TEXT NOT NULL DEFAULT '[]',
    last_verdict TEXT,
    note TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    UNIQUE(session_id, code)
);
CREATE INDEX dev_contracts_session ON dev_contracts(session_id, created_at);
CREATE INDEX dev_contracts_status ON dev_contracts(status);
-- At most one coder writes in a project at a time.
CREATE UNIQUE INDEX dev_contracts_one_writer ON dev_contracts(project_id) WHERE status='running_coder';

-- Append-only log of every state change of a contract.
CREATE TABLE dev_contract_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    contract_id TEXT NOT NULL REFERENCES dev_contracts(id),
    from_status TEXT,
    to_status TEXT NOT NULL,
    rework_count INTEGER NOT NULL,
    reason TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX dev_contract_events_contract ON dev_contract_events(contract_id, id);

-- How far the main conversation of a dev session has been scanned for contract blocks.
CREATE TABLE dev_contract_scans (
    session_id TEXT PRIMARY KEY NOT NULL REFERENCES dev_sessions(conversation_id),
    last_sequence INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- Deleting a group sets dev_sessions.group_id to NULL; without an index that scans the table.
CREATE INDEX dev_sessions_group ON dev_sessions(group_id);
PRAGMA user_version = 37;
