//! Phase 0 spike: SQLite FTS5 availability, query plans, sync and latency.
//!
//! Builds a spike-sized copy of the phase 1 schema (papers, authors,
//! paper_authors, categories, paper_categories, tags, tagged_papers and the
//! `paper_fts` virtual table), loads a JSONL corpus, then measures the query
//! shapes the acceptance criteria require and prints `EXPLAIN QUERY PLAN`.
//!
//! Usage: fts5_spike --input <corpus.jsonl> --db <spike.db> [--report <file.json>]

use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::Instant;

const PAGE_SIZE: i64 = 25;
const MAX_QUERY_CHARS: usize = 256;
const REPEATS: usize = 20;

#[derive(Debug, Deserialize)]
struct Paper {
    id: String,
    version: u32,
    title: String,
    summary: String,
    authors: Vec<String>,
    categories: Vec<String>,
    primary_category: String,
    published_ts: i64,
    updated_ts: i64,
    abs_url: String,
    pdf_url: String,
}

#[derive(Debug, Serialize)]
struct QueryReport {
    query: String,
    match_expr: String,
    rows: usize,
    p50_ms: f64,
    p95_ms: f64,
}

#[derive(Debug, Serialize, Clone)]
struct AuditReport {
    papers: i64,
    fts_rows: i64,
    missing_in_fts: i64,
    extra_in_fts: i64,
    content_mismatch: i64,
    integrity_check: String,
}

#[derive(Debug, Serialize)]
struct Report {
    papers: i64,
    fts_rows: i64,
    insert_seconds: f64,
    rebuild_seconds: f64,
    db_bytes: u64,
    wal_bytes: u64,
    fts_compile_options: Vec<String>,
    search_queries: Vec<QueryReport>,
    time_page_p95_ms: f64,
    detail_p95_ms: f64,
    plans: Vec<String>,
    edge_inputs: Vec<String>,
    audit_before: AuditReport,
    audit_after_break: AuditReport,
    audit_after_rebuild: AuditReport,
    sync_checks: Vec<String>,
}

fn parse_args() -> Result<(PathBuf, PathBuf, Option<PathBuf>)> {
    let mut input = None;
    let mut db = None;
    let mut report = None;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut next = || it.next().context("missing value");
        match arg.as_str() {
            "--input" => input = Some(PathBuf::from(next()?)),
            "--db" => db = Some(PathBuf::from(next()?)),
            "--report" => report = Some(PathBuf::from(next()?)),
            other => bail!("unknown argument: {other}"),
        }
    }
    Ok((
        input.context("--input required")?,
        db.context("--db required")?,
        report,
    ))
}

fn open_db(path: &Path) -> Result<Connection> {
    for candidate in [
        path.to_path_buf(),
        PathBuf::from(format!("{}-wal", path.display())),
        PathBuf::from(format!("{}-shm", path.display())),
    ] {
        if candidate.exists() {
            std::fs::remove_file(&candidate)?;
        }
    }
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "busy_timeout", 5_000)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    Ok(conn)
}

