//! Schema migration tests: empty database, idempotent re-run, staged upgrade,
//! checksum tampering and the read-only `--check` path.

mod common;

use arxide::db::Db;
use arxide::db::migrations::{self, MigrationSet};

use common::{TempDb, copy_migrations};

#[test]
fn empty_database_migrates_to_the_latest_version() {
    let temp = TempDb::new();
    let set = migrations::default_set().expect("default migration set");

    assert_eq!(
        temp.db().schema_version().expect("schema version"),
        set.latest_version()
    );
    assert_eq!(
        common::count_rows(temp.db(), "schema_migrations"),
        set.migrations().len() as i64
    );
    assert_eq!(common::count_rows(temp.db(), "papers"), 0);
    assert_eq!(common::count_rows(temp.db(), "paper_fts"), 0);
    assert_eq!(common::corpus_generation(temp.db()), 0);
}

#[test]
fn every_freshly_migrated_database_has_a_unique_instance_id() {
    let first = TempDb::new();
    let second = TempDb::new();

    let first_id = first.db().instance_id().expect("first instance id");
    let second_id = second.db().instance_id().expect("second instance id");

    assert_ne!(
        first_id, second_id,
        "two freshly migrated databases must not share an instance id"
    );
    for id in [&first_id, &second_id] {
        assert_eq!(id.len(), 32, "instance id must be 32 characters: {id}");
        assert!(
            id.bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
            "instance id must be lowercase hex: {id}"
        );
    }
}

#[test]
fn initial_schema_contains_every_required_table_and_index() {
    let temp = TempDb::new();
    let objects = common::schema_objects(temp.db());

    for table in [
        "papers",
        "authors",
        "paper_authors",
        "categories",
        "paper_categories",
        "users",
        "sessions",
        "tags",
        "tagged_papers",
        "legacy_account_claims",
        "instance_settings",
        "ingest_state",
        "paper_ai_results",
        "paper_ai_label_edits",
        "llm_provider_settings",
        "jobs",
        "ai_job_attempts",
        "derived_artifacts",
        "schema_migrations",
        "paper_fts",
    ] {
        assert!(
            objects.contains(&format!("table:{table}")),
            "missing table {table}"
        );
    }

    for index in [
        "papers_updated_idx",
        "paper_authors_author_idx",
        "paper_categories_category_idx",
        "tagged_papers_paper_idx",
        "sessions_user_idx",
        "sessions_expires_idx",
        "legacy_account_claims_user_idx",
        "jobs_mode_next_attempt_idx",
        "paper_ai_results_paper_idx",
    ] {
        assert!(
            objects.contains(&format!("index:{index}")),
            "missing index {index}"
        );
    }
}

#[test]
fn rerunning_migrations_is_a_noop() {
    let temp = TempDb::new();
    let applied_before = common::count_rows(temp.db(), "schema_migrations");
    let generation_before = common::corpus_generation(temp.db());

    let report = temp.db().migrate().expect("second migrate run");

    assert!(report.is_noop());
    assert!(report.applied.is_empty());
    assert_eq!(
        common::count_rows(temp.db(), "schema_migrations"),
        applied_before
    );
    assert_eq!(common::corpus_generation(temp.db()), generation_before);
    assert_eq!(
        temp.db().schema_version().expect("schema version"),
        report.current_version
    );
}

#[test]
fn applying_the_first_migration_then_migrating_reaches_the_latest_version() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let migrations_dir = directory.path().join("migrations");
    std::fs::create_dir_all(&migrations_dir).expect("create migrations directory");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations/0001_initial.sql"),
        migrations_dir.join("0001_initial.sql"),
    )
    .expect("copy first migration");
    let first_only = MigrationSet::from_dir(&migrations_dir).expect("first migration set");
    assert_eq!(first_only.migrations().len(), 1);

    let db = Db::open_path(&directory.path().join("arxide.db"), 1).expect("open database");
    let first = db.migrate_with(&first_only).expect("apply first migration");
    assert_eq!(first.applied, vec![1]);
    assert_eq!(db.schema_version().expect("schema version"), 1);
    assert!(
        db.read(|connection| Ok(connection.query_row(
            "SELECT count(*) FROM paper_fts",
            [],
            |row| row.get::<_, i64>(0)
        )?))
        .is_err(),
        "paper_fts must not exist before the second migration"
    );

    let full = migrations::default_set().expect("default migration set");
    let second = db.migrate_with(&full).expect("apply remaining migrations");
    assert_eq!(second.applied, vec![2, 3]);
    assert_eq!(
        db.schema_version().expect("schema version"),
        full.latest_version()
    );
    assert_eq!(common::count_rows(&db, "schema_migrations"), 3);
    assert_eq!(common::count_rows(&db, "paper_fts"), 0);
    assert!(db.check_migrations_with(&full).expect("check").is_clean());
}

