-- opencode_turns_and_mode
ALTER TABLE threads ADD COLUMN work_mode TEXT NOT NULL DEFAULT 'build';
ALTER TABLE threads ADD COLUMN turn_checkpoints TEXT NOT NULL DEFAULT '[]';
ALTER TABLE threads ADD COLUMN turn_diffs TEXT NOT NULL DEFAULT '[]';
ALTER TABLE threads ADD COLUMN pending_fork_context TEXT;
