ALTER TABLE usage_records ADD COLUMN context_window INTEGER NOT NULL DEFAULT 0;
PRAGMA user_version = 35;
