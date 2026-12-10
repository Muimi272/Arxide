//! Startup health checks, instance and task locks, and required directories.

mod common;

use arxide::config::{Config, ConfigOverrides, MapEnv};
use arxide::db::{self, Db, InstanceLock, TaskLock, TaskLockKind};

use common::TempDb;

#[test]
fn health_reports_all_green_after_migrate() {
    let temp = TempDb::new();
    let report = temp.db().health().expect("health report");

    assert!(report.schema_current, "{:?}", report.details);
    assert!(report.fts5_available, "{:?}", report.details);
    assert!(report.foreign_keys_on, "{:?}", report.details);
    assert!(report.writable, "{:?}", report.details);
    assert!(report.is_healthy());
    assert!(!report.details.is_empty());
    report.ensure_healthy().expect("healthy report");
}

#[test]
fn health_reports_an_explicit_error_when_the_schema_is_behind() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let db = Db::open_path(&directory.path().join("arxide.db"), 1).expect("open database");

    let report = db.health().expect("health report");
    assert!(!report.schema_current);
    assert!(!report.is_healthy());

    let err = report.ensure_healthy().expect_err("unhealthy report");
    assert_eq!(err.code(), "health_check_failed");
    assert!(err.to_string().contains("schema version is not current"));
}

#[test]
fn a_second_instance_lock_acquire_fails() {
    let directory = tempfile::tempdir().expect("create temporary directory");

    let first = InstanceLock::acquire(directory.path()).expect("first lock");
    let err = InstanceLock::acquire(directory.path()).expect_err("second lock");
    assert_eq!(err.code(), "instance_locked");

    drop(first);
    InstanceLock::acquire(directory.path()).expect("lock after release");
}

#[test]
fn task_locks_are_independent_per_task() {
    let directory = tempfile::tempdir().expect("create temporary directory");

    let fetch = TaskLock::acquire(directory.path(), TaskLockKind::Fetch).expect("fetch lock");
    let features =
        TaskLock::acquire(directory.path(), TaskLockKind::Features).expect("features lock");
    assert_eq!(fetch.path(), directory.path().join("fetch.lock"));
    assert_eq!(features.path(), directory.path().join("features.lock"));

    let err =
        TaskLock::acquire(directory.path(), TaskLockKind::Fetch).expect_err("second fetch lock");
    assert_eq!(err.code(), "instance_locked");

    drop(features);
    drop(fetch);
    TaskLock::acquire(directory.path(), TaskLockKind::Fetch).expect("fetch lock after release");
}

#[test]
fn a_missing_data_directory_produces_an_explicit_error() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let missing = directory.path().join("missing");

    let err = InstanceLock::acquire(&missing).expect_err("lock on a missing directory");
    assert_eq!(err.code(), "instance_locked");
    assert!(err.to_string().contains("data directory does not exist"));

    let err =
        Db::open_path(&missing.join("arxide.db"), 1).expect_err("database in a missing directory");
    assert_eq!(err.code(), "io_error");
    assert!(
        err.to_string()
            .contains("database directory does not exist")
    );
    assert!(
        !missing.exists(),
        "a failed open must not create directories"
    );
}

#[test]
fn missing_required_directories_are_reported() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let missing = directory.path().join("missing");
    let env = MapEnv::new()
        .with("DATA_DIR", missing.display().to_string())
        .with(
            "DATABASE_PATH",
            missing.join("arxide.db").display().to_string(),
        );
    let config = Config::from_sources(&ConfigOverrides::default(), &env, None).expect("config");

    let err = db::ensure_required_directories(&config).expect_err("missing directories");
    assert_eq!(err.code(), "health_check_failed");
    assert!(err.to_string().contains("required directory is missing"));

    std::fs::create_dir_all(&missing).expect("create data directory");
    db::ensure_required_directories(&config).expect("directories exist");
}

#[test]
fn db_and_config_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}

    assert_send_sync::<Db>();
    assert_send_sync::<Config>();
}
