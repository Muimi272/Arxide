-- Arxide phase 1 relational schema.
--
-- Forward-only migration: never edit a released file. All timestamps are
-- INTEGER UTC unix seconds and every foreign key is declared and enforced.

CREATE TABLE instance_settings (
    singleton         INTEGER PRIMARY KEY CHECK (singleton = 1),
    instance_id       TEXT    NOT NULL UNIQUE,
    schema_version    INTEGER NOT NULL,
    corpus_generation INTEGER NOT NULL,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL
) STRICT;

INSERT INTO instance_settings (singleton, instance_id, schema_version, corpus_generation, created_at, updated_at)
VALUES (1, lower(hex(randomblob(16))), 0, 0, unixepoch(), unixepoch());

CREATE TABLE schema_migrations (
    version    INTEGER PRIMARY KEY,
    name       TEXT    NOT NULL,
    checksum   TEXT    NOT NULL,
    applied_at INTEGER NOT NULL
) STRICT;

CREATE TABLE papers (
    paper_id     INTEGER PRIMARY KEY,
    arxiv_id     TEXT    NOT NULL UNIQUE,
    version      INTEGER NOT NULL,
    title        TEXT    NOT NULL,
    abstract     TEXT    NOT NULL,
    submitted_at INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL,
    abs_url      TEXT    NOT NULL,
    pdf_url      TEXT    NOT NULL
) STRICT;

CREATE TABLE authors (
    author_id    INTEGER PRIMARY KEY,
    display_name TEXT    NOT NULL,
    search_name  TEXT    NOT NULL
) STRICT;

CREATE TABLE paper_authors (
    paper_id  INTEGER NOT NULL REFERENCES papers (paper_id) ON DELETE CASCADE,
    position  INTEGER NOT NULL,
    author_id INTEGER NOT NULL REFERENCES authors (author_id) ON DELETE RESTRICT,
    PRIMARY KEY (paper_id, position)
) STRICT;

CREATE TABLE categories (
    category_id INTEGER PRIMARY KEY,
    code        TEXT    NOT NULL UNIQUE,
    name        TEXT    NOT NULL
) STRICT;

CREATE TABLE paper_categories (
    paper_id    INTEGER NOT NULL REFERENCES papers (paper_id) ON DELETE CASCADE,
    category_id INTEGER NOT NULL REFERENCES categories (category_id) ON DELETE RESTRICT,
    is_primary  INTEGER NOT NULL CHECK (is_primary IN (0, 1)),
    PRIMARY KEY (paper_id, category_id)
) STRICT;

CREATE TABLE users (
    user_id        INTEGER PRIMARY KEY,
    issuer         TEXT    NOT NULL,
    subject        TEXT    NOT NULL,
    username       TEXT    NOT NULL,
    email          TEXT,
    created_at     INTEGER NOT NULL,
    last_active_at INTEGER,
    UNIQUE (issuer, subject)
) STRICT;

CREATE TABLE sessions (
    session_id   TEXT    NOT NULL PRIMARY KEY,
    user_id      INTEGER REFERENCES users (user_id) ON DELETE CASCADE,
    is_anonymous INTEGER NOT NULL DEFAULT 0 CHECK (is_anonymous IN (0, 1)),
    created_at   INTEGER NOT NULL,
    expires_at   INTEGER NOT NULL,
    revoked_at   INTEGER,
    last_seen_at INTEGER
) STRICT;

CREATE TABLE tags (
    tag_id     INTEGER PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users (user_id) ON DELETE CASCADE,
    name       TEXT    NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE (user_id, name)
) STRICT;

CREATE TABLE tagged_papers (
    tag_id   INTEGER NOT NULL REFERENCES tags (tag_id) ON DELETE CASCADE,
    paper_id INTEGER NOT NULL REFERENCES papers (paper_id) ON DELETE CASCADE,
    added_at INTEGER NOT NULL,
    PRIMARY KEY (tag_id, paper_id)
) STRICT;

CREATE TABLE ingest_state (
    source                 TEXT    NOT NULL PRIMARY KEY,
    state                  TEXT    NOT NULL,
    completed_window_start INTEGER,
    completed_window_end   INTEGER,
    pending_window_start   INTEGER,
    pending_window_end     INTEGER,
    last_success_at        INTEGER,
    updated_at             INTEGER NOT NULL
) STRICT;

CREATE TABLE paper_ai_results (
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
    UNIQUE (paper_id, prompt_version, schema_version)
) STRICT;

CREATE TABLE paper_ai_label_edits (
    edit_id     INTEGER PRIMARY KEY,
    result_id   INTEGER NOT NULL REFERENCES paper_ai_results (result_id) ON DELETE CASCADE,
    user_id     INTEGER NOT NULL REFERENCES users (user_id) ON DELETE CASCADE,
    labels_json TEXT    NOT NULL,
    edited_at   INTEGER NOT NULL
) STRICT;

CREATE TABLE llm_provider_settings (
    config_version      INTEGER PRIMARY KEY,
    base_url_ciphertext BLOB    NOT NULL,
    api_key_ciphertext  BLOB    NOT NULL,
    key_version         INTEGER NOT NULL,
    model               TEXT    NOT NULL,
    created_at          INTEGER NOT NULL,
    updated_at          INTEGER NOT NULL,
    created_by          TEXT,
    is_active           INTEGER NOT NULL DEFAULT 0 CHECK (is_active IN (0, 1))
) STRICT;

CREATE TABLE jobs (
    job_id          INTEGER PRIMARY KEY,
    kind            TEXT    NOT NULL,
    mode            TEXT    NOT NULL,
    state           TEXT    NOT NULL,
    payload_json    TEXT    NOT NULL,
    attempts        INTEGER NOT NULL DEFAULT 0,
    next_attempt_at INTEGER,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
) STRICT;

CREATE TABLE ai_job_attempts (
    attempt_id  INTEGER PRIMARY KEY,
    job_id      INTEGER NOT NULL REFERENCES jobs (job_id) ON DELETE CASCADE,
    attempt_no  INTEGER NOT NULL,
    started_at  INTEGER NOT NULL,
    finished_at INTEGER,
    outcome     TEXT,
    error_code  TEXT,
    retry_after INTEGER,
    UNIQUE (job_id, attempt_no)
) STRICT;

CREATE TABLE derived_artifacts (
    artifact_id INTEGER PRIMARY KEY,
    kind        TEXT    NOT NULL,
    generation  INTEGER NOT NULL,
    path        TEXT    NOT NULL,
    checksum    TEXT    NOT NULL,
    created_at  INTEGER NOT NULL,
    UNIQUE (kind, generation)
) STRICT;

CREATE INDEX papers_updated_idx ON papers (updated_at DESC, paper_id DESC);
CREATE INDEX paper_authors_author_idx ON paper_authors (author_id, paper_id);
CREATE INDEX paper_categories_category_idx ON paper_categories (category_id, paper_id);
CREATE INDEX tagged_papers_paper_idx ON tagged_papers (paper_id, tag_id);
CREATE INDEX sessions_user_idx ON sessions (user_id);
CREATE INDEX sessions_expires_idx ON sessions (expires_at);
CREATE INDEX jobs_mode_next_attempt_idx ON jobs (mode, next_attempt_at);
CREATE INDEX paper_ai_results_paper_idx ON paper_ai_results (paper_id);
