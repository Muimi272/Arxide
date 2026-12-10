//! Foreign key, unique, check and column type constraints of the relational
//! schema. Every table is `STRICT` and every relation is declared with an
//! enforced foreign key, so these tests assert what the schema itself refuses.

mod common;

use arxide::db::Db;

use common::{TempDb, sample_paper};

fn insert_user(db: &Db, user_id: i64, subject: &str) {
    db.write_tx(|connection| {
        connection.execute(
            "INSERT INTO users (user_id, issuer, subject, username, created_at)
             VALUES (?1, 'trusted-proxy', ?2, ?3, 1)",
            rusqlite::params![user_id, subject, format!("user-{user_id}")],
        )?;
        Ok(())
    })
    .expect("insert user");
}

fn insert_tag(db: &Db, tag_id: i64, user_id: i64, name: &str) {
    db.write_tx(|connection| {
        connection.execute(
            "INSERT INTO tags (tag_id, user_id, name, created_at) VALUES (?1, ?2, ?3, 1)",
            rusqlite::params![tag_id, user_id, name],
        )?;
        Ok(())
    })
    .expect("insert tag");
}

fn insert_favorite(db: &Db, tag_id: i64, paper_id: i64) {
    db.write_tx(|connection| {
        connection.execute(
            "INSERT INTO tagged_papers (tag_id, paper_id, added_at) VALUES (?1, ?2, 1)",
            rusqlite::params![tag_id, paper_id],
        )?;
        Ok(())
    })
    .expect("insert favorite");
}

fn assert_rejected(result: arxide::Result<()>, what: &str) {
    let err = result.expect_err(what);
    assert_eq!(err.code(), "database_error", "{what}");
}

#[test]
fn orphan_relations_are_rejected_by_foreign_keys() {
    let temp = TempDb::new();
    let db = temp.db();
    let paper_id = db
        .write(|tx| tx.upsert_paper(&sample_paper("2401.10001")))
        .expect("insert paper");
    insert_user(db, 1, "subject-1");
    insert_tag(db, 1, 1, "todo");

    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO tags (tag_id, user_id, name, created_at) VALUES (2, 999, 'orphan', 1)",
                [],
            )?;
            Ok(())
        }),
        "a tag without a user must be rejected",
    );
    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO tagged_papers (tag_id, paper_id, added_at) VALUES (1, 999999, 1)",
                [],
            )?;
            Ok(())
        }),
        "a favorite without a paper must be rejected",
    );
    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO tagged_papers (tag_id, paper_id, added_at) VALUES (999999, ?1, 1)",
                [paper_id],
            )?;
            Ok(())
        }),
        "a favorite without a tag must be rejected",
    );
    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO paper_authors (paper_id, position, author_id)
                 VALUES (?1, 99, 999999)",
                [paper_id],
            )?;
            Ok(())
        }),
        "a paper author without an author must be rejected",
    );
    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO paper_categories (paper_id, category_id, is_primary)
                 VALUES (?1, 999999, 1)",
                [paper_id],
            )?;
            Ok(())
        }),
        "a paper category without a category must be rejected",
    );
    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO sessions
                    (session_id, user_id, is_anonymous, created_at, expires_at)
                 VALUES ('orphan', 999999, 0, 1, 2)",
                [],
            )?;
            Ok(())
        }),
        "a session without a user must be rejected",
    );

    assert_eq!(common::count_rows(db, "tags"), 1);
    assert_eq!(common::count_rows(db, "tagged_papers"), 0);
    assert_eq!(common::count_rows(db, "sessions"), 0);
    assert_eq!(common::count_rows(db, "paper_authors"), 2);
    assert_eq!(common::count_rows(db, "paper_categories"), 2);
}

#[test]
fn deleting_a_user_cascades_to_its_tags_favorites_and_sessions() {
    let temp = TempDb::new();
    let db = temp.db();
    let paper_id = db
        .write(|tx| tx.upsert_paper(&sample_paper("2401.10002")))
        .expect("insert paper");
    insert_user(db, 1, "subject-1");
    insert_user(db, 2, "subject-2");
    insert_tag(db, 1, 1, "todo");
    insert_tag(db, 2, 2, "todo");
    insert_favorite(db, 1, paper_id);
    insert_favorite(db, 2, paper_id);
    db.write_tx(|connection| {
        connection.execute(
            "INSERT INTO sessions (session_id, user_id, is_anonymous, created_at, expires_at)
             VALUES ('session-1', 1, 0, 1, 2), ('session-2', 2, 0, 1, 2)",
            [],
        )?;
        Ok(())
    })
    .expect("insert sessions");

    db.write_tx(|connection| {
        connection.execute("DELETE FROM users WHERE user_id = 1", [])?;
        Ok(())
    })
    .expect("delete the first user");

    assert_eq!(common::count_rows(db, "users"), 1);
    assert_eq!(common::count_rows(db, "tags"), 1);
    assert_eq!(common::count_rows(db, "tagged_papers"), 1);
    assert_eq!(common::count_rows(db, "sessions"), 1);
    assert_eq!(
        common::count_rows(db, "papers"),
        1,
        "papers are not user data"
    );
}

