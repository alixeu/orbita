-- Additional tables and indexes for workflow projects, after schema.sql.
CREATE INDEX IF NOT EXISTS tasks_design_topic ON tasks(json_extract(data,'$.approved_design.task_id'))
    WHERE json_extract(data,'$.approved_design.task_id') IS NOT NULL;
CREATE INDEX IF NOT EXISTS tasks_verified_repairs ON tasks(phase)
    WHERE phase='done' AND json_type(data,'$.review.repair')='object';
CREATE INDEX IF NOT EXISTS tasks_ready ON tasks(phase, ready_at, created_at);
CREATE UNIQUE INDEX IF NOT EXISTS tasks_branch ON tasks(branch) WHERE branch<>'';
CREATE INDEX IF NOT EXISTS runs_active_task ON runs(task_id, generation) WHERE status='running';
CREATE INDEX IF NOT EXISTS task_todos ON events(task_id, revision, id DESC) WHERE kind='todo_list_updated';
CREATE INDEX IF NOT EXISTS issue_reply_events ON events(id)
    WHERE kind='decision_answered' AND json_extract(data,'$.issue_ack')=1;
CREATE INDEX IF NOT EXISTS unassigned_pi_runs ON events(run_id)
    WHERE kind='pi_trace' AND task_id IS NULL;
