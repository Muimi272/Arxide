//! SQLite job creation, claiming and owner-scoped read operations.

use rusqlite::{Connection, OptionalExtension, Row, params};
use sha2::{Digest, Sha256};

use crate::ai::{OutputMode, schema::Summary};
use crate::{AppError, Result};

use super::state::*;

pub(crate) struct Submission<'a> {
    pub arxiv_id: &'a str,
    pub idempotency_key: &'a str,
    pub output_mode: OutputMode,
}

impl Submission<'_> {
    fn operation_token(&self) -> String {
        format!("{:x}", Sha256::digest(self.idempotency_key.as_bytes()))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Submitted {
    Created(i64),
    Existing(i64),
    Conflict,
    MissingPaper,
}

pub(crate) fn existing_submission(
    connection: &Connection,
    mode: Mode,
    owner: &Owner,
    request: &Submission<'_>,
    now: i64,
) -> Result<Option<Submitted>> {
    let existing: Option<(i64, String, String)> = connection
        .query_row(
            "SELECT j.job_id, p.arxiv_id, j.output_mode FROM jobs j
         JOIN papers p ON p.paper_id = j.paper_id
         WHERE j.kind = 'ai_reading' AND j.mode = ?1 AND j.owner_user_id IS ?2
           AND j.owner_session_id IS ?3 AND j.idempotency_key = ?4",
            params![
                mode.as_str(),
                owner.user(),
                owner.session(),
                request.operation_token()
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((id, arxiv_id, output_mode)) = existing else {
        return Ok(None);
    };
    if status(connection, mode, owner, id, now)?.is_none() {
        return Ok(Some(Submitted::Conflict));
    }
    Ok(Some(
        if arxiv_id == request.arxiv_id && output_mode == request.output_mode.as_str() {
            Submitted::Existing(id)
        } else {
            Submitted::Conflict
        },
    ))
}

pub(crate) fn submit(
    connection: &Connection,
    mode: Mode,
    owner: &Owner,
    request: &Submission<'_>,
    now: i64,
    expires_at: Option<i64>,
) -> Result<Submitted> {
    if let Some(result) = existing_submission(connection, mode, owner, request, now)? {
        return Ok(result);
    }
    let snapshot = connection
        .query_row(
            "SELECT paper_id, version, arxiv_id, title, abstract FROM papers WHERE arxiv_id = ?1",
            [request.arxiv_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    PaperSnapshot {
                        arxiv_id: row.get(2)?,
                        title: row.get(3)?,
                        abstract_text: row.get(4)?,
                    },
                ))
            },
        )
        .optional()?;
    let Some((paper_id, version, snapshot)) = snapshot else {
        return Ok(Submitted::MissingPaper);
    };
    let payload = encode(&snapshot)?;
    let id: i64 = connection.query_row(
        "UPDATE ai_job_sequence SET last_id = max(last_id, coalesce((SELECT max(job_id) FROM jobs), 0)) + 1
         WHERE singleton = 1 RETURNING last_id",
        [], |row| row.get(0),
    )?;
    connection.execute(
        "INSERT INTO jobs (job_id, kind, mode, state, payload_json, next_attempt_at, created_at, updated_at,
                 owner_user_id, owner_session_id, paper_id, paper_version, idempotency_key, output_mode, expires_at)
         VALUES (?11, 'ai_reading', ?1, 'queued', ?2, ?3, ?3, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![mode.as_str(), payload, now, owner.user(), owner.session(), paper_id, version,
            request.operation_token(), request.output_mode.as_str(), expires_at, id],
    )?;
    Ok(Submitted::Created(id))
}

pub(crate) fn claim_preview(
    connection: &Connection,
    owner: &Owner,
    id: i64,
    expected_attempt: i64,
    now: i64,
    lease_until: i64,
) -> Result<Option<Job>> {
    let changed = connection.execute(
        "UPDATE jobs SET state = 'running', attempts = attempts + 1, updated_at = ?1,
             lease_until = min(?2, expires_at), next_attempt_at = NULL, error_code = NULL,
             upstream_status = NULL, rate_limit_delay = NULL
         WHERE job_id = ?3 AND kind = 'ai_reading' AND mode = 'preview'
           AND owner_user_id IS ?4 AND owner_session_id IS ?5 AND expires_at > ?1
           AND state IN ('queued', 'retry_wait') AND next_attempt_at <= ?1
           AND attempts < ?6 AND ?7 = attempts + 1",
        params![
            now,
            lease_until,
            id,
            owner.user(),
            owner.session(),
            MAX_ATTEMPTS,
            expected_attempt
        ],
    )?;
    start_claim(connection, Mode::Preview, id, changed, now)
}

pub(crate) fn preview_output_mode(
    connection: &Connection,
    owner: &Owner,
    id: i64,
    now: i64,
) -> Result<Option<OutputMode>> {
    connection.query_row(
        "SELECT output_mode FROM jobs WHERE job_id = ?1 AND kind = 'ai_reading' AND mode = 'preview'
         AND owner_user_id IS ?2 AND owner_session_id IS ?3 AND expires_at > ?4",
        params![id, owner.user(), owner.session(), now], |row| row.get::<_, String>(0),
    ).optional()?.map(|text| OutputMode::from_db(&text).ok_or_else(|| AppError::internal("invalid stored AI output mode"))).transpose()
}

pub(crate) fn claim_backend(
    connection: &Connection,
    now: i64,
    lease_until: i64,
) -> Result<Option<Job>> {
    let Some(id) = connection
        .query_row(
            "SELECT job_id FROM jobs WHERE kind = 'ai_reading' AND mode = 'backend'
         AND state IN ('queued', 'retry_wait') AND waiting_on_job_id IS NULL
         AND owner_user_id IS NOT NULL
         AND next_attempt_at <= ?1 AND attempts < ?2 ORDER BY next_attempt_at, job_id LIMIT 1",
            params![now, MAX_ATTEMPTS],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let active = active_config_version(connection)?;
    let bound = connection.query_row(
        "SELECT config_version FROM jobs WHERE job_id = ?1",
        [id],
        |row| row.get::<_, Option<i64>>(0),
    )?;
    if bound.is_some() && bound != active {
        connection.execute(
            "UPDATE jobs SET state = 'config_changed', next_attempt_at = NULL, updated_at = ?1,
                 error_code = 'config_changed', upstream_status = NULL, rate_limit_delay = NULL WHERE job_id = ?2",
            params![now, id],
        )?;
        return Ok(None);
    }
    let Some(config_version) = active else {
        connection.execute(
            "UPDATE jobs SET state = 'failed', next_attempt_at = NULL, updated_at = ?1,
                 error_code = 'llm_config_error', upstream_status = NULL, rate_limit_delay = NULL WHERE job_id = ?2",
            params![now, id],
        )?;
        return Ok(None);
    };
    let changed = connection.execute(
        "UPDATE jobs SET state = 'running', attempts = attempts + 1, updated_at = ?1, lease_until = ?2,
             config_version = ?3, next_attempt_at = NULL, error_code = NULL, upstream_status = NULL,
             rate_limit_delay = NULL
         WHERE job_id = ?4 AND state IN ('queued', 'retry_wait') AND next_attempt_at <= ?1",
        params![now, lease_until, config_version, id],
    )?;
    start_claim(connection, Mode::Backend, id, changed, now)
}

pub(crate) fn active_config_version(connection: &Connection) -> Result<Option<i64>> {
    Ok(connection.query_row(
        "SELECT config_version FROM llm_provider_settings WHERE is_active = 1 ORDER BY config_version DESC LIMIT 1",
        [], |row| row.get(0),
    ).optional()?)
}

fn start_claim(
    connection: &Connection,
    mode: Mode,
    id: i64,
    changed: usize,
    now: i64,
) -> Result<Option<Job>> {
    if changed == 0 {
        return Ok(None);
    }
    let (user, session, paper_id, version, payload, attempt, config_version, expires_at) =
        connection.query_row(
            "SELECT owner_user_id, owner_session_id, paper_id, paper_version, payload_json,
                    attempts, config_version, expires_at FROM jobs WHERE job_id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get::<_, String>(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                ))
            },
        )?;
    let owner = match (user, session) {
        (Some(user), None) => Owner::User(user),
        (None, Some(session)) if mode == Mode::Preview => Owner::Session(session),
        _ => return Err(AppError::internal("stored AI job has an invalid owner")),
    };
    let paper = serde_json::from_str(&payload)
        .map_err(|_| AppError::internal("invalid stored paper snapshot"))?;
    connection.execute(
        "INSERT INTO ai_job_attempts (job_id, attempt_no, started_at) VALUES (?1, ?2, ?3)",
        params![id, attempt, now],
    )?;
    Ok(Some(Job {
        id,
        mode,
        owner,
        paper_id,
        paper_version: version,
        paper,
        attempt,
        config_version,
        expires_at,
    }))
}

