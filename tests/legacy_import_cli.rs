//! AC-102 fault reproduction and dry-run prediction through the normal CLI
//! entry.
//!
//! 502 valid, not yet imported papers are written into a temporary package, a
//! `BEFORE INSERT ON papers` trigger makes the 502nd write fail, and the import
//! runs through `arxide db import`. The first batch must survive, the second
//! batch must be rolled back completely, and removing the trigger must let the
//! same package fill the gap without duplicating anything.
//!
//! A second, small package checks that `--dry-run` predicts the applied run:
//! the same counters, the same orphan favorites and the same claims, with
//! nothing written to the target database.

use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const PAPER_COUNT: usize = 502;

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn paper_line(index: usize) -> String {
    let arxiv_id = format!("2401.{index:05}");
    let record = json!({
        "arxiv_id": arxiv_id,
        "legacy_key": arxiv_id,
        "version": 1,
        "title": format!("Synthetic paper {index}"),
        "abstract": format!("Abstract of synthetic paper {index} about diffusion models."),
        "submitted_at": 1_704_000_000 + index as i64,
        "updated_at": 1_704_000_000 + index as i64,
        "abs_url": format!("https://arxiv.org/abs/{arxiv_id}v1"),
        "pdf_url": format!("https://arxiv.org/pdf/{arxiv_id}v1"),
        "authors": [format!("Author {index}")],
        "categories": [{"code": "cs.CV", "is_primary": true}],
    });
    serde_json::to_string(&record).expect("serialise paper record")
}

fn write_package(directory: &Path) {
    std::fs::create_dir_all(directory).expect("create package directory");

    let papers = (1..=PAPER_COUNT)
        .map(paper_line)
        .collect::<Vec<String>>()
        .join("\n")
        + "\n";
    let users = serde_json::to_string(&json!({
        "legacy_username": "legacy-cli",
        "email": "cli@example.org",
        "last_active_at": 1_700_000_000,
        "tags": [{"name": "todo", "papers": ["2401.00001", "2401.00502"]}],
    }))
    .expect("serialise user record")
        + "\n";
    let issues = String::new();

    std::fs::write(directory.join("papers.jsonl"), papers.as_bytes()).expect("write papers.jsonl");
    std::fs::write(directory.join("users.jsonl"), users.as_bytes()).expect("write users.jsonl");
    std::fs::write(directory.join("export_issues.jsonl"), issues.as_bytes())
        .expect("write export_issues.jsonl");

    let manifest = json!({
        "format_version": 1,
        "files": [
            {"name": "papers.jsonl", "records": PAPER_COUNT, "sha256": sha256_hex(papers.as_bytes())},
            {"name": "users.jsonl", "records": 1, "sha256": sha256_hex(users.as_bytes())},
            {"name": "export_issues.jsonl", "records": 0, "sha256": sha256_hex(issues.as_bytes())},
        ],
    });
    std::fs::write(
        directory.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).expect("serialise manifest"),
    )
    .expect("write manifest.json");
}

fn write_identity_map(path: &Path) {
    let line = serde_json::to_string(&json!({
        "legacy_username": "legacy-cli",
        "issuer": "arxide-test-proxy",
        "subject": "cli-stable-id",
    }))
    .expect("serialise mapping");
    std::fs::write(path, format!("{line}\n")).expect("write identity map");
}

fn named_paper_line(arxiv_id: &str, title: &str) -> String {
    let record = json!({
        "arxiv_id": arxiv_id,
        "legacy_key": arxiv_id,
        "version": 1,
        "title": title,
        "abstract": format!("Abstract of {arxiv_id}."),
        "submitted_at": 1_704_000_000,
        "updated_at": 1_704_000_000,
        "abs_url": format!("https://arxiv.org/abs/{arxiv_id}v1"),
        "pdf_url": format!("https://arxiv.org/pdf/{arxiv_id}v1"),
        "authors": ["Ada Lovelace"],
        "categories": [{"code": "cs.CV", "is_primary": true}],
    });
    serde_json::to_string(&record).expect("serialise paper record")
}

