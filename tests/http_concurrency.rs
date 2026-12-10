//! Concurrency: 20 concurrent readiness reads while two background writers use
//! [`Db::write_tx`]. No unexpected 5xx, every response is 200 or a legitimate
//! 503, and every background write succeeds.

mod common;

use std::sync::Arc;
use std::time::Duration;

use arxide::web::server;

use common::{HttpResponse, count_rows, http_get, migrate_database, web_config};

const CONCURRENT_READS: usize = 20;
const WRITERS: i64 = 2;
const WRITES_PER_WRITER: i64 = 20;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_readiness_requests_survive_background_writers() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let config = Arc::new(web_config(directory.path(), &[]));
    migrate_database(&config);
    let server = server::prepare(Arc::clone(&config))
        .await
        .expect("prepare the server");
    let addr = server.local_addr();
    let db = Arc::clone(&server.state().db);

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(server.run(async move {
        let _ = shutdown_rx.await;
    }));

    let mut writers = Vec::new();
    for writer in 0..WRITERS {
        let db = Arc::clone(&db);
        writers.push(tokio::task::spawn_blocking(move || {
            for round in 0..WRITES_PER_WRITER {
                let user_id = writer * WRITES_PER_WRITER + round + 1;
                db.write_tx(|connection| {
                    connection.execute(
                        "INSERT INTO users (user_id, issuer, subject, username, created_at)
                         VALUES (?1, 'trusted-proxy', ?2, 'user', 1)",
                        rusqlite::params![user_id, format!("subject-{user_id}")],
                    )?;
                    connection.execute(
                        "INSERT INTO tags (tag_id, user_id, name, created_at)
                         VALUES (?1, ?1, 'todo', 1)",
                        [user_id],
                    )?;
                    Ok(())
                })
                .expect("background write");
                std::thread::sleep(Duration::from_millis(2));
            }
        }));
    }

    let mut reads = Vec::with_capacity(CONCURRENT_READS);
    for _ in 0..CONCURRENT_READS {
        reads.push(tokio::spawn(async move {
            http_get(addr, "/health/ready").await
        }));
    }

    let mut responses = Vec::with_capacity(CONCURRENT_READS);
    for read in reads {
        responses.push(read.await.expect("read task"));
    }
    for writer in writers {
        writer.await.expect("writer task");
    }

    for response in &responses {
        assert!(
            response.status == 200 || response.status == 503,
            "unexpected status {}",
            response.status
        );
        assert!(
            response.status < 500 || response.status == 503,
            "unexpected 5xx status {}",
            response.status
        );
        assert_legitimate_body(response);
    }

    assert_eq!(
        count_rows(&db, "users"),
        WRITERS * WRITES_PER_WRITER,
        "every background write must commit"
    );
    assert_eq!(count_rows(&db, "tags"), WRITERS * WRITES_PER_WRITER);
    assert_eq!(common::corpus_generation(&db), 0);

    shutdown_tx.send(()).expect("send the shutdown signal");
    handle
        .await
        .expect("server task")
        .expect("the server must stop cleanly");
}

fn assert_legitimate_body(response: &HttpResponse) {
    let body: serde_json::Value =
        serde_json::from_str(&response.body).expect("readiness must answer with json");
    let checks = body["checks"].as_object().expect("checks object");
    let all_green = checks.values().all(|passed| passed == true);
    if response.status == 200 {
        assert_eq!(body["status"], "ready");
        assert!(all_green, "a 200 response must report every check as green");
    } else {
        assert_eq!(body["status"], "not_ready");
        assert!(
            !all_green,
            "a 503 response must report at least one failed check"
        );
    }
}
