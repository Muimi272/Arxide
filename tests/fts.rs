//! AC-003 checks through the production search layer and index CLI.

mod common;

use std::process::{Command, Output};

use arxide::search::{SearchOptions, compile_match, explain, search};
use common::{TempDb, corpus_generation, fts_document, sample_paper};
use serde_json::{Value, json};

#[test]
fn unicode_phrase_prefix_and_boolean_literals_match_indexed_fields() {
    let temp = TempDb::new();
    let mut first = sample_paper("2401.0001");
    first.title = "Évolution of self supervised learning".into();
    first.abstract_text = "A transformer for semantic retrieval".into();
    first.authors = vec!["Zoë Álvarez".into(), "Second Author".into()];
    let mut second = sample_paper("2401.0002");
    second.title = "Self evaluation and supervised diffusion".into();
    second.abstract_text = "Application of the OR operation".into();
    second.authors = vec!["Unrelated author".into()];
    second.categories.clear();
    temp.db()
        .write(|tx| {
            tx.upsert_paper(&first)?;
            tx.upsert_paper(&second)?;
            Ok(())
        })
        .unwrap();
    for query in [
        "EVOLUTION",
        "alvarez",
        "ZOE evolut*",
        "\"self supervised\"",
        "semantic retriev*",
        "\"cs CV\"",
    ] {
        let page = search(temp.db(), query, SearchOptions::default()).unwrap();
        assert_eq!(page.hits.len(), 1, "query {query}");
        assert_eq!(page.hits[0].paper.arxiv_id, first.arxiv_id);
        assert_eq!(page.hits[0].authors, first.authors);
        assert_eq!(page.hits[0].categories[0].code, "cs.CV");
        assert!(page.hits[0].categories[0].is_primary);
    }
    let both = search(temp.db(), "self supervised", SearchOptions::default()).unwrap();
    assert_eq!(both.hits.len(), 2);
    let or = search(temp.db(), "OR", SearchOptions::default()).unwrap();
    assert_eq!(or.hits[0].paper.arxiv_id, second.arxiv_id);
    for query in [
        "foo OR bar",
        "title:foo",
        "NEAR(a b)",
        "^start",
        "\" OR 1=1 --",
        "xxx\0xxx",
        "\"unterminated",
        "***",
        " \n ",
        "",
        "no_such_term",
    ] {
        assert!(
            search(temp.db(), query, SearchOptions::default())
                .unwrap()
                .hits
                .is_empty(),
            "query {query:?}"
        );
    }
    assert_eq!(
        compile_match("self \"supervised learning\" trans*")
            .unwrap()
            .unwrap(),
        "\"self\" AND \"supervised learning\" AND \"trans\"*"
    );
    assert_eq!(
        compile_match("é".repeat(257).as_str()).unwrap_err().code(),
        "validation_error"
    );
    assert!(compile_match("é".repeat(256).as_str()).is_ok());
    for options in [
        SearchOptions {
            page_number: 0,
            ..SearchOptions::default()
        },
        SearchOptions {
            page_size: 0,
            ..SearchOptions::default()
        },
        SearchOptions {
            page_size: u32::MAX,
            page_number: u32::MAX,
            ..SearchOptions::default()
        },
    ] {
        assert_eq!(
            search(temp.db(), "self", options).unwrap_err().code(),
            "validation_error"
        );
    }
}

