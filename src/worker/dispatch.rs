//! Dispatch reservations and atomic completion of a leased attempt.

use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::ai::schema::{ADAPTER_ID, PROMPT_VERSION, SCHEMA_VERSION, Summary, TOPIC_TABLE_VERSION};

use super::queue::{self, active_config_version, encode};
use super::state::*;

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub instance_daily: u64,
    pub owner_daily: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reservation {
    Dispatch,
    Settled,
    Stale,
}

pub(crate) fn reserve(
    connection: &Connection,
    job: &Job,
    input: &InputIdentity,
    limits: Limits,
    now: i64,
) -> Result<Reservation> {
    if leased_dispatch(connection, job, now)? != Some(None) {
        return Ok(Reservation::Stale);
    }
    if job.mode == Mode::Backend {
        if active_config_version(connection)? != job.config_version {
            settle(
                connection,
                job,
                Outcome::failed(State::ConfigChanged, Code::ConfigChanged, None),
                now,
            )?;
            return Ok(Reservation::Settled);
        }
        if let Some(id) = cached_result(connection, job, input)? {
            settle(connection, job, Outcome::success(id), now)?;
            return Ok(Reservation::Settled);
        }
        let key = cache_key(job, input)?;
        connection.execute(
            "UPDATE jobs SET cache_key = ?1 WHERE job_id = ?2",
            params![key, job.id],
        )?;
        let unknown: Option<(Option<String>, Option<u16>)> = connection.query_row(
            "SELECT error_code, upstream_status FROM jobs WHERE kind = 'ai_reading' AND mode = 'backend'
              AND cache_key = ?1 AND job_id <> ?2 AND ambiguous_through_job_id >= ?2
              ORDER BY job_id DESC LIMIT 1",
            params![key, job.id], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        if let Some((error, upstream)) = unknown {
            let error = error
                .as_deref()
                .and_then(Code::from_db)
                .unwrap_or(Code::ResultUnknown);
            settle(
                connection,
                job,
                Outcome::failed(State::ResultUnknown, error, upstream),
                now,
            )?;
            return Ok(Reservation::Settled);
        }
        let leader = connection.query_row(
            "SELECT j.job_id FROM jobs j JOIN ai_job_attempts a ON a.job_id = j.job_id AND a.attempt_no = j.attempts
             WHERE j.kind = 'ai_reading' AND j.mode = 'backend' AND j.state = 'running' AND j.job_id <> ?2
               AND j.cache_key = ?1 AND a.dispatched_at IS NOT NULL ORDER BY j.job_id LIMIT 1",
            params![key, job.id], |row| row.get::<_, i64>(0),
        ).optional()?;
        if let Some(id) = leader {
            connection.execute(
                "UPDATE jobs SET state = 'queued', lease_until = NULL, next_attempt_at = NULL,
                  waiting_on_job_id = ?1, updated_at = ?2 WHERE job_id = ?3",
                params![id, now, job.id],
            )?;
            finish_attempt(
                connection,
                job.id,
                job.attempt,
                "coalesced",
                None,
                None,
                now,
            )?;
            return Ok(Reservation::Settled);
        }
    }

    let day = now.div_euclid(86_400);
    let (scope, owner) = job.owner.usage_key();
    if usage(connection, day, "instance", "")? >= limits.instance_daily
        || usage(connection, day, scope, &owner)? >= limits.owner_daily
    {
        settle(
            connection,
            job,
            Outcome::failed(State::Failed, Code::QuotaExceeded, None),
            now,
        )?;
        return Ok(Reservation::Settled);
    }

    // The caller commits this write before handing a request to the transport.
    let dispatched = connection.execute(
        "UPDATE ai_job_attempts SET dispatched_at = ?1 WHERE job_id = ?2 AND attempt_no = ?3
         AND dispatched_at IS NULL AND EXISTS (
             SELECT 1 FROM jobs WHERE job_id = ?2 AND state = 'running' AND attempts = ?3 AND lease_until > ?1
         )",
        params![now, job.id, job.attempt],
    )?;
    if dispatched == 0 {
        return Ok(Reservation::Stale);
    }
    for (scope, owner) in [("instance", ""), (scope, owner.as_str())] {
        connection.execute(
            "INSERT INTO llm_daily_usage (utc_day, scope, owner_key, calls) VALUES (?1, ?2, ?3, 1)
             ON CONFLICT (utc_day, scope, owner_key) DO UPDATE SET calls = calls + 1",
            params![day, scope, owner],
        )?;
    }
    Ok(Reservation::Dispatch)
}

fn leased_dispatch(connection: &Connection, job: &Job, now: i64) -> Result<Option<Option<i64>>> {
    Ok(connection
        .query_row(
            "SELECT a.dispatched_at FROM jobs j JOIN ai_job_attempts a
           ON a.job_id = j.job_id AND a.attempt_no = j.attempts
         WHERE j.job_id = ?1 AND j.kind = 'ai_reading' AND j.mode = ?2 AND j.state = 'running'
           AND j.attempts = ?3 AND j.lease_until > ?4",
            params![job.id, job.mode.as_str(), job.attempt, now],
            |row| row.get(0),
        )
        .optional()?)
}

fn usage(connection: &Connection, day: i64, scope: &str, owner: &str) -> Result<u64> {
    let count = connection.query_row(
        "SELECT calls FROM llm_daily_usage WHERE utc_day = ?1 AND scope = ?2 AND owner_key = ?3",
        params![day, scope, owner], |row| row.get::<_, i64>(0),
    ).optional()?.unwrap_or_default();
    Ok(count as u64)
}

#[derive(serde::Serialize)]
pub(crate) struct QueueMetrics {
    pub queued: u64,
    pub running: u64,
    pub retry_wait: u64,
    pub utc_day_calls: u64,
}

#[derive(serde::Serialize)]
pub(crate) struct AttemptMetrics {
    pub completed: i64,
    pub retries: i64,
    pub provider_errors: i64,
    pub invalid_credentials: i64,
    pub unknown: i64,
}

pub(crate) fn attempt_metrics(
    connection: &Connection,
    mode: Mode,
    since: i64,
) -> Result<AttemptMetrics> {
    Ok(connection.query_row(
        "SELECT count(*), count(*) FILTER (WHERE a.outcome = 'retry_wait'),
            count(*) FILTER (WHERE a.error_code IN ('provider_error', 'provider_timeout', 'provider_unavailable', 'rate_limited')),
            count(*) FILTER (WHERE a.error_code = 'invalid_api_key'), count(*) FILTER (WHERE a.outcome = 'result_unknown')
         FROM ai_job_attempts a JOIN jobs j ON j.job_id = a.job_id WHERE a.finished_at >= ?1
            AND j.mode = ?2 AND j.kind = 'ai_reading'",
        params![since, mode.as_str()], |row| Ok(AttemptMetrics { completed: row.get(0)?, retries: row.get(1)?,
            provider_errors: row.get(2)?, invalid_credentials: row.get(3)?, unknown: row.get(4)? }),
    )?)
}

pub(crate) fn metrics(connection: &Connection, mode: Mode, now: i64) -> Result<QueueMetrics> {
    let (queued, running, retry_wait): (i64, i64, i64) = connection.query_row(
        "SELECT count(*) FILTER (WHERE state = 'queued'), count(*) FILTER (WHERE state = 'running'),
                count(*) FILTER (WHERE state = 'retry_wait')
         FROM jobs WHERE kind = 'ai_reading' AND mode = ?1 AND state IN ('queued', 'running', 'retry_wait')
            AND (expires_at IS NULL OR expires_at > ?2)",
        params![mode.as_str(), now],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    Ok(QueueMetrics {
        queued: queued as u64,
        running: running as u64,
        retry_wait: retry_wait as u64,
        utc_day_calls: usage(connection, now.div_euclid(86_400), "instance", "")?,
    })
}

fn cache_key(job: &Job, input: &InputIdentity) -> Result<String> {
    let parameters = encode(&(
        job.paper_id,
        job.paper_version,
        input.source.as_str(),
        &input.sha256,
        job.config_version,
        ADAPTER_ID,
        &input.model,
        PROMPT_VERSION,
        SCHEMA_VERSION,
        TOPIC_TABLE_VERSION,
    ))?;
    Ok(format!("{:x}", Sha256::digest(parameters)))
}

fn cached_result(connection: &Connection, job: &Job, input: &InputIdentity) -> Result<Option<i64>> {
    Ok(connection.query_row(
        "SELECT result_id FROM paper_ai_results WHERE mode = 'backend' AND paper_id = ?1 AND paper_version = ?2
          AND input_source = ?3 AND input_sha256 = ?4 AND config_version = ?5 AND provider_adapter_id = ?6
          AND model = ?7 AND prompt_version = ?8 AND schema_version = ?9 AND topic_table_version = ?10
          AND status = 'succeeded'",
        params![job.paper_id, job.paper_version, input.source.as_str(), input.sha256, job.config_version,
            ADAPTER_ID, input.model, PROMPT_VERSION, SCHEMA_VERSION, TOPIC_TABLE_VERSION],
        |row| row.get(0),
    ).optional()?)
}

pub(crate) fn complete(
    connection: &Connection,
    job: &Job,
    input: &InputIdentity,
    summary: &Summary,
    now: i64,
) -> Result<bool> {
    if leased_dispatch(connection, job, now)?.flatten().is_none() {
        return Ok(false);
    }
    let (user, session) = if job.mode == Mode::Preview {
        (job.owner.user(), job.owner.session())
    } else {
        (None, None)
    };
    let id = connection.query_row(
        "INSERT INTO paper_ai_results (paper_id, paper_version, mode, input_source, input_sha256, provider_adapter_id,
             model, prompt_version, schema_version, topic_table_version, generated_at, result_json, status,
             config_version, owner_user_id, owner_session_id, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'succeeded', ?13, ?14, ?15, ?16)
         RETURNING result_id",
        params![job.paper_id, job.paper_version, job.mode.as_str(), input.source.as_str(), input.sha256,
            ADAPTER_ID, input.model, PROMPT_VERSION, SCHEMA_VERSION, TOPIC_TABLE_VERSION, now, encode(summary)?,
            job.config_version, user, session, job.expires_at], |row| row.get(0),
    )?;
    settle(connection, job, Outcome::success(id), now)?;
    Ok(true)
}

pub(crate) fn fail(connection: &Connection, job: &Job, failure: Failure, now: i64) -> Result<bool> {
    let Some(dispatch) = leased_dispatch(connection, job, now)? else {
        return Ok(false);
    };
    if let Some(dispatched_at) = dispatch
        && failure.code == Code::ProviderUnavailable
        && matches!(failure.effect, Effect::Retry { .. })
    {
        let (scope, owner) = job.owner.usage_key();
        for (scope, owner) in [("instance", ""), (scope, owner.as_str())] {
            connection.execute(
                "UPDATE llm_daily_usage SET calls = calls - 1 WHERE utc_day = ?1
                    AND scope = ?2 AND owner_key = ?3 AND calls > 0",
                params![dispatched_at.div_euclid(86_400), scope, owner],
            )?;
        }
    }
    let failure = if job.mode == Mode::Backend
        && matches!(failure.effect, Effect::Retry { .. })
        && active_config_version(connection)? != job.config_version
    {
        Failure {
            effect: Effect::ConfigChanged,
            ..Failure::permanent(Code::ConfigChanged)
        }
    } else {
        failure
    };
    if failure.code == Code::InvalidApiKey
        && dispatch.is_some()
        && matches!(failure.effect, Effect::Authentication)
        && let Some(version) = job.config_version
    {
        connection.execute(
            "UPDATE llm_provider_settings SET auth_failed_at = ?1 WHERE config_version = ?2",
            params![now, version],
        )?;
    }
    let (state, next) = failure.transition(job.attempt, now);
    if state == State::ResultUnknown {
        record_ambiguity(connection, job.id)?;
    }
    let outcome = Outcome {
        next,
        rate_limit_delay: failure.rate_limit_delay(job.attempt),
        ..Outcome::failed(state, failure.code, failure.upstream_status)
    };
    settle(connection, job, outcome, now)?;
    Ok(true)
}

#[derive(Clone, Copy)]
struct Outcome {
    state: State,
    next: Option<i64>,
    code: Option<Code>,
    upstream: Option<u16>,
    result: Option<i64>,
    rate_limit_delay: Option<i64>,
}

impl Outcome {
    fn failed(state: State, code: Code, upstream: Option<u16>) -> Self {
        Self {
            state,
            code: Some(code),
            next: None,
            upstream,
            result: None,
            rate_limit_delay: None,
        }
    }

    fn success(result: i64) -> Self {
        Self {
            state: State::Succeeded,
            code: None,
            next: None,
            upstream: None,
            result: Some(result),
            rate_limit_delay: None,
        }
    }
}

fn settle(connection: &Connection, job: &Job, outcome: Outcome, now: i64) -> Result<()> {
    update_job(connection, job.id, outcome, now)?;
    let delay = outcome
        .rate_limit_delay
        .or_else(|| outcome.next.map(|next| next.saturating_sub(now)));
    finish_attempt(
        connection,
        job.id,
        job.attempt,
        outcome.state.as_str(),
        outcome.code,
        delay,
        now,
    )?;
    update_followers(connection, job.id, outcome, now)
}

fn update_job(connection: &Connection, id: i64, outcome: Outcome, now: i64) -> Result<()> {
    connection.execute(
        "UPDATE jobs SET state = ?1, next_attempt_at = ?2, error_code = ?3, upstream_status = ?4,
          result_id = ?5, lease_until = NULL, waiting_on_job_id = NULL, updated_at = ?6, rate_limit_delay = ?7 WHERE job_id = ?8",
        params![outcome.state.as_str(), outcome.next, outcome.code.map(Code::as_str), outcome.upstream, outcome.result,
            now, outcome.rate_limit_delay, id],
    )?;
    Ok(())
}

fn update_followers(connection: &Connection, id: i64, outcome: Outcome, now: i64) -> Result<()> {
    connection.execute(
        "UPDATE jobs SET state = CASE WHEN ?1 = 'retry_wait' AND attempts >= ?2 THEN 'failed' ELSE ?1 END,
            next_attempt_at = CASE WHEN ?1 = 'retry_wait' AND attempts >= ?2 THEN NULL ELSE ?3 END,
            error_code = ?4, upstream_status = ?5, result_id = ?6, waiting_on_job_id = NULL, updated_at = ?7,
            rate_limit_delay = ?8
         WHERE kind = 'ai_reading' AND mode = 'backend' AND state = 'queued' AND waiting_on_job_id = ?9",
        params![outcome.state.as_str(), MAX_ATTEMPTS, outcome.next, outcome.code.map(Code::as_str), outcome.upstream,
            outcome.result, now, outcome.rate_limit_delay, id],
    )?;
    Ok(())
}

fn finish_attempt(
    connection: &Connection,
    job: i64,
    attempt: i64,
    outcome: &str,
    code: Option<Code>,
    retry_after: Option<i64>,
    now: i64,
) -> Result<()> {
    connection.execute(
        "UPDATE ai_job_attempts SET finished_at = ?1, outcome = ?2, error_code = ?3, retry_after = ?4
         WHERE job_id = ?5 AND attempt_no = ?6 AND finished_at IS NULL",
        params![now, outcome, code.map(Code::as_str), retry_after, job, attempt],
    )?;
    Ok(())
}

fn record_ambiguity(connection: &Connection, id: i64) -> Result<()> {
    connection.execute(
        "UPDATE jobs SET ambiguous_through_job_id = (SELECT max(job_id) FROM jobs)
         WHERE job_id = ?1 AND cache_key IS NOT NULL",
        [id],
    )?;
    Ok(())
}

pub(crate) fn cancel(
    connection: &Connection,
    mode: Mode,
    owner: &Owner,
    id: i64,
    now: i64,
) -> Result<bool> {
    let Some(view) = queue::status(connection, mode, owner, id, now)? else {
        return Ok(false);
    };
    if !view.status.active() {
        return Ok(true);
    }
    let (attempt, dispatched) = connection.query_row(
        "SELECT j.attempts, a.dispatched_at IS NOT NULL AND a.finished_at IS NULL FROM jobs j
         LEFT JOIN ai_job_attempts a ON a.job_id = j.job_id AND a.attempt_no = j.attempts WHERE j.job_id = ?1",
        [id], |row| Ok((row.get(0)?, row.get::<_, bool>(1)?)),
    )?;
    let cancelled = Outcome {
        state: State::Cancelled,
        next: None,
        code: None,
        upstream: None,
        result: None,
        rate_limit_delay: None,
    };
    update_job(connection, id, cancelled, now)?;
    finish_attempt(connection, id, attempt, "cancelled", None, None, now)?;
    let followers = if dispatched {
        record_ambiguity(connection, id)?;
        Outcome::failed(State::ResultUnknown, Code::ResultUnknown, None)
    } else {
        Outcome {
            state: State::RetryWait,
            next: Some(now),
            ..cancelled
        }
    };
    update_followers(connection, id, followers, now)?;
    Ok(true)
}

pub(crate) fn maintenance(
    connection: &Connection,
    mode: Mode,
    now: i64,
    startup: bool,
) -> Result<()> {
    if startup {
        connection.execute(
            "UPDATE ai_job_attempts SET finished_at = ?1, outcome = 'cancelled'
             WHERE finished_at IS NULL AND job_id IN (
                 SELECT job_id FROM jobs WHERE kind = 'ai_reading' AND mode <> ?2
                   AND state IN ('queued', 'running', 'retry_wait'))",
            params![now, mode.as_str()],
        )?;
        // Persist any ambiguity before clearing the dispatching tasks during a mode change.
        connection.execute(
            "UPDATE jobs SET ambiguous_through_job_id = (SELECT max(job_id) FROM jobs)
             WHERE kind = 'ai_reading' AND mode <> ?1 AND state = 'running' AND cache_key IS NOT NULL
               AND EXISTS (SELECT 1 FROM ai_job_attempts a WHERE a.job_id = jobs.job_id
                   AND a.attempt_no = jobs.attempts AND a.dispatched_at IS NOT NULL)",
            [mode.as_str()],
        )?;
        connection.execute(
            "UPDATE jobs SET state = 'cancelled', next_attempt_at = NULL, lease_until = NULL,
               waiting_on_job_id = NULL, error_code = NULL, upstream_status = NULL, rate_limit_delay = NULL, updated_at = ?1
             WHERE kind = 'ai_reading' AND mode <> ?2 AND state IN ('queued', 'running', 'retry_wait')",
            params![now, mode.as_str()],
        )?;
    }
    let mut query = connection.prepare_cached(
        "SELECT j.job_id, j.attempts, a.dispatched_at IS NOT NULL FROM jobs j
         JOIN ai_job_attempts a ON a.job_id = j.job_id AND a.attempt_no = j.attempts
         WHERE j.kind = 'ai_reading' AND j.mode = ?1 AND j.state = 'running' AND j.lease_until <= ?2",
    )?;
    let expired = query
        .query_map(params![mode.as_str(), now], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, attempt, dispatched) in expired {
        let outcome = if dispatched {
            record_ambiguity(connection, id)?;
            Outcome::failed(State::ResultUnknown, Code::ResultUnknown, None)
        } else {
            let (state, next) = Failure {
                effect: Effect::Retry { delay: None },
                ..Failure::permanent(Code::LeaseExpired)
            }
            .transition(attempt, now);
            Outcome {
                next,
                ..Outcome::failed(state, Code::LeaseExpired, None)
            }
        };
        update_job(connection, id, outcome, now)?;
        finish_attempt(
            connection,
            id,
            attempt,
            outcome.state.as_str(),
            outcome.code,
            outcome.next.map(|next| next.saturating_sub(now)),
            now,
        )?;
        update_followers(connection, id, outcome, now)?;
    }
    connection.execute(
        "DELETE FROM jobs WHERE kind = 'ai_reading' AND mode = 'preview' AND expires_at <= ?1",
        [now],
    )?;
    connection.execute(
        "DELETE FROM paper_ai_results WHERE mode = 'preview' AND expires_at <= ?1",
        [now],
    )?;
    connection.execute(
        "DELETE FROM llm_daily_usage WHERE utc_day < ?1",
        [now.div_euclid(86_400)],
    )?;
    // A SQLite cascade can remove a backend leader when deleting its owner.
    // Its queued followers have no result to use. End them conservatively.
    connection.execute(
        "UPDATE jobs SET state = 'result_unknown', error_code = 'result_unknown', updated_at = ?1
         WHERE kind = 'ai_reading' AND mode = 'backend' AND state = 'queued' AND attempts > 0
            AND waiting_on_job_id IS NULL AND next_attempt_at IS NULL",
        [now],
    )?;
    Ok(())
}