fn create_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE papers (
            paper_id     INTEGER PRIMARY KEY,
            arxiv_id     TEXT    NOT NULL UNIQUE,
            version      INTEGER NOT NULL,
            title        TEXT    NOT NULL,
            summary      TEXT    NOT NULL,
            published_at INTEGER NOT NULL,
            updated_at   INTEGER NOT NULL,
            abs_url      TEXT    NOT NULL,
            pdf_url      TEXT    NOT NULL
         );
         CREATE TABLE authors (
            author_id    INTEGER PRIMARY KEY,
            display_name TEXT NOT NULL,
            search_name  TEXT NOT NULL
         );
         CREATE TABLE paper_authors (
            paper_id  INTEGER NOT NULL REFERENCES papers(paper_id) ON DELETE CASCADE,
            position  INTEGER NOT NULL,
            author_id INTEGER NOT NULL REFERENCES authors(author_id),
            PRIMARY KEY (paper_id, position)
         );
         CREATE TABLE categories (
            category_id INTEGER PRIMARY KEY,
            code        TEXT NOT NULL UNIQUE,
            name        TEXT NOT NULL
         );
         CREATE TABLE paper_categories (
            paper_id    INTEGER NOT NULL REFERENCES papers(paper_id) ON DELETE CASCADE,
            category_id INTEGER NOT NULL REFERENCES categories(category_id),
            is_primary  INTEGER NOT NULL,
            PRIMARY KEY (paper_id, category_id)
         );
         CREATE TABLE users (
            user_id  INTEGER PRIMARY KEY,
            issuer   TEXT NOT NULL,
            subject  TEXT NOT NULL,
            username TEXT NOT NULL,
            UNIQUE (issuer, subject)
         );
         CREATE TABLE tags (
            tag_id  INTEGER PRIMARY KEY,
            user_id INTEGER NOT NULL REFERENCES users(user_id) ON DELETE CASCADE,
            name    TEXT    NOT NULL,
            UNIQUE (user_id, name)
         );
         CREATE TABLE tagged_papers (
            tag_id   INTEGER NOT NULL REFERENCES tags(tag_id) ON DELETE CASCADE,
            paper_id INTEGER NOT NULL REFERENCES papers(paper_id) ON DELETE CASCADE,
            added_at INTEGER NOT NULL,
            PRIMARY KEY (tag_id, paper_id)
         );
         CREATE INDEX papers_updated_idx ON papers (updated_at DESC, paper_id DESC);
         CREATE INDEX paper_authors_author_idx ON paper_authors (author_id, paper_id);
         CREATE INDEX paper_categories_cat_idx ON paper_categories (category_id, paper_id);
         CREATE INDEX tagged_papers_paper_idx ON tagged_papers (paper_id, tag_id);
         CREATE VIRTUAL TABLE paper_fts USING fts5(
            title, authors, summary, categories,
            tokenize = 'unicode61 remove_diacritics 2',
            prefix = '2 3'
         );",
    )?;
    Ok(())
}

fn load_corpus(conn: &Connection, input: &Path) -> Result<(i64, f64)> {
    let file = File::open(input).with_context(|| format!("open {input:?}"))?;
    let reader = BufReader::new(file);
    let started = Instant::now();
    let mut author_ids: HashMap<String, i64> = HashMap::new();
    let mut category_ids: HashMap<String, i64> = HashMap::new();
    let mut inserted = 0i64;

    let tx = conn.unchecked_transaction()?;
    {
        let mut ins_paper = tx.prepare(
            "INSERT INTO papers (arxiv_id, version, title, summary, published_at, updated_at, abs_url, pdf_url)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        let mut ins_author =
            tx.prepare("INSERT INTO authors (display_name, search_name) VALUES (?1, ?2)")?;
        let mut ins_paper_author = tx.prepare(
            "INSERT INTO paper_authors (paper_id, position, author_id) VALUES (?1, ?2, ?3)",
        )?;
        let mut ins_category = tx.prepare("INSERT INTO categories (code, name) VALUES (?1, ?2)")?;
        let mut ins_paper_category = tx.prepare(
            "INSERT OR IGNORE INTO paper_categories (paper_id, category_id, is_primary)
             VALUES (?1, ?2, ?3)",
        )?;
        let mut ins_fts = tx.prepare(
            "INSERT INTO paper_fts (rowid, title, authors, summary, categories)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;

        for (lineno, line) in reader.lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let paper: Paper = serde_json::from_str(&line)
                .with_context(|| format!("line {} is not a corpus record", lineno + 1))?;
            ins_paper.execute(params![
                paper.id,
                paper.version,
                paper.title,
                paper.summary,
                paper.published_ts,
                paper.updated_ts,
                paper.abs_url,
                paper.pdf_url
            ])?;
            let paper_id = tx.last_insert_rowid();

            let mut author_names = Vec::with_capacity(paper.authors.len());
            for (position, name) in paper.authors.iter().enumerate() {
                let author_id = match author_ids.get(name) {
                    Some(id) => *id,
                    None => {
                        ins_author.execute(params![name, name.to_lowercase()])?;
                        let id = tx.last_insert_rowid();
                        author_ids.insert(name.clone(), id);
                        id
                    }
                };
                ins_paper_author.execute(params![paper_id, position as i64, author_id])?;
                author_names.push(name.as_str());
            }

            let mut category_codes = Vec::with_capacity(paper.categories.len());
            for code in &paper.categories {
                let category_id = match category_ids.get(code) {
                    Some(id) => *id,
                    None => {
                        ins_category.execute(params![code, code])?;
                        let id = tx.last_insert_rowid();
                        category_ids.insert(code.clone(), id);
                        id
                    }
                };
                let is_primary = i64::from(*code == paper.primary_category);
                ins_paper_category.execute(params![paper_id, category_id, is_primary])?;
                category_codes.push(code.as_str());
            }

            ins_fts.execute(params![
                paper_id,
                paper.title,
                author_names.join(" "),
                paper.summary,
                category_codes.join(" ")
            ])?;
            inserted += 1;
        }
    }
    tx.commit()?;
    Ok((inserted, started.elapsed().as_secs_f64()))
}

/// Compile raw user input into a safe FTS5 MATCH expression.
///
/// Every term is emitted as a quoted string, so FTS5 operators in the input
/// (`OR`, `NEAR`, `^`, `title:`) are matched literally instead of being parsed.
fn compile_match(input: &str) -> Result<Option<String>> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_QUERY_CHARS {
        bail!("query exceeds {MAX_QUERY_CHARS} characters");
    }

    let mut parts: Vec<String> = Vec::new();
    let mut chars = trimmed.chars();
    let mut current = String::new();

    while let Some(c) = chars.next() {
        match c {
            '"' => {
                if !current.trim().is_empty() {
                    push_term(&mut parts, current.trim());
                    current.clear();
                }
                let mut phrase = String::new();
                for pc in chars.by_ref() {
                    if pc == '"' {
                        break;
                    }
                    phrase.push(pc);
                }
                push_phrase(&mut parts, phrase.trim());
            }
            c if c.is_whitespace() => {
                if !current.trim().is_empty() {
                    push_term(&mut parts, current.trim());
                    current.clear();
                }
            }
            c => current.push(c),
        }
    }
    if !current.trim().is_empty() {
        push_term(&mut parts, current.trim());
    }

    if parts.is_empty() {
        return Ok(None);
    }
    Ok(Some(parts.join(" AND ")))
}

