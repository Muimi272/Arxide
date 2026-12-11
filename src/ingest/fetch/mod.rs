//! Incremental arXiv ingest and historical backfill.

mod atom;
#[cfg(test)]
mod tests;
mod transport;

use std::collections::HashSet;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, SystemTime};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, Serializer};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::config::Config;
use crate::db::{self, Db, TaskLock, TaskLockKind, migrations};
use crate::domain::PaperInput;
use crate::{AppError, Result};

use self::transport::{HttpTransport, Request, Requester, Transport};

const PAGE_SIZE: u64 = 1_000;
const WINDOW_LIMIT: u64 = 10_000;
const MINUTE: i64 = 60;
const WEEK: i64 = 7 * 86_400;

/// A completed fetch command, including its report on failure or cancellation.
#[derive(Debug, Serialize)]
pub struct FetchReport {
    report_version: u8,
    mode: &'static str,
    source: String,
    status: &'static str,
    requested_range: Option<Window>,
    completed_window_end: Option<String>,
    pending_window: Option<Window>,
    #[serde(flatten)]
    counts: Counts,
    error: Option<FetchError>,
}

impl FetchReport {
    pub fn exit_code(&self) -> u8 {
        match self.status {
            "completed" => 0,
            "cancelled" => 130,
            _ => 1,
        }
    }
}

#[derive(Debug, Serialize)]
struct FetchError {
    code: &'static str,
    window: Option<Window>,
    page_start: Option<u64>,
    retry_after_seconds: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
struct Window {
    #[serde(serialize_with = "serialize_time")]
    from: i64,
    #[serde(serialize_with = "serialize_time")]
    to: i64,
}

impl Window {
    fn contains(self, updated_at: i64) -> bool {
        self.from <= updated_at && updated_at < self.to
    }
}

#[derive(Debug, Default, Serialize)]
struct Counts {
    inserted: u64,
    updated: u64,
    skipped: u64,
}

impl Counts {
    fn accumulate(&mut self, other: Self) {
        self.inserted += other.inserted;
        self.updated += other.updated;
        self.skipped += other.skipped;
    }
}

#[derive(Debug)]
enum Stop {
    Cancelled,
    Failed(FetchError, String),
}

type RoundResult<T> = std::result::Result<T, Stop>;

impl Stop {
    fn failure(
        code: &'static str,
        window: Option<Window>,
        page_start: Option<u64>,
        retry_after_seconds: Option<u64>,
        detail: impl Into<String>,
    ) -> Self {
        Self::Failed(
            FetchError {
                code,
                window,
                page_start,
                retry_after_seconds,
            },
            detail.into(),
        )
    }

    fn page_failure(
        code: &'static str,
        request: &Request<'_>,
        retry: Option<u64>,
        detail: impl Into<String>,
    ) -> Self {
        Self::failure(
            code,
            Some(request.window),
            Some(request.start),
            retry,
            detail,
        )
    }

    fn runtime(error: AppError, window: Option<Window>, page_start: Option<u64>) -> Self {
        Self::failure(error.code(), window, page_start, None, error.detail())
    }
}

#[derive(Clone, Default)]
struct Cancellation(Arc<CancelState>);

#[derive(Default)]
struct CancelState {
    cancelled: AtomicBool,
    notify: Notify,
}

impl Cancellation {
    fn request(&self) {
        self.0.cancelled.store(true, Ordering::Release);
        self.0.notify.notify_waiters();
    }

    fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Acquire)
    }

    fn check(&self) -> RoundResult<()> {
        if self.is_cancelled() {
            Err(Stop::Cancelled)
        } else {
            Ok(())
        }
    }

    async fn cancelled(&self) {
        let notified = self.0.notify.notified();
        if !self.is_cancelled() {
            notified.await;
        }
    }

    async fn wait(&self, duration: Duration) -> RoundResult<()> {
        self.check()?;
        if duration.is_zero() {
            return Ok(());
        }
        tokio::select! {
            biased;
            _ = self.cancelled() => Err(Stop::Cancelled),
            _ = tokio::time::sleep(duration) => Ok(()),
        }
    }
}

