-- thread_cwd: the folder a thread's agent runs in when it isn't the
-- project's own, such as a worktree the thread was started in. Its sessions
-- live there, so it reconnects there. NULL for the project folder.

ALTER TABLE threads ADD COLUMN cwd TEXT;
