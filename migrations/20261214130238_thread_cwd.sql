-- The folder a thread's agent runs in, when it differs from the project path.
-- NULL means the project path.
ALTER TABLE threads ADD COLUMN cwd TEXT;