struct Options {
    categories: Vec<String>,
    source: String,
    round_end: i64,
    backfill: Option<Window>,
}

impl Options {
    fn parse(
        categories: &[String],
        from: Option<&str>,
        to: Option<&str>,
        now: SystemTime,
    ) -> Result<Self> {
        let mut categories = categories.to_vec();
        categories.sort_unstable();
        categories.dedup();
        if categories.is_empty() || categories.iter().any(|code| !valid_category(code)) {
            return Err(AppError::config(
                "ARXIV_CATEGORIES must contain valid arXiv category codes",
            ));
        }
        let source = format!("arxiv:cat:{}", categories.join(","));
        let round_end = unix_seconds(now).div_euclid(MINUTE) * MINUTE;
        let backfill = match (from, to) {
            (None, None) => None,
            (Some(from), Some(to)) => {
                let from = parse_minute(from)?;
                let to = parse_minute(to)?;
                if from >= to || to > round_end {
                    return Err(AppError::validation(
                        "fetch requires --from < --to and --to no later than the current UTC minute",
                    ));
                }
                Some(Window { from, to })
            }
            _ => {
                return Err(AppError::validation(
                    "fetch requires --from and --to together",
                ));
            }
        };
        Ok(Self {
            categories,
            source,
            round_end,
            backfill,
        })
    }
}

fn parse_minute(input: &str) -> Result<i64> {
    let minute = OffsetDateTime::parse(input, &Rfc3339).ok().filter(|time| {
        !input.ends_with("-00:00")
            && time.offset().is_utc()
            && time.nanosecond() == 0
            && valid_minute(time.unix_timestamp())
    });
    minute.map(|time| time.unix_timestamp()).ok_or_else(|| {
        AppError::validation("fetch ranges require whole UTC minutes in RFC3339 format")
    })
}

fn valid_minute(timestamp: i64) -> bool {
    timestamp % MINUTE == 0
        && OffsetDateTime::from_unix_timestamp(timestamp).is_ok_and(|time| time.year() >= 0)
}

fn utc_time(timestamp: i64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(timestamp).expect("fetch time is a valid UTC minute")
}

fn unix_seconds(now: SystemTime) -> i64 {
    OffsetDateTime::from(now).unix_timestamp()
}

fn render_time(timestamp: i64) -> String {
    utc_time(timestamp)
        .format(&Rfc3339)
        .expect("fetch minute is representable as RFC3339")
}

fn serialize_time<S: Serializer>(
    timestamp: &i64,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_str(&render_time(*timestamp))
}