/// Three papers, one mapped account with a resolvable and an orphan favorite
/// plus an empty tag, and one unmapped account.
fn write_prediction_package(directory: &Path) {
    std::fs::create_dir_all(directory).expect("create package directory");

    let papers = [
        named_paper_line("2401.00001", "Diffusion models for synthesis"),
        named_paper_line("2401.00002", "A second synthetic paper"),
        named_paper_line("cs/0102003", "A historical identifier"),
    ]
    .join("\n")
        + "\n";
    let users = [
        json!({
            "legacy_username": "legacy-mapped",
            "email": "mapped@example.org",
            "last_active_at": 1_700_000_000,
            "tags": [
                {"name": "todo", "papers": ["2401.00001", "2401.99999"]},
                {"name": "empty", "papers": []},
            ],
        }),
        json!({
            "legacy_username": "legacy-unmapped",
            "email": null,
            "last_active_at": null,
            "tags": [{"name": "later", "papers": ["2401.00002"]}],
        }),
    ]
    .iter()
    .map(|record| serde_json::to_string(record).expect("serialise user record"))
    .collect::<Vec<String>>()
    .join("\n")
        + "\n";
    let issues = String::new();

    std::fs::write(directory.join("papers.jsonl"), papers.as_bytes()).expect("write papers.jsonl");
    std::fs::write(directory.join("users.jsonl"), users.as_bytes()).expect("write users.jsonl");
    std::fs::write(directory.join("export_issues.jsonl"), issues.as_bytes())
        .expect("write export_issues.jsonl");

    let manifest = json!({
        "format_version": 1,
        "files": [
            {"name": "papers.jsonl", "records": 3, "sha256": sha256_hex(papers.as_bytes())},
            {"name": "users.jsonl", "records": 2, "sha256": sha256_hex(users.as_bytes())},
            {"name": "export_issues.jsonl", "records": 0, "sha256": sha256_hex(issues.as_bytes())},
        ],
    });
    std::fs::write(
        directory.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).expect("serialise manifest"),
    )
    .expect("write manifest.json");
}

fn write_prediction_identity_map(path: &Path) {
    let line = serde_json::to_string(&json!({
        "legacy_username": "legacy-mapped",
        "issuer": "arxide-test-proxy",
        "subject": "mapped-stable-id",
    }))
    .expect("serialise mapping");
    std::fs::write(path, format!("{line}\n")).expect("write identity map");
}

fn run_cli(directory: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arxide"))
        .args(args)
        .current_dir(directory)
        .env("DATA_DIR", directory)
        .env("DATABASE_PATH", directory.join("arxide.db"))
        .env_remove("ARXIDE_CONFIG_FILE")
        .env_remove("RUST_LOG")
        .output()
        .expect("run arxide")
}

fn query(database: &Path, sql: &str) -> i64 {
    let connection = rusqlite::Connection::open(database).expect("open target database");
    connection
        .query_row(sql, [], |row| row.get(0))
        .expect("query target database")
}

fn install_trigger(database: &Path) {
    let connection = rusqlite::Connection::open(database).expect("open target database");
    connection
        .execute_batch(
            "CREATE TRIGGER inject_import_failure BEFORE INSERT ON papers
             WHEN NEW.arxiv_id = '2401.00502'
             BEGIN SELECT RAISE(ABORT, 'injected import failure'); END;",
        )
        .expect("create trigger");
}

fn drop_trigger(database: &Path) {
    let connection = rusqlite::Connection::open(database).expect("open target database");
    connection
        .execute_batch("DROP TRIGGER inject_import_failure;")
        .expect("drop trigger");
}