#[test]
fn a_failing_migration_rolls_back_to_the_previous_version() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let migrations_dir = directory.path().join("migrations");
    std::fs::create_dir_all(&migrations_dir).expect("create migrations directory");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations/0001_initial.sql"),
        migrations_dir.join("0001_initial.sql"),
    )
    .expect("copy first migration");
    // The second migration creates a table and a row before it fails, so a
    // rollback has to undo both.
    std::fs::write(
        migrations_dir.join("0002_broken.sql"),
        "CREATE TABLE partial_table (id INTEGER PRIMARY KEY) STRICT;\n\
         INSERT INTO partial_table (id) VALUES (1);\n\
         CREATE TABLE papers (duplicate INTEGER) STRICT;\n",
    )
    .expect("write the failing migration");

    let set = MigrationSet::from_dir(&migrations_dir).expect("migration set");
    assert_eq!(set.migrations().len(), 2);

    let db = Db::open_path(&directory.path().join("arxide.db"), 1).expect("open database");
    let err = db
        .migrate_with(&set)
        .expect_err("the second migration must fail");

    assert_eq!(err.code(), "migration_error");
    assert_eq!(db.schema_version().expect("schema version"), 1);
    assert_eq!(common::count_rows(&db, "schema_migrations"), 1);
    let objects = common::schema_objects(&db);
    assert!(
        !objects.contains("table:partial_table"),
        "the failed migration must not leave a table behind: {objects:?}"
    );
    assert!(objects.contains("table:papers"));
    assert_eq!(common::count_rows(&db, "papers"), 0);

    let status = db.check_migrations_with(&set).expect("check after failure");
    assert_eq!(status.pending, vec![2]);
    assert_eq!(status.settings_schema_version, Some(1));
}

#[test]
fn a_tampered_migration_file_is_detected() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let migrations_dir = directory.path().join("migrations");
    copy_migrations(&migrations_dir);

    let db = Db::open_path(&directory.path().join("arxide.db"), 1).expect("open database");
    let original = MigrationSet::from_dir(&migrations_dir).expect("migration set");
    db.migrate_with(&original).expect("apply migrations");
    assert!(
        db.check_migrations_with(&original)
            .expect("check")
            .is_clean()
    );

    let tampered_path = migrations_dir.join("0002_paper_fts.sql");
    let mut sql = std::fs::read_to_string(&tampered_path).expect("read migration file");
    sql.push_str("\n-- tampered after release\n");
    std::fs::write(&tampered_path, sql).expect("write migration file");

    let tampered = MigrationSet::from_dir(&migrations_dir).expect("tampered migration set");
    let status = db
        .check_migrations_with(&tampered)
        .expect("check after tampering");

    assert!(!status.is_clean());
    assert_eq!(status.incompatible.len(), 1);
    assert_eq!(status.incompatible[0].version, 2);
    assert_ne!(
        status.incompatible[0].recorded_checksum,
        status.incompatible[0].file_checksum
    );

    let err = db
        .migrate_with(&tampered)
        .expect_err("migrate must refuse a modified release");
    assert_eq!(err.code(), "migration_error");
}

#[test]
fn migrate_check_reports_pending_and_incompatible_states_without_writing() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let migrations_dir = directory.path().join("migrations");
    copy_migrations(&migrations_dir);
    let set = MigrationSet::from_dir(&migrations_dir).expect("migration set");
    let db_path = directory.path().join("arxide.db");

    let missing = migrations::check_path(&db_path, &set).expect("check missing database");
    assert!(missing.database_missing);
    assert!(!missing.is_clean());
    assert_eq!(missing.pending, vec![1, 2, 3]);
    assert!(!db_path.exists(), "the check must not create the database");

    let db = Db::open_path(&db_path, 1).expect("open database");
    let first_only =
        MigrationSet::from_migrations(vec![set.get(1).expect("first migration").clone()])
            .expect("first migration set");
    db.migrate_with(&first_only).expect("apply first migration");

    let applied_before = common::count_rows(&db, "schema_migrations");
    let settings_before = db.schema_version().expect("schema version");

    let pending = db.check_migrations_with(&set).expect("check pending");
    assert!(!pending.is_clean());
    assert_eq!(pending.pending, vec![2, 3]);
    assert!(pending.incompatible.is_empty());
    assert_eq!(pending.settings_schema_version, Some(1));

    let read_only = migrations::check_path(&db_path, &set).expect("read-only check");
    assert!(!read_only.database_missing);
    assert_eq!(read_only.pending, vec![2, 3]);

    assert_eq!(common::count_rows(&db, "schema_migrations"), applied_before);
    assert_eq!(
        db.schema_version().expect("schema version"),
        settings_before
    );
}
