CREATE TABLE single_chat_queue_v32 (
    id TEXT PRIMARY KEY NOT NULL,
    conversation_id TEXT NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL,
    model TEXT NOT NULL,
    text TEXT NOT NULL,
    reasoning_effort TEXT,
    service_tier TEXT,
    status TEXT NOT NULL DEFAULT 'queued' CHECK(status IN ('queued','paused','sending')),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
INSERT INTO single_chat_queue_v32(id,conversation_id,agent_id,model,text,reasoning_effort,service_tier,status,created_at)
SELECT id,conversation_id,agent_id,model,text,reasoning_effort,service_tier,status,created_at
FROM single_chat_queue
ORDER BY rowid ASC;
DROP TABLE single_chat_queue;
ALTER TABLE single_chat_queue_v32 RENAME TO single_chat_queue;
CREATE INDEX single_chat_queue_conv ON single_chat_queue(conversation_id);
PRAGMA user_version = 32;
