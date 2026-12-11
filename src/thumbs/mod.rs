//! On-demand, versioned paper thumbnails and their bounded render queue.

mod cache;
mod render;

#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::ai::pdf::ArxivPdf;
use crate::config::Config;
use crate::db::{BlockingGate, Db, unix_now};
use crate::domain::paper::is_canonical_arxiv_id;
use crate::{AppError, Result};

use self::cache::Cache;
use self::render::{Poppler, Renderer};

const LEASE_SECONDS: i64 = 50;

#[derive(Clone, Copy)]
pub enum Action {
    Build,
    Clean,
    Rebuild,
}

#[derive(Serialize)]
pub struct Report {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<i64>,
    removed: usize,
}

impl Report {
    pub fn exit_code(&self) -> u8 {
        match self.status {
            "renderer_unconfigured" => 2,
            "not_found" => 3,
            _ => 0,
        }
    }
}

fn renderer(config: &Config) -> Option<Poppler> {
    config
        .thumbs_enabled
        .then_some(config.thumbs_pdftoppm.as_deref())
        .flatten()
        .and_then(Poppler::configure)
}

pub(crate) fn availability(config: &Config) -> &'static str {
    if !config.thumbs_enabled {
        "disabled"
    } else if renderer(config).is_some() {
        "ready"
    } else {
        "renderer_unconfigured"
    }
}

pub fn manage(config: &Config, action: Action, arxiv_id: &str) -> Result<Report> {
    if arxiv_id.len() > 128 || !is_canonical_arxiv_id(arxiv_id) {
        return Err(AppError::validation("expected a versionless arXiv ID"));
    }
    let status = availability(config);
    if !matches!(action, Action::Clean) && status != "ready" {
        return Ok(Report {
            status,
            version: None,
            removed: 0,
        });
    }
    let set = crate::db::migrations::default_set()?;
    if !crate::db::migrations::check_path(&config.database_path, &set)?.is_clean() {
        return Err(AppError::migration(
            "run `arxide db migrate` before managing thumbnails",
        ));
    }
    let db = Db::open(config)?;
    let cache = Cache::new(&config.data_dir);
    db.write_tx(|connection| {
        let paper = paper_for_arxiv_id(connection, arxiv_id)?;
        if matches!(action, Action::Clean) {
            let removed = clean(connection, &cache, arxiv_id, paper.as_ref())?;
            return Ok(Report {
                status: "cleaned",
                version: paper.map(|paper| paper.version),
                removed,
            });
        }
        let Some(paper) = paper else {
            return Ok(Report {
                status: "not_found",
                version: None,
                removed: 0,
            });
        };
        let removed = if matches!(action, Action::Rebuild) {
            clean(connection, &cache, arxiv_id, Some(&paper))?
        } else {
            0
        };
        let status = enqueue(connection, &cache, &paper, unix_now())?;
        Ok(Report {
            status,
            version: Some(paper.version),
            removed,
        })
    })
}

fn clean(
    connection: &Connection,
    cache: &Cache,
    arxiv_id: &str,
    paper: Option<&Paper>,
) -> Result<usize> {
    let count = cache
        .clean(arxiv_id)
        .map_err(|error| AppError::io("clean paper thumbnails", error))?;
    if let Some(paper) = paper {
        connection.execute("DELETE FROM thumbnail_jobs WHERE paper_id = ?1", [paper.id])?;
    }
    Ok(count)
}

struct Paper {
    id: i64,
    arxiv_id: String,
    version: i64,
}

fn paper_for_arxiv_id(connection: &Connection, arxiv_id: &str) -> Result<Option<Paper>> {
    Ok(connection
        .query_row(
            "SELECT paper_id, arxiv_id, version FROM papers WHERE arxiv_id = ?1",
            [arxiv_id],
            |row| {
                Ok(Paper {
                    id: row.get(0)?,
                    arxiv_id: row.get(1)?,
                    version: row.get(2)?,
                })
            },
        )
        .optional()?)
}

pub(crate) fn request(
    connection: &Connection,
    config: &Config,
    arxiv_id: &str,
    now: i64,
) -> Result<&'static str> {
    let availability = availability(config);
    if availability != "ready" {
        return Ok(availability);
    }
    let Some(paper) = paper_for_arxiv_id(connection, arxiv_id)? else {
        return Ok("not_found");
    };
    enqueue(connection, &Cache::new(&config.data_dir), &paper, now)
}