fn has_alnum(s: &str) -> bool {
    s.chars().any(char::is_alphanumeric)
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn push_term(parts: &mut Vec<String>, raw: &str) {
    let (body, prefix) = match raw.strip_suffix('*') {
        Some(rest) => (rest, true),
        None => (raw, false),
    };
    let body = body.trim();
    if !has_alnum(body) {
        return;
    }
    if prefix {
        parts.push(format!("{}*", quote(body)));
    } else {
        parts.push(quote(body));
    }
}

fn push_phrase(parts: &mut Vec<String>, raw: &str) {
    if !has_alnum(raw) {
        return;
    }
    parts.push(quote(raw));
}

const SEARCH_SQL: &str = "SELECT p.paper_id, p.arxiv_id, p.title, p.updated_at,
        bm25(paper_fts, 8.0, 4.0, 1.0, 2.0) AS score
 FROM paper_fts
 JOIN papers p ON p.paper_id = paper_fts.rowid
 WHERE paper_fts MATCH ?1
   AND (?2 = 0 OR p.updated_at >= ?3)
   AND (?4 = 0 OR NOT EXISTS (
         SELECT 1 FROM tagged_papers tp
         JOIN tags t ON t.tag_id = tp.tag_id
         WHERE tp.paper_id = p.paper_id AND t.user_id = ?5))
 ORDER BY score ASC, p.updated_at DESC, p.paper_id DESC
 LIMIT ?6 OFFSET ?7";

const TIME_SQL: &str = "SELECT paper_id, arxiv_id, title, updated_at
 FROM papers
 WHERE (?1 = 0 OR updated_at >= ?2)
 ORDER BY updated_at DESC, paper_id DESC
 LIMIT ?3 OFFSET ?4";

const DETAIL_PAPER_SQL: &str =
    "SELECT paper_id, arxiv_id, version, title, summary, published_at, updated_at, abs_url, pdf_url
     FROM papers WHERE arxiv_id = ?1";

const DETAIL_AUTHORS_SQL: &str = "SELECT au.display_name
     FROM paper_authors pa JOIN authors au ON au.author_id = pa.author_id
     WHERE pa.paper_id = ?1 ORDER BY pa.position";

const DETAIL_CATEGORIES_SQL: &str = "SELECT c.code
     FROM paper_categories pc JOIN categories c ON c.category_id = pc.category_id
     WHERE pc.paper_id = ?1 ORDER BY c.code";

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn sorted_timings(mut timings: Vec<f64>) -> Vec<f64> {
    timings.sort_by(|a, b| a.partial_cmp(b).unwrap());
    timings
}

fn run_search(
    conn: &Connection,
    raw_query: &str,
    use_time_filter: bool,
    cutoff: i64,
    skip_have: bool,
    user_id: i64,
    offset: i64,
) -> Result<(String, usize, f64, f64)> {
    let Some(match_expr) = compile_match(raw_query)? else {
        return Ok((String::new(), 0, 0.0, 0.0));
    };
    let mut stmt = conn.prepare_cached(SEARCH_SQL)?;
    let mut timings = Vec::with_capacity(REPEATS);
    let mut rows = 0usize;
    for _ in 0..REPEATS {
        let started = Instant::now();
        let mut q = stmt.query(params![
            match_expr,
            i64::from(use_time_filter),
            cutoff,
            i64::from(skip_have),
            user_id,
            PAGE_SIZE,
            offset
        ])?;
        let mut count = 0usize;
        while q.next()?.is_some() {
            count += 1;
        }
        timings.push(started.elapsed().as_secs_f64() * 1_000.0);
        rows = count;
    }
    let timings = sorted_timings(timings);
    Ok((
        match_expr,
        rows,
        percentile(&timings, 0.50),
        percentile(&timings, 0.95),
    ))
}

fn measure_time_page(conn: &Connection, cutoff: i64, offset: i64) -> Result<f64> {
    let mut stmt = conn.prepare_cached(TIME_SQL)?;
    let mut timings = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        let started = Instant::now();
        let mut q = stmt.query(params![1i64, cutoff, PAGE_SIZE, offset])?;
        while q.next()?.is_some() {}
        timings.push(started.elapsed().as_secs_f64() * 1_000.0);
    }
    Ok(percentile(&sorted_timings(timings), 0.95))
}

