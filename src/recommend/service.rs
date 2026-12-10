//! Read recommendation inputs and result pages from a consistent SQLite snapshot.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use tokio::sync::watch;

use crate::db::accounts::{self, TagCount};
use crate::db::papers::{self, PaperDetails, PaperPageOptions};
use crate::db::{BlockingGate, Db};
use crate::{AppError, Result};

use super::artifact::{ArtifactStore, Available, Head};
use super::cache::{Key, ModelCache, Scope};
use super::svm::{self, DISPLAY_FACTOR, FitStatus, Model, TermWeight};

#[derive(Clone)]
pub struct RecommendationService {
    store: Arc<ArtifactStore>,
    cache: Arc<ModelCache>,
    pub(crate) gate: BlockingGate,
}

#[derive(Clone, Copy)]
pub(crate) enum RecommendationSource<'a> {
    Tags(&'a str),
    Paper(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    SignIn,
    SelectTags,
    SelectPaper,
    UnknownTags,
    MissingPaper,
    Pending,
    InvalidArtifact,
    EmptyCorpus,
    EmptyVocabulary,
    EmptyRow,
    NoPositiveSamples,
    NoNegativeSamples,
    InvalidC,
    DidNotConverge,
}

impl From<FitStatus> for Status {
    fn from(status: FitStatus) -> Self {
        match status {
            FitStatus::EmptyCorpus => Self::EmptyCorpus,
            FitStatus::EmptyVocabulary => Self::EmptyVocabulary,
            FitStatus::NoPositiveSamples => Self::NoPositiveSamples,
            FitStatus::NoNegativeSamples => Self::NoNegativeSamples,
            FitStatus::InvalidC => Self::InvalidC,
            FitStatus::DidNotConverge { .. } => Self::DidNotConverge,
        }
    }
}

#[derive(Default)]
pub(crate) struct Recommendation {
    pub papers: Vec<(PaperDetails, f64)>,
    pub has_next: bool,
    pub tags: Vec<TagCount>,
    pub missing_tags: Vec<String>,
    pub status: Option<Status>,
    pub positive_weights: Vec<TermWeight>,
    pub negative_weights: Vec<TermWeight>,
}

pub(crate) struct KeywordWeight {
    pub text: String,
    pub tfidf: f32,
    pub idf: f64,
}

impl RecommendationService {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            store: Arc::new(ArtifactStore::new(data_dir)),
            cache: Arc::new(ModelCache::default()),
            gate: BlockingGate::new(4),
        }
    }

    pub(crate) async fn maintain(self, db: Arc<Db>, stop: watch::Receiver<bool>) {
        self.store.run(db, stop).await;
    }

    pub(crate) fn page(
        &self,
        db: &Db,
        source: RecommendationSource<'_>,
        c: f64,
        options: PaperPageOptions,
    ) -> Result<Recommendation> {
        db.read_dedicated_snapshot(|connection| {
            let tags = match options.user_id {
                Some(id) => accounts::tags_for_user(connection, id)?,
                None => Vec::new(),
            };
            let mut page = Recommendation {
                tags,
                ..Recommendation::default()
            };
            let selection = match source {
                RecommendationSource::Tags(raw) => {
                    let Some(user_id) = options.user_id else {
                        page.status = Some(Status::SignIn);
                        return Ok(page);
                    };
                    if raw.is_empty() {
                        page.status = Some(Status::SelectTags);
                        return Ok(page);
                    }
                    let selected = select_tags(connection, user_id, raw, &page.tags)?;
                    page.missing_tags = selected.missing;
                    if !selected.has_selection {
                        page.status = Some(if page.missing_tags.is_empty() {
                            Status::NoPositiveSamples
                        } else {
                            Status::UnknownTags
                        });
                        return Ok(page);
                    }
                    if selected.positives.is_empty() {
                        page.status = Some(Status::NoPositiveSamples);
                        return Ok(page);
                    }
                    (Scope::User(user_id), selected.revision, selected.positives)
                }
                RecommendationSource::Paper(pid) => {
                    if pid.is_empty() {
                        page.status = Some(Status::SelectPaper);
                        return Ok(page);
                    }
                    let Some(id) = find_paper_id(connection, pid)? else {
                        page.status = Some(Status::MissingPaper);
                        return Ok(page);
                    };
                    (Scope::Paper(id), 0, vec![id])
                }
            };

            let head = Head::read(connection)?;
            let artifact = match self.store.get(&head)? {
                Available::Ready(artifact) => artifact,
                Available::Pending => {
                    page.status = Some(Status::Pending);
                    return Ok(page);
                }
                Available::Invalid => {
                    page.status = Some(Status::InvalidArtifact);
                    return Ok(page);
                }
            };
            let (scope, tag_revision, positives) = selection;
            let key = Key {
                instance: head.instance,
                generation: head.generation,
                pointer: head.pointer.expect("loaded features have a pointer"),
                scope,
                tag_revision,
                positives,
                c_bits: c.to_bits(),
            };
            let model = self.cache.get(key, &artifact)?;
            match &*model {
                Ok(model) => {
                    (page.papers, page.has_next) = filter_page(connection, model, options)?;
                    page.positive_weights = model.positive_weights.clone();
                    page.negative_weights = model.negative_weights.clone();
                }
                Err(status) => page.status = Some((*status).into()),
            }
            Ok(page)
        })
    }

    pub(crate) fn keywords(
        &self,
        connection: &Connection,
        paper_id: i64,
    ) -> Result<std::result::Result<Vec<KeywordWeight>, Status>> {
        let head = Head::read(connection)?;
        let artifact = match self.store.get(&head)? {
            Available::Ready(artifact) => artifact,
            Available::Pending => return Ok(Err(Status::Pending)),
            Available::Invalid => return Ok(Err(Status::InvalidArtifact)),
        };
        let features = &artifact.features;
        if features.paper_ids.is_empty() {
            return Ok(Err(Status::EmptyCorpus));
        }
        if features.terms.is_empty() {
            return Ok(Err(Status::EmptyVocabulary));
        }
        let Ok(row) = features.paper_ids.binary_search(&paper_id) else {
            return Ok(Err(Status::MissingPaper));
        };
        let (columns, values) = features.row(row);
        if columns.is_empty() {
            return Ok(Err(Status::EmptyRow));
        }
        let mut weights: Vec<_> = columns
            .iter()
            .zip(values)
            .map(|(&column, &tfidf)| {
                let term = &features.terms[column as usize];
                KeywordWeight {
                    text: term.text.clone(),
                    tfidf,
                    idf: term.idf,
                }
            })
            .collect();
        weights.sort_unstable_by(|a, b| b.tfidf.total_cmp(&a.tfidf).then(a.text.cmp(&b.text)));
        Ok(Ok(weights))
    }
}

