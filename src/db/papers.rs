//! Public corpus reads and batched display associations.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::domain::{Paper, PaperCategory};
use crate::{AppError, Result};

use super::Db;

pub const DEFAULT_PAGE_SIZE: u32 = 25;
pub const STAT_WINDOWS_HOURS: [u32; 7] = [1, 6, 12, 24, 48, 72, 96];
const RECENT_STATS_SQL: &str = "SELECT count(*) FROM papers WHERE updated_at > ?1";

#[derive(Debug, Clone, Copy)]
pub struct PaperPageOptions {
    pub updated_since: Option<i64>,
    pub user_id: Option<i64>,
    pub skip_have: bool,
    pub page_number: u32,
    pub page_size: u32,
}

impl Default for PaperPageOptions {
    fn default() -> Self {
        Self {
            updated_since: None,
            user_id: None,
            skip_have: false,
            page_number: 1,
            page_size: DEFAULT_PAGE_SIZE,
        }
    }
}

impl PaperPageOptions {
    pub(crate) fn offset(self) -> Result<i64> {
        let Self {
            page_number,
            page_size,
            ..
        } = self;
        if page_number == 0 || page_size == 0 {
            return Err(AppError::validation(
                "page number and size must be at least 1",
            ));
        }
        i64::from(page_number - 1)
            .checked_mul(i64::from(page_size))
            .ok_or_else(|| AppError::validation("page offset exceeds the supported range"))
    }

    pub(crate) fn limit(self) -> i64 {
        i64::from(self.page_size) + 1
    }

    pub(crate) fn exclude_user(self) -> Option<i64> {
        self.user_id.filter(|_| self.skip_have)
    }
}

#[derive(Debug, Default)]
pub(crate) struct PaperAssociations {
    pub authors: Vec<String>,
    pub categories: Vec<PaperCategory>,
    pub tags: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct PaperDetails {
    pub paper: Paper,
    pub associations: PaperAssociations,
}

pub(crate) enum SortOrder {
    Time,
    Random { seed: i64 },
}

#[derive(Debug)]
pub(crate) struct PaperPage {
    pub papers: Vec<PaperDetails>,
    pub has_next: bool,
}

// Resolve the page through the updated-at index and defer full-text columns
// and relationships until SQLite has selected the paper IDs.
const TIME_PAGE: &str = "WITH hits AS MATERIALIZED (
    SELECT p.paper_id, p.updated_at FROM papers p
    WHERE p.updated_at >= ?1 AND (?2 IS NULL OR NOT EXISTS (
        SELECT 1 FROM tagged_papers tp JOIN tags t ON t.tag_id = tp.tag_id
        WHERE tp.paper_id = p.paper_id AND t.user_id = ?2
    ))
    ORDER BY p.updated_at DESC, p.paper_id DESC LIMIT ?3 OFFSET ?4
)
SELECT p.paper_id, p.arxiv_id, p.version, p.title, p.abstract, p.submitted_at,
       p.updated_at, p.abs_url, p.pdf_url
FROM hits JOIN papers p ON p.paper_id = hits.paper_id
ORDER BY hits.updated_at DESC, hits.paper_id DESC";

// The odd multiplier defines a deterministic permutation of 31-bit IDs for
// each seed. Mask both operands before multiplying to stay within SQLite's
// signed integer range. The last key breaks ties for larger SQLite row IDs.
const RANDOM_PAGE: &str = "WITH hits AS MATERIALIZED (
    SELECT p.paper_id,
        (((p.paper_id & 2147483647) * ((((?5 & 2147483647) + 1103515245) & 2147483646) | 1)
          + (((?5 >> 31) + 12345) & 2147483647)) & 2147483647) AS random_order
    FROM papers p
    WHERE p.updated_at >= ?1 AND (?2 IS NULL OR NOT EXISTS (
        SELECT 1 FROM tagged_papers tp JOIN tags t ON t.tag_id = tp.tag_id
        WHERE tp.paper_id = p.paper_id AND t.user_id = ?2
    ))
    ORDER BY random_order, p.paper_id DESC LIMIT ?3 OFFSET ?4
)
SELECT p.paper_id, p.arxiv_id, p.version, p.title, p.abstract, p.submitted_at,
       p.updated_at, p.abs_url, p.pdf_url