fn enqueue(
    connection: &Connection,
    cache: &Cache,
    paper: &Paper,
    now: i64,
) -> Result<&'static str> {
    match queue_state(connection, paper.id, paper.version)?.as_deref() {
        Some("queued") => return Ok("queued"),
        Some("running") => return Ok("running"),
        Some("ready") if cache.read(&paper.arxiv_id, paper.version).is_some() => {
            return Ok("ready");
        }
        _ => {}
    }
    connection.execute(
        "INSERT INTO thumbnail_jobs (paper_id, version, state, updated_at) VALUES (?1, ?2, 'queued', ?3)
         ON CONFLICT (paper_id, version) DO UPDATE SET state = 'queued', updated_at = excluded.updated_at, error_code = NULL",
        params![paper.id, paper.version, now],
    )?;
    Ok("queued")
}

fn queue_state(connection: &Connection, paper_id: i64, version: i64) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT state FROM thumbnail_jobs WHERE paper_id = ?1 AND version = ?2",
            params![paper_id, version],
            |row| row.get(0),
        )
        .optional()?)
}

pub(crate) fn status(connection: &Connection, paper_id: i64, version: i64) -> Result<&'static str> {
    Ok(
        match queue_state(connection, paper_id, version)?.as_deref() {
            Some("queued") => "queued",
            Some("running") => "running",
            Some("ready") => "ready",
            Some("failed") => "failed",
            _ => "missing",
        },
    )
}

