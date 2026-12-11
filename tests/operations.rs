//! Exercise administrator diagnostics and maintenance command isolation.

mod common;

use std::process::Command;
use std::time::Duration;

use arxide::web::router;
use arxide::web::session::SessionKeyRing;
use axum::http::{StatusCode, header};
use common::{TempDb, sample_paper, session_cookie_headers, web_config, web_state};
use rusqlite::Connection;
use serde_json::Value;
use tokio::net::TcpListener;

#[tokio::test]
async fn operational_diagnostics_are_admin_only_redacted_and_read_only() {
    let directory = tempfile::tempdir().unwrap();
    let config = web_config(
        directory.path(),
        &[
            ("TRUSTED_PROXY_CIDRS", "127.0.0.1/32"),
            ("TRUSTED_PROXY_ISSUER", "operators"),
            ("TRUSTED_PROXY_ADMIN_SUBJECTS", "operator"),
            ("LLM_ENABLED", "false"),
            ("MAIL_ENABLED", "true"),
            ("MAIL_SMTP_PASSWORD", "synthetic-diagnostics-secret"),
            ("THUMBS_ENABLED", "true"),
            ("THUMBS_PDFTOPPM", "unconfigured-check"),
        ],
    );
    let (state, db) = web_state(config, SessionKeyRing::ephemeral().unwrap());
    db.write_tx(|connection| {
        connection.execute_batch(
            "INSERT INTO users (user_id, issuer, subject, username, email, created_at)
                VALUES (1, 'operators', 'operator', 'operator', 'private-operator@example.test', 0),
                       (2, 'operators', 'reader', 'reader', NULL, 0);
             INSERT INTO ingest_state (source, state, last_success_at, updated_at, pending_window_start, pending_window_end)
                VALUES ('arxiv:cat:cs.AI,cs.CL,cs.CV,cs.LG,cs.NE,cs.RO', 'failed', 15, 20, 16, 19);
             INSERT INTO mail_digest_jobs (user_id, window_start, window_end, papers_json, state, created_at, updated_at)
                VALUES (1, 1, 2, '[]', 'failed', 5, 6);",
        )?;
        Ok(())
    }).unwrap();
    arxide::db::fts::record_audit(&db, &arxide::db::fts::audit(&db).unwrap());
    let session = |user| {
        let id = state
            .sessions
            .create_for_user(user, Duration::from_secs(60))
            .unwrap();
        session_cookie_headers(&state.sessions.sign_cookie(&id))
    };
    let admin = session(1);
    let reader = session(2);
    let observer = Connection::open(db.path()).unwrap();
    let version = || {
        observer
            .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let before = version();
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let url = format!(
        "http://{}/health/diagnostics",
        listener.local_addr().unwrap()
    );
    let task = tokio::spawn(async move { axum::serve(listener, router(state)).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let anonymous = client.get(&url).send().await.unwrap();
    let regular = client.get(&url).headers(reader).send().await.unwrap();
    assert_eq!(anonymous.status(), StatusCode::NOT_FOUND);
    assert_eq!(regular.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        anonymous.text().await.unwrap(),
        regular.text().await.unwrap()
    );
    let response = client.get(&url).headers(admin).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert!(!response.headers().contains_key(header::SET_COOKIE));
    let body = response.text().await.unwrap();
    for canary in [
        "private-operator@example.test",
        "synthetic-diagnostics-secret",
        "unconfigured-check",
        "operators",
        "arxiv:cat:",
        "arxide.db",
    ] {
        assert!(!body.contains(canary));
    }
    let json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["mode"], "backend");
    assert_eq!(json["fetch"]["state"], "failed");
    assert_eq!(json["fetch"]["last_success_at"], 15);
    assert_eq!(json["fetch"]["pending_window"], true);
    assert_eq!(json["fts"]["audit"]["state"], "clean");
    assert!(json["fts"]["rebuild"].is_null());
    assert_eq!(json["ai"]["queue"]["utc_day_calls"], 0);
    assert_eq!(json["mail"]["status"], "smtp_unconfigured");
    assert_eq!(json["mail"]["queue"]["failed"], 1);
    assert_eq!(json["thumbnails"]["status"], "renderer_unconfigured");
    assert_eq!(json["recommendations"]["status"], "pending");
    assert!(json["sqlite"]["busy_or_locked_since_start"].is_u64());
    assert_eq!(version(), before);
    task.abort();
}

#[test]
fn index_operations_keep_their_reports_when_recording_diagnostics_fails() {
    let db = TempDb::new();
    db.db()
        .write(|tx| tx.upsert_paper(&sample_paper("2401.00001")))
        .unwrap();
    db.db()
        .write_tx(|connection| {
            connection.execute_batch(
                "CREATE TRIGGER reject_operation_diagnostics BEFORE INSERT ON fts_operations
             BEGIN SELECT RAISE(ABORT, 'synthetic-private-diagnostic-failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    let invoke = |action| {
        let output = Command::new(env!("CARGO_BIN_EXE_arxide"))
            .current_dir(db.dir())
            .env_clear()
            .env("DATA_DIR", db.dir())
            .env("DATABASE_PATH", db.path())
            .args(["index", action])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("FTS diagnostics could not be saved"));
        assert!(!stderr.contains("synthetic-private-diagnostic-failure"));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    assert_eq!(invoke("audit")["status"], "clean");
    assert_eq!(invoke("rebuild")["rebuilt_rows"], 1);
    assert!(arxide::db::fts::audit(db.db()).unwrap().is_clean());
    assert_eq!(common::corpus_generation(db.db()), 1);
    assert_eq!(common::count_rows(db.db(), "fts_operations"), 0);
}
