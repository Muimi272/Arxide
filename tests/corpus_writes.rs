//! Corpus write tests: papers, relations, FTS documents and the corpus
//! generation must commit or roll back together.

mod common;

use arxide::domain::CategoryInput;
use arxide::error::AppError;

use common::{TempDb, sample_paper};

#[test]
fn upsert_and_delete_keep_papers_relations_fts_and_generation_consistent() {
    let temp = TempDb::new();
    let db = temp.db();
    let base = common::corpus_generation(db);

    let paper_id = db
        .write(|tx| tx.upsert_paper(&sample_paper("2401.00001")))
        .expect("insert paper");

    assert_eq!(common::corpus_generation(db), base + 1);
    assert_eq!(common::count_rows(db, "papers"), 1);
    assert_eq!(common::count_rows(db, "paper_authors"), 2);
    assert_eq!(common::count_rows(db, "paper_categories"), 2);
    assert_eq!(common::count_rows(db, "authors"), 2);
    assert_eq!(common::count_rows(db, "categories"), 2);
    assert_eq!(common::count_rows(db, "paper_fts"), 1);
    let (title, authors, abstract_text, categories) =
        common::fts_document(db, paper_id).expect("fts document");
    assert_eq!(title, "Title of 2401.00001");
    assert_eq!(authors, "Ada Lovelace Alan Turing");
    assert_eq!(
        abstract_text,
        "Abstract of 2401.00001 about diffusion models."
    );
    assert_eq!(categories, "cs.CV cs.LG");

    let mut updated = sample_paper("2401.00001");
    updated.version = 2;
    updated.title = "Updated title".to_string();
    updated.authors = vec!["Grace Hopper".to_string()];
    updated.categories = vec![CategoryInput {
        code: "cs.AI".to_string(),
        name: Some("Artificial Intelligence".to_string()),
        is_primary: true,
    }];
    let same_id = db
        .write(|tx| tx.upsert_paper(&updated))
        .expect("update paper");

    assert_eq!(same_id, paper_id);
    assert_eq!(common::corpus_generation(db), base + 2);
    assert_eq!(common::count_rows(db, "papers"), 1);
    assert_eq!(common::count_rows(db, "paper_authors"), 1);
    assert_eq!(common::count_rows(db, "paper_categories"), 1);
    let (title, authors, _, categories) =
        common::fts_document(db, paper_id).expect("updated fts document");
    assert_eq!(title, "Updated title");
    assert_eq!(authors, "Grace Hopper");
    assert_eq!(categories, "cs.AI");

    db.write(|tx| tx.delete_paper(paper_id))
        .expect("delete paper");

    assert_eq!(common::corpus_generation(db), base + 3);
    assert_eq!(common::count_rows(db, "papers"), 0);
    assert_eq!(common::count_rows(db, "paper_authors"), 0);
    assert_eq!(common::count_rows(db, "paper_categories"), 0);
    assert_eq!(common::count_rows(db, "paper_fts"), 0);
    assert!(common::fts_document(db, paper_id).is_none());
}

#[test]
fn a_fault_inside_write_rolls_back_everything() {
    let temp = TempDb::new();
    let db = temp.db();
    let seeded = db
        .write(|tx| tx.upsert_paper(&sample_paper("2401.00003")))
        .expect("seed paper");

    let generation_before = common::corpus_generation(db);
    let papers_before = common::count_rows(db, "papers");
    let paper_authors_before = common::count_rows(db, "paper_authors");
    let paper_categories_before = common::count_rows(db, "paper_categories");
    let authors_before = common::count_rows(db, "authors");
    let categories_before = common::count_rows(db, "categories");
    let fts_before = common::count_rows(db, "paper_fts");
    let document_before = common::fts_document(db, seeded);

    let mut failing = sample_paper("2401.00004");
    failing.authors = vec!["New Author".to_string()];
    failing.categories = vec![CategoryInput {
        code: "cs.RO".to_string(),
        name: None,
        is_primary: true,
    }];

    let err = db
        .write(|tx| {
            tx.upsert_paper(&failing)?;
            Err::<(), AppError>(AppError::internal("injected fault"))
        })
        .expect_err("the write must fail");

    assert_eq!(err.code(), "internal_error");
    assert_eq!(common::corpus_generation(db), generation_before);
    assert_eq!(common::count_rows(db, "papers"), papers_before);
    assert_eq!(
        common::count_rows(db, "paper_authors"),
        paper_authors_before
    );
    assert_eq!(
        common::count_rows(db, "paper_categories"),
        paper_categories_before
    );
    assert_eq!(common::count_rows(db, "authors"), authors_before);
    assert_eq!(common::count_rows(db, "categories"), categories_before);
    assert_eq!(common::count_rows(db, "paper_fts"), fts_before);
    assert_eq!(common::fts_document(db, seeded), document_before);
    assert!(common::paper_id(db, "2401.00004").is_none());
}

