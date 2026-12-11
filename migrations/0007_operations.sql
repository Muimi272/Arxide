CREATE TABLE mail_digest_jobs (
    job_id       INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id      INTEGER NOT NULL REFERENCES users (user_id) ON DELETE CASCADE,
    window_start INTEGER NOT NULL,
    window_end   INTEGER NOT NULL CHECK (window_end > window_start),
    papers_json  TEXT NOT NULL,
    state        TEXT NOT NULL CHECK (state IN ('queued', 'sending', 'sent', 'failed', 'unknown')),
    attempts     INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    lease_until  INTEGER,
    error_code   TEXT,
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL,
    UNIQUE (user_id, window_start, window_end),
    CHECK ((state = 'sending') = (lease_until IS NOT NULL))
) STRICT;
CREATE INDEX mail_digest_jobs_queue_idx ON mail_digest_jobs (state, job_id);
CREATE INDEX mail_digest_jobs_lease_idx ON mail_digest_jobs (lease_until) WHERE state = 'sending';

CREATE TABLE thumbnail_jobs (
    paper_id    INTEGER NOT NULL REFERENCES papers (paper_id) ON DELETE CASCADE,
    version     INTEGER NOT NULL CHECK (version > 0),
    state       TEXT NOT NULL CHECK (state IN ('queued', 'running', 'ready', 'failed')),
    attempt     TEXT,
    lease_until INTEGER,
    error_code  TEXT,
    updated_at  INTEGER NOT NULL,
    PRIMARY KEY (paper_id, version),
    CHECK ((state = 'running') = (lease_until IS NOT NULL)),
    CHECK ((state = 'running') = (attempt IS NOT NULL))
) STRICT, WITHOUT ROWID;
CREATE INDEX thumbnail_jobs_queue_idx ON thumbnail_jobs (state, updated_at, paper_id);

CREATE TABLE fts_operations (
    operation    TEXT PRIMARY KEY CHECK (operation IN ('audit', 'rebuild')),
    state        TEXT NOT NULL CHECK (state IN ('clean', 'differences', 'rebuilt')),
    completed_at INTEGER NOT NULL,
    affected     INTEGER NOT NULL CHECK (affected >= 0),
    scope        TEXT NOT NULL CHECK (scope IN ('all', 'paper'))
) STRICT, WITHOUT ROWID;

CREATE INDEX ai_job_attempts_finished_idx ON ai_job_attempts (finished_at) WHERE finished_at IS NOT NULL;