fn valid_category(code: &str) -> bool {
    let (archive, subject) = code
        .split_once('.')
        .map_or((code, None), |(archive, subject)| (archive, Some(subject)));
    let mut archive = archive.bytes();
    archive.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && archive.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && subject.is_none_or(|subject| {
            !subject.is_empty()
                && subject
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

/// Validate inputs and storage, then run one fetch command until completion or
/// cancellation. Errors returned before the round starts have no JSON report.
pub async fn execute(config: &Config, from: Option<&str>, to: Option<&str>) -> Result<FetchReport> {
    let options = Options::parse(&config.arxiv_categories, from, to, SystemTime::now())?;
    let transport = HttpTransport::new()?;
    let config = config.clone();
    let interval = config.arxiv_min_interval_ms;
    let (_lock, locked_at, db) = tokio::task::spawn_blocking(move || {
        let schema = migrations::default_set()?;
        if !migrations::check_path(&config.database_path, &schema)?.is_clean() {
            return Err(AppError::migration(
                "recorded schema does not match the migration set; run `arxide db migrate`",
            ));
        }
        db::ensure_required_directories(&config)?;
        let lock = TaskLock::acquire(&config.data_dir, TaskLockKind::Fetch)?;
        let locked_at = Instant::now();
        let db = Db::open(&config)?;
        Ok::<_, AppError>((lock, locked_at, Arc::new(db)))
    })
    .await
    .map_err(blocking_error)??;
    let requester = Requester::new(transport, interval, locked_at);
    let cancel = Cancellation::default();
    let round = run(db, options, requester, SystemTime::now, cancel.clone());
    tokio::pin!(round);
    let result = tokio::select! {
        biased;
        _ = crate::shutdown::signal() => {
            cancel.request();
            round.await
        }
        result = &mut round => result,
    };
    Ok(result)
}

fn blocking_error(err: tokio::task::JoinError) -> AppError {
    AppError::internal(format!("arXiv database task could not complete: {err}"))
}

async fn database<T: Send + 'static>(
    db: &Arc<Db>,
    operation: impl FnOnce(&Db) -> Result<T> + Send + 'static,
) -> Result<T> {
    let db = Arc::clone(db);
    tokio::task::spawn_blocking(move || operation(&db))
        .await
        .map_err(blocking_error)?
}

#[derive(Clone, Copy, Debug, Default)]
struct State {
    completed_end: Option<i64>,
    pending: Option<Window>,
}

impl State {
    fn read(db: &Db, source: &str) -> Result<Self> {
        db.read(|connection| {
            let row = connection
                .query_row(
                    "SELECT completed_window_end, pending_window_start, pending_window_end
                 FROM ingest_state WHERE source = ?1",
                    [source],
                    |row| {
                        Ok((
                            row.get::<_, Option<i64>>(0)?,
                            row.get::<_, Option<i64>>(1)?,
                            row.get::<_, Option<i64>>(2)?,
                        ))
                    },
                )
                .optional()?;
            let Some((completed_end, pending_from, pending_to)) = row else {
                return Ok(Self::default());
            };
            let invalid_state =
                || AppError::internal("saved arXiv ingest state has invalid UTC window boundaries");
            if completed_end.is_some_and(|time| !valid_minute(time)) {
                return Err(invalid_state());
            }
            let pending = match (pending_from, pending_to) {
                (None, None) => None,
                (Some(from), Some(to))
                    if valid_minute(from)
                        && valid_minute(to)
                        && from < to
                        && completed_end
                            .is_none_or(|completed| from <= completed && completed < to) =>
                {
                    Some(Window { from, to })
                }
                _ => return Err(invalid_state()),
            };
            Ok(Self {
                completed_end,
                pending,
            })
        })
    }
}

struct Round<T, Clock> {
    db: Arc<Db>,
    options: Options,
    requests: Requester<T>,
    clock: Clock,
    cancel: Cancellation,
    state: State,
    requested: Option<Window>,
    counts: Counts,
}

async fn run<T: Transport>(
    db: Arc<Db>,
    options: Options,
    requests: Requester<T>,
    clock: impl Fn() -> SystemTime,
    cancel: Cancellation,
) -> FetchReport {
    let mode = if options.backfill.is_some() {
        "backfill"
    } else {
        "incremental"
    };
    tracing::info!(mode, "starting arXiv fetch");
    let mut round = Round {
        db,
        options,
        requests,
        clock,
        cancel,
        state: State::default(),
        requested: None,
        counts: Counts::default(),
    };
    let mut result = match round.options.backfill {
        Some(window) => {
            round.requested = Some(window);
            round.walk(window, window.from).await
        }
        None => round.incremental().await,
    };
    apply_cancellation(&mut result, &round.cancel);
    if round.options.backfill.is_none() {
        let state = match result {
            Ok(()) => "idle",
            Err(Stop::Cancelled) => "cancelled",
            Err(Stop::Failed(..)) => "failed",
        };
        if let Err(error) = round.set_status(state).await {
            let failure = Stop::runtime(error, None, None);
            if result.is_ok() {
                result = Err(failure);
                if let Err(error) = round.set_status("failed").await {
                    log_stop(&Stop::runtime(error, None, None));
                }
            } else if let Stop::Failed(error, detail) = failure {
                log_failure(&error, &detail);
            }
        }
        // A signal can arrive while SQLite commits the terminal status. The
        // watermarks remain committed and cancellation supersedes that status.
        if round.cancel.is_cancelled() && state != "cancelled" {
            apply_cancellation(&mut result, &round.cancel);
            if let Err(error) = round.set_status("cancelled").await {
                log_stop(&Stop::runtime(error, None, None));
            }
        }
    }
    let (status, error) = match result {
        Ok(()) => ("completed", None),
        Err(Stop::Cancelled) => ("cancelled", None),
        Err(Stop::Failed(error, detail)) => {
            log_failure(&error, &detail);
            ("failed", Some(error))
        }
    };
    tracing::info!(
        mode,
        status,
        inserted = round.counts.inserted,
        updated = round.counts.updated,
        skipped = round.counts.skipped,
        "arXiv fetch finished"
    );
    FetchReport {
        report_version: 1,
        mode,
        source: round.options.source,
        status,
        requested_range: round.requested,
        completed_window_end: round.state.completed_end.map(render_time),
        pending_window: round.state.pending,
        counts: round.counts,
        error,
    }
}

fn apply_cancellation(result: &mut RoundResult<()>, cancel: &Cancellation) {
    if cancel.is_cancelled() {
        if let Err(stop) = result {
            log_stop(stop);
        }
        *result = Err(Stop::Cancelled);
    }
}

fn log_stop(stop: &Stop) {
    if let Stop::Failed(error, detail) = stop {
        log_failure(error, detail);
    }
}

fn log_failure(error: &FetchError, _detail: &str) {
    tracing::error!(error.code = error.code, window = ?error.window,
        page_start = ?error.page_start, retry_after_seconds = ?error.retry_after_seconds, "arXiv fetch failed");
}

#[derive(Serialize)]
pub(crate) struct Diagnostics {
    state: &'static str,
    last_success_at: Option<i64>,
    updated_at: Option<i64>,
    pending_window: bool,
}

pub(crate) fn diagnostics(connection: &Connection, categories: &[String]) -> Result<Diagnostics> {
    let mut diagnostics = Diagnostics {
        state: "never_run",
        last_success_at: None,
        updated_at: None,
        pending_window: false,
    };
    let Ok(options) = Options::parse(categories, None, None, SystemTime::now()) else {
        diagnostics.state = "invalid_configuration";
        return Ok(diagnostics);
    };
    let row = connection.query_row(
        "SELECT state, last_success_at, updated_at, pending_window_start IS NOT NULL FROM ingest_state WHERE source = ?1",
        [options.source], |row| Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).optional()?;
    if let Some((state, last_success_at, updated_at, pending_window)) = row {
        diagnostics.state = match state.as_str() {
            "idle" => "idle",
            "running" => "running",
            "failed" => "failed",
            "cancelled" => "cancelled",
            _ => "unknown",
        };
        diagnostics.last_success_at = last_success_at;
        diagnostics.updated_at = updated_at;
        diagnostics.pending_window = pending_window;
    }
    Ok(diagnostics)
}

#[derive(Clone, Copy)]
struct ScanWindow {
    logical: Window,
    actual: Window,
}

impl ScanWindow {
    fn new(logical: Window, floor: i64) -> Self {
        Self {
            logical,
            actual: Window {
                from: (logical.from - MINUTE).max(floor),
                to: logical.to,
            },
        }
    }
}

#[derive(Debug)]
enum ScanResult {
    Complete,
    Split,
}

impl<T: Transport, Clock: Fn() -> SystemTime> Round<T, Clock> {
    async fn incremental(&mut self) -> RoundResult<()> {
        let source = self.options.source.clone();
        self.state = database(&self.db, move |db| State::read(db, &source))
            .await
            .map_err(|error| Stop::runtime(error, None, None))?;
        self.set_status("running")
            .await
            .map_err(|error| Stop::runtime(error, None, None))?;
        let to = self.options.round_end;
        if let Some(pending) = self.state.pending.filter(|pending| pending.to > to) {
            return Err(Stop::failure(
                "clock_before_pending_window",
                Some(pending),
                None,
                None,
                format!(
                    "round upper bound {} precedes pending upper bound {}",
                    render_time(to),
                    render_time(pending.to)
                ),
            ));
        }
        let from = self
            .state
            .completed_end
            .or_else(|| self.state.pending.map(|pending| pending.from))
            .unwrap_or(to - WEEK);
        if from >= to {
            return self.cancel.check();
        }
        let range = Window { from, to };
        self.requested = Some(range);
        let floor = if self.state.completed_end.is_some() {
            from - MINUTE
        } else {
            from
        };
        self.walk(range, floor).await
    }

    async fn walk(&mut self, range: Window, floor: i64) -> RoundResult<()> {
        let mut left = range.from;
        let mut resume = self.state.pending;
        while left < range.to {
            self.cancel.check()?;
            let initial = match resume.take() {
                Some(actual) => ScanWindow {
                    logical: Window {
                        from: left,
                        to: actual.to,
                    },
                    actual,
                },
                None => ScanWindow::new(
                    Window {
                        from: left,
                        to: range.to.min(left + WEEK),
                    },
                    floor,
                ),
            };
            let mut windows = vec![initial];
            while let Some(window) = windows.pop() {
                self.cancel.check()?;
                if self.options.backfill.is_none() && self.state.pending != Some(window.actual) {
                    self.start_window(window.actual).await?;
                }
                match self.scan(window).await? {
                    ScanResult::Complete if self.options.backfill.is_none() => {
                        self.complete_window(window).await?
                    }
                    ScanResult::Complete => {}
                    ScanResult::Split => {
                        let logical = window.logical;
                        let midpoint =
                            logical.from + ((logical.to - logical.from) / MINUTE / 2) * MINUTE;
                        windows.push(ScanWindow::new(
                            Window {
                                from: midpoint,
                                to: logical.to,
                            },
                            floor,
                        ));
                        windows.push(ScanWindow {
                            logical: Window {
                                from: logical.from,
                                to: midpoint,
                            },
                            actual: Window {
                                from: window.actual.from,
                                to: midpoint,
                            },
                        });
                    }
                }
            }
            left = initial.logical.to;
        }
        self.cancel.check()
    }

    async fn scan(&mut self, window: ScanWindow) -> RoundResult<ScanResult> {
        let mut start = 0;
        let mut total = None;
        let mut observed = HashSet::new();
        loop {
            let request = Request {
                categories: &self.options.categories,
                window: window.actual,
                start,
            };
            let body = self
                .requests
                .page(&request, &self.cancel, &self.clock)
                .await?;
            let page = atom::parse(&body)
                .map_err(|error| Stop::page_failure(error.code, &request, None, error.detail))?;
            if !pagination_valid(&page, start, total) {
                return Err(Stop::page_failure(
                    "invalid_pagination",
                    &request,
                    None,
                    "arXiv page offsets or counts do not match the requested page",
                ));
            }
            for paper in &page.papers {
                if !observed.insert(paper.arxiv_id.clone()) {
                    return Err(Stop::page_failure(
                        "invalid_pagination",
                        &request,
                        None,
                        "duplicate paper within one arXiv window scan",
                    ));
                }
            }
            if page.total > WINDOW_LIMIT {
                // A change to the total on a later page is rejected above.
                return if window.logical.to - window.logical.from >= 2 * MINUTE {
                    Ok(ScanResult::Split)
                } else {
                    Err(Stop::page_failure(
                        "window_too_large",
                        &request,
                        None,
                        "one-minute arXiv window exceeds 10,000 results",
                    ))
                };
            }
            let next = start + page.papers.len() as u64;
            self.write_page(window.actual, start, page.papers).await?;
            if next == page.total {
                return Ok(ScanResult::Complete);
            }
            total = Some(page.total);
            start = next;
        }
    }

    async fn set_status(&self, status: &'static str) -> Result<()> {
        let source = self.options.source.clone();
        let now = unix_seconds((self.clock)());
        database(&self.db, move |db| {
            db.write_tx(|connection| {
                connection.execute(
                    "INSERT INTO ingest_state (source, state, updated_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT (source) DO UPDATE SET state = excluded.state, updated_at = excluded.updated_at",
                    params![source, status, now],
                )?;
                Ok(())
            })
        }).await
    }

    async fn start_window(&mut self, window: Window) -> RoundResult<()> {
        let source = self.options.source.clone();
        let now = unix_seconds((self.clock)());
        let cancel = self.cancel.clone();
        let saved = database(&self.db, move |db| {
            db.write_tx(|connection| {
                if cancel.is_cancelled() {
                    return Ok(false);
                }
                connection.execute(
                    "UPDATE ingest_state SET pending_window_start = ?2, pending_window_end = ?3, updated_at = ?4
                     WHERE source = ?1",
                    params![source, window.from, window.to, now],
                )?;
                Ok(true)
            })
        }).await.map_err(|error| Stop::runtime(error, Some(window), None))?;
        if !saved {
            return Err(Stop::Cancelled);
        }
        self.state.pending = Some(window);
        Ok(())
    }

    async fn complete_window(&mut self, window: ScanWindow) -> RoundResult<()> {
        self.cancel.check()?;
        let source = self.options.source.clone();
        let now = unix_seconds((self.clock)());
        let cancel = self.cancel.clone();
        let saved = database(&self.db, move |db| {
            db.write_tx(|connection| {
                if cancel.is_cancelled() {
                    return Ok(false);
                }
                connection.execute(
                    "UPDATE ingest_state SET completed_window_start = ?2, completed_window_end = ?3,
                         pending_window_start = NULL, pending_window_end = NULL,
                         last_success_at = ?4, updated_at = ?4
                     WHERE source = ?1",
                    params![source, window.logical.from, window.logical.to, now],
                )?;
                Ok(true)
            })
        })
        .await
        .map_err(|error| Stop::runtime(error, Some(window.actual), None))?;
        if !saved {
            return Err(Stop::Cancelled);
        }
        self.state = State {
            completed_end: Some(window.logical.to),
            pending: None,
        };
        Ok(())
    }

    async fn write_page(
        &mut self,
        window: Window,
        start: u64,
        papers: Vec<PaperInput>,
    ) -> RoundResult<()> {
        self.cancel.check()?;
        if papers.is_empty() {
            return Ok(());
        }
        let cancel = self.cancel.clone();
        let counts = database(&self.db, move |db| {
            db.write_if_changed(|transaction| {
                if cancel.is_cancelled() {
                    return Ok((None, false));
                }
                let mut counts = Counts::default();
                let mut features_changed = false;
                for paper in papers {
                    if !window.contains(paper.updated_at) {
                        counts.skipped += 1;
                        continue;
                    }
                    let previous: Option<(i64, i64)> = transaction
                        .connection()
                        .prepare_cached(
                            "SELECT version, updated_at FROM papers WHERE arxiv_id = ?1",
                        )?
                        .query_row([&paper.arxiv_id], |row| Ok((row.get(0)?, row.get(1)?)))
                        .optional()?;
                    match previous {
                        Some(old) if old >= (paper.version, paper.updated_at) => {
                            counts.skipped += 1;
                            continue;
                        }
                        Some(_) => counts.updated += 1,
                        None => counts.inserted += 1,
                    }
                    features_changed |= transaction.upsert_paper_with_feature_change(&paper)?;
                }
                Ok((Some(counts), features_changed))
            })
        })
        .await
        .map_err(|error| Stop::runtime(error, Some(window), Some(start)))?;
        self.counts.accumulate(counts.ok_or(Stop::Cancelled)?);
        Ok(())
    }
}

fn pagination_valid(page: &atom::Page, start: u64, previous_total: Option<u64>) -> bool {
    page.start == start
        && page.items_per_page == PAGE_SIZE
        && (start < page.total || (start == 0 && page.total == 0))
        && page.papers.len() as u64 == PAGE_SIZE.min(page.total - start)
        && previous_total.is_none_or(|total| page.total == total)
}
