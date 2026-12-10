//! Feature build CLI, its report, and the shared task lock.

mod common;

use std::process::{Command, Output};

use arxide::db::{TaskLock, TaskLockKind};
use serde_json::Value;

#[test]
fn features_cli_requires_schema_and_uses_the_task_lock() {
    let empty = tempfile::tempdir().unwrap();
    let failed = command(empty.path());
    assert_eq!(failed.status.code(), Some(5));
    assert!(failed.stdout.is_empty());
    assert!(!empty.path().join("arxide.db").exists());

    let temp = common::TempDb::new();
    let lock = TaskLock::acquire(temp.dir(), TaskLockKind::Features).unwrap();
    let locked = command(temp.dir());
    assert_eq!(locked.status.code(), Some(4));
    assert!(locked.stdout.is_empty());
    drop(lock);
    assert_eq!(report(temp.dir())["status"], "built");
}

#[test]
fn persisted_cli_output_is_idempotent_and_corruption_is_recoverable() {
    let temp = common::TempDb::new();
    let first = report(temp.dir());
    for (field, value) in [
        ("papers", 0),
        ("terms", 0),
        ("nonzero", 0),
        ("generation", 0),
        ("format_version", 1),
    ] {
        assert_eq!(first[field], value);
    }
    assert_eq!(first["status"], "built");
    let name = || {
        temp.db()
            .read(|connection| {
                Ok(connection.query_row(
                    "SELECT path FROM derived_artifacts WHERE kind = 'tfidf'",
                    [],
                    |row| row.get::<_, String>(0),
                )?)
            })
            .unwrap()
    };
    let original = name();
    assert_eq!(report(temp.dir())["status"], "current");
    assert_eq!(name(), original);
    let original = temp.dir().join("features").join(original);
    assert_eq!(first["bytes"], std::fs::metadata(&original).unwrap().len());
    std::fs::write(&original, b"damaged feature file").unwrap();
    assert_eq!(report(temp.dir())["status"], "built");
    assert!(!original.exists());
    assert_eq!(report(temp.dir())["status"], "current");
    assert_eq!(common::corpus_generation(temp.db()), 0);
    assert_eq!(common::count_rows(temp.db(), "derived_artifacts"), 1);
}

fn command(directory: &std::path::Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arxide"))
        .current_dir(directory)
        .env_clear()
        .env("DATA_DIR", directory)
        .env("DATABASE_PATH", directory.join("arxide.db"))
        .args(["features", "build"])
        .output()
        .unwrap()
}

fn report(directory: &std::path::Path) -> Value {
    let response = command(directory);
    assert!(
        response.status.success(),
        "{}",
        String::from_utf8_lossy(&response.stderr)
    );
    serde_json::from_slice(&response.stdout).unwrap()
}
