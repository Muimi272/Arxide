//! Recommendation digest generation and the opt-in SMTP delivery queue.

mod queue;
mod smtp;

use askama::Template;
use serde::Serialize;
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

use crate::config::Config;
use crate::db::{Db, unix_now};
use crate::domain::paper::is_canonical_arxiv_id;
use crate::recommend::{DigestPaper, RecommendationService};
use crate::{AppError, Result};

pub(crate) use queue::{counts, run};
pub(crate) use smtp::availability;

const SECONDS_PER_DAY: i64 = 86_400;
const DIGEST_SUBJECT: &str = "Arxide paper recommendations";

#[derive(Clone, Copy, Serialize)]
pub struct Window {
    from: i64,
    to: i64,
}

impl Window {
    pub fn parse(from: Option<&str>, to: Option<&str>) -> Result<Self> {
        Self::at(from, to, unix_now())
    }

    fn at(from: Option<&str>, to: Option<&str>, now: i64) -> Result<Self> {
        let (from, to) = match (from, to) {
            (None, None) => {
                let to = now.div_euclid(SECONDS_PER_DAY) * SECONDS_PER_DAY;
                (to - 3 * SECONDS_PER_DAY, to)
            }
            (Some(from), Some(to)) => (parse_boundary(from)?, parse_boundary(to)?),
            _ => {
                return Err(AppError::validation(
                    "digest requires --from and --to together",
                ));
            }
        };
        if from >= to {
            return Err(AppError::validation(
                "digest requires --from to precede --to",
            ));
        }
        Ok(Self { from, to })
    }
}

fn parse_boundary(raw: &str) -> Result<i64> {
    let instant = OffsetDateTime::parse(raw, &Rfc3339)
        .ok()
        .filter(|instant| instant.offset() == UtcOffset::UTC && instant.nanosecond() == 0)
        .ok_or_else(|| {
            AppError::validation("digest boundaries must be whole seconds in RFC3339 UTC format")
        })?;
    Ok(instant.unix_timestamp())
}

#[derive(Serialize)]
pub struct DigestReport {
    status: &'static str,
    window: Window,
    eligible: usize,
    queued: usize,
    already_queued: usize,
    invalid_email: usize,
    insufficient_tags: usize,
    no_candidates: usize,
    fit_failures: std::collections::BTreeMap<&'static str, usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    previews: Vec<Preview>,
}

impl DigestReport {
    pub fn exit_code(&self) -> u8 {
        match self.status {
            "preview" | "queued" | "disabled" => 0,
            "smtp_unconfigured" => 2,
            _ => 1,
        }
    }
}

#[derive(Serialize)]
struct Preview {
    digest: usize,
    html: String,
}

pub fn digest(config: &Config, window: Window, dry_run: bool) -> Result<DigestReport> {
    let mut report = DigestReport {
        status: if dry_run {
            "preview"
        } else {
            availability(config)
        },
        window,
        eligible: 0,
        queued: 0,
        already_queued: 0,
        invalid_email: 0,
        insufficient_tags: 0,
        no_candidates: 0,
        fit_failures: Default::default(),
        previews: Vec::new(),
    };
    if !dry_run && report.status != "ready" {
        return Ok(report);
    }
    let set = crate::db::migrations::default_set()?;
    if !crate::db::migrations::check_path(&config.database_path, &set)?.is_clean() {
        return Err(AppError::migration(
            "run `arxide db migrate` before generating digests",
        ));
    }
    let reader = Db::open_read_only(&config.database_path, 1)?;
    let recommendations = RecommendationService::new(&config.data_dir);
    let selection = match recommendations.digests(&reader, window.from, window.to)? {
        Ok(selection) => selection,
        Err(status) => {
            report.status = status.code();
            return Ok(report);
        }
    };
    if dry_run {
        for (index, selection) in selection.selections.iter().enumerate() {
            report.previews.push(Preview {
                digest: index + 1,
                html: render(window, &selection.papers)?,
            });
        }
    } else {
        let db = Db::open(config)?;
        report.status = "queued";
        for selection in &selection.selections {
            let enqueue = db.write_tx(|connection| {
                queue::enqueue(
                    connection,
                    selection.user_id,
                    window,
                    &selection.papers,
                    unix_now(),
                )
            })?;
            match enqueue {
                queue::Enqueue::Created => report.queued += 1,
                queue::Enqueue::Existing => report.already_queued += 1,
                queue::Enqueue::InvalidRecipient => report.invalid_email += 1,
            }
        }
    }
    report.eligible = selection.selections.len();
    report.invalid_email += selection.invalid_email;
    report.insufficient_tags = selection.insufficient_tags;
    report.no_candidates = selection.no_candidates;
    report.fit_failures = selection.fit_failures;
    tracing::info!(
        status = report.status,
        queued = report.queued,
        existing = report.already_queued,
        eligible = report.eligible,
        "mail digest scheduling finished"
    );
    Ok(report)
}

#[derive(Serialize)]
pub struct RetryReport {
    pub job_id: i64,
    pub status: &'static str,
}

impl RetryReport {
    pub fn exit_code(&self) -> u8 {
        match self.status {
            "queued" | "disabled" => 0,
            "not_found" => 3,
            _ => 2,
        }
    }
}

pub fn retry(config: &Config, id: i64) -> Result<RetryReport> {
    let status = availability(config);
    if status != "ready" {
        return Ok(RetryReport { job_id: id, status });
    }
    let set = crate::db::migrations::default_set()?;
    if !crate::db::migrations::check_path(&config.database_path, &set)?.is_clean() {
        return Err(AppError::migration(
            "run `arxide db migrate` before retrying a digest",
        ));
    }
    Db::open(config)?.write_tx(|connection| queue::retry(connection, id, unix_now()))
}

#[derive(Template)]
#[template(path = "mail-digest.html")]
struct DigestTemplate<'a> {
    from: String,
    to: String,
    papers: &'a [DigestPaper],
}

fn render(window: Window, papers: &[DigestPaper]) -> Result<String> {
    let display_time = |unix| {
        OffsetDateTime::from_unix_timestamp(unix)
            .ok()
            .and_then(|instant| instant.format(&Rfc3339).ok())
            .ok_or_else(|| AppError::validation("invalid digest window"))
    };
    if papers.is_empty()
        || papers.len() > 20
        || papers
            .iter()
            .any(|paper| !is_canonical_arxiv_id(&paper.arxiv_id))
    {
        return Err(AppError::internal("invalid digest paper snapshot"));
    }
    DigestTemplate {
        from: display_time(window.from)?,
        to: display_time(window.to)?,
        papers,
    }
    .render()
    .map_err(|_| AppError::internal("could not render a recommendation digest"))
}
