//! Shared FTS5 document projection, maintenance and integrity checks.

use std::time::Instant;

use rusqlite::{Connection, OptionalExtension, Statement, ffi, params};
use serde::Serialize;

use crate::domain::paper::is_canonical_arxiv_id;
use crate::{AppError, Result};

use super::{Db, unix_now};

const SAMPLE_LIMIT: usize = 20;
const INSERT_DOCUMENT: &str = "INSERT INTO paper_fts (rowid, title, authors, abstract, categories) VALUES (?1, ?2, ?3, ?4, ?5)";

#[derive(Debug, Serialize)]
pub struct AuditReport {
    pub status: &'static str,
    pub papers: u64,
    pub fts_rows: u64,
    pub missing_in_fts: u64,
    pub extra_in_fts: u64,
    pub content_mismatch: u64,
    pub integrity_check: &'static str,
    pub samples: AuditSamples,
}

impl AuditReport {
    pub fn is_clean(&self) -> bool {
        self.status == "clean"
    }
}

#[derive(Debug, Default, Serialize)]
pub struct AuditSamples {
    pub missing_in_fts: Vec<i64>,
    pub extra_in_fts: Vec<i64>,
    pub content_mismatch: Vec<i64>,
}

#[derive(Debug, Serialize)]
pub struct RebuildReport<'a> {
    pub status: &'static str,
    pub scope: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arxiv_id: Option<&'a str>,
    pub rebuilt_rows: u64,
    pub elapsed_ms: u128,
}

/// Audit the index and roll back the write transaction used by `integrity-check`.
pub fn audit(db: &Db) -> Result<AuditReport> {
    db.inspect_writer(audit_connection)
}

/// Publish last-successful audit diagnostics after the audit transaction rolls back.
pub fn record_audit(db: &Db, report: &AuditReport) {
    let differences = report
        .missing_in_fts
        .saturating_add(report.extra_in_fts)
        .saturating_add(report.content_mismatch);
    tracing::info!(
        state = report.status,
        integrity = report.integrity_check,
        differences,
        "FTS audit finished"
    );
    let state = if report.is_clean() {
        "clean"
    } else {
        "differences"
    };
    record_operation(db, "audit", state, differences, "all");
}

/// Publish diagnostics independently of the already committed rebuild.
pub fn record_rebuild(db: &Db, report: &RebuildReport<'_>) {
    tracing::info!(
        state = report.status,
        scope = report.scope,
        rebuilt = report.rebuilt_rows,
        "FTS rebuild finished"
    );
    record_operation(
        db,
        "rebuild",
        report.status,
        report.rebuilt_rows,
        report.scope,
    );
}

fn record_operation(db: &Db, name: &str, state: &str, affected: u64, scope: &str) {
    let result = db.write_tx(|connection| {
        connection.execute(
            "INSERT INTO fts_operations (operation, state, completed_at, affected, scope) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (operation) DO UPDATE SET state = excluded.state, completed_at = excluded.completed_at,
                affected = excluded.affected, scope = excluded.scope",
            params![name, state, unix_now(), i64::try_from(affected).unwrap_or(i64::MAX), scope],
        )?;
        Ok(())
    });
    if let Err(error) = result {
        tracing::warn!(
            operation = name,
            code = error.code(),
            "FTS diagnostics could not be saved"
        );
    }
}

#[derive(Serialize)]
pub(crate) struct OperationStatus {
    pub state: String,
    pub completed_at: i64,
    pub affected: i64,
    pub scope: String,
}

pub(crate) fn last_operation(
    connection: &Connection,
    name: &str,
) -> Result<Option<OperationStatus>> {
    Ok(connection
        .query_row(
            "SELECT state, completed_at, affected, scope FROM fts_operations WHERE operation = ?1",
            [name],
            |row| {
                Ok(OperationStatus {
                    state: row.get(0)?,
                    completed_at: row.get(1)?,
                    affected: row.get(2)?,
                    scope: row.get(3)?,
                })
            },
        )
        .optional()?)
}

