-- Phase 1 installed the AI table shapes before any supported writer existed.
-- Keep existing rows and distinguish them from versioned, visible results.
CREATE TABLE paper_ai_results_v6 (
    result_id           INTEGER PRIMARY KEY,
    paper_id            INTEGER NOT NULL REFERENCES papers (paper_id) ON DELETE CASCADE,
    prompt_version      INTEGER NOT NULL,
    schema_version      INTEGER NOT NULL,
    input_source        TEXT    NOT NULL,
    input_sha256        TEXT    NOT NULL,
    provider_adapter_id TEXT    NOT NULL,
    model               TEXT    NOT NULL,
    topic_table_version INTEGER NOT NULL,
    generated_at        INTEGER NOT NULL,
    result_json         TEXT    NOT NULL,
    status              TEXT    NOT NULL,
    paper_version       INTEGER,
    mode                TEXT    NOT NULL DEFAULT 'legacy' CHECK (mode IN ('legacy', 'backend', 'preview')),
    config_version      INTEGER REFERENCES llm_provider_settings (config_version),
    owner_user_id       INTEGER REFERENCES users (user_id) ON DELETE CASCADE,
    owner_session_id    TEXT    REFERENCES sessions (session_id) ON DELETE CASCADE,
    expires_at          INTEGER,
    CHECK (mode = 'legacy' OR (paper_version IS NOT NULL AND paper_version > 0
           AND input_source IN ('full_text', 'full_text_excerpt', 'original_abstract'))),
    CHECK (mode = 'legacy'
        OR (mode = 'backend' AND config_version IS NOT NULL AND expires_at IS NULL
            AND owner_user_id IS NULL AND owner_session_id IS NULL)
        OR (mode = 'preview' AND config_version IS NULL AND expires_at IS NOT NULL
            AND (owner_user_id IS NULL) <> (owner_session_id IS NULL)))
) STRICT;

INSERT INTO paper_ai_results_v6
    (result_id, paper_id, prompt_version, schema_version, input_source, input_sha256,
     provider_adapter_id, model, topic_table_version, generated_at, result_json, status)
SELECT result_id, paper_id, prompt_version, schema_version, input_source, input_sha256,
       provider_adapter_id, model, topic_table_version, generated_at, result_json, status
FROM paper_ai_results;

CREATE TABLE paper_ai_label_edits_v6 (
    edit_id          INTEGER PRIMARY KEY,
    result_id        INTEGER NOT NULL REFERENCES paper_ai_results_v6 (result_id) ON DELETE CASCADE,
    user_id          INTEGER NOT NULL REFERENCES users (user_id) ON DELETE CASCADE,
    labels_json      TEXT    NOT NULL,
    edited_at        INTEGER NOT NULL
) STRICT;

INSERT INTO paper_ai_label_edits_v6 (edit_id, result_id, user_id, labels_json, edited_at)
SELECT edit_id, result_id, user_id, labels_json, edited_at FROM paper_ai_label_edits;
DROP TABLE paper_ai_label_edits;
DROP TABLE paper_ai_results;
ALTER TABLE paper_ai_results_v6 RENAME TO paper_ai_results;
ALTER TABLE paper_ai_label_edits_v6 RENAME TO paper_ai_label_edits;

CREATE INDEX paper_ai_results_paper_idx ON paper_ai_results (paper_id);
CREATE INDEX paper_ai_label_edits_owner_idx ON paper_ai_label_edits (result_id, user_id, edit_id DESC);
CREATE INDEX paper_ai_results_expiry_idx ON paper_ai_results (expires_at) WHERE mode = 'preview';
CREATE UNIQUE INDEX paper_ai_results_backend_input_idx ON paper_ai_results (
    paper_id, paper_version, input_source, input_sha256, config_version, provider_adapter_id,
    model, prompt_version, schema_version, topic_table_version
) WHERE mode = 'backend';

ALTER TABLE llm_provider_settings ADD COLUMN output_mode TEXT NOT NULL DEFAULT 'json_schema'
    CHECK (output_mode IN ('json_schema', 'json_prompt'));
ALTER TABLE llm_provider_settings ADD COLUMN auth_failed_at INTEGER;

