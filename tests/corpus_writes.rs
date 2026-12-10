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
fn write_if_changed_only_publishes_a_generation_when_the_corpus_changed() {
    let temp = TempDb::new();
    let db = temp.db();
    let base = common::corpus_generation(db);

    let unchanged = db
        .write_if_changed(|_tx| Ok((7usize, false)))
        .expect("transaction without changes");
    assert_eq!(unchanged, 7);
    assert_eq!(common::corpus_generation(db), base);

    db.write_if_changed(|tx| {
        tx.upsert_paper(&sample_paper("2401.00008"))?;
        Ok(((), true))
    })
    .expect("transaction with changes");
    assert_eq!(common::corpus_generation(db), base + 1);
    assert_eq!(common::count_rows(db, "papers"), 1);

    let err = db
        .write_if_changed(|tx| {
            tx.upsert_paper(&sample_paper("2401.00009"))?;
            Err::<((), bool), AppError>(AppError::internal("injected fault"))
        })
        .expect_err("the transaction must fail");
    assert_eq!(err.code(), "internal_error");
    assert_eq!(common::corpus_generation(db), base + 1);
    assert_eq!(common::count_rows(db, "papers"), 1);
}

#[test]
fn a_read_only_handle_reads_and_refuses_every_write() {
    let temp = TempDb::new();
    db_write_one_paper(temp.db(), "2401.00010");
    let generation = common::corpus_generation(temp.db());
    let papers = common::count_rows(temp.db(), "papers");

    let read_only = arxide::db::Db::open_read_only(temp.path(), 2).expect("read-only handle");
    assert!(read_only.is_read_only());
    assert_eq!(
        read_only.schema_version().expect("schema version"),
        temp.db().schema_version().expect("schema version")
    );
    assert_eq!(
        read_only.corpus_generation().expect("generation"),
        generation
    );
    assert_eq!(common::count_rows(&read_only, "papers"), papers);

    let write = read_only
        .write(|tx| tx.upsert_paper(&sample_paper("2401.00011")))
        .expect_err("a read-only handle must refuse a corpus write");
    assert_eq!(write.code(), "validation_error");

    let non_corpus = read_only
        .write_tx(|connection| {
            connection.execute(
                "INSERT INTO users (user_id, issuer, subject, username, created_at)
                 VALUES (1, 'trusted-proxy', 'subject-1', 'ada', 1)",
                [],
            )?;
            Ok(())
        })
        .expect_err("a read-only handle must refuse a non-corpus write");
    assert_eq!(non_corpus.code(), "validation_error");

    let changed = read_only
        .write_if_changed(|_tx| Ok(((), false)))
        .expect_err("a read-only handle must refuse a conditional write");
    assert_eq!(changed.code(), "validation_error");

    let migrate = read_only
        .migrate()
        .expect_err("a read-only handle must refuse migrations");
    assert_eq!(migrate.code(), "validation_error");

    assert_eq!(common::corpus_generation(temp.db()), generation);
    assert_eq!(common::count_rows(temp.db(), "papers"), papers);
    assert_eq!(common::count_rows(temp.db(), "users"), 0);

    let missing = arxide::db::Db::open_read_only(&temp.dir().join("absent.db"), 1)
        .expect_err("a missing database must be refused");
    assert_eq!(missing.code(), "migration_error");
}

fn db_write_one_paper(db: &arxide::db::Db, arxiv_id: &str) {
    db.write(|tx| tx.upsert_paper(&sample_paper(arxiv_id)))
        .expect("seed paper");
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
