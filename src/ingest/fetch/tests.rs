use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use reqwest::{StatusCode, header::HeaderValue};
use rusqlite::functions::FunctionFlags;
use serde_json::{Value, json};

use super::transport::Response;
use super::*;

const NOW: &str = "2026-12-10T12:00:00Z";
const SOURCE: &str = "arxiv:cat:cs.AI,cs.LG";
const ROOT: &str = "<feed xmlns='http://www.w3.org/2005/Atom' xmlns:o='http://a9.com/-/spec/opensearch/1.1/' xmlns:a='http://arxiv.org/schemas/atom'>";

#[derive(Clone, Debug)]
struct Call {
    window: Window,
    page: u64,
    categories: Vec<String>,
    at: Duration,
}

enum Reply {
    Response(Response),
    TransportError,
    Pending,
}

type Step = Box<dyn FnOnce() -> Reply + Send + Sync>;

struct Script {
    steps: VecDeque<Step>,
    calls: Arc<Mutex<Vec<Call>>>,
    start: Instant,
}

impl Script {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            steps: steps.into(),
            calls: Arc::default(),
            start: Instant::now(),
        }
    }
}

impl Transport for Script {
    async fn send(&mut self, request: &Request<'_>) -> std::result::Result<Response, String> {
        self.calls.lock().unwrap().push(Call {
            window: request.window,
            page: request.start,
            categories: request.categories.to_vec(),
            at: self.start.elapsed(),
        });
        match self.steps.pop_front().expect("unexpected arXiv request")() {
            Reply::Response(response) => Ok(response),
            Reply::TransportError => Err("test transport failure".into()),
            Reply::Pending => std::future::pending().await,
        }
    }
}

fn step(body: impl Into<String>) -> Step {
    let body = body.into().into_bytes();
    Box::new(move || {
        Reply::Response(Response {
            status: StatusCode::OK,
            retry_after: None,
            body,
        })
    })
}

fn http(code: StatusCode, retry_after: Option<&str>) -> Step {
    let retry_after = retry_after.map(|value| HeaderValue::from_str(value).unwrap());
    Box::new(move || {
        Reply::Response(Response {
            status: code,
            retry_after,
            body: Vec::new(),
        })
    })
}

fn feed(total: u64, start: u64, entries: &str) -> String {
    format!(
        "{ROOT}<o:totalResults>{total}</o:totalResults><o:startIndex>{start}</o:startIndex><o:itemsPerPage>1000</o:itemsPerPage>{entries}</feed>"
    )
}

fn entry(id: &str, updated: &str) -> String {
    format!("<entry><id>http://export.arxiv.org/abs/{id}</id><title> Synthetic &amp; indexed&#x20; title </title>
        <summary> Test <![CDATA[<abstract>]]> summary </summary><published>2020-02-29T22:12:00-05:00</published>
        <updated>{updated}</updated><author><name> Writer   One </name></author><author><name>Writer Two</name></author>
        <category term='cs.LG'/><category term='cs.AI'/><category term='cs.LG'/></entry>")
}

fn many(first: u32, count: u32, updated: &str) -> String {
    (first..first + count)
        .map(|id| entry(&format!("2612.{id:05}"), updated))
        .collect()
}

fn unix(input: &str) -> i64 {
    OffsetDateTime::parse(input, &Rfc3339)
        .unwrap()
        .unix_timestamp()
}

fn clock() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(unix(NOW) as u64 + 37)
}

fn incremental() -> Options {
    Options::parse(
        &["cs.LG".into(), "cs.AI".into(), "cs.LG".into()],
        None,
        None,
        clock(),
    )
    .unwrap()
}

fn backfill(from: &str, to: &str) -> Options {
    Options::parse(
        &["cs.AI".into(), "cs.LG".into()],
        Some(from),
        Some(to),
        clock(),
    )
    .unwrap()
}

fn database_fixture() -> (tempfile::TempDir, Arc<Db>) {
    let temp = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open_path(&temp.path().join("fetch.db"), 2).unwrap());
    db.migrate().unwrap();
    (temp, db)
}

async fn simulate(db: &Arc<Db>, options: Options, steps: Vec<Step>) -> (FetchReport, Vec<Call>) {
    simulation(db, options, steps, Cancellation::default(), clock).await
}

async fn simulation(
    db: &Arc<Db>,
    options: Options,
    steps: Vec<Step>,
    cancel: Cancellation,
    clock: impl Fn() -> SystemTime,
) -> (FetchReport, Vec<Call>) {
    let script = Script::new(steps);
    let calls = Arc::clone(&script.calls);
    let start = script.start;
    let report = run(
        Arc::clone(db),
        options,
        Requester::new(script, 1, start),
        clock,
        cancel,
    )
    .await;
    let calls = calls.lock().unwrap().clone();
    (report, calls)
}

fn range(from: &str, to: &str) -> Window {
    Window {
        from: unix(from),
        to: unix(to),
    }
}

fn inspect(db: &Db, sql: &str) -> i64 {
    db.read(|conn| Ok(conn.query_row(sql, [], |row| row.get(0))?))
        .unwrap()
}

#[derive(Debug, PartialEq, Eq)]
struct StateRow {
    status: String,
    completed_start: Option<i64>,
    completed_end: Option<i64>,
    pending_from: Option<i64>,
    pending_to: Option<i64>,
    last_success: Option<i64>,
    updated_at: i64,
}

fn state(db: &Db, source: &str) -> Option<StateRow> {
    db.read(|conn| {
        Ok(conn
            .query_row(
                "SELECT state, completed_window_start, completed_window_end, pending_window_start,
            pending_window_end, last_success_at, updated_at FROM ingest_state WHERE source = ?1",
                [source],
                |row| {
                    Ok(StateRow {
                        status: row.get(0)?,
                        completed_start: row.get(1)?,
                        completed_end: row.get(2)?,
                        pending_from: row.get(3)?,
                        pending_to: row.get(4)?,
                        last_success: row.get(5)?,
                        updated_at: row.get(6)?,
                    })
                },
            )
            .optional()?)
    })
    .unwrap()
}