CREATE TABLE llm_provider_settings_audit (
    config_version INTEGER PRIMARY KEY,
    key_version    INTEGER NOT NULL,
    operator_id    INTEGER NOT NULL,
    changed_at     INTEGER NOT NULL
) STRICT;

ALTER TABLE jobs ADD COLUMN owner_user_id INTEGER REFERENCES users (user_id) ON DELETE CASCADE;
ALTER TABLE jobs ADD COLUMN owner_session_id TEXT REFERENCES sessions (session_id) ON DELETE CASCADE;
ALTER TABLE jobs ADD COLUMN paper_id INTEGER REFERENCES papers (paper_id) ON DELETE CASCADE;
ALTER TABLE jobs ADD COLUMN paper_version INTEGER;
ALTER TABLE jobs ADD COLUMN idempotency_key TEXT;
ALTER TABLE jobs ADD COLUMN output_mode TEXT CHECK (output_mode IN ('json_schema', 'json_prompt'));
ALTER TABLE jobs ADD COLUMN lease_until INTEGER;
ALTER TABLE jobs ADD COLUMN expires_at INTEGER;
ALTER TABLE jobs ADD COLUMN config_version INTEGER REFERENCES llm_provider_settings (config_version);
ALTER TABLE jobs ADD COLUMN result_id INTEGER REFERENCES paper_ai_results (result_id) ON DELETE SET NULL;
ALTER TABLE jobs ADD COLUMN error_code TEXT;
ALTER TABLE jobs ADD COLUMN upstream_status INTEGER;
ALTER TABLE jobs ADD COLUMN rate_limit_delay INTEGER CHECK (rate_limit_delay >= 0);
ALTER TABLE jobs ADD COLUMN cache_key TEXT;
ALTER TABLE jobs ADD COLUMN waiting_on_job_id INTEGER REFERENCES jobs (job_id) ON DELETE SET NULL;
ALTER TABLE jobs ADD COLUMN ambiguous_through_job_id INTEGER;
ALTER TABLE ai_job_attempts ADD COLUMN dispatched_at INTEGER;

CREATE UNIQUE INDEX ai_jobs_user_idempotency_idx
    ON jobs (mode, owner_user_id, idempotency_key) WHERE kind = 'ai_reading' AND owner_user_id IS NOT NULL;
CREATE UNIQUE INDEX ai_jobs_session_idempotency_idx
    ON jobs (mode, owner_session_id, idempotency_key) WHERE kind = 'ai_reading' AND owner_session_id IS NOT NULL;
CREATE INDEX ai_jobs_user_paper_idx ON jobs (owner_user_id, mode, paper_id, job_id DESC) WHERE kind = 'ai_reading';
CREATE INDEX ai_jobs_session_paper_idx ON jobs (owner_session_id, mode, paper_id, job_id DESC) WHERE kind = 'ai_reading';
CREATE INDEX ai_jobs_lease_idx ON jobs (lease_until) WHERE kind = 'ai_reading' AND state = 'running';
CREATE INDEX ai_jobs_expiry_idx ON jobs (expires_at) WHERE kind = 'ai_reading' AND mode = 'preview';
CREATE INDEX ai_jobs_backend_input_idx ON jobs (cache_key, state, job_id) WHERE kind = 'ai_reading' AND mode = 'backend';
CREATE INDEX ai_jobs_leader_idx ON jobs (waiting_on_job_id) WHERE kind = 'ai_reading' AND waiting_on_job_id IS NOT NULL;

CREATE TABLE ai_job_sequence (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    last_id   INTEGER NOT NULL CHECK (last_id >= 0)
) STRICT;
INSERT INTO ai_job_sequence VALUES (1, max(0, coalesce((SELECT max(job_id) FROM jobs), 0)));

CREATE TABLE llm_daily_usage (
    utc_day   INTEGER NOT NULL,
    scope     TEXT    NOT NULL CHECK (scope IN ('instance', 'user', 'session')),
    owner_key TEXT    NOT NULL,
    calls     INTEGER NOT NULL CHECK (calls >= 0),
    PRIMARY KEY (utc_day, scope, owner_key)
) STRICT, WITHOUT ROWID;