pub(crate) fn ready_for_page(connection: &Connection, ids: &[i64]) -> Result<HashSet<(i64, i64)>> {
    let ids =
        serde_json::to_string(ids).map_err(|_| AppError::internal("encode thumbnail page IDs"))?;
    let mut statement = connection.prepare_cached(
        "SELECT job.paper_id, job.version FROM json_each(?1) ids
         JOIN papers p ON p.paper_id = ids.value
         JOIN thumbnail_jobs job ON job.paper_id = p.paper_id AND job.version = p.version
         WHERE job.state = 'ready'",
    )?;
    Ok(statement
        .query_map([ids], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn read(
    config: &Config,
    db: &Db,
    paper_id: i64,
    version: i64,
) -> Result<Option<Vec<u8>>> {
    if !config.thumbs_enabled || paper_id <= 0 || version <= 0 {
        return Ok(None);
    }
    let arxiv_id: Option<String> = db.read_snapshot(|connection| {
        Ok(connection.query_row(
            "SELECT p.arxiv_id FROM papers p JOIN thumbnail_jobs j ON j.paper_id = p.paper_id AND j.version = p.version
             WHERE p.paper_id = ?1 AND p.version = ?2 AND j.state = 'ready'",
            params![paper_id, version], |row| row.get(0),
        ).optional()?)
    })?;
    Ok(arxiv_id.and_then(|id| Cache::new(&config.data_dir).read(&id, version)))
}

struct Job {
    paper: Paper,
    attempt: String,
}

fn claim(connection: &Connection, now: i64) -> Result<Option<Job>> {
    let recovered = connection.execute(
        "UPDATE thumbnail_jobs SET state = 'failed', attempt = NULL, lease_until = NULL, error_code = 'lease_expired', updated_at = ?1
         WHERE state = 'running' AND lease_until <= ?1",
        [now],
    )?;
    if recovered > 0 {
        tracing::warn!(recovered, "thumbnail leases recovered");
    }
    connection.execute(
        "UPDATE thumbnail_jobs SET state = 'failed', error_code = 'paper_version_changed', updated_at = ?1
         WHERE state = 'queued' AND version <> (SELECT p.version FROM papers p WHERE p.paper_id = thumbnail_jobs.paper_id)",
        [now],
    )?;
    let mut random = [0u8; 16];
    getrandom::fill(&mut random)
        .map_err(|_| AppError::internal("generate thumbnail attempt ID"))?;
    let attempt = format!("{:032x}", u128::from_be_bytes(random));
    let paper = connection.query_row(
        "UPDATE thumbnail_jobs SET state = 'running', attempt = ?1, lease_until = ?2, updated_at = ?3
         WHERE (paper_id, version) = (
            SELECT j.paper_id, j.version FROM thumbnail_jobs j JOIN papers p ON p.paper_id = j.paper_id AND p.version = j.version
            WHERE j.state = 'queued' ORDER BY j.updated_at, j.paper_id LIMIT 1
         ) RETURNING paper_id, (SELECT p.arxiv_id FROM papers p WHERE p.paper_id = thumbnail_jobs.paper_id), version",
        params![attempt, now.saturating_add(LEASE_SECONDS), now],
        |row| Ok(Paper { id: row.get(0)?, arxiv_id: row.get(1)?, version: row.get(2)? }),
    ).optional()?;
    Ok(paper.map(|paper| Job { paper, attempt }))
}

fn store_result(
    connection: &Connection,
    job: &Job,
    cache: &Cache,
    png: std::result::Result<tempfile::NamedTempFile, &'static str>,
    now: i64,
) -> Result<Option<&'static str>> {
    let current = connection.query_row(
        "SELECT p.version = j.version FROM thumbnail_jobs j JOIN papers p ON p.paper_id = j.paper_id
         WHERE j.paper_id = ?1 AND j.version = ?2 AND j.attempt = ?3 AND j.state = 'running' AND j.lease_until > ?4",
        params![job.paper.id, job.paper.version, job.attempt, now], |row| row.get::<_, bool>(0),
    ).optional()?;
    let Some(current) = current else {
        return Ok(None);
    };
    let result = if current {
        png.and_then(|staged| {
            cache
                .publish(&job.paper.arxiv_id, job.paper.version, staged)
                .map_err(|_| "thumbnail_publish_failed")
        })
    } else {
        Err("paper_version_changed")
    };
    let (state, code) = match result {
        Ok(()) => ("ready", None),
        Err(code) => ("failed", Some(code)),
    };
    connection.execute(
        "UPDATE thumbnail_jobs SET state = ?1, error_code = ?2, attempt = NULL, lease_until = NULL, updated_at = ?3
         WHERE paper_id = ?4 AND version = ?5",
        params![state, code, now, job.paper.id, job.paper.version],
    )?;
    Ok(Some(code.unwrap_or("ready")))
}

async fn execute(
    job: Job,
    bytes: Option<Vec<u8>>,
    cache: Arc<Cache>,
    db: Arc<Db>,
    gate: &BlockingGate,
    pdf: &ArxivPdf,
    renderer: &dyn Renderer,
) -> Result<()> {
    let image = match bytes {
        Some(bytes) => match pdf.validate_pages(bytes).await {
            Ok(bytes) => renderer.render(&bytes).await,
            Err(code) => Err(code),
        },
        None => Err("pdf_unavailable"),
    };
    let result = gate
        .run(move || {
            let staged = image.and_then(|image| {
                cache
                    .stage(&job.paper.arxiv_id, &image)
                    .map_err(|_| "thumbnail_invalid_or_unwritable")
            });
            db.write_tx(|connection| store_result(connection, &job, &cache, staged, unix_now()))
        })
        .await?;
    if let Some(code) = result {
        tracing::info!(code, "thumbnail render finished");
    }
    Ok(())
}

pub(crate) async fn run(
    config: Arc<Config>,
    db: Arc<Db>,
    pdf: Arc<ArxivPdf>,
    mut stop: watch::Receiver<bool>,
) {
    let Some(renderer) = renderer(&config) else {
        return;
    };
    let cache = Arc::new(Cache::new(&config.data_dir));
    let gate = BlockingGate::new(1);
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => break,
            _ = tick.tick() => {},
        }
        let queue = db.clone();
        match gate.run(move || {
            let now = unix_now();
            let queued = queue.read_snapshot(|connection| Ok(connection.query_row(
                "SELECT EXISTS (SELECT 1 FROM thumbnail_jobs WHERE state = 'queued' OR (state = 'running' AND lease_until <= ?1))",
                [now], |row| row.get::<_, bool>(0),
            )?))?;
            if queued { queue.write_tx(|connection| claim(connection, now)) } else { Ok(None) }
        }).await {
            Ok(Some(job)) => {
                let deadline = Instant::now() + Duration::from_secs(25);
                let bytes = pdf.load(&job.paper.arxiv_id, job.paper.version, deadline).await;
                if let Err(error) = execute(job, bytes, cache.clone(), db.clone(), &gate, &pdf, &renderer).await {
                    tracing::warn!(code = error.code(), "thumbnail worker failed");
                }
            }
            Ok(None) => {},
            Err(error) => tracing::warn!(code = error.code(), "thumbnail claim failed"),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Counts {
    pub queued: i64,
    pub running: i64,
    pub ready: i64,
    pub failed: i64,
}

pub(crate) fn counts(connection: &Connection) -> Result<Counts> {
    Ok(connection.query_row(
        "SELECT count(*) FILTER (WHERE j.state = 'queued'), count(*) FILTER (WHERE j.state = 'running'),
            count(*) FILTER (WHERE j.state = 'ready'), count(*) FILTER (WHERE j.state = 'failed')
         FROM thumbnail_jobs j JOIN papers p ON p.paper_id = j.paper_id AND p.version = j.version",
        [], |row| Ok(Counts { queued: row.get(0)?, running: row.get(1)?, ready: row.get(2)?, failed: row.get(3)? }),
    )?)
}