#[test]
fn rank_ties_pagination_filtering_and_associations_use_the_production_match_query() {
    let temp = TempDb::new();
    let db = temp.db();
    let db_ids = db
        .write(|tx| {
            let mut ids = Vec::new();
            for (index, updated_at) in [100, 200, 300, 300, 250].into_iter().enumerate() {
                let mut paper = sample_paper(&format!("2401.{:04}", index + 1));
                paper.updated_at = updated_at;
                paper.title = if index == 4 { "weighted" } else { "regular" }.into();
                paper.abstract_text = "weighted result".into();
                ids.push(tx.upsert_paper(&paper)?);
            }
            Ok(ids)
        })
        .unwrap();
    db.write_tx(|connection| {
        connection.execute_batch("INSERT INTO users (user_id, issuer, subject, username, created_at) VALUES
            (1, 'test', 'one', 'One', 0), (2, 'test', 'two', 'Two', 0);
            INSERT INTO tags(tag_id, user_id, name, created_at) VALUES (1, 1, 'own', 0), (2, 2, 'other', 0);")?;
        connection.execute("INSERT INTO tagged_papers(tag_id, paper_id, added_at) VALUES (1, ?1, 0), (2, ?2, 0)", [db_ids[3], db_ids[2]])?;
        Ok(())
    }).unwrap();
    let options = SearchOptions {
        updated_since: Some(200),
        user_id: Some(1),
        page_size: 2,
        ..SearchOptions::default()
    };
    let first = search(db, "weighted", options).unwrap();
    let ids = |page: &arxide::search::SearchPage| {
        page.hits
            .iter()
            .map(|hit| hit.paper.paper_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&first), [db_ids[4], db_ids[3]]);
    assert!(first.hits[0].score < first.hits[1].score);
    assert_eq!(first.hits[1].tags, ["own"]);
    assert!(first.has_next);
    let second = search(
        db,
        "weighted",
        SearchOptions {
            page_number: 2,
            ..options
        },
    )
    .unwrap();
    assert_eq!(ids(&second), [db_ids[2], db_ids[1]]);
    assert!(!second.has_next);
    assert!(second.hits[0].tags.is_empty());
    let excluded = search(
        db,
        "weighted",
        SearchOptions {
            skip_have: true,
            ..options
        },
    )
    .unwrap();
    assert_eq!(ids(&excluded), [db_ids[4], db_ids[2]]);
    let anonymous = search(
        db,
        "weighted",
        SearchOptions {
            user_id: None,
            skip_have: true,
            ..options
        },
    )
    .unwrap();
    assert_eq!(ids(&anonymous), ids(&first));
    assert!(anonymous.hits.iter().all(|hit| hit.tags.is_empty()));
    let plan = explain(db, "weighted", options).unwrap();
    assert!(
        plan.iter()
            .any(|line| line.contains("paper_fts VIRTUAL TABLE INDEX") && line.contains(":M")),
        "{plan:?}"
    );
}

#[test]
fn audit_and_rebuild_report_separate_differences_and_repair_only_the_selected_scope() {
    let temp = TempDb::new();
    let db = temp.db();
    let (first, second, third) = db
        .write(|tx| {
            Ok((
                tx.upsert_paper(&sample_paper("2401.0001"))?,
                tx.upsert_paper(&sample_paper("hep-th/9901001"))?,
                tx.upsert_paper(&sample_paper("2401.0003"))?,
            ))
        })
        .unwrap();
    let generation = corpus_generation(db);
    let expected_clean = json!({"status": "clean", "papers": 3, "fts_rows": 3,
        "missing_in_fts": 0, "extra_in_fts": 0, "content_mismatch": 0, "integrity_check": "ok",
        "samples": {"missing_in_fts": [], "extra_in_fts": [], "content_mismatch": []}});
    assert_eq!(report(&cli(&temp, &["index", "audit"]), 0), expected_clean);
    let third_before = fts_document(db, third);
    db.write_tx(|conn| {
        conn.execute("DELETE FROM paper_fts WHERE rowid = ?1", [second])?;
        conn.execute(
            "UPDATE paper_fts SET title = 'changed index only' WHERE rowid = ?1",
            [first],
        )?;
        conn.execute(
            "INSERT INTO paper_fts(rowid, title) VALUES (100, 'extra')",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let changed_first = fts_document(db, first);
    let differences = json!({"status": "inconsistent", "papers": 3, "fts_rows": 3,
        "missing_in_fts": 1, "extra_in_fts": 1, "content_mismatch": 1, "integrity_check": "ok",
        "samples": {"missing_in_fts": [second], "extra_in_fts": [100], "content_mismatch": [first]}});
    assert_eq!(report(&cli(&temp, &["index", "audit"]), 7), differences);
    assert_eq!(fts_document(db, first), changed_first);
    assert!(fts_document(db, second).is_none());
    assert_eq!(corpus_generation(db), generation);

    let output = cli(&temp, &["index", "rebuild", "--paper", "hep-th/9901001"]);
    let single = report(&output, 0);
    assert_eq!(single["status"], "rebuilt");
    assert_eq!(single["scope"], "paper");
    assert_eq!(single["arxiv_id"], "hep-th/9901001");
    assert_eq!(single["rebuilt_rows"], 1);
    assert!(single["elapsed_ms"].is_u64());
    assert_eq!(fts_document(db, first), changed_first);
    assert_eq!(fts_document(db, third), third_before);
    assert!(fts_document(db, second).is_some());
    for (id, code) in [("2401.0001v2", 2), ("2401.0009", 3)] {
        let output = cli(&temp, &["index", "rebuild", "--paper", id]);
        assert_exit_no_report(&output, code);
    }

    let rebuilt = report(&cli(&temp, &["index", "rebuild"]), 0);
    assert_eq!(rebuilt["scope"], "all");
    assert_eq!(rebuilt["rebuilt_rows"], 3);
    assert!(!rebuilt.as_object().unwrap().contains_key("arxiv_id"));
    assert_eq!(report(&cli(&temp, &["index", "audit"]), 0), expected_clean);
    assert_eq!(corpus_generation(db), generation);
}

#[test]
fn audit_catches_fts_corruption_and_bounds_sorted_examples() {
    let temp = TempDb::new();
    let db = temp.db();
    db.write(|tx| {
        let id = tx.upsert_paper(&sample_paper("2401.0001"))?;
        tx.connection()
            .execute("DELETE FROM paper_fts_docsize WHERE id = ?1", [id])?;
        for id in (100..125).rev() {
            tx.connection().execute(
                "INSERT INTO paper_fts (rowid, title) VALUES (?1, 'Unrelated paper')",
                [id],
            )?;
        }
        Ok(())
    })
    .unwrap();
    let audit = report(&cli(&temp, &["index", "audit"]), 7);
    assert_eq!(audit["integrity_check"], "failed");
    assert_eq!(audit["extra_in_fts"], 25);
    assert_eq!(
        audit["samples"]["extra_in_fts"],
        json!((100..120).collect::<Vec<_>>())
    );
    assert_eq!(common::count_rows(db, "paper_fts_docsize"), 25);
    let rebuilt = report(&cli(&temp, &["index", "rebuild"]), 0);
    assert_eq!(rebuilt["rebuilt_rows"], 1);
    let repaired = report(&cli(&temp, &["index", "audit"]), 0);
    assert_eq!(repaired["integrity_check"], "ok");
    assert_eq!(repaired["fts_rows"], 1);
}

#[test]
fn failed_index_operations_have_no_json_and_rebuild_rolls_back() {
    let temp = TempDb::new();
    let db = temp.db();
    let (one, two) = db
        .write(|tx| {
            Ok((
                tx.upsert_paper(&sample_paper("2401.0001"))?,
                tx.upsert_paper(&sample_paper("2401.0002"))?,
            ))
        })
        .unwrap();
    let generation = corpus_generation(db);
    db.write_tx(|conn| {
        conn.execute(
            "UPDATE paper_fts SET title = 'inconsistent' WHERE rowid = ?1",
            [one],
        )?;
        conn.execute_batch(
            "CREATE TRIGGER fail_rebuild BEFORE INSERT ON paper_fts_content
            WHEN new.id = 2 BEGIN SELECT RAISE(ABORT, 'test index write failure'); END",
        )?;
        Ok(())
    })
    .unwrap();
    let before = [fts_document(db, one), fts_document(db, two)];
    for args in [
        vec!["index", "rebuild"],
        vec!["index", "rebuild", "--paper", "2401.0002"],
    ] {
        assert_exit_no_report(&cli(&temp, &args), 1);
        assert_eq!([fts_document(db, one), fts_document(db, two)], before);
        assert_eq!(corpus_generation(db), generation);
    }
    db.write_tx(|conn| {
        conn.execute_batch(
            "DROP TRIGGER fail_rebuild;
            CREATE TRIGGER alter_document AFTER INSERT ON paper_fts_content
            BEGIN UPDATE paper_fts_content SET c0 = 'changed' WHERE id = new.id; END",
        )?;
        Ok(())
    })
    .unwrap();
    for args in [
        vec!["index", "rebuild"],
        vec!["index", "rebuild", "--paper", "2401.0002"],
    ] {
        assert_exit_no_report(&cli(&temp, &args), 1);
        assert_eq!([fts_document(db, one), fts_document(db, two)], before);
    }
    db.write_tx(|conn| {
        conn.execute("DROP TRIGGER alter_document", [])?;
        conn.execute("ALTER TABLE paper_fts RENAME TO unavailable_fts", [])?;
        Ok(())
    })
    .unwrap();
    assert_exit_no_report(&cli(&temp, &["index", "audit"]), 1);
}

fn cli(temp: &TempDb, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arxide"))
        .current_dir(temp.dir())
        .env_clear()
        .env("DATA_DIR", temp.dir())
        .env("DATABASE_PATH", temp.path())
        .args(args)
        .output()
        .unwrap()
}

fn report(output: &Output, exit: i32) -> Value {
    assert_eq!(
        output.status.code(),
        Some(exit),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.ends_with(b"\n"));
    serde_json::from_slice(&output.stdout).unwrap()
}

fn assert_exit_no_report(output: &Output, exit: i32) {
    assert_eq!(
        output.status.code(),
        Some(exit),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}
