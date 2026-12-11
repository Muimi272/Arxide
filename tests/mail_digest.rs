//! Exercise the digest CLI on production TF-IDF and SVM artifacts.

mod common;

use std::collections::HashMap;
use std::process::{Command, Output};

use arxide::recommend;
use common::{TempDb, count_rows, sample_paper};
use rusqlite::params;
use serde_json::Value;

const FROM: &str = "2023-11-14T22:13:20Z";
const TO: &str = "2023-11-14T22:30:00Z";
const START: i64 = 1_700_000_000;
const END: i64 = START + 1000;
const ADDRESS: &str = "digest-test-recipient@example.test";
const PASSWORD: &str = "synthetic-smtp-password";

fn cli(db: &TempDb, args: &[&str], settings: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arxide"))
        .current_dir(db.dir())
        .env_clear()
        .env("DATA_DIR", db.dir())
        .env("DATABASE_PATH", db.path())
        .env("RUST_LOG", "trace")
        .envs(settings.iter().copied())
        .args(["mail", "digest"])
        .args(args)
        .output()
        .unwrap()
}

fn report(output: Output, expected: i32) -> Value {
    let standard_error = String::from_utf8(output.stderr).unwrap();
    let standard_output = String::from_utf8(output.stdout).unwrap();
    assert_eq!(output.status.code(), Some(expected), "{standard_error}");
    for private in [ADDRESS, PASSWORD, "mail-test-sender@example.test"] {
        assert!(!standard_output.contains(private) && !standard_error.contains(private));
    }
    serde_json::from_str(&standard_output).unwrap()
}

#[test]
fn dry_run_uses_distinct_tags_and_an_exclusive_window_without_writing() {
    let db = TempDb::new();
    assert_eq!(report(cli(&db, &[], &[]), 0)["status"], "disabled");
    assert_eq!(
        report(
            cli(
                &db,
                &[],
                &[("MAIL_ENABLED", "true"), ("MAIL_SMTP_PORT", "bad-port")]
            ),
            2
        )["status"],
        "smtp_unconfigured"
    );
    assert_eq!(
        report(cli(&db, &["--dry-run"], &[]), 1)["status"],
        "features_pending"
    );
    assert_eq!(count_rows(db.db(), "mail_digest_jobs"), 0);

    let mut paper_ids = Vec::new();
    for number in 1..=100 {
        let mut paper = sample_paper(&format!("2311.{number:05}"));
        let cohort = (number - 1) / 5;
        let theme = if cohort % 2 == 0 {
            "spectraltexturegeometry"
        } else {
            "graphkernelembedding"
        };
        paper.title = format!("Paper {number} <study> of {theme} cohort{cohort:02} matrix");
        paper.abstract_text =
            format!("Measurements of {theme} cohort{cohort:02} over rarepublicfeatures.");
        paper.updated_at = match number {
            1 => START - 1,
            30 => END,
            _ => START + (number - 2),
        };
        let id = db.db().write(|tx| tx.upsert_paper(&paper)).unwrap();
        paper_ids.push((paper.arxiv_id, id));
    }
    db.db()
        .write_tx(|connection| {
            connection.execute(
                "INSERT INTO users (user_id, issuer, subject, username, email, created_at)
             VALUES (1, 'test', 'one', 'one', ?1, 0), (2, 'test', 'two', 'two', NULL, 0),
                    (3, 'test', 'three', 'three', 'untagged@example.test', 0)",
                [ADDRESS],
            )?;
            connection.execute_batch(
                "INSERT INTO tags (tag_id, user_id, name, created_at) VALUES
             (1, 1, 'kernels', 0), (2, 1, 'textures', 0), (3, 1, 'empty', 0), (4, 2, 'second', 0);",
            )?;
            for (tag, id) in [
                (1, paper_ids[2].1),
                (2, paper_ids[6].1),
                (4, paper_ids[7].1),
            ] {
                connection.execute(
                    "INSERT INTO tagged_papers (tag_id, paper_id, added_at) VALUES (?1, ?2, 0)",
                    params![tag, id],
                )?;
            }
            Ok(())
        })
        .unwrap();
    recommend::build_features(db.db(), db.dir()).unwrap();
    let scores = |tag| -> HashMap<_, _> {
        let report = recommend::score_tag(db.db(), db.dir(), 1, tag, 0.01, true).unwrap();
        report
            .scores
            .unwrap_or_else(|| {
                panic!(
                    "tag {tag} fit status {} with {} positive samples",
                    report.status, report.positive_samples
                )
            })
            .into_iter()
            .collect()
    };
    let kernels = scores("kernels");
    let textures = scores("textures");
    let mut expected = paper_ids[1..]
        .iter()
        .filter(|(arxiv_id, id)| {
            *id != paper_ids[2].1 && *id != paper_ids[6].1 && *arxiv_id != paper_ids[29].0
        })
        .map(|(arxiv_id, id)| (arxiv_id, *id, kernels[arxiv_id].max(textures[arxiv_id])))
        .collect::<Vec<_>>();
    expected.sort_unstable_by(|(_, a_id, a), (_, b_id, b)| b.total_cmp(a).then(b_id.cmp(a_id)));

    let plan = ["--from", FROM, "--to", TO];
    let preview = vec!["--dry-run", plan[0], plan[1], plan[2], plan[3]];
    let generation = common::corpus_generation(db.db());
    let dry = report(cli(&db, &preview, &[]), 0);
    assert_eq!(dry["window"], serde_json::json!({"from":START,"to":END}));
    assert_eq!(dry["status"], "preview");
    assert_eq!(dry["eligible"], 1);
    assert_eq!(dry["invalid_email"], 1);
    assert_eq!(dry["insufficient_tags"], 1);
    let html = dry["previews"][0]["html"].as_str().unwrap();
    assert!(html.contains("&#60;study&#62;"));
    let urls: Vec<_> = html
        .split("https://arxiv.org/abs/")
        .skip(1)
        .map(|tail| tail.split('"').next().unwrap())
        .collect();
    assert_eq!(
        urls,
        expected
            .iter()
            .take(20)
            .map(|(id, _, _)| id.as_str())
            .collect::<Vec<_>>()
    );
    assert_eq!(count_rows(db.db(), "mail_digest_jobs"), 0);

    let smtp = [
        ("MAIL_ENABLED", "true"),
        ("MAIL_SMTP_HOST", "smtp.example.test"),
        ("MAIL_SMTP_USERNAME", "synthetic-account"),
        ("MAIL_SMTP_PASSWORD", PASSWORD),
        ("MAIL_FROM", "mail-test-sender@example.test"),
    ];
    assert_eq!(report(cli(&db, &preview, &smtp), 0), dry);
    assert_eq!(report(cli(&db, &plan, &smtp), 0)["queued"], 1);
    let duplicate = report(cli(&db, &plan, &smtp), 0);
    assert_eq!(duplicate["queued"], 0);
    assert_eq!(duplicate["already_queued"], 1);
    assert_eq!(count_rows(db.db(), "mail_digest_jobs"), 1);
    assert_eq!(common::corpus_generation(db.db()), generation);
}