const JOB_SELECT: &str = "SELECT job_id, state, paper_version, attempts, next_attempt_at, error_code, upstream_status, result_id, output_mode, rate_limit_delay
    FROM jobs WHERE kind = 'ai_reading' AND mode = ?1 AND owner_user_id IS ?2 AND owner_session_id IS ?3
    AND (expires_at IS NULL OR expires_at > ?4)";

pub(crate) fn status(
    connection: &Connection,
    mode: Mode,
    owner: &Owner,
    id: i64,
    now: i64,
) -> Result<Option<JobView>> {
    let query = format!("{JOB_SELECT} AND job_id = ?5");
    let row = connection
        .prepare_cached(&query)?
        .query_row(
            params![mode.as_str(), owner.user(), owner.session(), now, id],
            StoredJob::read,
        )
        .optional()?;
    row.map(|row| row.view(connection, mode, owner, now))
        .transpose()
}

pub(crate) fn list(
    connection: &Connection,
    mode: Mode,
    owner: &Owner,
    arxiv_id: &str,
    now: i64,
) -> Result<Vec<JobView>> {
    let query = format!(
        "{JOB_SELECT} AND paper_id = (SELECT paper_id FROM papers WHERE arxiv_id = ?5)
                        ORDER BY job_id DESC LIMIT 30"
    );
    let mut statement = connection.prepare_cached(&query)?;
    let rows = statement.query_map(
        params![mode.as_str(), owner.user(), owner.session(), now, arxiv_id],
        StoredJob::read,
    )?;
    rows.map(|row| row?.view(connection, mode, owner, now))
        .collect()
}

