CREATE TABLE IF NOT EXISTS im_manager_mailbox (
    mail_id TEXT PRIMARY KEY,
    workspace_dir TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    to_session_key TEXT NOT NULL,
    from_kind TEXT NOT NULL,
    from_id TEXT NOT NULL,
    from_label TEXT,
    kind TEXT NOT NULL,
    topic TEXT,
    body TEXT NOT NULL,
    delivery_mode TEXT NOT NULL,
    dedupe_key TEXT,
    hop_count INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    read_at INTEGER,
    acked_at INTEGER,
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_im_manager_mailbox_to_status
    ON im_manager_mailbox(to_session_key, status, created_at);
CREATE INDEX IF NOT EXISTS idx_im_manager_mailbox_workspace
    ON im_manager_mailbox(workspace_dir, created_at);
CREATE INDEX IF NOT EXISTS idx_im_manager_mailbox_from
    ON im_manager_mailbox(from_kind, from_id, created_at);
CREATE INDEX IF NOT EXISTS idx_im_manager_mailbox_dedupe
    ON im_manager_mailbox(to_session_key, dedupe_key);