fn report_of(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("reconciliation report on stdout")
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

#[test]
fn a_tampered_package_and_an_invalid_map_exit_with_code_2_and_write_nothing() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let root = directory.path();
    let package = root.join("export");
    write_package(&package);
    let map = root.join("identity-map.jsonl");
    write_identity_map(&map);
    let database = root.join("arxide.db");
    let package_arg = package.to_str().expect("package path");
    let map_arg = map.to_str().expect("map path");

    let migrate = run_cli(root, &["db", "migrate"]);
    assert!(
        migrate.status.success(),
        "db migrate failed: {}",
        stderr_of(&migrate)
    );

    let tampered = root.join("tampered");
    std::fs::create_dir_all(&tampered).expect("create tampered package");
    for name in [
        "papers.jsonl",
        "users.jsonl",
        "export_issues.jsonl",
        "manifest.json",
    ] {
        std::fs::copy(package.join(name), tampered.join(name)).expect("copy package file");
    }
    let papers = std::fs::read_to_string(tampered.join("papers.jsonl")).expect("read papers");
    std::fs::write(
        tampered.join("papers.jsonl"),
        papers.replace("Synthetic paper 1", "Tampered paper 1"),
    )
    .expect("write tampered papers");

    let checksum_failure = run_cli(
        root,
        &[
            "db",
            "import",
            "--input",
            tampered.to_str().expect("tampered path"),
            "--identity-map",
            map_arg,
        ],
    );
    assert_eq!(
        checksum_failure.status.code(),
        Some(2),
        "a checksum mismatch must exit with code 2: {}",
        stderr_of(&checksum_failure)
    );
    assert!(
        stderr_of(&checksum_failure).contains("validation_error"),
        "the error code must be reported: {}",
        stderr_of(&checksum_failure)
    );

    let duplicate_map = root.join("duplicate-map.jsonl");
    let line = std::fs::read_to_string(&map).expect("read map");
    std::fs::write(&duplicate_map, format!("{line}{line}")).expect("write duplicate map");
    let map_failure = run_cli(
        root,
        &[
            "db",
            "import",
            "--input",
            package_arg,
            "--identity-map",
            duplicate_map.to_str().expect("duplicate map path"),
        ],
    );
    assert_eq!(
        map_failure.status.code(),
        Some(2),
        "a duplicate mapping must exit with code 2: {}",
        stderr_of(&map_failure)
    );

    assert_eq!(query(&database, "SELECT count(*) FROM papers"), 0);
    assert_eq!(query(&database, "SELECT count(*) FROM paper_fts"), 0);
    assert_eq!(query(&database, "SELECT count(*) FROM users"), 0);
    assert_eq!(
        query(&database, "SELECT count(*) FROM legacy_account_claims"),
        0
    );
    assert_eq!(
        query(
            &database,
            "SELECT corpus_generation FROM instance_settings WHERE singleton = 1"
        ),
        0,
        "a rejected precheck must not commit a batch"
    );
}

