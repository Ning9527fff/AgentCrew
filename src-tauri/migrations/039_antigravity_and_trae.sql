CREATE TABLE IF NOT EXISTS antigravity_sessions (
    conversation_id TEXT PRIMARY KEY NOT NULL REFERENCES conversations(id),
    thread_id TEXT NOT NULL UNIQUE,
    turn_id TEXT,
    model TEXT NOT NULL DEFAULT '',
    runtime_version TEXT NOT NULL DEFAULT '',
    workspace_path TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'idle',
    error TEXT,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

CREATE TABLE IF NOT EXISTS trae_sessions (
    conversation_id TEXT PRIMARY KEY NOT NULL REFERENCES conversations(id),
    thread_id TEXT NOT NULL UNIQUE,
    turn_id TEXT,
    model TEXT NOT NULL DEFAULT '',
    runtime_version TEXT NOT NULL DEFAULT '',
    workspace_path TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'idle',
    error TEXT,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);

-- Reset legacy gemini agent rows that previously latched onto an `agy` binary so
-- Gemini re-probes strictly for `@google/gemini-cli` while Antigravity registers independently.
UPDATE agents
SET availability = 'checking',
    runtime_version = NULL,
    executable_path = NULL,
    error = NULL,
    updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
WHERE id = 'gemini'
  AND executable_path IS NOT NULL
  AND (
      lower(executable_path) = 'agy'
      OR lower(executable_path) = 'agy.exe'
      OR lower(executable_path) LIKE '%/agy'
      OR lower(executable_path) LIKE '%\agy'
      OR lower(executable_path) LIKE '%/agy.exe'
      OR lower(executable_path) LIKE '%\agy.exe'
  );

PRAGMA user_version = 39;
