ALTER TABLE app_controls ADD COLUMN notification_mode TEXT NOT NULL DEFAULT 'background';
ALTER TABLE app_controls ADD COLUMN notification_sound INTEGER NOT NULL DEFAULT 1;
ALTER TABLE app_controls ADD COLUMN notification_on_approval INTEGER NOT NULL DEFAULT 1;

PRAGMA user_version = 30;
