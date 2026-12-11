//! HTTP smoke test against the real server on `127.0.0.1:0`: the two health
//! endpoints, the start page, the JSON error response, graceful shutdown and
//! the instance lock.

mod common;

use std::sync::Arc;

use arxide::db::InstanceLock;
use arxide::web::server;

use common::{http_get, migrate_database, web_config};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_server_answers_health_and_start_page_then_stops_cleanly() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let config = Arc::new(web_config(directory.path(), &[]));
    migrate_database(&config);
    let server = server::prepare(Arc::clone(&config))
        .await
        .expect("prepare the server");
    let addr = server.local_addr();
    assert_eq!(addr.ip().to_string(), "127.0.0.1");
    assert_ne!(addr.port(), 0);

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(server.run(async move {
        let _ = shutdown_rx.await;
    }));

    let live = http_get(addr, "/health/live").await;
    assert_eq!(live.status, 200);
    assert_eq!(
        live.header("content-type").expect("content type"),
        "application/json"
    );
    assert_eq!(live.body.trim(), "{\"status\":\"live\"}");
    assert_eq!(live.header("cache-control"), Some("no-store"));

    let ready = http_get(addr, "/health/ready").await;
    assert_eq!(ready.status, 200);
    assert_eq!(
        ready.header("content-type").expect("content type"),
        "application/json"
    );
    assert_eq!(ready.header("cache-control"), Some("no-store"));
    let body: serde_json::Value = serde_json::from_str(&ready.body).expect("json body");
    assert_eq!(body["status"], "ready");
    assert_eq!(body["mode"], "backend");
    assert!(body["schema_version"].as_i64().expect("schema version") >= 1);
    assert_eq!(body["corpus_generation"], 0);
    assert_eq!(body["checks"]["schema_current"], true);
    assert_eq!(body["checks"]["fts5_available"], true);
    assert_eq!(body["checks"]["foreign_keys_on"], true);
    assert_eq!(body["checks"]["writable"], true);
    assert_eq!(body["checks"]["instance_lock"], true);
    assert!(
        !ready.body.contains("arxide.db")
            && !ready.body.contains(&config.data_dir.display().to_string()),
        "the readiness body must not leak the database path: {}",
        ready.body
    );
    assert!(!ready.body.contains("instance_id"));

    let page = http_get(addr, "/").await;
    assert_eq!(page.status, 200);
    assert_eq!(
        page.header("content-type").expect("content type"),
        "text/html; charset=utf-8"
    );
    assert_eq!(page.header("cache-control"), Some("no-store"));
    assert!(page.body.contains("<h1>Papers</h1>"));
    assert!(page.body.contains("No papers on this page."));
    assert!(page.body.contains("/static/style.css"));
    assert!(!page.body.contains("<script"));
    assert!(!page.body.contains("http://") && !page.body.contains("https://"));

    let missing = http_get(addr, "/papers").await;
    assert_eq!(missing.status, 404);
    assert_eq!(
        missing.header("content-type").expect("content type"),
        "application/json"
    );
    let error: serde_json::Value = serde_json::from_str(&missing.body).expect("json error body");
    assert_eq!(error["error"]["code"], "not_found");
    assert!(error["error"]["message"].is_string());

    shutdown_tx.send(()).expect("send the shutdown signal");
    handle
        .await
        .expect("server task")
        .expect("the server must stop cleanly");

    InstanceLock::acquire(&config.data_dir).expect("the instance lock must be released");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preview_mode_is_reported_by_readiness() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let config = Arc::new(web_config(
        directory.path(),
        &[("ENABLE_PREVIEW_MODE", "true")],
    ));
    migrate_database(&config);
    let server = server::prepare(Arc::clone(&config))
        .await
        .expect("prepare the server");
    let addr = server.local_addr();

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = tokio::spawn(server.run(async move {
        let _ = shutdown_rx.await;
    }));

    let ready = http_get(addr, "/health/ready").await;
    assert_eq!(ready.status, 200);
    let body: serde_json::Value = serde_json::from_str(&ready.body).expect("json body");
    assert_eq!(body["mode"], "preview");

    shutdown_tx.send(()).expect("send the shutdown signal");
    handle
        .await
        .expect("server task")
        .expect("the server must stop cleanly");
}

#[tokio::test]
async fn a_second_serve_on_the_same_data_directory_fails_with_the_lock_error() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let config = Arc::new(web_config(directory.path(), &[]));
    migrate_database(&config);

    let first = server::prepare(Arc::clone(&config))
        .await
        .expect("first serve");

    let err = server::prepare(Arc::clone(&config))
        .await
        .expect_err("the second serve must fail");
    assert_eq!(err.code(), "instance_locked");

    drop(first);
    server::prepare(Arc::clone(&config))
        .await
        .expect("serve after the first instance stopped");
}

#[tokio::test]
async fn a_second_serve_needs_both_a_distinct_data_directory_and_database() {
    let first_dir = tempfile::tempdir().unwrap();
    let second_dir = tempfile::tempdir().unwrap();
    let first_config = Arc::new(web_config(first_dir.path(), &[]));
    migrate_database(&first_config);
    let first = server::prepare(first_config.clone()).await.unwrap();

    let mut second_config = web_config(second_dir.path(), &[("ENABLE_PREVIEW_MODE", "true")]);
    second_config.database_path = first_config
        .database_path
        .parent()
        .unwrap()
        .join(".")
        .join("arxide.db");
    let error = server::prepare(Arc::new(second_config)).await.unwrap_err();
    assert_eq!(error.code(), "instance_locked");
    assert_eq!(error.exit_code(), 4);

    let preview_config = Arc::new(web_config(
        second_dir.path(),
        &[("ENABLE_PREVIEW_MODE", "true")],
    ));
    migrate_database(&preview_config);
    let preview = server::prepare(preview_config).await.unwrap();
    assert!(!first.state().config.enable_preview_mode);
    assert!(preview.state().config.enable_preview_mode);

    drop(first);
    server::prepare(first_config).await.unwrap();
}