fn seed_state(db: &Db, completed: Option<Window>, pending: Option<Window>) {
    db.write_tx(|conn| {
        conn.execute("INSERT INTO ingest_state (source, state, completed_window_start, completed_window_end,
            pending_window_start, pending_window_end, last_success_at, updated_at) VALUES (?1, 'running', ?2, ?3, ?4, ?5, ?6, ?7)",
            params![SOURCE, completed.map(|window| window.from), completed.map(|window| window.to),
                pending.map(|window| window.from), pending.map(|window| window.to), completed.map(|window| window.to + 1), unix(NOW) - 12])?;
        Ok(())
    }).unwrap();
}

fn json_report(report: &FetchReport) -> Value {
    serde_json::to_value(report).unwrap()
}

fn error(
    report: &FetchReport,
    code: &str,
    window: Option<Window>,
    page: Option<u64>,
    retry_after: Option<u64>,
) {
    assert_eq!(report.exit_code(), 1);
    assert_eq!(report.status, "failed");
    assert_eq!(
        json_report(report)["error"],
        json!({"code": code, "window": window, "page_start": page, "retry_after_seconds": retry_after})
    );
}

#[test]
fn validates_config_categories_and_ranges_before_accessing_storage() {
    use crate::config::{ConfigOverrides, MapEnv};

    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("fetch.env");
    std::fs::write(&config_path, "ARXIV_CATEGORIES=  cs.LG, cs.AI,cs.LG  \n").unwrap();
    let opts = ConfigOverrides::default();
    let load = |env: &MapEnv| Config::from_sources(&opts, env, Some(&config_path)).unwrap();
    let config = load(&MapEnv::new());
    let normalized = Options::parse(&config.arxiv_categories, None, None, clock()).unwrap();
    assert_eq!(normalized.categories, ["cs.AI", "cs.LG"]);
    assert_eq!(normalized.source, SOURCE);
    for raw in [
        "",
        "  ",
        " , , ",
        "cs.AI,CS.LG",
        "cs.LG OR cat:cs.AI",
        "cs..AI",
    ] {
        let config = load(&MapEnv::new().with("ARXIV_CATEGORIES", raw));
        let error = Options::parse(&config.arxiv_categories, None, None, clock())
            .err()
            .unwrap();
        assert_eq!(error.exit_code(), 2, "categories {raw:?}");
    }
    std::fs::write(&config_path, "ARXIV_CATEGORIES=\n").unwrap();
    assert!(load(&MapEnv::new()).arxiv_categories.is_empty());
    let default = Config::from_sources(&opts, &MapEnv::new(), None).unwrap();
    let default_opts = Options::parse(&default.arxiv_categories, None, None, clock()).unwrap();
    assert_eq!(
        default_opts.categories,
        ["cs.AI", "cs.CL", "cs.CV", "cs.LG", "cs.NE", "cs.RO"]
    );

    for from in [
        "2026-12-10T11:59:01Z",
        "2026-12-10T11:59:00.1Z",
        "2026-12-10T11:59:00+01:00",
        "2026-12-10T11:59:00-00:00",
        "2026-02-29T00:00:00Z",
        "2026-12-10T11:59:00",
        "2026-12-10T12:00:00Z",
    ] {
        assert!(
            Options::parse(&default.arxiv_categories, Some(from), Some(NOW), clock()).is_err(),
            "{from}"
        );
    }
    assert!(
        Options::parse(
            &default.arxiv_categories,
            Some(NOW),
            Some("2026-12-10T12:01:00Z"),
            clock()
        )
        .is_err()
    );
    assert!(Options::parse(&default.arxiv_categories, Some(NOW), None, clock()).is_err());
    assert!(Options::parse(&default.arxiv_categories, None, Some(NOW), clock()).is_err());
    assert!(
        Options::parse(
            &default.arxiv_categories,
            Some("2026-12-10T11:59:00+00:00"),
            Some(NOW),
            clock()
        )
        .is_ok()
    );
}