/// Validate the optional versionless identifier accepted by `index rebuild`.
pub fn validate_rebuild_id(arxiv_id: Option<&str>) -> Result<()> {
    if arxiv_id.is_some_and(|id| !is_canonical_arxiv_id(id)) {
        return Err(AppError::validation("expected a versionless arXiv ID"));
    }
    Ok(())
}

/// Replace and verify one document or the entire index in one transaction.
pub fn rebuild<'a>(db: &Db, arxiv_id: Option<&'a str>) -> Result<RebuildReport<'a>> {
    validate_rebuild_id(arxiv_id)?;
    let start = Instant::now();
    let (scope, rebuilt_rows) = db.write_tx(|connection| match arxiv_id {
        Some(id) => {
            let paper_id: i64 = connection
                .query_row(
                    "SELECT paper_id FROM papers WHERE arxiv_id = ?1",
                    [id],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| AppError::not_found("arXiv paper does not exist"))?;
            let document = source_document(connection, paper_id)?
                .ok_or_else(|| AppError::internal("rebuild source paper disappeared"))?;
            replace_document(connection, paper_id, &document)?;
            let matches = connection
                .query_row(
                    "SELECT title IS ?2 AND authors IS ?3 AND abstract IS ?4 AND categories IS ?5
                 FROM paper_fts WHERE rowid = ?1",
                    params![
                        paper_id,
                        document.title,
                        document.authors,
                        document.abstract_text,
                        document.categories
                    ],
                    |row| row.get::<_, bool>(0),
                )
                .optional()?
                .unwrap_or(false);
            if !matches {
                return Err(AppError::internal(
                    "rebuilt FTS document differs from the source",
                ));
            }
            Ok(("paper", 1))
        }
        None => {
            connection.execute("DELETE FROM paper_fts", [])?;
            let mut source = connection
                .prepare("SELECT paper_id, title, abstract FROM papers ORDER BY paper_id")?;
            let mut papers = source.query([])?;
            let mut insert = connection.prepare(INSERT_DOCUMENT)?;
            let mut rebuilt_rows = 0;
            while let Some(paper) = papers.next()? {
                let paper_id = paper.get(0)?;
                let document =
                    document_with_relations(connection, paper_id, paper.get(1)?, paper.get(2)?)?;
                insert_document(&mut insert, paper_id, &document)?;
                rebuilt_rows += 1;
            }
            if !audit_connection(connection)?.is_clean() {
                return Err(AppError::internal("rebuilt FTS index failed verification"));
            }
            Ok(("all", rebuilt_rows))
        }
    })?;
    Ok(RebuildReport {
        status: "rebuilt",
        scope,
        arxiv_id,
        rebuilt_rows,
        elapsed_ms: start.elapsed().as_millis(),
    })
}

