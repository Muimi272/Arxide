//! Schema migration tests: empty database, idempotent re-run, staged upgrade,
//! checksum tampering and the read-only `--check` path.

mod common;

use arxide::db::Db;
use arxide::db::migrations::{self, MigrationSet};
use rusqlite::{Connection, params};
use std::{fs, path::Path, process::Command};

use common::{TempDb, copy_migrations};

#[test]
fn v3_database_created_with_crlf_restores_and_upgrades_with_lf_migrations() {
    let directory = tempfile::tempdir().expect("temp dir");
    let source_dir = directory.path().join("source");
    let migrations_dir = directory.path().join("crlf");
    let restored_dir = directory.path().join("restored");
    for path in [&source_dir, &migrations_dir, &restored_dir] {
        fs::create_dir(path).expect("create test dirs");
    }
    let old_path = source_dir.join("old.db");
    let restored_path = restored_dir.join("restored.db");

    let embedded = MigrationSet::embedded().expect("embedded migrations");
    for migration in &embedded.migrations()[..3] {
        assert!(!migration.sql.contains('\r'), "checkout must use LF");
        let crlf_sql = migration.sql.replace('\n', "\r\n");
        fs::write(migrations_dir.join(&migration.file_name), crlf_sql)
            .expect("write CRLF migration");
    }
    let crlf = MigrationSet::from_dir(&migrations_dir).expect("CRLF migrations");
    let checksums = |db: &Db| {
        db.read(|connection| {
            let mut statement = connection.prepare(
                "SELECT checksum FROM schema_migrations WHERE version <= 3 ORDER BY version",
            )?;
            Ok(statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .expect("checksums")
    };
    let old_checksums = {
        let old = Db::open_path(&old_path, 1).expect("open v3 database");
        assert_eq!(
            old.migrate_with(&crlf).expect("apply CRLF v3").applied,
            [1, 2, 3]
        );
        old.write(|tx| tx.upsert_paper(&common::sample_paper("2401.0001")))
            .expect("seed source DB");
        checksums(&old)
    };
    assert_eq!(
        old_checksums,
        crlf.migrations()
            .iter()
            .map(|row| &row.checksum)
            .cloned()
            .collect::<Vec<_>>()
    );
    assert_ne!(
        old_checksums,
        embedded.migrations()[..3]
            .iter()
            .map(|row| &row.checksum)
            .cloned()
            .collect::<Vec<_>>()
    );
    // The closed source has checkpointed. Restore its standalone SQLite file
    // to a new directory and use the CLI without a migrations directory.
    fs::copy(&old_path, &restored_path).expect("restore source snapshot");
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_arxide"))
            .current_dir(&restored_dir)
            .env_clear()
            .env("DATABASE_PATH", &restored_path)
            .args(args)
            .output()
            .expect("CLI")
    };
    let pending = cli(&["db", "migrate", "--check"]);
    assert_eq!(pending.status.code(), Some(5));
    let stdout = String::from_utf8(pending.stdout).expect("UTF-8 stdout");
    assert!(stdout.contains("pending migrations: 0004"));
    assert!(stdout.contains("incompatible migrations: none"));
    assert!(cli(&["db", "migrate"]).status.success());
    assert!(cli(&["db", "migrate", "--check"]).status.success());

    let restored = Db::open_path(&restored_path, 1).expect("open restored DB");
    let disk = MigrationSet::from_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations"))
        .expect("production migrations on disk");
    assert!(restored.check_migrations_with(&disk).unwrap().is_clean());
    assert_eq!(checksums(&restored), old_checksums);
    assert_eq!(common::corpus_generation(&restored), 1);
    assert_eq!(common::count_rows(&restored, "papers"), 1);
    assert_eq!(common::count_rows(&restored, "paper_fts"), 1);
    assert!(common::schema_objects(&restored).contains("index:authors_display_search_idx"));

    restored
        .write_tx(|connection| {
            let duplicate = &common::sample_paper("2401.0001").authors[0];
            connection.execute(
                "INSERT INTO authors (display_name, search_name) VALUES (?1, ?2)",
                params![duplicate, duplicate.to_lowercase()],
            )?;
            Ok(())
        })
        .expect("the new index allows duplicate names");
    assert_eq!(common::count_rows(&restored, "authors"), 3);

    let modified = directory.path().join("modified");
    fs::create_dir(&modified).unwrap();
    for migration in disk.migrations() {
        let sql = match migration.version {
            2 => migration.sql.replace("prefix = '2 3'", "prefix = '3 4'"),
            4 => migration.sql.replace('\n', "\r\n"),
            _ => migration.sql.clone(),
        };
        fs::write(modified.join(&migration.file_name), sql).unwrap();
    }
    let modified = MigrationSet::from_dir(&modified).unwrap();
    let rejected = restored.check_migrations_with(&modified).unwrap();
    assert_eq!(
        rejected
            .incompatible
            .iter()
            .map(|row| row.version)
            .collect::<Vec<_>>(),
        [2, 4]
    );
    assert!(restored.migrate_with(&modified).is_err());
    assert_eq!(checksums(&restored), old_checksums);
}

#[test]
fn lf_records_can_be_checked_with_the_exact_published_crlf_files() {
    let db = TempDb::new();
    let old_migrations = db.dir().join("migrations");
    fs::create_dir(&old_migrations).unwrap();
    let embedded = MigrationSet::embedded().unwrap();
    for migration in embedded.migrations() {
        let sql = if migration.version <= 3 {
            migration.sql.replace('\n', "\r\n")
        } else {
            migration.sql.clone()
        };
        fs::write(old_migrations.join(&migration.file_name), sql).unwrap();
    }
    let crlf = MigrationSet::from_dir(&old_migrations).unwrap();
    assert!(db.db().check_migrations_with(&crlf).unwrap().is_clean());

    let connection = Connection::open(db.path()).unwrap();
    connection
        .execute(
            "UPDATE schema_migrations SET checksum = ?1 WHERE version = 1",
            params!["0".repeat(64)],
        )
        .unwrap();
    assert_eq!(
        db.db()
            .check_migrations_with(&crlf)
            .unwrap()
            .incompatible
            .len(),
        1
    );
}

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
        "authors_display_search_idx",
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
    assert_eq!(second.applied, vec![2, 3, 4, 5, 6, 7]);
    assert_eq!(
        db.schema_version().expect("schema version"),
        full.latest_version()
    );
    assert_eq!(common::count_rows(&db, "schema_migrations"), 7);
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
fn v5_upgrade_and_failed_migration_preserve_a_populated_v4_database() {
    let directory = tempfile::tempdir().unwrap();
    let db = Db::open_path(&directory.path().join("v4.db"), 1).unwrap();
    let embedded = MigrationSet::embedded().unwrap();
    let full = MigrationSet::from_migrations(embedded.migrations()[..5].to_vec()).unwrap();
    let v4 = MigrationSet::from_migrations(embedded.migrations()[..4].to_vec()).unwrap();
    assert_eq!(db.migrate_with(&v4).unwrap().current_version, 4);
    let paper = db
        .write(|tx| tx.upsert_paper(&common::sample_paper("2401.00001")))
        .unwrap();
    db.write_tx(|connection| {
        connection.execute_batch(
            "INSERT INTO users (user_id, issuer, subject, username, created_at)
                 VALUES (1, 'test', 'one', 'one', 0), (2, 'test', 'two', 'two', 0);
             INSERT INTO tags (tag_id, user_id, name, created_at) VALUES (1, 1, 'read', 0);
             INSERT INTO derived_artifacts (kind, generation, path, checksum, created_at)
                 VALUES ('tfidf', 1, 'old.bin', 'old', 0);",
        )?;
        connection.execute("INSERT INTO tagged_papers VALUES (1, ?1, 0)", [paper])?;
        Ok(())
    })
    .unwrap();
    let mut broken = full.migrations().to_vec();
    broken
        .last_mut()
        .unwrap()
        .sql
        .push_str("\nCREATE TABLE users (fail INTEGER);");
    let broken = MigrationSet::from_migrations(broken).unwrap();
    assert_eq!(
        db.migrate_with(&broken).unwrap_err().code(),
        "migration_error"
    );
    assert!(db.check_migrations_with(&v4).unwrap().is_clean());
    assert!(!common::schema_objects(&db).contains("trigger:tags_revision_insert"));
    db.read(|connection| {
        assert!(
            connection
                .prepare("SELECT tag_revision FROM users")
                .is_err()
        );
        assert!(
            connection
                .prepare("SELECT format_version FROM derived_artifacts")
                .is_err()
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(db.migrate_with(&full).unwrap().applied, [5]);
    assert!(db.check_migrations_with(&full).unwrap().is_clean());
    assert_eq!(common::count_rows(&db, "tagged_papers"), 1);
    assert_eq!(common::count_rows(&db, "paper_fts"), 1);
    assert_eq!(common::corpus_generation(&db), 1);
    assert_eq!(
        db.read(|connection| Ok(connection.query_row(
            "SELECT format_version FROM derived_artifacts WHERE kind = 'tfidf'",
            [],
            |row| row.get::<_, i64>(0)
        )?))
        .unwrap(),
        0
    );

    let revisions = || {
        db.read(|connection| {
            let mut statement =
                connection.prepare("SELECT tag_revision FROM users ORDER BY user_id")?;
            Ok(statement
                .query_map([], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .unwrap()
    };
    assert_eq!(revisions(), [0, 0]);
    db.write_tx(|connection| {
        connection.execute_batch(
            "INSERT INTO tagged_papers SELECT * FROM tagged_papers WHERE tag_id = 1 ON CONFLICT DO NOTHING;
             UPDATE tags SET name = name WHERE tag_id = 1;
             UPDATE tagged_papers SET added_at = added_at;
             DELETE FROM tags WHERE tag_id = 999;",
        )?;
        Ok(())
    }).unwrap();
    assert_eq!(revisions(), [0, 0]);
    let failed = db.write_tx(|connection| -> arxide::Result<()> {
        connection.execute("DELETE FROM tags WHERE tag_id = 1", [])?;
        Err(arxide::AppError::internal("injected tag rollback"))
    });
    assert!(failed.is_err());
    assert_eq!(revisions(), [0, 0]);
    assert_eq!(common::count_rows(&db, "tagged_papers"), 1);
    db.write_tx(|connection| {
        connection.execute("UPDATE tags SET user_id = 2 WHERE tag_id = 1", [])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(revisions(), [1, 1]);
    assert_eq!(common::corpus_generation(&db), 1);
    db.write(|tx| tx.delete_paper(paper)).unwrap();
    assert_eq!(revisions(), [1, 2]);
    assert_eq!(common::count_rows(&db, "tagged_papers"), 0);
    assert_eq!(common::corpus_generation(&db), 2);
    db.write_tx(|connection| {
        connection.execute("DELETE FROM tags WHERE tag_id = 1", [])?;
        assert!(
            connection
                .prepare("PRAGMA foreign_key_check")?
                .query([])?
                .next()?
                .is_none()
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(revisions(), [1, 3]);
    assert_eq!(common::corpus_generation(&db), 2);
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
fn v6_upgrade_and_failed_migration_preserve_the_v5_ai_tables() {
    let directory = tempfile::tempdir().unwrap();
    let db = Db::open_path(&directory.path().join("v5.db"), 1).unwrap();
    let embedded = MigrationSet::embedded().unwrap();
    let full = MigrationSet::from_migrations(embedded.migrations()[..6].to_vec()).unwrap();
    let v5 = MigrationSet::from_migrations(embedded.migrations()[..5].to_vec()).unwrap();
    assert_eq!(db.migrate_with(&v5).unwrap().current_version, 5);
    let paper = db
        .write(|tx| tx.upsert_paper(&common::sample_paper("2401.00001")))
        .unwrap();
    db.write_tx(|connection| {
        connection.execute_batch(
            "INSERT INTO users (user_id, issuer, subject, username, created_at)
                VALUES (1, 'test', 'one', 'one', 0);
             INSERT INTO jobs (job_id, kind, mode, state, payload_json, created_at, updated_at)
                VALUES (47, 'legacy', 'backend', 'failed', '{}', 1, 2);
             INSERT INTO ai_job_attempts (job_id, attempt_no, started_at, finished_at, outcome)
                VALUES (47, 1, 1, 2, 'failed');
             INSERT INTO llm_provider_settings VALUES (3, X'1101', X'0010', 1, 'test', 1, 1, NULL, 1);",
        )?;
        connection.execute(
            "INSERT INTO paper_ai_results VALUES (7, ?1, 1, 1, 'abstract', 'old', 'legacy', 'test', 1, 0, '{}', 'succeeded')",
            [paper],
        )?;
        connection.execute("INSERT INTO paper_ai_label_edits VALUES (8, 7, 1, '[\"unclassified\"]', 3)", [])?;
        Ok(())
    }).unwrap();

    let mut broken = full.migrations().to_vec();
    broken
        .last_mut()
        .unwrap()
        .sql
        .push_str("\nCREATE TABLE users (fail INTEGER);");
    let broken = MigrationSet::from_migrations(broken).unwrap();
    assert_eq!(
        db.migrate_with(&broken).unwrap_err().code(),
        "migration_error"
    );
    assert!(db.check_migrations_with(&v5).unwrap().is_clean());
    assert!(!common::schema_objects(&db).contains("table:ai_job_sequence"));
    assert_eq!(common::count_rows(&db, "paper_ai_label_edits"), 1);
    assert_eq!(db.migrate_with(&full).unwrap().applied, [6]);
    assert!(db.check_migrations_with(&full).unwrap().is_clean());
    db.read(|connection| {
        let mode: String = connection.query_row(
            "SELECT mode FROM paper_ai_results WHERE result_id = 7",
            [],
            |row| row.get(0),
        )?;
        let edit: String = connection.query_row(
            "SELECT labels_json FROM paper_ai_label_edits WHERE result_id = 7 AND edit_id = 8",
            [],
            |row| row.get(0),
        )?;
        let ciphertext: Vec<u8> = connection.query_row(
            "SELECT api_key_ciphertext FROM llm_provider_settings WHERE config_version = 3",
            [],
            |row| row.get(0),
        )?;
        let last_job: i64 =
            connection.query_row("SELECT last_id FROM ai_job_sequence", [], |row| row.get(0))?;
        assert_eq!(mode, "legacy");
        assert_eq!(edit, "[\"unclassified\"]");
        assert_eq!(ciphertext, [0, 16]);
        assert_eq!(last_job, 47);
        assert!(
            connection
                .prepare("PRAGMA foreign_key_check")?
                .query([])?
                .next()?
                .is_none()
        );
        Ok(())
    })
    .unwrap();
    assert_eq!(common::count_rows(&db, "ai_job_attempts"), 1);
    assert_eq!(common::count_rows(&db, "paper_fts"), 1);
    assert_eq!(common::corpus_generation(&db), 1);
}

#[test]
fn v7_upgrade_preserves_ai_and_user_data_and_adds_empty_optional_queues() {
    let directory = tempfile::tempdir().unwrap();
    let db = Db::open_path(&directory.path().join("v6.db"), 1).unwrap();
    let embedded = MigrationSet::embedded().unwrap();
    let v6 = MigrationSet::from_migrations(embedded.migrations()[..6].to_vec()).unwrap();
    let full = embedded.clone();
    assert_eq!(db.migrate_with(&v6).unwrap().current_version, 6);
    let paper = db
        .write(|tx| tx.upsert_paper(&common::sample_paper("2401.00001")))
        .unwrap();
    db.write_tx(|connection| {
        connection.execute_batch(
            "INSERT INTO users (user_id, issuer, subject, username, email, created_at)
                VALUES (1, 'test', 'one', 'one', 'private@example.test', 0);
             INSERT INTO tags (tag_id, user_id, name, created_at) VALUES (1, 1, 'saved', 0);",
        )?;
        connection.execute(
            "INSERT INTO paper_ai_results (paper_id, prompt_version, schema_version, input_source, input_sha256,
                provider_adapter_id, model, topic_table_version, generated_at, result_json, status,
                paper_version, mode, config_version, expires_at)
             VALUES (?1, 1, 1, 'original_abstract', ?, 'openai_chat_completions', 'private-model', 1, 1, '{}',
                'succeeded', NULL, 'legacy', NULL, NULL)",
            params![paper, "a".repeat(64)],
        )?;
        Ok(())
    })
    .unwrap();

    let mut broken = full.migrations().to_vec();
    broken
        .last_mut()
        .unwrap()
        .sql
        .push_str("\nCREATE TABLE papers (failed INTEGER);");
    let broken = MigrationSet::from_migrations(broken).unwrap();
    assert_eq!(
        db.migrate_with(&broken).unwrap_err().code(),
        "migration_error"
    );
    assert!(db.check_migrations_with(&v6).unwrap().is_clean());
    assert!(!common::schema_objects(&db).contains("table:mail_digest_jobs"));
    assert_eq!(common::count_rows(&db, "paper_ai_results"), 1);

    assert_eq!(db.migrate_with(&full).unwrap().applied, [7]);
    assert!(db.check_migrations_with(&full).unwrap().is_clean());
    assert_eq!(common::count_rows(&db, "papers"), 1);
    assert_eq!(common::count_rows(&db, "paper_fts"), 1);
    assert_eq!(common::count_rows(&db, "paper_ai_results"), 1);
    for table in ["mail_digest_jobs", "thumbnail_jobs", "fts_operations"] {
        assert_eq!(common::count_rows(&db, table), 0);
    }
    db.read(|connection| {
        let (email, model, mode): (String, String, String) = connection.query_row(
            "SELECT u.email, r.model, r.mode FROM users u JOIN paper_ai_results r ON r.owner_user_id IS NULL WHERE u.user_id = 1",
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        assert_eq!((email.as_str(), model.as_str(), mode.as_str()), ("private@example.test", "private-model", "legacy"));
        assert!(connection.prepare("PRAGMA foreign_key_check")?.query([])?.next()?.is_none());
        Ok(())
    }).unwrap();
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
    assert_eq!(missing.pending, vec![1, 2, 3, 4, 5, 6, 7]);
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
    assert_eq!(pending.pending, vec![2, 3, 4, 5, 6, 7]);
    assert!(pending.incompatible.is_empty());
    assert_eq!(pending.settings_schema_version, Some(1));

    let read_only = migrations::check_path(&db_path, &set).expect("read-only check");
    assert!(!read_only.database_missing);
    assert_eq!(read_only.pending, vec![2, 3, 4, 5, 6, 7]);

    assert_eq!(common::count_rows(&db, "schema_migrations"), applied_before);
    assert_eq!(
        db.schema_version().expect("schema version"),
        settings_before
    );
}