struct StoredJob {
    id: i64,
    state: String,
    version: i64,
    attempts: i64,
    next_at: Option<i64>,
    error: Option<String>,
    upstream: Option<u16>,
    result_id: Option<i64>,
    output_mode: String,
    rate_limit_delay: Option<i64>,
}

impl StoredJob {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            state: row.get(1)?,
            version: row.get(2)?,
            attempts: row.get(3)?,
            next_at: row.get(4)?,
            error: row.get(5)?,
            upstream: row.get(6)?,
            result_id: row.get(7)?,
            output_mode: row.get(8)?,
            rate_limit_delay: row.get(9)?,
        })
    }

    fn view(self, connection: &Connection, mode: Mode, owner: &Owner, now: i64) -> Result<JobView> {
        let state = State::from_db(&self.state)
            .ok_or_else(|| AppError::internal("invalid stored AI job state"))?;
        let remaining = self
            .next_at
            .map(|next| next.saturating_sub(now).max(0) as u64);
        let retry_after = if let Some(rate_limit_delay) = self.rate_limit_delay {
            Some(remaining.unwrap_or(rate_limit_delay as u64))
        } else {
            remaining.filter(|&delay| delay > 0)
        };
        let next_attempt = (mode == Mode::Preview
            && matches!(state, State::Queued | State::RetryWait)
            && self.next_at.is_some()
            && self.attempts < MAX_ATTEMPTS)
            .then_some(self.attempts + 1);
        let error = self
            .error
            .as_deref()
            .and_then(Code::from_db)
            .map(|code| PublicError {
                code,
                message: code.message(),
                retryable: state == State::RetryWait,
                upstream_status: self.upstream,
            });
        let result = self
            .result_id
            .map(|id| result_view(connection, mode, owner, id, now))
            .transpose()?
            .flatten();
        let output_mode = OutputMode::from_db(&self.output_mode)
            .ok_or_else(|| AppError::internal("invalid stored AI output mode"))?;
        Ok(JobView {
            job_id: self.id,
            status: state,
            paper_version: self.version,
            output_mode,
            next_attempt,
            retry_after,
            error,
            result,
        })
    }
}