struct SelectedTags {
    missing: Vec<String>,
    has_selection: bool,
    positives: Vec<i64>,
    revision: i64,
}

fn select_tags(
    connection: &Connection,
    user_id: i64,
    raw: &str,
    available: &[TagCount],
) -> Result<SelectedTags> {
    let revision = connection
        .query_row(
            "SELECT tag_revision FROM users WHERE user_id = ?1",
            [user_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let all = raw == "all";
    let mut missing = Vec::new();
    let mut selected = Vec::new();
    if !all {
        let mut seen = HashSet::new();
        // Match the upstream URL: only the exact value `all` is special.
        for tag in raw.split(',').filter(|tag| seen.insert(*tag)) {
            if available.iter().any(|entry| entry.name == tag) {
                selected.push(tag);
            } else {
                missing.push(tag.to_owned());
            }
        }
    }
    let selection = serde_json::to_string(&selected)
        .map_err(|error| AppError::internal(format!("serialize selected tag names: {error}")))?;
    let mut statement = connection.prepare_cached(
        "SELECT DISTINCT tp.paper_id FROM tags t JOIN tagged_papers tp ON tp.tag_id = t.tag_id
         WHERE t.user_id = ?1 AND (?2 OR t.name IN (SELECT value FROM json_each(?3)))
         ORDER BY tp.paper_id",
    )?;
    let positives = statement
        .query_map(params![user_id, all, selection], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(SelectedTags {
        missing,
        has_selection: if all {
            !available.is_empty()
        } else {
            !selected.is_empty()
        },
        positives,
        revision,
    })
}

fn find_paper_id(connection: &Connection, pid: &str) -> Result<Option<i64>> {
    Ok(connection
        .prepare_cached("SELECT paper_id FROM papers WHERE arxiv_id = ?1")?
        .query_row([pid], |row| row.get(0))
        .optional()?)
}

fn filter_page(
    connection: &Connection,
    model: &Model,
    options: PaperPageOptions,
) -> Result<(Vec<(PaperDetails, f64)>, bool)> {
    let offset = usize::try_from(options.offset()?).unwrap_or(usize::MAX);
    // Use sorted model rows directly when there are no filters. Otherwise
    // fetch only eligible IDs in this snapshot, leaving metadata for the page.
    let exclusion = options.exclude_user();
    let eligible = if exclusion.is_some() || options.updated_since.is_some() {
        let mut statement = connection.prepare_cached(
            "SELECT p.paper_id FROM papers p WHERE p.updated_at >= ?1
             AND (?2 IS NULL OR NOT EXISTS (
                 SELECT 1 FROM tagged_papers tp JOIN tags t ON t.tag_id = tp.tag_id
                 WHERE tp.paper_id = p.paper_id AND t.user_id = ?2
             ))",
        )?;
        let ids = statement.query_map(
            params![options.updated_since.unwrap_or(i64::MIN), exclusion],
            |row| row.get::<_, i64>(0),
        )?;
        Some(ids.collect::<rusqlite::Result<HashSet<_>>>()?)
    } else {
        None
    };
    let limit = usize::try_from(options.limit()).unwrap_or(usize::MAX);
    let mut positions = model
        .ranked
        .iter()
        .filter(|paper| {
            eligible
                .as_ref()
                .is_none_or(|ids| ids.contains(&paper.paper_id))
        })
        .skip(offset)
        .take(limit);
    let page: Vec<_> = positions
        .by_ref()
        .take(options.page_size as usize)
        .collect();
    let has_next = positions.next().is_some();
    let ids: Vec<_> = page.iter().map(|paper| paper.paper_id).collect();
    let papers = papers::details_for_ids(connection, options.user_id, &ids)?;
    if papers.len() != page.len() {
        return Err(AppError::internal(
            "ranked paper has no row in the current corpus snapshot",
        ));
    }
    Ok((
        papers
            .into_iter()
            .zip(page)
            .map(|(details, ranked)| (details, ranked.score * DISPLAY_FACTOR))
            .collect(),
        has_next,
    ))
}

/// Cold evaluation against a persisted feature file, with no fit cache.
/// Used by the production-algorithm benchmark.
pub fn score_tag(
    db: &Db,
    data_dir: &Path,
    user_id: i64,
    tag: &str,
    c: f64,
    include_scores: bool,
) -> Result<TagEvaluation> {
    let load_start = Instant::now();
    let store = ArtifactStore::new(data_dir);
    store.load_only(db)?;
    let load_seconds = load_start.elapsed().as_secs_f64();
    db.read_dedicated_snapshot(|connection| {
        let head = Head::read(connection)?;
        let Available::Ready(artifact) = store.get(&head)? else {
            return Err(AppError::validation(
                "feature generation changed during evaluation",
            ));
        };
        let tags = accounts::tags_for_user(connection, user_id)?;
        let selected = select_tags(connection, user_id, tag, &tags)?;
        if !selected.missing.is_empty() || !selected.has_selection {
            return Err(AppError::validation(
                "benchmark tag is unavailable for the specified user",
            ));
        }
        let fit_start = Instant::now();
        let model = svm::fit(&artifact.features, &selected.positives, c);
        let fit_seconds = fit_start.elapsed().as_secs_f64();
        let (iterations, status, scores) = match model {
            Ok(model) => {
                let scores = if include_scores {
                    Some(export_scores(connection, &model)?)
                } else {
                    None
                };
                (model.iterations, "converged", scores)
            }
            Err(status) => {
                let (iterations, status) = match status {
                    FitStatus::EmptyCorpus => (0, "empty_corpus"),
                    FitStatus::EmptyVocabulary => (0, "empty_vocabulary"),
                    FitStatus::NoPositiveSamples => (0, "no_positive_samples"),
                    FitStatus::NoNegativeSamples => (0, "no_negative_samples"),
                    FitStatus::InvalidC => (0, "invalid_c"),
                    FitStatus::DidNotConverge { iterations } => (iterations, "did_not_converge"),
                };
                (iterations, status, None)
            }
        };
        Ok(TagEvaluation {
            generation: head.generation,
            format_version: head
                .pointer
                .expect("loaded features have a pointer")
                .format_version,
            papers: artifact.features.paper_ids.len(),
            positive_samples: selected.positives.len(),
            c,
            load_seconds,
            fit_seconds,
            iterations,
            converged: status == "converged",
            status,
            scores,
        })
    })
}

#[derive(Serialize)]
pub struct TagEvaluation {
    pub generation: i64,
    pub format_version: u32,
    pub papers: usize,
    pub positive_samples: usize,
    pub c: f64,
    pub load_seconds: f64,
    pub fit_seconds: f64,
    pub iterations: usize,
    pub converged: bool,
    pub status: &'static str,
    #[serde(skip)]
    pub scores: Option<TagScores>,
}

pub type TagScores = Vec<(String, f64)>;

fn export_scores(connection: &Connection, model: &Model) -> Result<TagScores> {
    let by_id: HashMap<_, _> = model
        .ranked
        .iter()
        .map(|paper| (paper.paper_id, paper.score))
        .collect();
    let mut statement =
        connection.prepare("SELECT paper_id, arxiv_id FROM papers ORDER BY arxiv_id")?;
    let mut rows = statement.query([])?;
    let mut scores = Vec::with_capacity(by_id.len());
    while let Some(row) = rows.next()? {
        let paper_id: i64 = row.get(0)?;
        let score = by_id
            .get(&paper_id)
            .ok_or_else(|| AppError::internal("missing score for snapshot paper"))?;
        scores.push((row.get(1)?, *score));
    }
    Ok(scores)
}