#[test]
fn unique_constraints_prevent_duplicate_identities_tags_and_favorites() {
    let temp = TempDb::new();
    let db = temp.db();
    let paper_id = db
        .write(|tx| tx.upsert_paper(&sample_paper("2401.10003")))
        .expect("insert paper");
    insert_user(db, 1, "subject-1");
    insert_user(db, 2, "subject-2");
    insert_tag(db, 1, 1, "todo");
    insert_favorite(db, 1, paper_id);

    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO users (user_id, issuer, subject, username, created_at)
                 VALUES (3, 'trusted-proxy', 'subject-1', 'impostor', 1)",
                [],
            )?;
            Ok(())
        }),
        "a repeated (issuer, subject) must be rejected",
    );
    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO tags (tag_id, user_id, name, created_at) VALUES (2, 1, 'todo', 1)",
                [],
            )?;
            Ok(())
        }),
        "a repeated tag name for the same user must be rejected",
    );
    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO tagged_papers (tag_id, paper_id, added_at) VALUES (1, ?1, 1)",
                [paper_id],
            )?;
            Ok(())
        }),
        "saving the same paper twice under one tag must be rejected",
    );
    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO papers
                    (arxiv_id, version, title, abstract, submitted_at, updated_at, abs_url, pdf_url)
                 VALUES ('2401.10003', 1, 'duplicate', 'duplicate', 1, 2, 'a', 'b')",
                [],
            )?;
            Ok(())
        }),
        "a repeated arXiv id must be rejected",
    );
    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO paper_authors (paper_id, position, author_id)
                 SELECT ?1, 0, author_id FROM paper_authors WHERE paper_id = ?1 LIMIT 1",
                [paper_id],
            )?;
            Ok(())
        }),
        "a repeated author position must be rejected",
    );

    insert_tag(db, 2, 2, "todo");
    insert_favorite(db, 2, paper_id);
    assert_eq!(common::count_rows(db, "tags"), 2);
    assert_eq!(common::count_rows(db, "tagged_papers"), 2);
}

#[test]
fn check_and_column_type_constraints_are_enforced() {
    let temp = TempDb::new();
    let db = temp.db();
    let paper_id = db
        .write(|tx| tx.upsert_paper(&sample_paper("2401.10004")))
        .expect("insert paper");
    let generation = common::corpus_generation(db);

    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO sessions (session_id, user_id, is_anonymous, created_at, expires_at)
                 VALUES ('bad-flag', NULL, 2, 1, 2)",
                [],
            )?;
            Ok(())
        }),
        "is_anonymous outside 0 and 1 must be rejected",
    );
    db.write_tx(|connection| {
        connection.execute(
            "INSERT INTO categories (code, name) VALUES ('cs.RO', 'Robotics')",
            [],
        )?;
        Ok(())
    })
    .expect("insert an unused category");
    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO paper_categories (paper_id, category_id, is_primary)
                 SELECT ?1, category_id, 2 FROM categories WHERE code = 'cs.RO'",
                [paper_id],
            )?;
            Ok(())
        }),
        "is_primary outside 0 and 1 must be rejected",
    );
    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "UPDATE papers SET updated_at = 'soon' WHERE paper_id = ?1",
                [paper_id],
            )?;
            Ok(())
        }),
        "text in an integer column must be rejected",
    );
    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "UPDATE instance_settings SET corpus_generation = 'many' WHERE singleton = 1",
                [],
            )?;
            Ok(())
        }),
        "text in an integer settings column must be rejected",
    );
    assert_rejected(
        db.write_tx(|connection| {
            connection.execute(
                "INSERT INTO instance_settings
                    (singleton, instance_id, schema_version, corpus_generation, created_at, updated_at)
                 VALUES (2, 'second', 2, 0, 1, 1)",
                [],
            )?;
            Ok(())
        }),
        "a second instance_settings row must be rejected",
    );

    assert_eq!(common::count_rows(db, "sessions"), 0);
    assert_eq!(common::count_rows(db, "instance_settings"), 1);
    assert_eq!(
        common::corpus_generation(db),
        generation,
        "rejected statements must not touch the corpus generation"
    );
}