#[test]
fn a_failing_second_batch_keeps_the_first_batch_and_can_be_resumed() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let root = directory.path();
    let package = root.join("export");
    write_package(&package);
    let map = root.join("identity-map.jsonl");
    write_identity_map(&map);
    let database = root.join("arxide.db");
    let package_arg = package.to_str().expect("package path");
    let map_arg = map.to_str().expect("map path");

    let migrate = run_cli(root, &["db", "migrate"]);
    assert!(
        migrate.status.success(),
        "db migrate failed: {}",
        stderr_of(&migrate)
    );

    let dry_run = run_cli(
        root,
        &[
            "db",
            "import",
            "--input",
            package_arg,
            "--identity-map",
            map_arg,
            "--dry-run",
        ],
    );
    assert!(
        dry_run.status.success(),
        "dry run must pass the precheck: {}",
        stderr_of(&dry_run)
    );
    let dry_report = report_of(&dry_run);
    assert_eq!(dry_report["mode"], "dry_run");
    assert_eq!(dry_report["papers"]["legacy_records"], 502);
    let batches = dry_report["papers"]["batches"]
        .as_array()
        .expect("batch list");
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0]["line_start"], 1);
    assert_eq!(batches[0]["line_end"], 500);
    assert_eq!(batches[1]["line_start"], 501);
    assert_eq!(batches[1]["line_end"], 502);
    assert_eq!(query(&database, "SELECT count(*) FROM papers"), 0);

    install_trigger(&database);

    let failed = run_cli(
        root,
        &[
            "db",
            "import",
            "--input",
            package_arg,
            "--identity-map",
            map_arg,
        ],
    );
    assert_eq!(
        failed.status.code(),
        Some(1),
        "a runtime failure must exit with code 1: {}",
        stderr_of(&failed)
    );
    let report = report_of(&failed);
    assert_eq!(report["failure"]["file"], "papers.jsonl");
    assert_eq!(report["failure"]["batch"], 2);
    assert_eq!(report["failure"]["line_start"], 501);
    assert_eq!(report["failure"]["line_end"], 502);
    assert_eq!(report["failure"]["committed_batches"], 1);
    assert_eq!(report["papers"]["committed_batches"], 1);
    assert_eq!(report["users"]["transactions_committed"], 0);
    assert_eq!(report["corpus_generation"]["before"], 0);
    assert_eq!(report["corpus_generation"]["after"], 1);

    assert_eq!(query(&database, "SELECT count(*) FROM papers"), 500);
    assert_eq!(query(&database, "SELECT count(*) FROM paper_fts"), 500);
    assert_eq!(
        query(
            &database,
            "SELECT count(*) FROM papers WHERE arxiv_id = '2401.00500'"
        ),
        1,
        "the first batch must be committed"
    );
    assert_eq!(
        query(
            &database,
            "SELECT count(*) FROM papers WHERE arxiv_id IN ('2401.00501', '2401.00502')"
        ),
        0,
        "the failed batch must not leave papers behind"
    );
    assert_eq!(
        query(
            &database,
            "SELECT count(*) FROM paper_authors pa
             JOIN papers p ON p.paper_id = pa.paper_id
             WHERE p.arxiv_id IN ('2401.00501', '2401.00502')"
        ),
        0
    );
    assert_eq!(
        query(
            &database,
            "SELECT count(*) FROM paper_categories pc
             JOIN papers p ON p.paper_id = pc.paper_id
             WHERE p.arxiv_id IN ('2401.00501', '2401.00502')"
        ),
        0
    );
    assert_eq!(
        query(
            &database,
            "SELECT count(*) FROM paper_fts WHERE rowid IN (
                SELECT paper_id FROM papers WHERE arxiv_id IN ('2401.00501', '2401.00502'))"
        ),
        0
    );
    assert_eq!(query(&database, "SELECT count(*) FROM users"), 0);
    assert_eq!(
        query(&database, "SELECT count(*) FROM legacy_account_claims"),
        0
    );
    assert_eq!(query(&database, "SELECT count(*) FROM tags"), 0);
    assert_eq!(
        query(
            &database,
            "SELECT corpus_generation FROM instance_settings WHERE singleton = 1"
        ),
        1,
        "only the first batch may publish a corpus generation"
    );

    drop_trigger(&database);

    let resumed = run_cli(
        root,
        &[
            "db",
            "import",
            "--input",
            package_arg,
            "--identity-map",
            map_arg,
        ],
    );
    assert!(
        resumed.status.success(),
        "the resumed import must succeed: {}",
        stderr_of(&resumed)
    );
    let report = report_of(&resumed);
    assert_eq!(report["papers"]["inserted"], 2);
    assert_eq!(report["papers"]["skipped_same"], 500);
    assert_eq!(report["papers"]["committed_batches"], 1);
    assert_eq!(report["users"]["transactions_committed"], 1);
    assert_eq!(report["favorites"]["created"], 2);
    assert_eq!(report["corpus_generation"]["after"], 2);

    assert_eq!(query(&database, "SELECT count(*) FROM papers"), 502);
    assert_eq!(query(&database, "SELECT count(*) FROM paper_fts"), 502);
    assert_eq!(query(&database, "SELECT count(*) FROM users"), 1);
    assert_eq!(
        query(&database, "SELECT count(*) FROM legacy_account_claims"),
        1
    );
    assert_eq!(query(&database, "SELECT count(*) FROM tags"), 1);
    assert_eq!(query(&database, "SELECT count(*) FROM tagged_papers"), 2);

    let again = run_cli(
        root,
        &[
            "db",
            "import",
            "--input",
            package_arg,
            "--identity-map",
            map_arg,
        ],
    );
    assert!(
        again.status.success(),
        "the third run must succeed: {}",
        stderr_of(&again)
    );
    let report = report_of(&again);
    assert_eq!(report["papers"]["skipped_same"], 502);
    assert_eq!(report["papers"]["committed_batches"], 0);
    assert_eq!(report["users"]["transactions_committed"], 0);
    assert_eq!(report["users"]["already_claimed"], 1);
    assert_eq!(report["tags"]["created"], 0);
    assert_eq!(report["tags"]["existing"], 1);
    assert_eq!(report["favorites"]["created"], 0);
    assert_eq!(report["favorites"]["existing"], 2);
    assert_eq!(report["corpus_generation"]["after"], 2);

    assert_eq!(query(&database, "SELECT count(*) FROM papers"), 502);
    assert_eq!(query(&database, "SELECT count(*) FROM paper_fts"), 502);
    assert_eq!(query(&database, "SELECT count(*) FROM tagged_papers"), 2);
    assert_eq!(
        query(
            &database,
            "SELECT corpus_generation FROM instance_settings WHERE singleton = 1"
        ),
        2,
        "a run without changes must not publish a generation"
    );
}

