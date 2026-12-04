ALTER TABLE delegated_tasks ADD COLUMN mode TEXT NOT NULL DEFAULT '';
PRAGMA user_version = 34;
