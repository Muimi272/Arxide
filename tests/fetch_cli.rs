//! Normal CLI startup, reports, locking, and Unix signal handling for fetch.

mod common;

use std::path::Path;
use std::process::{Command, Output};

use arxide::db::{TaskLock, TaskLockKind};
use common::TempDb;
use rusqlite::params;
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const SOURCE: &str = "arxiv:cat:cs.AI,cs.LG";

fn cli(dir: &Path, db: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arxide"));
    command
        .current_dir(dir)
        .env_clear()
        .env("DATA_DIR", dir)
        .env("DATABASE_PATH", db)
        .env("ARXIV_CATEGORIES", "cs.LG, cs.AI, cs.LG")
        .env("ARXIDE_LOG_FORMAT", "json")
        .arg("fetch");
    command
}

fn assert_exit(output: &Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.stderr.is_empty());
}

fn report(output: &Output, code: i32) -> Value {
    assert_exit(output, code);
    assert_eq!(
        output.stdout.iter().filter(|&&byte| byte == b'\n').count(),
        1
    );
    assert!(output.stdout.ends_with(b"\n"));
    serde_json::from_slice(&output.stdout).unwrap()
}

fn check_failure(output: &Output, code: i32) {
    assert_exit(output, code);
    assert!(output.stdout.is_empty());
}

fn timestamp(value: &str) -> i64 {
    OffsetDateTime::parse(value, &Rfc3339)
        .unwrap()
        .unix_timestamp()
}

#[test]
fn startup_preflight_keeps_stdout_empty_and_surfaces_validation_lock_and_schema_codes() {
    let db = TempDb::new();
    for args in [
        vec!["--from", "2000-01-01T00:00:00Z"],
        vec!["--to", "2000-01-01T00:00:00Z"],
        vec![
            "--from",
            "2000-01-01T00:00:20Z",
            "--to",
            "2000-01-02T00:00:00Z",
        ],
        vec![
            "--from",
            "2000-01-01T00:00:00Z",
            "--to",
            "2999-01-02T00:00:00Z",
        ],
    ] {
        check_failure(&cli(db.dir(), db.path()).args(args).output().unwrap(), 2);
    }
    for categories in ["", "cs.AI:NOT", " , "] {
        check_failure(
            &cli(db.dir(), db.path())
                .env("ARXIV_CATEGORIES", categories)
                .output()
                .unwrap(),
            2,
        );
    }
    let lock = TaskLock::acquire(db.dir(), TaskLockKind::Fetch).unwrap();
    check_failure(&cli(db.dir(), db.path()).output().unwrap(), 4);
    let mut backfill = cli(db.dir(), db.path());
    backfill.args([
        "--from",
        "2000-01-01T00:00:00Z",
        "--to",
        "2000-01-02T00:00:00Z",
    ]);
    check_failure(&backfill.output().unwrap(), 4);
    let missing = db.dir().join("missing.db");
    check_failure(&cli(db.dir(), &missing).output().unwrap(), 5);
    assert!(!missing.exists());
    let malformed = db.dir().join("invalid.db");
    std::fs::write(&malformed, b"This is not a database").unwrap();
    check_failure(&cli(db.dir(), &malformed).output().unwrap(), 1);
    drop(lock);
    assert_eq!(common::count_rows(db.db(), "ingest_state"), 0);
}

#[test]
fn empty_and_clock_skew_reports_use_stdout_and_log_to_stderr() {
    let db = TempDb::new();
    let completed = "2998-12-31T23:59:00Z";
    db.db().write_tx(|conn| {
        conn.execute("INSERT INTO ingest_state(source, state, completed_window_start, completed_window_end,
            last_success_at, updated_at) VALUES (?1, 'running', ?2, ?3, ?4, ?4)",
            params![SOURCE, timestamp(completed) - 60, timestamp(completed), 1])?;
        Ok(())
    }).unwrap();
    // A first-send interval of an hour proves the empty run never enters the
    // throttle. No publisher or network calls are needed to finish it.
    let run = || {
        cli(db.dir(), db.path())
            .env("ARXIV_MIN_INTERVAL_MS", "3600000")
            .output()
            .unwrap()
    };
    assert_eq!(
        report(&run(), 0),
        json!({"report_version": 1, "mode": "incremental", "source": SOURCE,
        "status": "completed", "requested_range": null, "completed_window_end": completed,
        "pending_window": null, "inserted": 0, "updated": 0, "skipped": 0, "error": null})
    );
    let pending_to = "2999-01-01T00:00:00Z";
    db.db()
        .write_tx(|conn| {
            conn.execute(
                "UPDATE ingest_state SET pending_window_start = ?1, pending_window_end = ?2",
                [timestamp(completed), timestamp(pending_to)],
            )?;
            Ok(())
        })
        .unwrap();
    let skew = run();
    assert_eq!(
        report(&skew, 1),
        json!({"report_version": 1, "mode": "incremental", "source": SOURCE,
        "status": "failed", "requested_range": null, "completed_window_end": completed,
        "pending_window": {"from": completed, "to": pending_to}, "inserted": 0, "updated": 0, "skipped": 0,
        "error": {"code": "clock_before_pending_window", "window": {"from": completed, "to": pending_to},
            "page_start": null, "retry_after_seconds": null}})
    );
    let logs = String::from_utf8(skew.stderr).unwrap();
    assert!(logs.contains("clock_before_pending_window"));
    assert!(!logs.contains(pending_to));
}

#[cfg(unix)]
#[test]
fn sigterm_writes_one_cancelled_report_and_leaves_the_pending_window_for_retry() {
    use std::{
        process::Stdio,
        thread,
        time::{Duration, Instant},
    };

    let db = TempDb::new();
    let mut child = cli(db.dir(), db.path())
        .env("ARXIV_MIN_INTERVAL_MS", "3600000")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let pending = loop {
        let state = db
            .db()
            .read(|connection| {
                use rusqlite::OptionalExtension;
                Ok(connection
                    .query_row(
                        "SELECT pending_window_start, pending_window_end FROM ingest_state
                WHERE source = ?1 AND state = 'running' AND pending_window_end IS NOT NULL",
                        [SOURCE],
                        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                    )
                    .optional()?)
            })
            .unwrap();
        if let Some(pending) = state {
            break pending;
        }
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!(
                "fetch never saved a pending window: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        thread::sleep(Duration::from_millis(20));
    };
    let signal = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(signal.success());
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline + Duration::from_secs(5) {
            let _ = child.kill();
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    let report = report(&output, 130);
    let rfc3339 = |timestamp| {
        OffsetDateTime::from_unix_timestamp(timestamp)
            .unwrap()
            .format(&Rfc3339)
            .unwrap()
    };
    let range = json!({"from": rfc3339(pending.0), "to": rfc3339(pending.1)});
    assert_eq!(
        report,
        json!({"report_version": 1, "mode": "incremental", "source": SOURCE,
        "status": "cancelled", "requested_range": range, "completed_window_end": null,
        "pending_window": range, "inserted": 0, "updated": 0, "skipped": 0, "error": null})
    );
    assert_eq!(
        db.db()
            .read(|conn| Ok(conn.query_row(
                "SELECT state FROM ingest_state WHERE source = ?1",
                [SOURCE],
                |row| row.get::<_, String>(0)
            )?))
            .unwrap(),
        "cancelled"
    );
}