fn result_view(
    connection: &Connection,
    mode: Mode,
    owner: &Owner,
    id: i64,
    now: i64,
) -> Result<Option<ResultView>> {
    let row = connection.query_row(
        "SELECT input_source, paper_version, model, generated_at, prompt_version, schema_version,
                topic_table_version, provider_adapter_id, result_json,
                (SELECT e.labels_json FROM paper_ai_label_edits e WHERE e.result_id = r.result_id
                 AND e.user_id = ?3 ORDER BY e.edit_id DESC LIMIT 1)
         FROM paper_ai_results r WHERE r.result_id = ?1 AND r.mode = ?2
           AND (r.mode = 'backend' OR (r.owner_user_id IS ?3 AND r.owner_session_id IS ?4 AND r.expires_at > ?5))",
        params![id, mode.as_str(), owner.user(), owner.session(), now], |row| Ok((
            row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?,
            row.get(7)?, row.get::<_, String>(8)?, row.get::<_, Option<String>>(9)?,
        )),
    ).optional()?;
    row.map(
        |(
            input_source,
            paper_version,
            model,
            generated_at,
            prompt_version,
            schema_version,
            topic_table_version,
            provider_adapter_id,
            summary,
            edited_labels,
        )| {
            let summary = serde_json::from_str::<Summary>(&summary)
                .map_err(|_| AppError::internal("invalid stored AI result"))?;
            let edited_labels = edited_labels
                .map(|labels| serde_json::from_str(&labels))
                .transpose()
                .map_err(|_| AppError::internal("invalid stored AI labels"))?;
            Ok(ResultView {
                input_source,
                paper_version,
                model,
                generated_at,
                prompt_version,
                schema_version,
                topic_table_version,
                provider_adapter_id,
                summary,
                edited_labels,
            })
        },
    )
    .transpose()
}

pub(crate) fn edit_labels(
    connection: &Connection,
    mode: Mode,
    user_id: i64,
    id: i64,
    labels: &[String],
    now: i64,
) -> Result<bool> {
    let encoded = encode(&labels)?;
    let changed = connection.execute(
        "INSERT INTO paper_ai_label_edits (result_id, user_id, labels_json, edited_at)
         SELECT r.result_id, ?1, ?2, ?3 FROM jobs j JOIN paper_ai_results r ON r.result_id = j.result_id
         WHERE j.job_id = ?4 AND j.kind = 'ai_reading' AND j.owner_user_id = ?1 AND j.mode = ?5
           AND j.state = 'succeeded' AND r.mode = j.mode
           AND (j.mode = 'backend' OR (j.expires_at > ?3 AND r.expires_at > ?3 AND r.owner_user_id = ?1))
           AND (SELECT e.labels_json FROM paper_ai_label_edits e WHERE e.result_id = r.result_id
                AND e.user_id = ?1 ORDER BY e.edit_id DESC LIMIT 1) IS NOT ?2",
        params![user_id, encoded, now, id, mode.as_str()],
    )?;
    if changed != 0 {
        return Ok(true);
    }
    Ok(status(connection, mode, &Owner::User(user_id), id, now)?
        .is_some_and(|view| view.result.is_some()))
}

pub(super) fn encode<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|_| AppError::internal("could not encode an AI record"))
}