#[tokio::test(start_paused = true)]
async fn incremental_rounds_share_canonical_source_apply_utc_readback_and_preserve_tags() {
    let (_temp, db) = database_fixture();
    let expected_window = range("2026-12-03T12:00:00Z", NOW);
    let topic = feed(
        3,
        0,
        &[
            entry("2612.0001", "2026-12-10T14:59:05+03:00"),
            entry("2612.00002v1", "2026-12-10T11:59:20Z"),
            entry("hep-th/9901001v02", "2026-12-10T11:59:15Z"),
        ]
        .concat(),
    );
    let observed = Arc::clone(&db);
    let (first, calls) = simulate(
        &db,
        incremental(),
        vec![Box::new(move || {
            assert_eq!(
                state(&observed, SOURCE).unwrap(),
                StateRow {
                    status: "running".into(),
                    completed_start: None,
                    completed_end: None,
                    pending_from: Some(expected_window.from),
                    pending_to: Some(expected_window.to),
                    last_success: None,
                    updated_at: unix(NOW) + 37,
                }
            );
            step(topic)()
        })],
    )
    .await;
    assert_eq!(calls[0].window, expected_window);
    assert_eq!(calls[0].categories, ["cs.AI", "cs.LG"]);
    assert_eq!(calls[0].at, Duration::from_secs(3));
    assert_eq!(
        json_report(&first),
        json!({"report_version": 1, "mode": "incremental", "source": SOURCE,
        "status": "completed", "requested_range": expected_window, "completed_window_end": NOW,
        "pending_window": null, "inserted": 3, "updated": 0, "skipped": 0, "error": null})
    );
    assert_eq!(first.exit_code(), 0);
    let stored = db
        .read(|conn| {
            conn.query_row(
                "SELECT p.title, p.arxiv_id, p.version, p.updated_at, f.authors, p.pdf_url,
            p.abs_url, p.abstract FROM papers p JOIN paper_fts f ON f.rowid = p.paper_id
            WHERE p.arxiv_id = 'hep-th/9901001'",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                    ))
                },
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(stored.0, "Synthetic & indexed title");
    assert_eq!(stored.1, "hep-th/9901001");
    assert_eq!(stored.2, 2);
    assert_eq!(stored.3, unix("2026-12-10T11:59:15Z"));
    assert_eq!(stored.4, "Writer One Writer Two");
    assert_eq!(stored.5, "https://arxiv.org/pdf/hep-th/9901001v2");
    assert_eq!(stored.6, "https://arxiv.org/abs/hep-th/9901001v2");
    assert_eq!(stored.7, "Test <abstract> summary");
    assert_eq!(
        inspect(
            &db,
            "SELECT updated_at FROM papers WHERE arxiv_id = '2612.0001'"
        ),
        unix("2026-12-10T11:59:05Z")
    );
    assert_eq!(
        inspect(
            &db,
            "SELECT count(*) FROM paper_categories pc JOIN categories c USING(category_id) WHERE pc.is_primary = 1 AND c.code = 'cs.AI'"
        ),
        3
    );
    assert_eq!(db.corpus_generation().unwrap(), 1);
    db.write_tx(|conn| {
        conn.execute_batch("INSERT INTO users (user_id, issuer, subject, username, created_at)
            VALUES (1,'issuer','subject','Test',0);
            INSERT INTO tags VALUES (1,1,'saved',0);
            INSERT INTO tagged_papers SELECT 1, paper_id, 0 FROM papers WHERE arxiv_id = '2612.0001';")?;
        Ok(())
    }).unwrap();

    let (empty, calls) = simulate(&db, incremental(), vec![]).await;
    assert!(calls.is_empty());
    assert_eq!(
        json_report(&empty),
        json!({"report_version": 1, "mode": "incremental", "source": SOURCE,
        "status": "completed", "requested_range": null, "completed_window_end": NOW, "pending_window": null,
        "inserted": 0, "updated": 0, "skipped": 0, "error": null})
    );

    let next_clock = || clock() + Duration::from_secs(60);
    let second =
        Options::parse(&["cs.AI".into(), "cs.LG".into()], None, None, next_clock()).unwrap();
    let entries = [
        entry("2612.0001v2", "2026-12-10T12:00:02Z").replace("cs.LG", "cs.CL"),
        entry("2612.00002v1", "2026-12-10T11:59:20.5Z"),
        entry("hep-th/9901001v1", "2026-12-10T12:00:05Z"),
    ]
    .concat();
    let (second, calls) = simulation(
        &db,
        second,
        vec![step(feed(3, 0, &entries))],
        Cancellation::default(),
        next_clock,
    )
    .await;
    assert_eq!(
        calls[0].window,
        range("2026-12-10T11:59:00Z", "2026-12-10T12:01:00Z")
    );
    assert_eq!(
        second.requested_range,
        Some(range(NOW, "2026-12-10T12:01:00Z"))
    );
    assert_eq!(
        (
            second.counts.inserted,
            second.counts.updated,
            second.counts.skipped
        ),
        (0, 1, 2)
    );
    assert_eq!(db.corpus_generation().unwrap(), 1, "metadata-only update");
    assert_eq!(
        inspect(
            &db,
            "SELECT p.version FROM papers p JOIN tagged_papers USING (paper_id) WHERE p.arxiv_id = '2612.0001'"
        ),
        2
    );
    assert_eq!(
        inspect(
            &db,
            "SELECT count(*) FROM paper_fts WHERE categories = 'cs.AI cs.CL'"
        ),
        1
    );

    let unique_opts = Options::parse(&["cs.LG".into()], None, None, clock()).unwrap();
    let (other, calls) = simulate(&db, unique_opts, vec![step(feed(0, 0, ""))]).await;
    assert_eq!(calls[0].window, expected_window);
    assert_eq!(other.source, "arxiv:cat:cs.LG");
    assert_eq!(
        state(&db, SOURCE).unwrap().completed_end,
        Some(unix("2026-12-10T12:01:00Z"))
    );
    assert_eq!(state(&db, "arxiv:cat:cs.LG").unwrap().status, "idle");
}

#[tokio::test(start_paused = true)]
async fn backfill_repeats_the_requested_bounds_and_does_not_write_ingest_state() {
    let (_temp, db) = database_fixture();
    let from = "2026-12-02T12:00:00Z";
    let midpoint = "2026-12-09T12:00:00Z";
    let before = range("2026-12-01T12:00:00Z", from);
    seed_state(&db, Some(before), Some(range("2026-12-02T11:59:00Z", NOW)));
    let previous_state = state(&db, SOURCE);
    let first_page = feed(
        2,
        0,
        &[entry("2612.0011", from), entry("2612.0012", midpoint)].concat(),
    );
    let second_page = feed(
        3,
        0,
        &[
            entry("2612.0011", "2026-12-09T11:59:30Z"),
            entry("2612.0012", midpoint),
            entry("2612.0013", NOW),
        ]
        .concat(),
    );
    for (inserted, updated, skipped) in [(2, 1, 2), (0, 0, 5)] {
        let (report, calls) = simulate(
            &db,
            backfill(from, NOW),
            vec![step(&first_page), step(&second_page)],
        )
        .await;
        assert_eq!(calls[0].window, range(from, midpoint));
        assert_eq!(calls[1].window, range("2026-12-09T11:59:00Z", NOW));
        assert_eq!(state(&db, SOURCE), previous_state);
        assert_eq!(
            json_report(&report),
            json!({"report_version": 1, "mode": "backfill", "source": SOURCE,
            "status": "completed", "requested_range": range(from, NOW), "completed_window_end": null,
            "pending_window": null, "inserted": inserted, "updated": updated, "skipped": skipped, "error": null})
        );
    }
    assert_eq!(db.corpus_generation().unwrap(), 2);
    assert_eq!(
        inspect(
            &db,
            "SELECT count(*) FROM papers WHERE arxiv_id = '2612.0013'"
        ),
        0
    );
}

#[tokio::test(start_paused = true)]
async fn full_window_uses_all_ten_offsets_and_an_empty_or_short_final_page_is_valid() {
    let (_temp, db) = database_fixture();
    let from = "2026-12-10T11:55:00Z";
    let steps = (0..10)
        .map(|page| {
            step(feed(
                10_000,
                u64::from(page * 1000),
                &many(page * 1_000 + 1, 1_000, NOW),
            ))
        })
        .collect();
    let (report, requests) = simulate(&db, backfill(from, NOW), steps).await;
    assert_eq!(report.exit_code(), 0);
    assert_eq!(report.counts.skipped, 10_000);
    assert_eq!(report.counts.inserted, 0);
    assert_eq!(
        requests.iter().map(|call| call.page).collect::<Vec<_>>(),
        (0..10).map(|i| i * 1_000).collect::<Vec<_>>()
    );
    assert_eq!(requests.last().unwrap().at, Duration::from_secs(30));
    assert!(requests.iter().all(|call| call.window == range(from, NOW)));
    let (report, calls) = simulate(
        &db,
        backfill(from, NOW),
        vec![
            step(feed(1001, 0, &many(1, 1_000, NOW))),
            step(feed(1001, 1_000, &entry("2612.80001", from))),
        ],
    )
    .await;
    assert_eq!(report.exit_code(), 0);
    assert_eq!((report.counts.inserted, report.counts.skipped), (1, 1000));
    assert_eq!(calls[1].page, 1000);
    let (report, _) = simulate(&db, backfill(from, NOW), vec![step(feed(0, 0, ""))]).await;
    assert_eq!(report.exit_code(), 0);
    assert_eq!(report.counts.inserted, 0);
}

#[tokio::test(start_paused = true)]
async fn split_commits_each_earlier_window_and_resumes_saved_later_bounds() {
    let (_temp, db) = database_fixture();
    let from = "2026-12-10T11:55:00Z";
    let midway = "2026-12-10T11:57:00Z";
    let first_split = "2026-12-10T11:56:00Z";
    let old = range("2026-12-10T11:51:00Z", from);
    seed_state(&db, Some(old), None);
    let oversize = feed(10_001, 0, &many(2_001, 1_000, from));
    let entry_after_cut = feed(1, 0, &entry("2612.00004", "2026-12-10T11:56:30Z"));
    let observed = Arc::clone(&db);
    let (report, calls) = simulate(
        &db,
        incremental(),
        vec![
            step(&oversize),
            step(&oversize),
            step(feed(0, 0, "")),
            step(&entry_after_cut),
            Box::new(move || {
                let state = state(&observed, SOURCE).unwrap();
                assert_eq!(state.status, "running");
                assert_eq!(state.completed_start, Some(unix(first_split)));
                assert_eq!(state.completed_end, Some(unix(midway)));
                assert_eq!(state.pending_from, Some(unix(first_split)));
                assert_eq!(state.pending_to, Some(unix(NOW)));
                assert_eq!(state.last_success, Some(unix(NOW) + 37));
                http(StatusCode::NOT_FOUND, None)()
            }),
        ],
    )
    .await;
    assert_eq!(
        calls.iter().map(|call| call.window).collect::<Vec<_>>(),
        [
            range("2026-12-10T11:54:00Z", NOW),
            range("2026-12-10T11:54:00Z", midway),
            range("2026-12-10T11:54:00Z", first_split),
            range(from, midway),
            range(first_split, NOW),
        ]
    );
    assert!(calls.iter().all(|call| call.page == 0));
    assert_eq!(report.counts.inserted, 1);
    assert_eq!(report.counts.skipped, 0, "probe pages are discarded");
    assert_eq!(inspect(&db, "SELECT count(*) FROM paper_fts"), 1);
    error(
        &report,
        "arxiv_request_failed",
        Some(range(first_split, NOW)),
        Some(0),
        None,
    );
    assert_eq!(state(&db, SOURCE).unwrap().status, "failed");
    let (resumed, resumed_calls) = simulate(&db, incremental(), vec![step(&entry_after_cut)]).await;
    assert_eq!(resumed_calls[0].window, range(first_split, NOW));
    assert_eq!(resumed_calls[0].page, 0);
    assert_eq!(resumed.requested_range, Some(range(midway, NOW)));
    assert_eq!(resumed.counts.skipped, 1);
    assert_eq!(state(&db, SOURCE).unwrap().completed_end, Some(unix(NOW)));
}

#[tokio::test(start_paused = true)]
async fn one_minute_overflow_returns_zero_probe_counts_and_keeps_the_window() {
    let (_temp, db) = database_fixture();
    let from = "2026-12-10T11:59:00Z";
    let pending = range(from, NOW);
    seed_state(&db, None, Some(pending));
    let (report, calls) = simulate(
        &db,
        incremental(),
        vec![step(feed(10_001, 0, &many(1, 1_000, from)))],
    )
    .await;
    assert_eq!(calls.len(), 1);
    assert_eq!(
        report.counts.inserted + report.counts.updated + report.counts.skipped,
        0
    );
    assert_eq!(report.pending_window, Some(pending));
    assert!(report.completed_window_end.is_none());
    error(&report, "window_too_large", Some(pending), Some(0), None);
    assert_eq!(inspect(&db, "SELECT count(*) FROM papers"), 0);
}

#[tokio::test(start_paused = true)]
async fn restored_pending_window_rejects_clock_skew_then_resumes_at_equal_upper_bound() {
    let pending = range("2026-12-10T11:59:00Z", "2026-12-10T12:10:00Z");
    for previous in [None, Some(range("2026-12-10T11:35:00Z", NOW))] {
        let (_temp, db) = database_fixture();
        seed_state(&db, previous, Some(pending));
        let before = state(&db, SOURCE).unwrap();
        let (report, calls) = simulate(&db, incremental(), vec![]).await;
        assert!(calls.is_empty());
        assert_eq!(
            json_report(&report),
            json!({"report_version": 1, "mode": "incremental", "source": SOURCE,
            "status": "failed", "requested_range": null, "completed_window_end": previous.map(|_| NOW),
            "pending_window": pending, "inserted": 0, "updated": 0, "skipped": 0,
            "error": {"code": "clock_before_pending_window", "window": pending,
                "page_start": null, "retry_after_seconds": null}})
        );
        assert_eq!(
            state(&db, SOURCE).unwrap(),
            StateRow {
                status: "failed".into(),
                updated_at: unix(NOW) + 37,
                ..before
            }
        );
        let later_clock = || clock() + Duration::from_secs(600);
        let options =
            Options::parse(&["cs.AI".into(), "cs.LG".into()], None, None, later_clock()).unwrap();
        let (resumed, calls) = simulation(
            &db,
            options,
            vec![step(feed(0, 0, ""))],
            Cancellation::default(),
            later_clock,
        )
        .await;
        assert_eq!(resumed.exit_code(), 0);
        assert_eq!(
            resumed.requested_range.unwrap().from,
            previous.map_or(pending.from, |window| window.to)
        );
        assert_eq!(calls[0].window, pending);
        assert_eq!(calls[0].page, 0);
        assert_eq!(state(&db, SOURCE).unwrap().status, "idle");
    }
}

#[tokio::test(start_paused = true)]
async fn invalid_atom_entries_fail_the_entire_page_even_outside_the_filter() {
    let pending = range("2026-12-10T11:59:00Z", NOW);
    let (_temp, db) = database_fixture();
    let previous = range("2026-12-10T11:58:00Z", "2026-12-10T11:59:00Z");
    seed_state(&db, Some(previous), Some(pending));
    let valid_first = entry("2612.00001", "2026-12-10T11:59:33Z");
    let valid_second = entry("2612.00002", NOW);
    let variants = [
        ("<id>http://export.arxiv.org/abs/2612.00002</id>", ""),
        ("</id>", "</id><id>http://arxiv.org/abs/2612.00002</id>"),
        ("</title>", "</title><title>duplicate</title>"),
        ("</summary>", "</summary><summary>duplicate</summary>"),
        (
            "</published>",
            "</published><published>2020-02-29T00:00:00Z</published>",
        ),
        (
            "</updated>",
            "</updated><updated>2026-12-10T12:00:00Z</updated>",
        ),
        (
            "<title> Synthetic &amp; indexed&#x20; title </title>",
            "<title> \t </title>",
        ),
        (
            "<summary> Test <![CDATA[<abstract>]]> summary </summary>",
            "<summary/>",
        ),
        (
            "<updated>2026-12-10T12:00:00Z</updated>",
            "<updated>2026-02-29T12:00:00Z</updated>",
        ),
        (
            "<published>2020-02-29T22:12:00-05:00</published>",
            "<published>2030-01-01T00:00:00Z</published>",
        ),
        ("<name> Writer   One </name>", "<name>   </name>"),
        (
            "<name> Writer   One </name>",
            "<name>First</name><name>Second</name>",
        ),
        ("<name> Writer   One </name>", ""),
        ("term='cs.AI'", "term='cs.AI OR foo'"),
        ("term='cs.AI'", "scheme='arxiv'"),
        ("</entry>", "<a:primary_category term='cs.CL'/></entry>"),
        (
            "</entry>",
            "<a:primary_category term='cs.AI'/><a:primary_category term='cs.LG'/></entry>",
        ),
        ("/abs/2612.00002", "/abs/2612.00002v0"),
        ("/abs/2612.00002", "/abs/2612.00002v-1"),
        ("/abs/2612.00002", "/abs/2612.00002v9223372036854775808"),
        ("/abs/2612.00002", "/abs/2612.002"),
        ("/abs/2612.00002", "/abs/2612.00002?"),
        ("/abs/2612.00002", "/abs/2612.00002#ref"),
        ("/abs/2612.00002", "/api/errors"),
        ("/abs/2612.00002", "/abs/./2612.00002"),
        (
            "http://export.arxiv.org",
            "http://export.arxiv.org.evil.invalid",
        ),
        ("http://export.arxiv.org", "http://user@export.arxiv.org"),
        ("http://export.arxiv.org", "http://@export.arxiv.org"),
        ("http://export.arxiv.org", "http://export.arxiv.org:444"),
        ("http://export.arxiv.org", "ftp://arxiv.org"),
    ];
    for (old, replacement) in variants {
        assert!(valid_second.contains(old), "missing test marker {old}");
        let invalid = valid_second.replacen(old, replacement, 1);
        let (report, _) = simulate(
            &db,
            incremental(),
            vec![step(feed(2, 0, &format!("{valid_first}{invalid}")))],
        )
        .await;
        error(&report, "invalid_atom_entry", Some(pending), Some(0), None);
        assert_eq!(
            report.completed_window_end.as_deref(),
            Some("2026-12-10T11:59:00Z")
        );
        assert_eq!(report.pending_window, Some(pending));
        assert_eq!(
            report.counts.inserted + report.counts.updated + report.counts.skipped,
            0
        );
        assert_eq!(inspect(&db, "SELECT count(*) FROM papers"), 0);
        assert_eq!(inspect(&db, "SELECT count(*) FROM paper_fts"), 0);
    }

    for malformed in [
        "",
        ROOT,
        "<html></html>",
        "<feed/>",
        "<feed xmlns='http://www.w3.org/2005/Atom'><entry></feed>",
        "<feed xmlns='http://www.w3.org/2005/Atom'><unknown>&bogus;</unknown></feed>",
        "<feed xmlns='http://www.w3.org/2005/Atom'><undeclared:entry/></feed>",
        "<feed xmlns='http://www.w3.org/2005/Atom'/><feed xmlns='http://www.w3.org/2005/Atom'/>",
    ] {
        let (report, _) = simulate(&db, incremental(), vec![step(malformed)]).await;
        error(&report, "invalid_atom_xml", Some(pending), Some(0), None);
    }
    let good = feed(1, 0, "<entry><id>https://arxiv.org:443/abs/math.GT/0309136</id><title>Title</title>
        <summary>Summary</summary><published>2020-02-29T00:00:00Z</published><updated>2026-12-10T11:59:05Z</updated></entry>");
    let record = atom::parse(good.as_bytes()).unwrap().papers.pop().unwrap();
    assert_eq!(record.arxiv_id, "math.GT/0309136");
    assert_eq!(record.version, 1);
    assert_eq!(record.abs_url, "https://arxiv.org/abs/math.GT/0309136v1");
    assert_eq!(record.pdf_url, "https://arxiv.org/pdf/math.GT/0309136v1");
    assert!(record.authors.is_empty() && record.categories.is_empty());
    let good = [
        "2026-12-10T11:59:05Z",
        "2026-12-10T12:59:05+01:00",
        "2026-12-10T06:29:05-05:30",
    ];
    for value in good {
        assert_eq!(
            atom::parse(feed(1, 0, &entry("2612.00001", value)).as_bytes())
                .unwrap()
                .papers[0]
                .updated_at,
            unix("2026-12-10T11:59:05Z")
        );
    }
}

#[tokio::test(start_paused = true)]
async fn invalid_opensearch_counts_offsets_and_duplicate_ids_fail_before_writing_that_page() {
    let (_temp, db) = database_fixture();
    let from = "2026-12-10T11:59:00Z";
    let window = range(from, NOW);
    let old = entry("2612.0001", from);
    let one = feed(1, 0, &old);
    for bad in [
        one.replace("<o:totalResults>1</o:totalResults>", ""),
        one.replace(
            "</o:totalResults>",
            "</o:totalResults><o:totalResults>1</o:totalResults>",
        ),
        one.replace("<o:startIndex>0</o:startIndex>", ""),
        one.replace(
            "</o:startIndex>",
            "</o:startIndex><o:startIndex>0</o:startIndex>",
        ),
        one.replace("<o:itemsPerPage>1000</o:itemsPerPage>", ""),
        one.replace(
            "</o:itemsPerPage>",
            "</o:itemsPerPage><o:itemsPerPage>1000</o:itemsPerPage>",
        ),
        one.replace("<o:totalResults>1", "<o:totalResults>-1"),
        one.replace("<o:totalResults>1", "<o:totalResults>1e2"),
        one.replace("<o:startIndex>0", "<o:startIndex>1"),
        one.replace("<o:startIndex>0", "<o:startIndex>-1"),
        one.replace("<o:itemsPerPage>1000", "<o:itemsPerPage>999"),
        one.replace("<o:itemsPerPage>1000", "<o:itemsPerPage>bad"),
        feed(0, 0, &old),
        feed(1, 0, ""),
        feed(1, 0, &format!("{old}{}", entry("2612.0002", from))),
        feed(2, 0, &format!("{old}{}", entry("2612.0001v8", NOW))),
        feed(10_001, 0, ""),
    ] {
        let (report, _) = simulate(&db, backfill(from, NOW), vec![step(bad)]).await;
        error(&report, "invalid_pagination", Some(window), Some(0), None);
        assert_eq!(report.counts.inserted + report.counts.skipped, 0);
        assert_eq!(inspect(&db, "SELECT count(*) FROM papers"), 0);
    }

    let first = feed(1001, 0, &format!("{old}{}", many(10, 999, NOW)));
    for (second, expected_inserted) in [
        (feed(1002, 1000, &many(2_002, 2, from)), 1),
        (feed(1001, 1000, ""), 0),
        (feed(1001, 1000, &entry("2612.0001v2", NOW)), 0),
        (feed(1000, 1000, ""), 0),
        (feed(1001, 1000, &many(2_002, 2, from)), 0),
    ] {
        let (report, calls) =
            simulate(&db, backfill(from, NOW), vec![step(&first), step(second)]).await;
        assert_eq!(calls[1].page, 1_000);
        error(
            &report,
            "invalid_pagination",
            Some(window),
            Some(1000),
            None,
        );
        assert_eq!(report.counts.inserted, expected_inserted);
        assert_eq!(report.counts.skipped, 1_000 - expected_inserted);
        assert_eq!(inspect(&db, "SELECT count(*) FROM papers"), 1);
        assert_eq!(inspect(&db, "SELECT count(*) FROM paper_fts"), 1);
        assert_eq!(db.corpus_generation().unwrap(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn retry_after_and_transport_retries_follow_their_limits() {
    let (_temp, db) = database_fixture();
    let from = "2026-12-10T11:59:00Z";
    let window = range(from, NOW);
    let (success, calls) = simulate(
        &db,
        backfill(from, NOW),
        vec![
            http(StatusCode::TOO_MANY_REQUESTS, Some("300")),
            http(StatusCode::SERVICE_UNAVAILABLE, None),
            Box::new(|| Reply::TransportError),
            step(feed(0, 0, "")),
        ],
    )
    .await;
    assert_eq!(success.exit_code(), 0);
    assert_eq!(
        calls
            .iter()
            .map(|call| call.at.as_secs())
            .collect::<Vec<_>>(),
        [3, 303, 318, 363]
    );
    assert!(
        calls
            .iter()
            .all(|call| call.page == 0 && call.window == window)
    );

    let (exceeded, calls) = simulate(
        &db,
        backfill(from, NOW),
        vec![http(StatusCode::TOO_MANY_REQUESTS, Some("301"))],
    )
    .await;
    assert_eq!(calls.len(), 1);
    error(
        &exceeded,
        "retry_after_too_long",
        Some(window),
        Some(0),
        Some(301),
    );
    let (exhausted, calls) = simulate(
        &db,
        backfill(from, NOW),
        (0..4)
            .map(|_| http(StatusCode::TOO_MANY_REQUESTS, None))
            .collect(),
    )
    .await;
    error(
        &exhausted,
        "arxiv_request_failed",
        Some(window),
        Some(0),
        Some(30),
    );
    assert_eq!(
        calls
            .iter()
            .map(|call| call.at.as_secs())
            .collect::<Vec<_>>(),
        [3, 33, 63, 93]
    );
    let (failed, calls) = simulate(
        &db,
        backfill(from, NOW),
        (0..4)
            .map(|_| Box::new(|| Reply::TransportError) as Step)
            .collect(),
    )
    .await;
    error(&failed, "arxiv_request_failed", Some(window), Some(0), None);
    assert_eq!(
        calls
            .iter()
            .map(|call| call.at.as_secs())
            .collect::<Vec<_>>(),
        [3, 8, 23, 68]
    );

    let now = || clock() + Duration::from_millis(250);
    let date = httpdate::fmt_http_date(clock() + Duration::from_secs(7));
    let old_date = httpdate::fmt_http_date(clock() - Duration::from_secs(7));
    let (dated, calls) = simulation(
        &db,
        backfill(from, NOW),
        vec![
            http(StatusCode::TOO_MANY_REQUESTS, Some(&date)),
            http(StatusCode::TOO_MANY_REQUESTS, Some(&old_date)),
            step(feed(0, 0, "")),
        ],
        Cancellation::default(),
        now,
    )
    .await;
    assert_eq!(dated.exit_code(), 0);
    assert_eq!(
        calls
            .iter()
            .map(|call| call.at.as_secs())
            .collect::<Vec<_>>(),
        [3, 10, 13]
    );

    let script = Script::new(vec![step(feed(0, 0, ""))]);
    let (start, calls) = (script.start, Arc::clone(&script.calls));
    tokio::time::advance(Duration::from_millis(1_250)).await;
    let config_interval = 7_250;
    let result = run(
        Arc::clone(&db),
        backfill(from, NOW),
        Requester::new(script, config_interval, start),
        clock,
        Cancellation::default(),
    )
    .await;
    assert_eq!(result.exit_code(), 0);
    assert_eq!(
        calls.lock().unwrap()[0].at,
        Duration::from_millis(config_interval)
    );
}

#[tokio::test(start_paused = true)]
async fn cancellation_interrupts_throttle_network_or_retry_without_changing_pending_watermark() {
    for when in [
        Duration::from_secs(1),
        Duration::from_secs(4),
        Duration::from_secs(5),
    ] {
        let (_temp, db) = database_fixture();
        let cancel = Cancellation::default();
        let mut steps = Vec::new();
        match when.as_secs() {
            1 => {}
            4 => steps.push(Box::new(|| Reply::Pending) as Step),
            _ => steps.push(http(StatusCode::TOO_MANY_REQUESTS, Some("30"))),
        }
        let set_cancel = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(when).await;
            set_cancel.request();
        });
        let (report, calls) = simulation(&db, incremental(), steps, cancel, clock).await;
        assert_eq!(report.exit_code(), 130);
        assert_eq!(calls.len(), usize::from(when.as_secs() > 3));
        let pending = range("2026-12-03T12:00:00Z", NOW);
        assert_eq!(
            json_report(&report),
            json!({"report_version": 1, "mode": "incremental", "source": SOURCE,
            "status": "cancelled", "requested_range": pending, "completed_window_end": null, "pending_window": pending,
            "inserted": 0, "updated": 0, "skipped": 0, "error": null})
        );
        assert_eq!(state(&db, SOURCE).unwrap().status, "cancelled");
    }
}

fn cancellation_trigger(db: &Db, trigger: &str, cancel: Cancellation) {
    db.write_tx(|conn| {
        conn.create_scalar_function("test_cancel", 0, FunctionFlags::SQLITE_UTF8, move |_| {
            cancel.request();
            Ok(0i64)
        })?;
        conn.execute_batch(trigger)?;
        Ok(())
    })
    .unwrap();
}

#[tokio::test(start_paused = true)]
async fn cancellation_during_page_commit_counts_the_page_but_restarts_the_window() {
    let (_temp, db) = database_fixture();
    let cancel = Cancellation::default();
    let entryset = [
        entry("2612.0001", "2026-12-10T11:59:01Z"),
        entry("2612.0002", "2026-12-10T11:59:02Z"),
    ]
    .concat();
    let page = feed(2, 0, &entryset);
    cancellation_trigger(
        &db,
        "CREATE TRIGGER cancellation BEFORE INSERT ON papers
        WHEN new.arxiv_id='2612.0001' BEGIN SELECT test_cancel(); END",
        cancel.clone(),
    );
    let (report, _) = simulation(&db, incremental(), vec![step(&page)], cancel, clock).await;
    let pending = report.requested_range.unwrap();
    assert_eq!(report.exit_code(), 130);
    assert!(report.completed_window_end.is_none());
    assert_eq!(report.pending_window, Some(pending));
    assert_eq!(report.counts.inserted, 2);
    assert_eq!(inspect(&db, "SELECT count(*) FROM papers"), 2);
    assert_eq!(inspect(&db, "SELECT count(*) FROM paper_fts"), 2);
    assert_eq!(db.corpus_generation().unwrap(), 1);
    let (report, calls) = simulate(&db, incremental(), vec![step(page)]).await;
    assert_eq!(calls[0].page, 0);
    assert_eq!(calls[0].window, pending);
    assert_eq!(report.pending_window, None);
    assert_eq!((report.counts.inserted, report.counts.skipped), (0, 2));
    assert_eq!(db.corpus_generation().unwrap(), 1);
}

#[tokio::test(start_paused = true)]
async fn cancellation_during_watermark_or_final_status_preserves_the_new_watermark() {
    for predicate in [
        "new.completed_window_end IS NOT old.completed_window_end",
        "new.state = 'idle'",
    ] {
        let (_temp, db) = database_fixture();
        let cancel = Cancellation::default();
        let sql = format!(
            "CREATE TRIGGER cancellation BEFORE UPDATE ON ingest_state WHEN {predicate}
            BEGIN SELECT test_cancel(); END"
        );
        cancellation_trigger(&db, &sql, cancel.clone());
        let (report, _) = simulation(
            &db,
            incremental(),
            vec![step(feed(0, 0, ""))],
            cancel,
            clock,
        )
        .await;
        assert_eq!(report.exit_code(), 130);
        assert!(report.error.is_none());
        assert!(report.pending_window.is_none());
        assert_eq!(report.completed_window_end.as_deref(), Some(NOW));
        assert_eq!(state(&db, SOURCE).unwrap().status, "cancelled");
        assert_eq!(state(&db, SOURCE).unwrap().completed_end, Some(unix(NOW)));
        let (report, calls) = simulate(&db, incremental(), vec![]).await;
        assert!(calls.is_empty());
        assert_eq!(report.status, "completed");
    }
}

#[tokio::test(start_paused = true)]
async fn split_restarts_after_dropping_the_round_between_window_state_commits() {
    let (_temp, db) = database_fixture();
    let logical_start = "2026-12-10T11:55:00Z";
    let midpoint = "2026-12-10T11:57:00Z";
    let left_actual = "2026-12-10T11:54:00Z";
    seed_state(
        &db,
        Some(range("2026-12-10T11:10:00Z", logical_start)),
        None,
    );
    let calls_to_clock = Arc::new(AtomicUsize::new(0));
    let before_next_window_write = Arc::clone(&calls_to_clock);
    let abrupt_stop = tokio::spawn(async move {
        simulation(
            &db,
            incremental(),
            vec![
                step(feed(10_001, 0, &many(1, 1_000, logical_start))),
                step(feed(0, 0, "")),
            ],
            Cancellation::default(),
            || {
                // Clock calls occur on running, the parent pending, the left
                // pending, and the left completion. Terminate before the
                // right pending write so no round finalizer can run.
                assert_ne!(
                    before_next_window_write.fetch_add(1, Ordering::Relaxed),
                    4,
                    "test abrupt termination"
                );
                clock()
            },
        )
        .await
    });
    // Open a new process-equivalent handle after the interrupted one is gone.
    assert!(abrupt_stop.await.unwrap_err().is_panic());
    let db = Arc::new(Db::open_path(&_temp.path().join("fetch.db"), 1).unwrap());
    let checkpoint = state(&db, SOURCE).unwrap();
    assert_eq!(checkpoint.status, "running");
    assert_eq!(checkpoint.completed_start, Some(unix(logical_start)));
    assert_eq!(checkpoint.completed_end, Some(unix(midpoint)));
    assert_eq!(checkpoint.pending_from, None);
    assert_eq!(checkpoint.pending_to, None);
    let (resumed, calls) = simulate(&db, incremental(), vec![step(feed(0, 0, ""))]).await;
    assert_eq!(calls[0].window, range("2026-12-10T11:56:00Z", NOW));
    assert_eq!(calls[0].page, 0);
    assert_ne!(calls[0].window, range(left_actual, NOW));
    assert_eq!(resumed.requested_range, Some(range(midpoint, NOW)));
    assert_eq!(resumed.completed_window_end.as_deref(), Some(NOW));
}

#[tokio::test(start_paused = true)]
async fn second_page_sqlite_fault_keeps_the_first_page_and_rolls_back_the_batch() {
    let (_temp, db) = database_fixture();
    let from = "2026-12-10T11:59:00Z";
    let pending = range(from, NOW);
    seed_state(&db, None, Some(pending));
    db.write_tx(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER test_failure BEFORE INSERT ON papers
            WHEN new.arxiv_id = '2612.01002' BEGIN SELECT RAISE(ABORT, 'test page fault'); END",
        )?;
        Ok(())
    })
    .unwrap();
    let first = feed(
        1002,
        0,
        &format!("{}{}", entry("2612.00001", from), many(2, 999, NOW)),
    );
    let next = feed(1002, 1000, &many(1001, 2, from));
    let (failed, calls) = simulate(&db, incremental(), vec![step(&first), step(&next)]).await;
    assert_eq!(calls[1].page, 1000);
    error(&failed, "database_error", Some(pending), Some(1000), None);
    assert_eq!((failed.counts.inserted, failed.counts.skipped), (1, 999));
    assert_eq!(failed.pending_window, Some(pending));
    assert_eq!(inspect(&db, "SELECT count(*) FROM papers"), 1);
    assert_eq!(inspect(&db, "SELECT count(*) FROM paper_fts"), 1);
    assert_eq!(inspect(&db, "SELECT count(*) FROM paper_authors"), 2);
    assert_eq!(inspect(&db, "SELECT count(*) FROM paper_categories"), 2);
    assert_eq!(db.corpus_generation().unwrap(), 1);
    db.write_tx(|conn| {
        conn.execute("DROP TRIGGER test_failure", [])?;
        Ok(())
    })
    .unwrap();
    let (resumed, calls) = simulate(&db, incremental(), vec![step(first), step(next)]).await;
    assert_eq!(calls[0].page, 0);
    assert_eq!((resumed.counts.inserted, resumed.counts.skipped), (2, 1000));
    assert_eq!(resumed.completed_window_end.as_deref(), Some(NOW));
    assert_eq!(db.corpus_generation().unwrap(), 2);
}

#[tokio::test]
async fn reqwest_encodes_the_atom_query_and_never_follows_a_redirect() {
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    let (_temp, db) = database_fixture();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let endpoint = format!("{origin}/api/query");
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let request = read_http_request(&mut stream).await;
        assert!(request.starts_with("GET /api/query?"));
        let target = request.split_whitespace().nth(1).unwrap();
        let received_url = reqwest::Url::parse(&format!("{origin}{target}")).unwrap();
        let query = received_url
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(
            query["search_query"],
            "(cat:cs.AI OR cat:cs.LG) AND lastUpdatedDate:[202612101159 TO 202612101200]"
        );
        assert_eq!(query["start"], "0");
        assert_eq!(query["max_results"], "1000");
        assert_eq!(query["sortBy"], "lastUpdatedDate");
        assert_eq!(query["sortOrder"], "descending");
        stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        drop(stream);
        assert!(
            tokio::time::timeout(Duration::from_millis(300), listener.accept())
                .await
                .is_err(),
            "redirect was followed"
        );
    });
    let transport = HttpTransport::with_endpoint(&endpoint, Duration::from_secs(2), false).unwrap();
    let from = "2026-12-10T11:59:00Z";
    let report = run(
        db,
        backfill(from, NOW),
        Requester::new(transport, 1, Instant::now() - Duration::from_secs(3)),
        clock,
        Cancellation::default(),
    )
    .await;
    error(
        &report,
        "arxiv_request_failed",
        Some(range(from, NOW)),
        Some(0),
        None,
    );
    server.await.unwrap();
}

#[tokio::test]
async fn reqwest_attempt_timeout_includes_reading_the_response_body() {
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let (wrote_headers, headers_sent) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        read_http_request(&mut stream).await;
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10000\r\n\r\n<feed>")
            .await
            .unwrap();
        wrote_headers.send(()).unwrap();
        std::future::pending::<()>().await;
        drop(stream);
    });
    let mut transport = HttpTransport::with_endpoint(
        &format!("http://{address}/api/query"),
        Duration::from_millis(300),
        false,
    )
    .unwrap();
    let request = Request {
        categories: &["cs.LG".into()],
        window: range("2026-12-10T11:59:00Z", NOW),
        start: 0,
    };
    let result = transport.send(&request).await;
    assert!(headers_sent.await.is_ok());
    // Timeout errors after the 200 headers use the same transport error path
    // tested above for 5/15/45 second retries.
    assert!(
        matches!(result, Err(error) if error.contains("decoding response body") || error.contains("request or response body") || error.contains("operation timed out"))
    );
    server.abort();
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> String {
    use tokio::io::AsyncReadExt;

    let mut received = Vec::new();
    while !received.ends_with(b"\r\n\r\n") {
        received.push(stream.read_u8().await.unwrap());
    }
    String::from_utf8(received).unwrap()
}
