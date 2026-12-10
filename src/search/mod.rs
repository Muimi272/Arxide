//! FTS5 query compilation, filtering and result ordering.

use crate::db::Db;
use crate::db::papers::{load_associations, paper_from_row};
use crate::domain::{Paper, PaperCategory};
use crate::{AppError, Result};

pub use crate::db::papers::{DEFAULT_PAGE_SIZE, PaperPageOptions as SearchOptions};
pub const MAX_QUERY_CHARS: usize = 256;

// Rank and limit compact hits before loading display columns. CROSS JOIN keeps
// MATCH as the driving index, even with a selective timestamp filter.
const SEARCH_SQL: &str = "WITH hits AS MATERIALIZED (
    SELECT p.paper_id, p.updated_at, bm25(paper_fts, 8.0, 4.0, 1.0, 2.0) AS score
    FROM paper_fts CROSS JOIN papers p ON p.paper_id = paper_fts.rowid
    WHERE paper_fts MATCH ?1
      AND (?2 IS NULL OR p.updated_at >= ?2)
      AND (?3 IS NULL OR NOT EXISTS (
          SELECT 1 FROM tagged_papers tp JOIN tags t ON t.tag_id = tp.tag_id
          WHERE tp.paper_id = p.paper_id AND t.user_id = ?3
      ))
    ORDER BY score, p.updated_at DESC, p.paper_id DESC
    LIMIT ?4 OFFSET ?5
)
SELECT p.paper_id, p.arxiv_id, p.version, p.title, p.abstract, p.submitted_at,
       p.updated_at, p.abs_url, p.pdf_url, hits.score
FROM hits JOIN papers p ON p.paper_id = hits.paper_id
ORDER BY hits.score, hits.updated_at DESC, hits.paper_id DESC";

#[derive(Debug, Default)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    pub has_next: bool,
}

#[derive(Debug)]
pub struct SearchHit {
    pub paper: Paper,
    pub score: f64,
    pub authors: Vec<String>,
    pub categories: Vec<PaperCategory>,
    pub tags: Vec<String>,
}

/// Compile ordinary input to an AND of quoted FTS terms and phrases.
pub fn compile_match(input: &str) -> Result<Option<String>> {
    if input.chars().take(MAX_QUERY_CHARS + 1).count() > MAX_QUERY_CHARS {
        return Err(AppError::validation(format!(
            "search query exceeds {MAX_QUERY_CHARS} characters"
        )));
    }

    let mut parts = Vec::new();
    // A NUL would terminate SQLite's MATCH parser input, even in a bound
    // string. Treat it as a term delimiter before compiling.
    let mut chars = input.chars().map(|ch| if ch == '\0' { ' ' } else { ch });
    let mut term = String::new();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                push_term(&mut parts, &term);
                term.clear();
                let phrase: String = chars.by_ref().take_while(|&ch| ch != '"').collect();
                if phrase.chars().any(char::is_alphanumeric) {
                    parts.push(quote(phrase.trim()));
                }
            }
            ch if ch.is_whitespace() => {
                push_term(&mut parts, &term);
                term.clear();
            }
            ch => term.push(ch),
        }
    }
    push_term(&mut parts, &term);

    Ok((!parts.is_empty()).then(|| parts.join(" AND ")))
}

fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

fn push_term(parts: &mut Vec<String>, term: &str) {
    let body = term.strip_suffix('*').unwrap_or(term);
    if body.chars().any(char::is_alphanumeric) {
        let mut quoted = quote(body);
        if body.len() != term.len() {
            quoted.push('*');
        }
        parts.push(quoted);
    }
}

/// Fetch a page and its display associations from one read snapshot.
pub fn search(db: &Db, input: &str, options: SearchOptions) -> Result<SearchPage> {
    let Some(query) = SearchQuery::new(input, options)? else {
        return Ok(SearchPage::default());
    };
    db.read_snapshot(|connection| {
        let mut statement = connection.prepare_cached(SEARCH_SQL)?;
        let mut hits = statement
            .query_map(query.bindings(), |row| {
                Ok(SearchHit {
                    paper: paper_from_row(row)?,
                    score: row.get(9)?,
                    authors: Vec::new(),
                    categories: Vec::new(),
                    tags: Vec::new(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let page_size = options.page_size as usize;
        let has_next = hits.len() > page_size;
        hits.truncate(page_size);
        let ids: Vec<_> = hits.iter().map(|hit| hit.paper.paper_id).collect();
        let mut associations = load_associations(connection, options.user_id, &ids)?;
        for hit in &mut hits {
            if let Some(row) = associations.remove(&hit.paper.paper_id) {
                hit.authors = row.authors;
                hit.categories = row.categories;
                hit.tags = row.tags;
            }
        }
        Ok(SearchPage { hits, has_next })
    })
}

/// Explain the exact bound production MATCH query.
pub fn explain(db: &Db, input: &str, options: SearchOptions) -> Result<Vec<String>> {
    let Some(query) = SearchQuery::new(input, options)? else {
        return Ok(Vec::new());
    };
    db.read(|connection| {
        let mut statement = connection.prepare(&format!("EXPLAIN QUERY PLAN {SEARCH_SQL}"))?;
        Ok(statement
            .query_map(query.bindings(), |row| row.get(3))?
            .collect::<rusqlite::Result<_>>()?)
    })
}

struct SearchQuery {
    expression: String,
    updated_since: Option<i64>,
    exclude_user: Option<i64>,
    limit: i64,
    offset: i64,
}

impl SearchQuery {
    fn new(input: &str, options: SearchOptions) -> Result<Option<Self>> {
        let offset = options.offset()?;
        Ok(compile_match(input)?.map(|expression| Self {
            expression,
            updated_since: options.updated_since,
            exclude_user: options.exclude_user(),
            limit: options.limit(),
            offset,
        }))
    }

    fn bindings(&self) -> impl rusqlite::Params {
        (
            self.expression.as_str(),
            self.updated_since,
            self.exclude_user,
            self.limit,
            self.offset,
        )
    }
}