CREATE TABLE IF NOT EXISTS effects (
    key TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    state TEXT NOT NULL,
    receipt TEXT
);
CREATE TABLE IF NOT EXISTS telegram_work (
    id TEXT PRIMARY KEY,
    bot_id INTEGER NOT NULL,
    chat_id INTEGER NOT NULL,
    thread_id INTEGER,
    operator_id INTEGER NOT NULL,
    message_id INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('ask','btw')),
    task_id TEXT NOT NULL REFERENCES tasks(id),
    root_id TEXT NOT NULL REFERENCES tasks(id),
    version INTEGER NOT NULL,
    node TEXT NOT NULL,
    text TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('queued','running','done')),
    data TEXT NOT NULL,
    UNIQUE (bot_id, chat_id, message_id)
);
CREATE INDEX IF NOT EXISTS telegram_work_ready ON telegram_work(kind, state, root_id, task_id);
CREATE TABLE IF NOT EXISTS telegram_work_outbox (
    id INTEGER PRIMARY KEY,
    work_id TEXT NOT NULL REFERENCES telegram_work(id),
    notice TEXT NOT NULL,
    binding TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS work_nodes (
    node_id TEXT PRIMARY KEY,
    root_task_id TEXT NOT NULL REFERENCES tasks(id),
    task_revision INTEGER NOT NULL,
    plan_version INTEGER NOT NULL DEFAULT 1,
    parent_id TEXT REFERENCES work_nodes(node_id),
    depth INTEGER NOT NULL DEFAULT 0,
    generation INTEGER NOT NULL DEFAULT 0,
    node_key TEXT,
    domain TEXT NOT NULL CHECK (domain IN ('research','development')),
    child_task_id TEXT REFERENCES tasks(id),
    title TEXT NOT NULL,
    brief TEXT NOT NULL,
    work_state TEXT NOT NULL CHECK (work_state IN (
        'staged','pending','working','waiting_for_children',
        'waiting_for_parent','result_available','completed','cancelled','failed'
    )),
    context_spec_json TEXT,
    policy_json TEXT NOT NULL,
    effort_json TEXT,
    result_json TEXT,
    active_run_id TEXT,
    active_session_id TEXT,
    active_invocation_id TEXT,
    last_event_id INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS work_nodes_tree
    ON work_nodes(root_task_id, task_revision, plan_version, parent_id, work_state);
CREATE UNIQUE INDEX IF NOT EXISTS work_nodes_sibling_key
    ON work_nodes(root_task_id, task_revision, plan_version, parent_id, node_key)
    WHERE node_key IS NOT NULL AND work_state <> 'cancelled';
CREATE INDEX IF NOT EXISTS work_nodes_child_task
    ON work_nodes(child_task_id)
    WHERE child_task_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS work_messages (
    id INTEGER PRIMARY KEY,
    event_id INTEGER NOT NULL REFERENCES events(id),
    root_task_id TEXT NOT NULL REFERENCES tasks(id),
    task_revision INTEGER NOT NULL,
    plan_version INTEGER NOT NULL,
    sender_id TEXT NOT NULL REFERENCES work_nodes(node_id),
    sender_generation INTEGER NOT NULL,
    recipient_id TEXT NOT NULL REFERENCES work_nodes(node_id),
    recipient_generation INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN (
        'question','finding','challenge',
        'update_request','escalate','guidance','followup','reply'
    )),
    delivery_mode TEXT NOT NULL CHECK (delivery_mode IN ('auto','steer','queue','wait')),
    delivery_state TEXT NOT NULL CHECK (delivery_state IN (
        'saved','queued','observed','deferred','answered','superseded'
    )),
    resolution_state TEXT NOT NULL CHECK (resolution_state IN (
        'none','pending','addressed','adjudicated','dismissed'
    )),
    thread_root_id INTEGER REFERENCES work_messages(id),
    hop_count INTEGER NOT NULL DEFAULT 0,
    reply_to_id INTEGER REFERENCES work_messages(id),
    ref_message_ids_json TEXT,
    body TEXT NOT NULL,
    evidence_refs_json TEXT,
    dedupe_key TEXT NOT NULL,
    observed_session_id TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS work_messages_inbox
    ON work_messages(root_task_id, task_revision, plan_version, recipient_id, id);
CREATE UNIQUE INDEX IF NOT EXISTS work_messages_dedupe
    ON work_messages(root_task_id, task_revision, plan_version, sender_id, dedupe_key);
CREATE TABLE IF NOT EXISTS work_records (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL,
    version INTEGER NOT NULL,
    epoch INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN (
        'invocation','attempt','submission','candidate','review','delivery'
    )),
    operation_key TEXT NOT NULL,
    input_digest TEXT NOT NULL,
    node_id TEXT,
    generation INTEGER,
    parent_id TEXT REFERENCES work_records(id),
    candidate_id TEXT REFERENCES work_records(id),
    session_id TEXT,
    body_json TEXT NOT NULL CHECK(json_valid(body_json)),
    created_at INTEGER NOT NULL,
    UNIQUE(task_id,revision,version,epoch,kind,operation_key)
);
CREATE INDEX IF NOT EXISTS work_record_lookup ON work_records
    (task_id,revision,version,epoch,node_id,generation,kind);
CREATE INDEX IF NOT EXISTS work_record_candidate ON work_records(candidate_id,kind);
CREATE TABLE IF NOT EXISTS github_editor_jobs (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    parent_id TEXT REFERENCES github_editor_jobs(id),
    depth INTEGER NOT NULL DEFAULT 0,
    event_type TEXT NOT NULL,
    target_type TEXT NOT NULL CHECK (target_type IN ('discussion','issue','asset','subtask')),
    source_version INTEGER NOT NULL DEFAULT 1,
    source_digest TEXT,
    generation INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL CHECK (status IN (
        'pending','collecting','editing','delegating','visualizing',
        'publishing','verifying','published','notified','retry_wait',
        'failed','superseded'
    )),
    priority INTEGER NOT NULL DEFAULT 0,
    session_id TEXT,
    brief TEXT,
    role TEXT NOT NULL,
    pass_context INTEGER NOT NULL CHECK (pass_context IN (0,1)),
    result_json TEXT,
    remote_url TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_retry_at INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS github_editor_jobs_ready
    ON github_editor_jobs(status, next_retry_at, priority DESC, created_at);
CREATE INDEX IF NOT EXISTS github_editor_jobs_task
    ON github_editor_jobs(task_id, target_type, source_version DESC, created_at DESC);
CREATE INDEX IF NOT EXISTS github_editor_jobs_parent
    ON github_editor_jobs(parent_id) WHERE parent_id IS NOT NULL;
CREATE TABLE IF NOT EXISTS github_publications (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    repository TEXT NOT NULL,
    target_type TEXT NOT NULL CHECK (target_type IN ('discussion','issue')),
    remote_id TEXT,
    remote_number INTEGER,
    remote_url TEXT NOT NULL,
    source_version INTEGER NOT NULL,
    source_digest TEXT NOT NULL,
    publication_digest TEXT NOT NULL,
    title TEXT NOT NULL,
    telegram_summary TEXT NOT NULL,
    review_verdict TEXT,
    assets_json TEXT NOT NULL DEFAULT '[]',
    published_at INTEGER NOT NULL,
    verified_at INTEGER,
    UNIQUE (task_id, target_type, source_version, source_digest)
);
CREATE INDEX IF NOT EXISTS github_publications_lookup
    ON github_publications(task_id, source_version, source_digest, verified_at);
CREATE TABLE IF NOT EXISTS github_editor_assets (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    version INTEGER NOT NULL,
    asset_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    remote_url TEXT,
    release_id INTEGER,
    asset_name TEXT,
    status TEXT NOT NULL CHECK (status IN ('rendered','uploaded','failed')),
    last_error TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (task_id, version, digest)
);
CREATE INDEX IF NOT EXISTS github_editor_assets_task
    ON github_editor_assets(task_id, version, asset_id);