fn audit_connection(connection: &Connection) -> Result<AuditReport> {
    let integrity_ok = check_integrity(connection)?;
    let mut report = AuditReport {
        status: "clean",
        papers: 0,
        fts_rows: connection.query_row("SELECT count(*) FROM paper_fts", [], |row| {
            row.get::<_, i64>(0)
        })? as u64,
        missing_in_fts: 0,
        extra_in_fts: 0,
        content_mismatch: 0,
        integrity_check: if integrity_ok { "ok" } else { "failed" },
        samples: AuditSamples::default(),
    };
    let mut statement = connection.prepare(
        "SELECT p.paper_id, p.title, p.abstract, f.rowid, f.title, f.authors, f.abstract, f.categories
         FROM papers p LEFT JOIN paper_fts f ON f.rowid = p.paper_id ORDER BY p.paper_id",
    )?;
    let mut rows = statement.query([])?;
    while let Some(paper) = rows.next()? {
        report.papers += 1;
        let paper_id = paper.get(0)?;
        if paper.get::<_, Option<i64>>(3)?.is_none() {
            report.missing_in_fts += 1;
            sample(&mut report.samples.missing_in_fts, paper_id);
            continue;
        }
        let expected = document_with_relations(connection, paper_id, paper.get(1)?, paper.get(2)?)?;
        if paper.get_ref(4)? != expected.title.as_str().into()
            || paper.get_ref(5)? != expected.authors.as_str().into()
            || paper.get_ref(6)? != expected.abstract_text.as_str().into()
            || paper.get_ref(7)? != expected.categories.as_str().into()
        {
            report.content_mismatch += 1;
            sample(&mut report.samples.content_mismatch, paper_id);
        }
    }
    report.extra_in_fts = report.fts_rows - (report.papers - report.missing_in_fts);
    let mut statement = connection.prepare(
        "SELECT f.rowid FROM paper_fts f LEFT JOIN papers p ON p.paper_id = f.rowid
         WHERE p.paper_id IS NULL ORDER BY f.rowid LIMIT ?1",
    )?;
    report.samples.extra_in_fts = statement
        .query_map([SAMPLE_LIMIT as i64], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !integrity_ok || report.missing_in_fts + report.extra_in_fts + report.content_mismatch > 0 {
        report.status = "inconsistent";
    }
    Ok(report)
}

fn check_integrity(connection: &Connection) -> Result<bool> {
    match connection.execute(
        "INSERT INTO paper_fts(paper_fts) VALUES('integrity-check')",
        [],
    ) {
        Ok(_) => Ok(true),
        Err(rusqlite::Error::SqliteFailure(error, _))
            if error.extended_code == ffi::SQLITE_CORRUPT_VTAB =>
        {
            Ok(false)
        }
        Err(error) => Err(AppError::database("check FTS5 integrity", error)),
    }
}

fn sample(samples: &mut Vec<i64>, rowid: i64) {
    if samples.len() < SAMPLE_LIMIT {
        samples.push(rowid);
    }
}

struct Document {
    title: String,
    abstract_text: String,
    authors: String,
    categories: String,
}

fn source_document(connection: &Connection, paper_id: i64) -> Result<Option<Document>> {
    let paper = connection
        .prepare_cached("SELECT title, abstract FROM papers WHERE paper_id = ?1")?
        .query_row([paper_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    paper
        .map(|(title, abstract_text)| {
            document_with_relations(connection, paper_id, title, abstract_text)
        })
        .transpose()
}

fn document_with_relations(
    connection: &Connection,
    paper_id: i64,
    title: String,
    abstract_text: String,
) -> Result<Document> {
    let authors = author_names(connection, paper_id)?;
    let first_named_author = authors
        .iter()
        .position(|name| !name.is_empty())
        .unwrap_or(authors.len());
    let mut categories = connection.prepare_cached(
        "SELECT c.code FROM paper_categories pc JOIN categories c ON c.category_id = pc.category_id
         WHERE pc.paper_id = ?1 ORDER BY c.code",
    )?;
    let categories = categories
        .query_map([paper_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Document {
        title,
        abstract_text,
        authors: authors[first_named_author..].join(" "),
        categories: categories.join(" "),
    })
}

pub(crate) fn author_names(connection: &Connection, paper_id: i64) -> Result<Vec<String>> {
    let mut statement = connection.prepare_cached(
        "SELECT a.display_name FROM paper_authors pa JOIN authors a ON a.author_id = pa.author_id
         WHERE pa.paper_id = ?1 ORDER BY pa.position",
    )?;
    Ok(statement
        .query_map([paper_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn rewrite_document(connection: &Connection, paper_id: i64) -> Result<()> {
    let document = source_document(connection, paper_id)?;
    match document {
        Some(document) => replace_document(connection, paper_id, &document),
        None => {
            delete_document(connection, paper_id)?;
            Err(AppError::not_found(format!(
                "paper {paper_id} does not exist"
            )))
        }
    }
}

fn replace_document(connection: &Connection, paper_id: i64, document: &Document) -> Result<()> {
    delete_document(connection, paper_id)?;
    let mut insert = connection.prepare_cached(INSERT_DOCUMENT)?;
    insert_document(&mut insert, paper_id, document)
}

fn delete_document(connection: &Connection, paper_id: i64) -> Result<()> {
    connection
        .prepare_cached("DELETE FROM paper_fts WHERE rowid = ?1")?
        .execute([paper_id])?;
    Ok(())
}

fn insert_document(
    statement: &mut Statement<'_>,
    paper_id: i64,
    document: &Document,
) -> Result<()> {
    statement.execute(params![
        paper_id,
        document.title,
        document.authors,
        document.abstract_text,
        document.categories
    ])?;
    Ok(())
}