FROM hits JOIN papers p ON p.paper_id = hits.paper_id
ORDER BY hits.random_order, hits.paper_id DESC";

pub(crate) fn list(db: &Db, ordering: SortOrder, options: PaperPageOptions) -> Result<PaperPage> {
    let cutoff = options.updated_since.unwrap_or(i64::MIN);
    let user_id = options.exclude_user();
    let limit = options.limit();
    let offset = options.offset()?;
    db.read_snapshot(|connection| {
        let mut papers = match ordering {
            SortOrder::Time => connection
                .prepare_cached(TIME_PAGE)?
                .query_map(params![cutoff, user_id, limit, offset], paper_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?,
            SortOrder::Random { seed } => connection
                .prepare_cached(RANDOM_PAGE)?
                .query_map(
                    params![cutoff, user_id, limit, offset, seed],
                    paper_from_row,
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?,
        };
        let has_next = papers.len() > options.page_size as usize;
        papers.truncate(options.page_size as usize);
        let ids: Vec<_> = papers.iter().map(|paper| paper.paper_id).collect();
        let mut associations = load_associations(connection, options.user_id, &ids)?;
        let papers = papers
            .into_iter()
            .map(|paper| PaperDetails {
                associations: associations.remove(&paper.paper_id).unwrap_or_default(),
                paper,
            })
            .collect();
        Ok(PaperPage { papers, has_next })
    })
}

pub(crate) fn detail(
    connection: &Connection,
    id: &str,
    user_id: Option<i64>,
) -> Result<Option<PaperDetails>> {
    let paper = connection.prepare_cached(
        "SELECT paper_id, arxiv_id, version, title, abstract, submitted_at, updated_at, abs_url, pdf_url
         FROM papers WHERE arxiv_id = ?1",
    )?.query_row([id], paper_from_row).optional()?;
    let Some(paper) = paper else { return Ok(None) };
    let associations = load_associations(connection, user_id, &[paper.paper_id])?
        .remove(&paper.paper_id)
        .unwrap_or_default();
    Ok(Some(PaperDetails {
        paper,
        associations,
    }))
}

pub(crate) fn details_for_ids(
    connection: &Connection,
    user_id: Option<i64>,
    paper_ids: &[i64],
) -> Result<Vec<PaperDetails>> {
    if paper_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids = encode_ids(paper_ids)?;
    let mut statement = connection.prepare_cached(
        "SELECT p.paper_id, p.arxiv_id, p.version, p.title, p.abstract, p.submitted_at,
                p.updated_at, p.abs_url, p.pdf_url
         FROM json_each(?1) ids JOIN papers p ON p.paper_id = ids.value ORDER BY ids.key",
    )?;
    let papers = statement
        .query_map([ids], paper_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut associations = load_associations(connection, user_id, paper_ids)?;
    Ok(papers
        .into_iter()
        .map(|paper| PaperDetails {
            associations: associations.remove(&paper.paper_id).unwrap_or_default(),
            paper,
        })
        .collect())
}

pub(crate) fn paper_from_row(row: &Row<'_>) -> rusqlite::Result<Paper> {
    Ok(Paper {
        paper_id: row.get(0)?,
        arxiv_id: row.get(1)?,
        version: row.get(2)?,
        title: row.get(3)?,
        abstract_text: row.get(4)?,
        submitted_at: row.get(5)?,
        updated_at: row.get(6)?,
        abs_url: row.get(7)?,
        pdf_url: row.get(8)?,
    })
}

pub(crate) fn load_associations(
    connection: &Connection,
    user_id: Option<i64>,
    paper_ids: &[i64],
) -> Result<HashMap<i64, PaperAssociations>> {
    if paper_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut by_id: HashMap<i64, PaperAssociations> = HashMap::with_capacity(paper_ids.len());
    let ids = encode_ids(paper_ids)?;
    let mut authors = connection.prepare_cached(
        "SELECT pa.paper_id, a.display_name FROM paper_authors pa
         JOIN authors a ON a.author_id = pa.author_id
         WHERE pa.paper_id IN (SELECT value FROM json_each(?1)) ORDER BY pa.paper_id, pa.position",
    )?;
    let mut rows = authors.query([&ids])?;
    while let Some(row) = rows.next()? {
        by_id
            .entry(row.get(0)?)
            .or_default()
            .authors
            .push(row.get(1)?);
    }

    let mut categories = connection.prepare_cached(
        "SELECT pc.paper_id, c.category_id, c.code, pc.is_primary FROM paper_categories pc
         JOIN categories c ON c.category_id = pc.category_id
         WHERE pc.paper_id IN (SELECT value FROM json_each(?1)) ORDER BY pc.paper_id, c.code",
    )?;
    let mut rows = categories.query([&ids])?;
    while let Some(row) = rows.next()? {
        let paper_id = row.get::<_, i64>(0)?;
        by_id
            .entry(paper_id)
            .or_default()
            .categories
            .push(PaperCategory {
                paper_id,
                category_id: row.get(1)?,
                code: row.get(2)?,
                is_primary: row.get(3)?,
            });
    }

    if let Some(user_id) = user_id {
        let mut tags = connection.prepare_cached(
            "SELECT tp.paper_id, t.name FROM tagged_papers tp JOIN tags t ON t.tag_id = tp.tag_id
             WHERE tp.paper_id IN (SELECT value FROM json_each(?1)) AND t.user_id = ?2
             ORDER BY tp.paper_id, t.name",
        )?;
        let mut rows = tags.query(params![ids, user_id])?;
        while let Some(row) = rows.next()? {
            by_id.entry(row.get(0)?).or_default().tags.push(row.get(1)?);
        }
    }
    Ok(by_id)
}

fn encode_ids(paper_ids: &[i64]) -> Result<String> {
    serde_json::to_string(paper_ids)
        .map_err(|err| AppError::internal(format!("encode page paper IDs: {err}")))
}

pub(crate) struct CorpusStats {
    pub total: u64,
    pub oldest: Option<i64>,
    pub newest: Option<i64>,
    pub recent: Vec<(u32, u64)>,
}

pub(crate) fn stats(db: &Db, now: i64) -> Result<CorpusStats> {
    db.read_snapshot(|connection| {
        let total = connection.query_row("SELECT count(*) FROM papers", [], |row| {
            row.get::<_, i64>(0)
        })? as u64;
        let oldest =
            connection.query_row("SELECT min(updated_at) FROM papers", [], |row| row.get(0))?;
        let newest =
            connection.query_row("SELECT max(updated_at) FROM papers", [], |row| row.get(0))?;
        let mut count = connection.prepare_cached(RECENT_STATS_SQL)?;
        let mut recent = Vec::with_capacity(STAT_WINDOWS_HOURS.len());
        for hours in STAT_WINDOWS_HOURS {
            let cutoff = now - i64::from(hours) * 3600;
            let rows = count.query_row([cutoff], |row| row.get::<_, i64>(0))? as u64;
            recent.push((hours, rows));
        }
        Ok(CorpusStats {
            total,
            oldest,
            newest,
            recent,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chronological_pages_and_recent_counts_use_the_time_index() {
        let directory = tempfile::tempdir().unwrap();
        let db = Db::open_path(&directory.path().join("plan.db"), 1).unwrap();
        db.migrate().unwrap();
        db.read(|connection| {
            for (sql, bindings) in [
                (TIME_PAGE, params![0i64, Some(1i64), 26i64, 0i64]),
                (RECENT_STATS_SQL, params![0i64]),
            ] {
                let mut query = connection.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
                let details = query
                    .query_map(bindings, |row| row.get::<_, String>(3))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                assert!(
                    details
                        .iter()
                        .any(|line| line.contains("papers_updated_idx")),
                    "{details:?}"
                );
            }
            Ok(())
        })
        .unwrap();
    }
}
