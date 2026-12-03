ALTER TABLE group_task_inputs ADD COLUMN parent_input_id INTEGER;
ALTER TABLE group_task_inputs ADD COLUMN resume_input_id INTEGER;
CREATE INDEX group_inputs_parent ON group_task_inputs(task_id, parent_input_id);
CREATE INDEX group_inputs_resume ON group_task_inputs(task_id, resume_input_id);
PRAGMA user_version = 33;
