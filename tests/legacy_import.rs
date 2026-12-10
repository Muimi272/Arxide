//! Legacy import tests against the committed export fixtures.
//!
//! `tests/fixtures/legacy/<scenario>/` holds a synthetic export package, a test
//! identity map and the reconciliation results an independent Python model
//! computed from that package. The importer must reproduce them exactly.

mod common;

use std::path::{Path, PathBuf};

use arxide::db::Db;
use arxide::ingest::import::{
    self, CategoryRecord, ExportPackage, IdentityMap, ImportMode, ImportReport,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use common::TempDb;

fn fixture_dir(scenario: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/legacy")
        .join(scenario)
}

fn export_dir(scenario: &str) -> PathBuf {
    fixture_dir(scenario).join("export")
}

fn identity_map_path(scenario: &str) -> PathBuf {
    fixture_dir(scenario).join("identity-map.jsonl")
}

fn expected_report(scenario: &str) -> Value {
    let text = std::fs::read_to_string(fixture_dir(scenario).join("expected-report.json"))
        .expect("read expected report");
    serde_json::from_str(&text).expect("parse expected report")
}

fn load(scenario: &str) -> (ExportPackage, IdentityMap) {
    let package = ExportPackage::load(&export_dir(scenario)).expect("load export package");
    let map = IdentityMap::load(&identity_map_path(scenario)).expect("load identity map");
    (package, map)
}

#[test]
fn metadata_only_import_commits_its_batch_and_preserves_the_feature_generation() {
    let db = TempDb::new();
    let (mut package, map) = load("baseline");
    let initial = import::run(db.db(), &package, &map, ImportMode::Import).unwrap();
    assert!(!initial.failed());
    let generation = common::corpus_generation(db.db());
    let paper = package
        .papers
        .iter_mut()
        .find(|paper| paper.authors.len() > 1)
        .unwrap();
    let paper_id = common::paper_id(db.db(), &paper.arxiv_id).unwrap();

    paper.version += 1;
    paper.updated_at += 60;
    paper.abs_url = format!("https://arxiv.org/abs/{}v{}", paper.arxiv_id, paper.version);
    paper.pdf_url = format!("https://arxiv.org/pdf/{}v{}", paper.arxiv_id, paper.version);
    paper.categories = vec![CategoryRecord {
        code: "cs.RO".into(),
        is_primary: true,
    }];
    let updated = import::run(db.db(), &package, &map, ImportMode::Import).unwrap();
    assert!(!updated.failed());
    assert_eq!(updated.report.papers.updated, 1);
    assert_eq!(updated.report.papers.committed_batches, 1);
    assert_eq!(updated.report.corpus_generation.batches_committed, 1);
    assert_eq!(updated.report.corpus_generation.after, generation);
    assert_eq!(common::fts_document(db.db(), paper_id).unwrap().3, "cs.RO");

    let paper = package
        .papers
        .iter_mut()
        .find(|paper| paper.authors.len() > 1)
        .unwrap();
    paper.updated_at += 1;
    paper.authors.reverse();
    let ordered_authors = paper.authors.join(" ");
    let changed = import::run(db.db(), &package, &map, ImportMode::Import).unwrap();
    assert!(!changed.failed());
    assert_eq!(changed.report.papers.updated, 1);
    assert_eq!(changed.report.corpus_generation.after, generation + 1);
    assert_eq!(
        common::fts_document(db.db(), paper_id).unwrap().1,
        ordered_authors
    );
}

fn report_value(report: &ImportReport) -> Value {
    serde_json::to_value(report).expect("serialise report")
}

fn snapshot(db: &Db) -> Value {
    json!({
        "papers": common::count_rows(db, "papers"),
        "paper_authors": common::count_rows(db, "paper_authors"),
        "paper_categories": common::count_rows(db, "paper_categories"),
        "authors": common::count_rows(db, "authors"),
        "categories": common::count_rows(db, "categories"),
        "paper_fts": common::count_rows(db, "paper_fts"),
        "users": common::count_rows(db, "users"),
        "legacy_account_claims": common::count_rows(db, "legacy_account_claims"),
        "tags": common::count_rows(db, "tags"),
        "tagged_papers": common::count_rows(db, "tagged_papers"),
        "corpus_generation": common::corpus_generation(db),
        "schema_version": db.schema_version().expect("schema version"),
    })
}

fn assert_state(db: &Db, expected: &Value) {
    for (table, field) in [
        ("papers", "papers"),
        ("authors", "authors"),
        ("paper_authors", "paper_authors"),
        ("categories", "categories"),
        ("paper_categories", "paper_categories"),
        ("users", "users"),
        ("legacy_account_claims", "legacy_account_claims"),
        ("tags", "tags"),
        ("tagged_papers", "tagged_papers"),
        ("paper_fts", "paper_fts"),
    ] {
        assert_eq!(
            common::count_rows(db, table),
            expected[field].as_i64().expect("expected row count"),
            "row count of {table}"
        );
    }
    assert_eq!(
        common::corpus_generation(db),
        expected["corpus_generation"]
            .as_i64()
            .expect("expected generation")
    );
}

fn papers_state(db: &Db) -> Value {
    let rows = db
        .read(|connection| {
            let mut statement = connection.prepare(
                "SELECT p.paper_id, p.arxiv_id, p.version, p.title, p.submitted_at, p.updated_at
                 FROM papers p ORDER BY p.arxiv_id",
            )?;
            let mut rows = statement.query([])?;
            let mut papers = Vec::new();
            while let Some(row) = rows.next()? {
                let paper_id: i64 = row.get(0)?;
                let mut authors_statement = connection.prepare(
                    "SELECT a.display_name FROM paper_authors pa
                     JOIN authors a ON a.author_id = pa.author_id
                     WHERE pa.paper_id = ?1 ORDER BY pa.position",
                )?;
                let authors: Vec<String> = authors_statement
                    .query_map([paper_id], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                let mut categories_statement = connection.prepare(
                    "SELECT c.code, pc.is_primary FROM paper_categories pc
                     JOIN categories c ON c.category_id = pc.category_id
                     WHERE pc.paper_id = ?1 ORDER BY c.code",
                )?;
                let categories: Vec<Value> = categories_statement
                    .query_map([paper_id], |row| {
                        Ok(json!({
                            "code": row.get::<_, String>(0)?,
                            "is_primary": row.get::<_, i64>(1)? != 0,
                        }))
                    })?
                    .collect::<rusqlite::Result<Vec<Value>>>()?;
                papers.push(json!({
                    "arxiv_id": row.get::<_, String>(1)?,
                    "version": row.get::<_, i64>(2)?,
                    "title": row.get::<_, String>(3)?,
                    "submitted_at": row.get::<_, i64>(4)?,
                    "updated_at": row.get::<_, i64>(5)?,
                    "authors": authors,
                    "categories": categories,
                }));
            }
            Ok(papers)
        })
        .expect("read papers");
    Value::Array(rows)
}

fn user_data_state(db: &Db) -> Value {
    let rows = db
        .read(|connection| {
            let mut statement = connection.prepare(
                "SELECT user_id, issuer, subject, username, email, last_active_at
                 FROM users ORDER BY user_id",
            )?;
            let mut rows = statement.query([])?;
            let mut users = Vec::new();
            while let Some(row) = rows.next()? {
                let user_id: i64 = row.get(0)?;
                let mut tags_statement = connection
                    .prepare("SELECT tag_id, name FROM tags WHERE user_id = ?1 ORDER BY name")?;
                let mut tag_rows = tags_statement.query([user_id])?;
                let mut tags = Vec::new();
                while let Some(tag_row) = tag_rows.next()? {
                    let tag_id: i64 = tag_row.get(0)?;
                    let mut papers_statement = connection.prepare(
                        "SELECT p.arxiv_id FROM tagged_papers tp
                         JOIN papers p ON p.paper_id = tp.paper_id
                         WHERE tp.tag_id = ?1 ORDER BY p.arxiv_id",
                    )?;
                    let papers: Vec<String> = papers_statement
                        .query_map([tag_id], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<String>>>()?;
                    tags.push(json!({
                        "name": tag_row.get::<_, String>(1)?,
                        "papers": papers,
                    }));
                }
                users.push(json!({
                    "user_id": user_id,
                    "issuer": row.get::<_, String>(1)?,
                    "subject": row.get::<_, String>(2)?,
                    "username": row.get::<_, String>(3)?,
                    "email": row.get::<_, Option<String>>(4)?,
                    "last_active_at": row.get::<_, Option<i64>>(5)?,
                    "tags": tags,
                }));
            }
            Ok(users)
        })
        .expect("read users");
    Value::Array(rows)
}

/// Bidirectional rowid consistency of `paper_fts` plus a fixed word MATCH.
fn assert_fts_consistent(db: &Db, search_word: &str) {
    let (papers, fts, orphans, mismatched, matches) = db
        .read(|connection| {
            let papers: i64 =
                connection.query_row("SELECT count(*) FROM papers", [], |row| row.get(0))?;
            let fts: i64 =
                connection.query_row("SELECT count(*) FROM paper_fts", [], |row| row.get(0))?;
            let orphans: i64 = connection.query_row(
                "SELECT count(*) FROM paper_fts f
                 LEFT JOIN papers p ON p.paper_id = f.rowid
                 WHERE p.paper_id IS NULL",
                [],
                |row| row.get(0),
            )?;
            let missing: i64 = connection.query_row(
                "SELECT count(*) FROM papers p
                 LEFT JOIN paper_fts f ON f.rowid = p.paper_id
                 WHERE f.rowid IS NULL",
                [],
                |row| row.get(0),
            )?;
            let mismatched: i64 = connection.query_row(
                "SELECT count(*) FROM papers p
                 JOIN paper_fts f ON f.rowid = p.paper_id
                 WHERE f.title != p.title OR f.abstract != p.abstract",
                [],
                |row| row.get(0),
            )?;
            let matches: i64 = connection.query_row(
                "SELECT count(*) FROM paper_fts WHERE paper_fts MATCH ?1",
                [search_word],
                |row| row.get(0),
            )?;
            Ok((papers, fts, orphans + missing, mismatched, matches))
        })
        .expect("audit paper_fts");

    assert_eq!(fts, papers, "paper_fts must hold one row per paper");
    assert_eq!(orphans, 0, "paper_fts rowids must match papers.paper_id");
    assert_eq!(mismatched, 0, "paper_fts content must match the papers row");
    assert!(matches > 0, "the fixed word must match at least one paper");
}

fn copy_export(scenario: &str, destination: &Path) {
    std::fs::create_dir_all(destination).expect("create package directory");
    for name in [
        "papers.jsonl",
        "users.jsonl",
        "export_issues.jsonl",
        "manifest.json",
    ] {
        std::fs::copy(export_dir(scenario).join(name), destination.join(name))
            .expect("copy package file");
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Re-pin `papers.jsonl` in the manifest after the test changed the file.
fn repin_papers_manifest(directory: &Path) {
    let bytes = std::fs::read(directory.join("papers.jsonl")).expect("read papers.jsonl");
    let records = bytes.iter().filter(|byte| **byte == b'\n').count() as i64;
    let manifest_path = directory.join("manifest.json");
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    for entry in manifest["files"]
        .as_array_mut()
        .expect("manifest files array")
    {
        if entry["name"] == json!("papers.jsonl") {
            entry["records"] = json!(records);
            entry["sha256"] = json!(sha256_hex(&bytes));
        }
    }
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).expect("serialise manifest"),
    )
    .expect("write manifest");
}

fn map_lines(scenario: &str) -> Vec<String> {
    std::fs::read_to_string(identity_map_path(scenario))
        .expect("read identity map")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_string)
        .collect()
}

#[test]
fn a_dry_run_predicts_the_import_and_changes_nothing() {
    let temp = TempDb::new();
    let (package, map) = load("baseline");
    let before = snapshot(temp.db());
    let expected = expected_report("baseline");

    let read_only = Db::open_read_only(temp.path(), 2).expect("read-only handle");
    let outcome = import::run(&read_only, &package, &map, ImportMode::DryRun).expect("dry run");

    assert!(!outcome.failed());
    assert_eq!(report_value(&outcome.report), expected["dry_run"]);
    assert_eq!(outcome.report.mode, ImportMode::DryRun);
    assert_eq!(outcome.report.papers.committed_batches, 0);
    assert_eq!(outcome.report.users.transactions_committed, 0);
    assert_eq!(
        outcome.report.corpus_generation.after,
        outcome.report.corpus_generation.before
    );
    assert_eq!(snapshot(temp.db()), before);
}

#[test]
fn the_baseline_import_matches_the_expected_report_and_state() {
    let temp = TempDb::new();
    let (package, map) = load("baseline");
    let expected = expected_report("baseline");

    let outcome = import::run(temp.db(), &package, &map, ImportMode::Import).expect("import");

    assert!(!outcome.failed());
    assert_eq!(report_value(&outcome.report), expected["import"]);
    assert!(outcome.report.failure.is_none());
    assert_state(temp.db(), &expected["state_after_import"]);
    assert_eq!(papers_state(temp.db()), expected["papers_after_import"]);
    assert_eq!(
        user_data_state(temp.db()),
        expected["user_data_after_import"]
    );
    assert_fts_consistent(temp.db(), "diffusion");
}

#[test]
fn reimporting_the_baseline_package_changes_nothing() {
    let temp = TempDb::new();
    let (package, map) = load("baseline");
    let expected = expected_report("baseline");
    import::run(temp.db(), &package, &map, ImportMode::Import).expect("first import");
    let after_first = snapshot(temp.db());
    let revisions = || {
        temp.db()
            .read(|connection| {
                let mut statement = connection.prepare(
                    "SELECT u.tag_revision, count(DISTINCT t.tag_id) + count(tp.paper_id)
             FROM users u LEFT JOIN tags t ON t.user_id = u.user_id
             LEFT JOIN tagged_papers tp ON tp.tag_id = t.tag_id
             GROUP BY u.user_id ORDER BY u.user_id",
                )?;
                Ok(statement
                    .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap()
    };
    let initial_revisions = revisions();
    assert!(initial_revisions.iter().any(|&(revision, _)| revision > 0));
    assert!(
        initial_revisions
            .iter()
            .all(|(revision, changes)| revision == changes)
    );

    let outcome = import::run(temp.db(), &package, &map, ImportMode::Import).expect("reimport");

    assert!(!outcome.failed());
    assert_eq!(report_value(&outcome.report), expected["reimport"]);
    assert_eq!(outcome.report.papers.skipped_same, package.papers.len());
    assert_eq!(outcome.report.papers.committed_batches, 0);
    assert_eq!(outcome.report.users.transactions_committed, 0);
    assert_eq!(snapshot(temp.db()), after_first);
    assert_eq!(revisions(), initial_revisions);
    assert_state(temp.db(), &expected["state_after_import"]);
}

#[test]
fn the_anomaly_package_reports_source_problems_and_still_completes() {
    let temp = TempDb::new();
    let (package, map) = load("anomalies");
    let expected = expected_report("anomalies");

    let dry_run = import::run(temp.db(), &package, &map, ImportMode::DryRun).expect("dry run");
    assert_eq!(report_value(&dry_run.report), expected["dry_run"]);

    let outcome = import::run(temp.db(), &package, &map, ImportMode::Import).expect("import");
    assert!(!outcome.failed());
    assert_eq!(report_value(&outcome.report), expected["import"]);

    assert!(outcome.report.source_issues.total > 0);
    assert!(!outcome.report.source_issues.by_kind.is_empty());
    assert!(outcome.report.favorites.orphan > 0);
    assert!(!outcome.report.favorites.orphan_entries.is_empty());
    assert!(!outcome.report.users.skipped_unmapped.is_empty());
    for skipped in &outcome.report.users.skipped_unmapped {
        assert_eq!(
            skipped.status,
            import::SkippedStatus::SkippedUnmapped,
            "every skipped account must be recorded as skipped_unmapped"
        );
    }

    assert_state(temp.db(), &expected["state_after_import"]);
    assert_eq!(papers_state(temp.db()), expected["papers_after_import"]);
    assert_eq!(
        user_data_state(temp.db()),
        expected["user_data_after_import"]
    );

    let reimport = import::run(temp.db(), &package, &map, ImportMode::Import).expect("reimport");
    assert_eq!(report_value(&reimport.report), expected["reimport"]);
}

#[test]
fn omitting_the_identity_map_imports_only_papers() {
    let temp = TempDb::new();
    let (package, _map) = load("baseline");

    let outcome = import::run(
        temp.db(),
        &package,
        &IdentityMap::empty(),
        ImportMode::Import,
    )
    .expect("import");

    assert!(!outcome.failed());
    assert_eq!(outcome.report.users.mapped, 0);
    assert_eq!(outcome.report.users.unmapped, package.users.len());
    assert!(outcome.report.users.claims.is_empty());
    assert_eq!(
        outcome.report.users.skipped_unmapped.len(),
        package.users.len()
    );
    assert_eq!(
        common::count_rows(temp.db(), "papers"),
        package.papers.len() as i64
    );
    assert_eq!(common::count_rows(temp.db(), "users"), 0);
    assert_eq!(common::count_rows(temp.db(), "legacy_account_claims"), 0);
    assert_eq!(common::count_rows(temp.db(), "tags"), 0);
    assert_eq!(common::count_rows(temp.db(), "tagged_papers"), 0);
}

#[test]
fn an_appended_mapping_migrates_only_the_newly_mapped_account() {
    let temp = TempDb::new();
    let (package, _map) = load("baseline");
    let lines = map_lines("baseline");
    assert!(
        lines.len() >= 2,
        "the baseline map needs at least two accounts"
    );

    let partial = temp.dir().join("partial-map.jsonl");
    std::fs::write(&partial, format!("{}\n", lines[0])).expect("write partial map");
    let full = temp.dir().join("full-map.jsonl");
    std::fs::write(&full, lines.join("\n") + "\n").expect("write full map");

    let first = import::run(
        temp.db(),
        &package,
        &IdentityMap::load(&partial).expect("partial map"),
        ImportMode::Import,
    )
    .expect("partial import");
    assert_eq!(first.report.users.mapped, 1);
    assert_eq!(first.report.users.unmapped, package.users.len() - 1);
    assert_eq!(common::count_rows(temp.db(), "users"), 1);
    assert_eq!(common::count_rows(temp.db(), "legacy_account_claims"), 1);
    let generation_after_first = common::corpus_generation(temp.db());

    let second = import::run(
        temp.db(),
        &package,
        &IdentityMap::load(&full).expect("full map"),
        ImportMode::Import,
    )
    .expect("appended import");

    assert_eq!(second.report.users.mapped, lines.len());
    assert_eq!(
        second.report.users.unmapped,
        package.users.len() - lines.len()
    );
    assert_eq!(second.report.users.claimed_new_users, lines.len() - 1);
    assert_eq!(second.report.users.already_claimed, 1);
    assert_eq!(second.report.papers.skipped_same, package.papers.len());
    assert_eq!(
        common::corpus_generation(temp.db()),
        generation_after_first,
        "the appended mapping must not touch the corpus"
    );
    assert_eq!(
        common::count_rows(temp.db(), "users"),
        lines.len() as i64,
        "one user row per mapped account"
    );
    assert_eq!(
        common::count_rows(temp.db(), "legacy_account_claims"),
        lines.len() as i64
    );

    let owned = temp
        .db()
        .read(|connection| {
            let orphans: i64 = connection.query_row(
                "SELECT count(*) FROM tags t
                 LEFT JOIN users u ON u.user_id = t.user_id
                 WHERE u.user_id IS NULL",
                [],
                |row| row.get(0),
            )?;
            let unowned: i64 = connection.query_row(
                "SELECT count(*) FROM tagged_papers tp
                 JOIN tags t ON t.tag_id = tp.tag_id
                 LEFT JOIN users u ON u.user_id = t.user_id
                 WHERE u.user_id IS NULL",
                [],
                |row| row.get(0),
            )?;
            Ok((orphans, unowned))
        })
        .expect("audit ownership");
    assert_eq!(
        owned,
        (0, 0),
        "every tag and favorite must belong to a user"
    );
}

#[test]
fn merging_into_an_existing_identity_keeps_the_profile_and_merges_tags() {
    let temp = TempDb::new();
    let (package, map) = load("baseline");
    let first = map.mappings()[0].clone();

    let seeded_user_id = temp
        .db()
        .write_tx(|connection| {
            connection.execute(
                "INSERT INTO users (issuer, subject, username, email, created_at, last_active_at)
                 VALUES (?1, ?2, 'existing-profile', 'existing@example.org', 1, 5)",
                rusqlite::params![first.issuer, first.subject],
            )?;
            let user_id = connection.last_insert_rowid();
            connection.execute(
                "INSERT INTO tags (user_id, name, created_at) VALUES (?1, 'existing-tag', 1)",
                [user_id],
            )?;
            Ok(user_id)
        })
        .expect("seed user");

    let outcome = import::run(temp.db(), &package, &map, ImportMode::Import).expect("import");

    let claim = outcome
        .report
        .users
        .claims
        .iter()
        .find(|claim| claim.legacy_username == first.legacy_username)
        .expect("claim of the seeded identity");
    assert_eq!(claim.action, import::ClaimAction::Merged);
    assert_eq!(claim.user_id, Some(seeded_user_id));
    assert!(
        !claim.email_applied,
        "an existing mail address is preserved"
    );
    assert_eq!(outcome.report.users.claimed_existing_users, 1);
    assert_eq!(outcome.report.emails.preserved, 1);

    let (username, email, tags) = temp
        .db()
        .read(|connection| {
            let (username, email): (String, Option<String>) = connection.query_row(
                "SELECT username, email FROM users WHERE user_id = ?1",
                [seeded_user_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let mut statement =
                connection.prepare("SELECT name FROM tags WHERE user_id = ?1 ORDER BY name")?;
            let tags: Vec<String> = statement
                .query_map([seeded_user_id], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok((username, email, tags))
        })
        .expect("read seeded user");

    assert_eq!(username, "existing-profile");
    assert_eq!(email.as_deref(), Some("existing@example.org"));
    assert!(
        tags.contains(&"existing-tag".to_string()),
        "the pre-existing tag must survive: {tags:?}"
    );
    assert!(
        tags.len() > 1,
        "the legacy tags must be merged in: {tags:?}"
    );
}

#[test]
fn conflicting_and_unknown_mappings_are_rejected_before_any_write() {
    let temp = TempDb::new();
    let (package, map) = load("baseline");
    let lines = map_lines("baseline");
    import::run(temp.db(), &package, &map, ImportMode::Import).expect("first import");
    let before = snapshot(temp.db());

    let first: Value = serde_json::from_str(&lines[0]).expect("first mapping");
    let legacy_username = first["legacy_username"].as_str().expect("username");

    let rebound = temp.dir().join("rebound.jsonl");
    std::fs::write(
        &rebound,
        format!(
            "{}\n",
            json!({
                "legacy_username": legacy_username,
                "issuer": "arxide-test-proxy",
                "subject": "someone-else",
            })
        ),
    )
    .expect("write rebinding map");
    let err = import::run(
        temp.db(),
        &package,
        &IdentityMap::load(&rebound).expect("rebinding map"),
        ImportMode::Import,
    )
    .expect_err("re-binding a claimed account must fail");
    assert_eq!(err.code(), "validation_error");

    let second: Value = serde_json::from_str(&lines[1]).expect("second mapping");
    let stolen = temp.dir().join("stolen.jsonl");
    std::fs::write(
        &stolen,
        format!(
            "{}\n",
            json!({
                "legacy_username": "legacy-account-that-does-not-exist",
                "issuer": second["issuer"],
                "subject": second["subject"],
            })
        ),
    )
    .expect("write unknown account map");
    let err = import::run(
        temp.db(),
        &package,
        &IdentityMap::load(&stolen).expect("unknown account map"),
        ImportMode::Import,
    )
    .expect_err("an unknown legacy account must fail");
    assert_eq!(err.code(), "validation_error");

    let duplicate_source = temp.dir().join("duplicate-source.jsonl");
    std::fs::write(&duplicate_source, format!("{0}\n{0}\n", lines[0])).expect("write map");
    let err = IdentityMap::load(&duplicate_source).expect_err("duplicate legacy account");
    assert_eq!(err.code(), "validation_error");

    let duplicate_target = temp.dir().join("duplicate-target.jsonl");
    std::fs::write(
        &duplicate_target,
        format!(
            "{}\n{}\n",
            lines[0],
            json!({
                "legacy_username": "legacy-other-account",
                "issuer": first["issuer"],
                "subject": first["subject"],
            })
        ),
    )
    .expect("write map");
    let err = IdentityMap::load(&duplicate_target).expect_err("duplicate target identity");
    assert_eq!(err.code(), "validation_error");

    let empty_field = temp.dir().join("empty-field.jsonl");
    std::fs::write(
        &empty_field,
        format!(
            "{}\n",
            json!({"legacy_username": legacy_username, "issuer": "", "subject": "x"})
        ),
    )
    .expect("write map");
    let err = IdentityMap::load(&empty_field).expect_err("empty issuer");
    assert_eq!(err.code(), "validation_error");

    let err = IdentityMap::load(&temp.dir().join("absent.jsonl"))
        .expect_err("a missing map file must fail");
    assert_eq!(err.code(), "validation_error");

    assert_eq!(snapshot(temp.db()), before);
}

#[test]
fn a_tampered_package_is_rejected_by_the_precheck_with_zero_writes() {
    let temp = TempDb::new();
    let before = snapshot(temp.db());

    let changed = temp.dir().join("changed");
    copy_export("baseline", &changed);
    let papers = std::fs::read_to_string(changed.join("papers.jsonl")).expect("read papers");
    std::fs::write(
        changed.join("papers.jsonl"),
        papers.replace("diffusion", "diffusioN"),
    )
    .expect("write papers");
    let err = ExportPackage::load(&changed).expect_err("a changed file must fail the checksum");
    assert_eq!(err.code(), "validation_error");

    let wrong_count = temp.dir().join("wrong-count");
    copy_export("baseline", &wrong_count);
    let manifest_path = wrong_count.join("manifest.json");
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    for entry in manifest["files"].as_array_mut().expect("files") {
        if entry["name"] == json!("papers.jsonl") {
            let records = entry["records"].as_i64().expect("records");
            entry["records"] = json!(records + 1);
        }
    }
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).expect("serialise manifest"),
    )
    .expect("write manifest");
    let err = ExportPackage::load(&wrong_count).expect_err("a wrong record count must fail");
    assert_eq!(err.code(), "validation_error");

    let malformed = temp.dir().join("malformed");
    copy_export("baseline", &malformed);
    let papers = std::fs::read_to_string(malformed.join("papers.jsonl")).expect("read papers");
    let mut lines: Vec<&str> = papers.lines().collect();
    lines[0] = "{\"arxiv_id\":";
    std::fs::write(malformed.join("papers.jsonl"), lines.join("\n") + "\n").expect("write papers");
    repin_papers_manifest(&malformed);
    let err = ExportPackage::load(&malformed).expect_err("a malformed line must fail");
    assert_eq!(err.code(), "validation_error");

    let unknown_field = temp.dir().join("unknown-field");
    copy_export("baseline", &unknown_field);
    let papers = std::fs::read_to_string(unknown_field.join("papers.jsonl")).expect("read papers");
    let mut lines: Vec<String> = papers.lines().map(str::to_string).collect();
    let mut record: Value = serde_json::from_str(&lines[0]).expect("first record");
    record["unexpected"] = json!(1);
    lines[0] = serde_json::to_string(&record).expect("serialise record");
    std::fs::write(unknown_field.join("papers.jsonl"), lines.join("\n") + "\n")
        .expect("write papers");
    repin_papers_manifest(&unknown_field);
    let err = ExportPackage::load(&unknown_field).expect_err("an unknown field must fail");
    assert_eq!(err.code(), "validation_error");

    let future_version = temp.dir().join("future-version");
    copy_export("baseline", &future_version);
    let manifest_path = future_version.join("manifest.json");
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    manifest["format_version"] = json!(2);
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).expect("serialise manifest"),
    )
    .expect("write manifest");
    let err =
        ExportPackage::load(&future_version).expect_err("an unknown format version must fail");
    assert_eq!(err.code(), "validation_error");

    let missing_file = temp.dir().join("missing-file");
    copy_export("baseline", &missing_file);
    std::fs::remove_file(missing_file.join("users.jsonl")).expect("remove users.jsonl");
    let err = ExportPackage::load(&missing_file).expect_err("a missing required file must fail");
    assert_eq!(err.code(), "validation_error");

    let missing_directory = temp.dir().join("absent-package");
    let err = ExportPackage::load(&missing_directory).expect_err("a missing directory must fail");
    assert_eq!(err.code(), "validation_error");

    assert_eq!(snapshot(temp.db()), before);
}

#[test]
fn a_runtime_failure_rolls_back_the_batch_and_reports_it() {
    let temp = TempDb::new();
    let (package, map) = load("baseline");
    let target = package
        .papers
        .last()
        .expect("at least one paper")
        .arxiv_id
        .clone();
    assert!(
        target
            .chars()
            .all(|character| character.is_ascii_alphanumeric()
                || matches!(character, '.' | '/' | '-')),
        "a canonical identifier is inlined into the trigger: {target}"
    );

    // SQLite forbids bound parameters inside a trigger definition.
    let trigger = format!(
        "CREATE TRIGGER inject_import_failure BEFORE INSERT ON papers
         WHEN NEW.arxiv_id = '{target}'
         BEGIN SELECT RAISE(ABORT, 'injected import failure'); END"
    );
    temp.db()
        .write_tx(|connection| {
            connection.execute(&trigger, [])?;
            Ok(())
        })
        .expect("create trigger");

    let outcome = import::run(temp.db(), &package, &map, ImportMode::Import).expect("import");

    assert!(outcome.failed());
    let failure = outcome.report.failure.as_ref().expect("failure report");
    assert_eq!(failure.file, import::PAPERS_FILE);
    assert_eq!(failure.batch, 1);
    assert_eq!(failure.line_start, 1);
    assert_eq!(failure.line_end, package.papers.len());
    assert_eq!(failure.committed_batches, 0);
    assert_eq!(failure.error_code, "database_error");
    assert_eq!(outcome.report.papers.committed_batches, 0);
    assert_eq!(outcome.report.papers.inserted, 0);
    assert_eq!(common::count_rows(temp.db(), "papers"), 0);
    assert_eq!(common::count_rows(temp.db(), "paper_fts"), 0);
    assert_eq!(common::count_rows(temp.db(), "users"), 0);
    assert_eq!(common::corpus_generation(temp.db()), 0);

    temp.db()
        .write_tx(|connection| {
            connection.execute("DROP TRIGGER inject_import_failure", [])?;
            Ok(())
        })
        .expect("drop trigger");

    let retry = import::run(temp.db(), &package, &map, ImportMode::Import).expect("retry");
    assert!(!retry.failed());
    assert_eq!(
        common::count_rows(temp.db(), "papers"),
        package.papers.len() as i64
    );
    assert_eq!(
        common::count_rows(temp.db(), "users"),
        map.mappings().len() as i64
    );
}
