-- Shared by ordinary chats, Telegram inboxes and workflow projects.
-- The usage index is defined alongside its queries in usage.rs.
CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    spec TEXT NOT NULL,
    source TEXT NOT NULL,
    mode TEXT NOT NULL DEFAULT 'development' CHECK (mode IN ('development','brainstorming')),
    parent_id TEXT REFERENCES tasks(id),
    branch TEXT NOT NULL DEFAULT '',
    issue INTEGER UNIQUE,
    issue_digest TEXT,
    fingerprint TEXT UNIQUE,
    revision INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    phase TEXT NOT NULL,
    ready_at INTEGER NOT NULL,
    data TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS tasks_parent ON tasks(parent_id) WHERE parent_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS runs (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    revision INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    phase TEXT NOT NULL,
    status TEXT NOT NULL,
    started_at INTEGER NOT NULL,
    finished_at INTEGER
);
CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY,
    task_id TEXT REFERENCES tasks(id),
    revision INTEGER,
    run_id TEXT,
    kind TEXT NOT NULL,
    data TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS task_events ON events(task_id, id);
CREATE INDEX IF NOT EXISTS task_pi_sessions ON events(task_id) WHERE kind='pi_session';
CREATE TABLE IF NOT EXISTS metadata (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