fn measure_detail(conn: &Connection, arxiv_id: &str) -> Result<f64> {
    let mut paper_stmt = conn.prepare_cached(DETAIL_PAPER_SQL)?;
    let mut authors_stmt = conn.prepare_cached(DETAIL_AUTHORS_SQL)?;
    let mut categories_stmt = conn.prepare_cached(DETAIL_CATEGORIES_SQL)?;
    let mut timings = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        let started = Instant::now();
        let paper_id: i64 = paper_stmt.query_row(params![arxiv_id], |r| r.get(0))?;
        let mut authors = authors_stmt.query(params![paper_id])?;
        while authors.next()?.is_some() {}
        let mut categories = categories_stmt.query(params![paper_id])?;
        while categories.next()?.is_some() {}
        timings.push(started.elapsed().as_secs_f64() * 1_000.0);
    }
    Ok(percentile(&sorted_timings(timings), 0.95))
}

fn explain(conn: &Connection, sql: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
    let params: Vec<rusqlite::types::Value> = (0..stmt.parameter_count())
        .map(|_| rusqlite::types::Value::Null)
        .collect();
    let rows = stmt.query_map(rusqlite::params_from_iter(params), |row| {
        row.get::<_, String>(3)
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn fts_compile_options(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("PRAGMA compile_options")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        let opt = row?;
        if opt.contains("FTS") {
            out.push(opt);
        }
    }
    Ok(out)
}

/// Expected FTS document for one paper, built in Rust so that author order is
/// explicit (SQLite `group_concat` ordering is not guaranteed).
fn expected_doc(conn: &Connection, paper_id: i64) -> Result<(String, String, String, String)> {
    let (title, summary): (String, String) = conn.query_row(
        "SELECT title, summary FROM papers WHERE paper_id = ?1",
        params![paper_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut authors_stmt = conn.prepare_cached(DETAIL_AUTHORS_SQL)?;
    let mut authors = Vec::new();
    let mut rows = authors_stmt.query(params![paper_id])?;
    while let Some(row) = rows.next()? {
        authors.push(row.get::<_, String>(0)?);
    }
    let mut categories_stmt = conn.prepare_cached(DETAIL_CATEGORIES_SQL)?;
    let mut categories = Vec::new();
    let mut rows = categories_stmt.query(params![paper_id])?;
    while let Some(row) = rows.next()? {
        categories.push(row.get::<_, String>(0)?);
    }
    Ok((title, authors.join(" "), summary, categories.join(" ")))
}

fn audit(conn: &Connection) -> Result<AuditReport> {
    let papers: i64 = conn.query_row("SELECT COUNT(*) FROM papers", [], |r| r.get(0))?;
    let fts_rows: i64 = conn.query_row("SELECT COUNT(*) FROM paper_fts", [], |r| r.get(0))?;

    let mut missing_in_fts = 0i64;
    let mut content_mismatch = 0i64;
    let mut fts_stmt = conn.prepare_cached(
        "SELECT title, authors, summary, categories FROM paper_fts WHERE rowid = ?1",
    )?;
    let mut paper_stmt = conn.prepare_cached("SELECT paper_id FROM papers ORDER BY paper_id")?;
    let mut rows = paper_stmt.query([])?;
    while let Some(row) = rows.next()? {
        let paper_id: i64 = row.get(0)?;
        let found = fts_stmt
            .query_row(params![paper_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .ok();
        match found {
            None => missing_in_fts += 1,
            Some(doc) => {
                let expected = expected_doc(conn, paper_id)?;
                if doc != expected {
                    content_mismatch += 1;
                }
            }
        }
    }

    let extra_in_fts: i64 = conn.query_row(
        "SELECT COUNT(*) FROM paper_fts f
         WHERE NOT EXISTS (SELECT 1 FROM papers p WHERE p.paper_id = f.rowid)",
        [],
        |r| r.get(0),
    )?;

    let integrity =
        match conn.execute_batch("INSERT INTO paper_fts(paper_fts) VALUES('integrity-check')") {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("failed: {err}"),
        };

    Ok(AuditReport {
        papers,
        fts_rows,
        missing_in_fts,
        extra_in_fts,
        content_mismatch,
        integrity_check: integrity,
    })
}

fn rebuild_fts(conn: &Connection) -> Result<f64> {
    let started = Instant::now();
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM paper_fts", [])?;
    {
        let mut ids_stmt = tx.prepare("SELECT paper_id FROM papers ORDER BY paper_id")?;
        let mut ins = tx.prepare(
            "INSERT INTO paper_fts (rowid, title, authors, summary, categories)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        let mut ids = Vec::new();
        let mut rows = ids_stmt.query([])?;
        while let Some(row) = rows.next()? {
            ids.push(row.get::<_, i64>(0)?);
        }
        drop(rows);
        for paper_id in ids {
            let (title, authors, summary, categories) = expected_doc(&tx, paper_id)?;
            ins.execute(params![paper_id, title, authors, summary, categories])?;
        }
    }
    tx.commit()?;
    Ok(started.elapsed().as_secs_f64())
}

fn main() -> Result<()> {
    let (input, db_path, report_path) = parse_args()?;
    let conn = open_db(&db_path)?;
    create_schema(&conn)?;
    let (inserted, insert_seconds) = load_corpus(&conn, &input)?;
    println!("inserted {inserted} papers in {insert_seconds:.2}s");

    // demo user with two tags so that skip_have can be exercised
    conn.execute(
        "INSERT INTO users (issuer, subject, username) VALUES ('spike', 'spike-user', 'spike')",
        [],
    )?;
    let user_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO tags (user_id, name) VALUES (?1, 'spike-a'), (?1, 'spike-b')",
        params![user_id],
    )?;
    conn.execute(
        "INSERT INTO tagged_papers (tag_id, paper_id, added_at)
         SELECT tag_id, paper_id, 0 FROM (
            SELECT * FROM (SELECT (SELECT tag_id FROM tags WHERE name = 'spike-a') AS tag_id, paper_id
              FROM papers ORDER BY paper_id LIMIT 200)
            UNION ALL
            SELECT * FROM (SELECT (SELECT tag_id FROM tags WHERE name = 'spike-b') AS tag_id, paper_id
              FROM papers ORDER BY paper_id DESC LIMIT 200)
         )",
        [],
    )?;

    let max_updated: i64 =
        conn.query_row("SELECT MAX(updated_at) FROM papers", [], |r| r.get(0))?;
    let cutoff = max_updated - 7 * 86_400;

    let queries = [
        "transformer",
        "vision transformer",
        "\"self supervised\"",
        "reinforcement learning",
        "diffusion model*",
        "graph neural network",
        "large language model",
        "robot manipulation",
        "contrastive learning",
        "neural machine translation",
    ];
    let mut search_reports = Vec::new();
    for q in queries {
        let (match_expr, rows, p50, p95) = run_search(&conn, q, true, cutoff, true, user_id, 0)?;
        println!("q={q:<30} match={match_expr:<46} rows={rows:<3} p50={p50:.2}ms p95={p95:.2}ms");
        search_reports.push(QueryReport {
            query: q.to_string(),
            match_expr,
            rows,
            p50_ms: p50,
            p95_ms: p95,
        });
    }

    let time_page_p95 = measure_time_page(&conn, cutoff, 0)?;
    let sample_id: String = conn.query_row(
        "SELECT arxiv_id FROM papers ORDER BY updated_at DESC LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    let detail_p95 = measure_detail(&conn, &sample_id)?;
    println!("time page p95={time_page_p95:.2}ms, detail p95={detail_p95:.2}ms");

    let mut plans = explain(&conn, SEARCH_SQL)?;
    plans.extend(explain(&conn, TIME_SQL)?);
    plans.extend(explain(&conn, DETAIL_PAPER_SQL)?);
    for plan in &plans {
        println!("plan: {plan}");
    }

    // hostile and edge inputs must compile or fail cleanly, never panic or inject
    let long_query = "very long ".repeat(40);
    let mut edge_inputs = Vec::new();
    for hostile in [
        "",
        "   ",
        "\" OR 1=1 --",
        "title:foo OR bar",
        "NEAR(a b)",
        "^start",
        "unterminated \"phrase",
        "***",
        "a\"b\"c",
        long_query.as_str(),
    ] {
        let line = match compile_match(hostile) {
            Ok(Some(expr)) => format!("{hostile:?} -> {expr}"),
            Ok(None) => format!("{hostile:?} -> (no terms, empty result)"),
            Err(err) => format!("{hostile:?} -> rejected: {err}"),
        };
        println!("input: {line}");
        edge_inputs.push(line);
    }

    // FTS sync: update one paper title and delete another paper
    let mut sync_checks = Vec::new();
    let updated_paper: i64 = conn.query_row(
        "SELECT paper_id FROM papers ORDER BY paper_id LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    conn.execute(
        "UPDATE papers SET title = ?2 WHERE paper_id = ?1",
        params![updated_paper, "synchronised title spike"],
    )?;
    let (title, authors, summary, categories) = expected_doc(&conn, updated_paper)?;
    conn.execute(
        "DELETE FROM paper_fts WHERE rowid = ?1",
        params![updated_paper],
    )?;
    conn.execute(
        "INSERT INTO paper_fts (rowid, title, authors, summary, categories) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![updated_paper, title, authors, summary, categories],
    )?;
    let after_update = audit(&conn)?;
    sync_checks.push(format!(
        "after title update: missing={} mismatch={}",
        after_update.missing_in_fts, after_update.content_mismatch
    ));

    let deleted_paper: i64 = conn.query_row(
        "SELECT paper_id FROM papers ORDER BY paper_id DESC LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    conn.execute(
        "DELETE FROM papers WHERE paper_id = ?1",
        params![deleted_paper],
    )?;
    conn.execute(
        "DELETE FROM paper_fts WHERE rowid = ?1",
        params![deleted_paper],
    )?;
    let leftover_authors: i64 = conn.query_row(
        "SELECT COUNT(*) FROM paper_authors WHERE paper_id = ?1",
        params![deleted_paper],
        |r| r.get(0),
    )?;
    sync_checks.push(format!(
        "after paper delete: cascading paper_authors rows = {leftover_authors}"
    ));

    let audit_before = audit(&conn)?;
    conn.execute(
        "DELETE FROM paper_fts WHERE rowid = (SELECT paper_id FROM papers ORDER BY paper_id LIMIT 1)",
        [],
    )?;
    let audit_after_break = audit(&conn)?;
    let rebuild_seconds = rebuild_fts(&conn)?;
    let audit_after_rebuild = audit(&conn)?;
    println!(
        "audit clean_missing={} broken_missing={} rebuilt_missing={} rebuild={rebuild_seconds:.2}s",
        audit_before.missing_in_fts,
        audit_after_break.missing_in_fts,
        audit_after_rebuild.missing_in_fts
    );

    let db_bytes = std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
    let wal_bytes = std::fs::metadata(format!("{}-wal", db_path.display()))
        .map(|m| m.len())
        .unwrap_or(0);

    let report = Report {
        papers: audit_after_rebuild.papers,
        fts_rows: audit_after_rebuild.fts_rows,
        insert_seconds,
        rebuild_seconds,
        db_bytes,
        wal_bytes,
        fts_compile_options: fts_compile_options(&conn)?,
        search_queries: search_reports,
        time_page_p95_ms: time_page_p95,
        detail_p95_ms: detail_p95,
        plans,
        edge_inputs,
        audit_before,
        audit_after_break,
        audit_after_rebuild,
        sync_checks,
    };
    let json = serde_json::to_string_pretty(&report)?;
    if let Some(path) = report_path {
        std::fs::write(&path, format!("{json}\n"))?;
        println!("report written to {path:?}");
    } else {
        println!("{json}");
    }
    Ok(())
}