#[test]
fn a_dry_run_predicts_the_favorites_and_claims_of_the_import() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let root = directory.path();
    let package = root.join("export");
    write_prediction_package(&package);
    let map = root.join("identity-map.jsonl");
    write_prediction_identity_map(&map);
    let database = root.join("arxide.db");
    let package_arg = package.to_str().expect("package path");
    let map_arg = map.to_str().expect("map path");

    let migrate = run_cli(root, &["db", "migrate"]);
    assert!(
        migrate.status.success(),
        "db migrate failed: {}",
        stderr_of(&migrate)
    );

    let dry_run = run_cli(
        root,
        &[
            "db",
            "import",
            "--input",
            package_arg,
            "--identity-map",
            map_arg,
            "--dry-run",
        ],
    );
    assert!(
        dry_run.status.success(),
        "dry run must pass the precheck: {}",
        stderr_of(&dry_run)
    );
    let predicted = report_of(&dry_run);

    assert_eq!(predicted["mode"], "dry_run");
    assert_eq!(predicted["papers"]["inserted"], 3);
    assert_eq!(predicted["papers"]["committed_batches"], 0);
    assert_eq!(predicted["papers"]["batches"][0]["line_start"], 1);
    assert_eq!(predicted["papers"]["batches"][0]["line_end"], 3);
    assert_eq!(predicted["papers"]["batches"][0]["written"], 3);
    assert_eq!(predicted["papers"]["batches"][0]["committed"], false);
    assert_eq!(predicted["users"]["mapped"], 1);
    assert_eq!(predicted["users"]["unmapped"], 1);
    assert_eq!(predicted["users"]["transactions_committed"], 0);
    assert_eq!(predicted["users"]["claims"][0]["user_id"], Value::Null);
    assert_eq!(predicted["users"]["claims"][0]["action"], "created");
    assert_eq!(predicted["users"]["claims"][0]["tags_created"], 2);
    assert_eq!(predicted["users"]["claims"][0]["favorites_created"], 1);
    assert_eq!(
        predicted["users"]["skipped_unmapped"][0]["status"],
        "skipped_unmapped"
    );
    assert_eq!(predicted["users"]["skipped_unmapped"][0]["favorites"], 1);
    assert_eq!(predicted["tags"]["created"], 2);
    assert_eq!(predicted["favorites"]["created"], 1);
    assert_eq!(predicted["favorites"]["orphan"], 1);
    assert_eq!(
        predicted["favorites"]["orphan_entries"][0]["legacy_username"],
        "legacy-mapped"
    );
    assert_eq!(predicted["favorites"]["orphan_entries"][0]["tag"], "todo");
    assert_eq!(
        predicted["favorites"]["orphan_entries"][0]["paper"],
        "2401.99999"
    );
    assert_eq!(predicted["emails"]["legacy_with_email"], 1);
    assert_eq!(predicted["emails"]["applied"], 1);
    assert_eq!(predicted["corpus_generation"]["before"], 0);
    assert_eq!(predicted["corpus_generation"]["after"], 0);
    assert_eq!(predicted["failure"], Value::Null);

    assert_eq!(query(&database, "SELECT count(*) FROM papers"), 0);
    assert_eq!(query(&database, "SELECT count(*) FROM users"), 0);
    assert_eq!(query(&database, "SELECT count(*) FROM tags"), 0);
    assert_eq!(query(&database, "SELECT count(*) FROM tagged_papers"), 0);
    assert_eq!(
        query(
            &database,
            "SELECT corpus_generation FROM instance_settings WHERE singleton = 1"
        ),
        0,
        "a dry run must not publish a corpus generation"
    );

    let applied = run_cli(
        root,
        &[
            "db",
            "import",
            "--input",
            package_arg,
            "--identity-map",
            map_arg,
        ],
    );
    assert!(
        applied.status.success(),
        "the import must succeed: {}",
        stderr_of(&applied)
    );
    let report = report_of(&applied);

    assert_eq!(report["mode"], "import");
    assert_eq!(report["papers"]["committed_batches"], 1);
    assert_eq!(report["papers"]["batches"][0]["committed"], true);
    assert_eq!(report["users"]["transactions_committed"], 1);
    assert_eq!(report["users"]["claims"][0]["user_id"], 1);
    assert_eq!(report["corpus_generation"]["after"], 1);

    for path in [
        "package",
        "papers/legacy_records",
        "papers/inserted",
        "papers/updated",
        "papers/skipped_same",
        "papers/skipped_newer",
        "papers/id_differences",
        "papers/version_differences",
        "papers/time_differences",
        "papers/author_differences",
        "papers/category_differences",
        "users/legacy_records",
        "users/mapped",
        "users/unmapped",
        "users/claimed_new_users",
        "users/claimed_existing_users",
        "users/already_claimed",
        "users/skipped_unmapped",
        "tags",
        "favorites",
        "emails",
        "source_issues",
    ] {
        assert_eq!(
            predicted[path], report[path],
            "the dry run and the import disagree on {path}"
        );
    }

    let mut predicted_claim = predicted["users"]["claims"][0].clone();
    let mut applied_claim = report["users"]["claims"][0].clone();
    predicted_claim
        .as_object_mut()
        .expect("predicted claim object")
        .remove("user_id");
    applied_claim
        .as_object_mut()
        .expect("applied claim object")
        .remove("user_id");
    assert_eq!(
        predicted_claim, applied_claim,
        "the predicted claim must match the applied claim"
    );

    assert_eq!(query(&database, "SELECT count(*) FROM papers"), 3);
    assert_eq!(query(&database, "SELECT count(*) FROM paper_fts"), 3);
    assert_eq!(query(&database, "SELECT count(*) FROM users"), 1);
    assert_eq!(
        query(&database, "SELECT count(*) FROM legacy_account_claims"),
        1
    );
    assert_eq!(query(&database, "SELECT count(*) FROM tags"), 2);
    assert_eq!(
        query(&database, "SELECT count(*) FROM tagged_papers"),
        1,
        "the orphan favorite must not be written"
    );
}