#[test]
fn generation_increments_exactly_once_per_successful_commit() {
    let temp = TempDb::new();
    let db = temp.db();
    let base = common::corpus_generation(db);

    db.write(|tx| {
        assert_eq!(tx.corpus_generation(), base);
        tx.upsert_paper(&sample_paper("2401.00005"))?;
        Ok(())
    })
    .expect("first write");
    assert_eq!(common::corpus_generation(db), base + 1);

    db.write(|tx| {
        assert_eq!(tx.corpus_generation(), base + 1);
        Ok(())
    })
    .expect("second write");
    assert_eq!(common::corpus_generation(db), base + 2);

    let err = db
        .write(|_tx| -> arxide::Result<()> { Err(AppError::internal("injected fault")) })
        .expect_err("the write must fail");
    assert_eq!(err.code(), "internal_error");
    assert_eq!(common::corpus_generation(db), base + 2);
}

#[test]
fn write_tx_leaves_the_corpus_generation_untouched() {
    let temp = TempDb::new();
    let db = temp.db();
    let base = common::corpus_generation(db);

    db.write_tx(|connection| {
        connection.execute(
            "INSERT INTO users (user_id, issuer, subject, username, created_at)
             VALUES (1, 'trusted-proxy', 'subject-1', 'ada', 1)",
            [],
        )?;
        Ok(())
    })
    .expect("non-corpus write");

    assert_eq!(common::corpus_generation(db), base);
    assert_eq!(common::count_rows(db, "users"), 1);

    let err = db
        .write_tx(|connection| {
            connection.execute(
                "INSERT INTO users (user_id, issuer, subject, username, created_at)
                 VALUES (2, 'trusted-proxy', 'subject-2', 'grace', 1)",
                [],
            )?;
            Err::<(), AppError>(AppError::internal("injected fault"))
        })
        .expect_err("the transaction must fail");
    assert_eq!(err.code(), "internal_error");
    assert_eq!(common::count_rows(db, "users"), 1);
    assert_eq!(common::corpus_generation(db), base);

    db.write(|tx| tx.upsert_paper(&sample_paper("2401.00007")))
        .expect("corpus write");
    assert_eq!(common::corpus_generation(db), base + 1);
}

#[test]
fn deleting_a_paper_cascades_to_tagged_papers() {
    let temp = TempDb::new();
    let db = temp.db();
    let paper_id = db
        .write(|tx| tx.upsert_paper(&sample_paper("2401.00006")))
        .expect("insert paper");

    db.write(|tx| {
        let connection = tx.connection();
        connection.execute(
            "INSERT INTO users (user_id, issuer, subject, username, created_at)
             VALUES (1, 'trusted-proxy', 'subject-1', 'ada', 1)",
            [],
        )?;
        connection.execute(
            "INSERT INTO tags (tag_id, user_id, name, created_at) VALUES (1, 1, 'todo', 1)",
            [],
        )?;
        connection.execute(
            "INSERT INTO tagged_papers (tag_id, paper_id, added_at) VALUES (1, ?1, 1)",
            [paper_id],
        )?;
        Ok(())
    })
    .expect("tag paper");
    assert_eq!(common::count_rows(db, "tagged_papers"), 1);

    db.write(|tx| tx.delete_paper(paper_id))
        .expect("delete paper");

    assert_eq!(common::count_rows(db, "tagged_papers"), 0);
    assert_eq!(common::count_rows(db, "tags"), 1);
}
