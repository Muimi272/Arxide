//! Public SSR routes for papers, search, statistics and project information.

use askama::Template;
use axum::extract::{Query, State, rejection::QueryRejection};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Redirect, Response};
use serde::{Deserialize, Serialize};

use crate::db::{accounts, papers, unix_now};
use crate::domain::PaperCategory;
use crate::domain::paper::is_canonical_arxiv_id;
use crate::recommend::{
    DEFAULT_C, KeywordWeight, Recommendation, RecommendationSource, Status, TermWeight,
};
use crate::{AppError, Result, search};

use super::AppState;
use super::account::MAX_TAG_CHARS;
use super::session::SessionContext;
use super::views::{DateText, WebError, WebResult, render, with_cookie};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rank {
    Time,
    Random,
    Search,
    Tags,
    Paper,
}

impl Rank {
    fn parse(rank: &str) -> Result<Self> {
        match rank {
            "" | "time" => Ok(Self::Time),
            "random" => Ok(Self::Random),
            "search" => Ok(Self::Search),
            "tags" => Ok(Self::Tags),
            "pid" => Ok(Self::Paper),
            _ => Err(AppError::validation("Choose a supported sort order.")),
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::Time => "time",
            Self::Random => "random",
            Self::Search => "search",
            Self::Tags => "tags",
            Self::Paper => "pid",
        }
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct HomeQuery {
    #[serde(skip_serializing_if = "String::is_empty")]
    rank: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    q: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    tags: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pid: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    time_filter: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    skip_have: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    page_number: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    svm_c: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    seed: String,
}

impl HomeQuery {
    fn page_url(&self, page: u32) -> Result<String> {
        let mut query = self.clone();
        query.page_number = page.to_string();
        query_url("/", &query)
    }
}

struct CatalogOptions {
    rank: Rank,
    query: HomeQuery,
    page: u32,
    seed: i64,
    redirect_to_seed: bool,
    updated_since: Option<i64>,
    svm_c: f64,
}

impl CatalogOptions {
    fn from_query(mut query: HomeQuery, now: i64) -> Result<Self> {
        if query.tags.len() > 2048 || query.pid.len() > 128 {
            return Err(AppError::validation(
                "Shorten the tags or arXiv identifier.",
            ));
        }
        let rank = if query.q.is_empty() {
            Rank::parse(&query.rank)?
        } else {
            Rank::Search
        };
        query.rank = rank.code().to_owned();
        if rank == Rank::Paper && !query.pid.is_empty() && !is_canonical_arxiv_id(&query.pid) {
            return Err(AppError::validation(
                "Enter a versionless arXiv identifier.",
            ));
        }
        let page = query
            .page_number
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|page| *page > 0)
            .unwrap_or(1);
        let updated_since = if query.time_filter.is_empty() {
            None
        } else {
            let days = query
                .time_filter
                .trim()
                .parse::<i64>()
                .map_err(|_| AppError::validation("Enter a whole number of days."))?;
            query.time_filter = days.to_string();
            Some(
                now.saturating_sub(days.saturating_mul(86_400))
                    .saturating_add(1),
            )
        };
        query.skip_have = if query.skip_have == "yes" {
            "yes".to_owned()
        } else {
            String::new()
        };
        let svm_c = query
            .svm_c
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or(DEFAULT_C);
        query.svm_c = svm_c.to_string();
        let supplied_seed = query.seed.parse::<i64>().ok().filter(|seed| *seed >= 0);
        let redirect_to_seed = rank == Rank::Random && supplied_seed.is_none();
        let seed = if redirect_to_seed {
            let mut bytes = [0; 8];
            getrandom::fill(&mut bytes)
                .map_err(|err| AppError::internal(format!("generate random order seed: {err}")))?;
            i64::from_le_bytes(bytes) & i64::MAX
        } else {
            supplied_seed.unwrap_or_default()
        };
        query.seed = if rank == Rank::Random || supplied_seed.is_some() {
            seed.to_string()
        } else {
            String::new()
        };
        Ok(Self {
            rank,
            query,
            page,
            seed,
            redirect_to_seed,
            updated_since,
            svm_c,
        })
    }

    fn options(&self, user_id: Option<i64>) -> papers::PaperPageOptions {
        papers::PaperPageOptions {
            updated_since: self.updated_since,
            user_id,
            skip_have: self.query.skip_have == "yes",
            page_number: self.page,
            ..papers::PaperPageOptions::default()
        }
    }
}

#[derive(Template)]
#[template(path = "catalog.html")]
struct CatalogPage {
    query: HomeQuery,
    cards: Vec<PaperCard>,
    tag_counts: Vec<accounts::TagCount>,
    recommendation: Option<&'static str>,
    missing_tags: Vec<String>,
    positive_weights: Vec<TermWeight>,
    negative_weights: Vec<TermWeight>,
    viewer: Viewer,
    previous: Option<String>,
    next: Option<String>,
    page_number: u32,
    return_to: String,
    max_query_chars: usize,
    max_tag_chars: usize,
}

#[derive(Template)]
#[template(path = "paper.html")]
struct DetailPage {
    paper: PaperCard,
    viewer: Viewer,
    return_to: String,
    max_tag_chars: usize,
    reading: super::ai::ReadingPanel,
    thumbnail_request: bool,
    thumbnail_state: &'static str,
    keywords: std::result::Result<Vec<KeywordWeight>, &'static str>,
}

#[derive(Template)]
#[template(path = "stats.html")]
struct StatsPage {
    total: u64,
    oldest: Option<DateText>,
    newest: Option<DateText>,
    recent: Vec<(u32, u64)>,
    signed_in: bool,
}

#[derive(Template)]
#[template(path = "about.html")]
struct AboutPage {
    signed_in: bool,
}

struct Viewer {
    signed_in: bool,
    csrf: String,
}

impl Viewer {
    fn from_session(state: &AppState, session: &SessionContext) -> Self {
        let signed_in = session.user_id.is_some();
        let csrf = session
            .session_id
            .as_ref()
            .filter(|_| signed_in)
            .map(|id| state.sessions.keys().csrf_token(id))
            .unwrap_or_default();
        Self { signed_in, csrf }
    }
}

struct PaperCard {
    paper_id: i64,
    arxiv_id: String,
    version: i64,
    title: String,
    abstract_text: String,
    authors: String,
    categories: Vec<PaperCategory>,
    tags: Vec<String>,
    submitted: Option<DateText>,
    updated: Option<DateText>,
    arxiv_page: Option<String>,
    pdf: Option<String>,
    detail: String,
    summary: String,
    similar: String,
    score: Option<f64>,
    thumbnail: Option<String>,
}

impl PaperCard {
    fn new(details: papers::PaperDetails) -> Result<Self> {
        let papers::PaperDetails {
            paper,
            associations,
        } = details;
        let url_id = (is_canonical_arxiv_id(&paper.arxiv_id) && paper.version > 0)
            .then(|| format!("{}v{}", paper.arxiv_id, paper.version));
        let detail = query_url("/inspect", &[("pid", paper.arxiv_id.as_str())])?;
        let similar = query_url("/", &[("rank", "pid"), ("pid", paper.arxiv_id.as_str())])?;
        Ok(Self {
            paper_id: paper.paper_id,
            arxiv_id: paper.arxiv_id,
            version: paper.version,
            title: paper.title,
            abstract_text: paper.abstract_text,
            authors: associations.authors.join(", "),
            categories: associations.categories,
            tags: associations.tags,
            submitted: DateText::from_unix(paper.submitted_at),
            updated: DateText::from_unix(paper.updated_at),
            arxiv_page: url_id
                .as_ref()
                .map(|id| format!("https://arxiv.org/abs/{id}")),
            pdf: url_id
                .as_ref()
                .map(|id| format!("https://arxiv.org/pdf/{id}")),
            summary: format!("{detail}#ai-summary"),
            detail,
            similar,
            score: None,
            thumbnail: None,
        })
    }
}

pub(super) async fn index(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: std::result::Result<Query<HomeQuery>, QueryRejection>,
) -> WebResult<Response> {
    let Query(query) = query.map_err(|err| WebError::Form(err.status()))?;
    let options = CatalogOptions::from_query(query, unix_now())?;
    if options.redirect_to_seed {
        let url = options.query.page_url(options.page)?;
        return Ok(Redirect::temporary(&url).into_response());
    }
    let recommendation = matches!(options.rank, Rank::Tags | Rank::Paper);
    let page = if recommendation {
        let gate = state.gate.clone();
        let viewer = state.clone();
        let session = gate.run(move || viewer.resolve_session(&headers)).await?;
        let gate = state.recommendations.gate.clone();
        gate.run(move || list_page(&state, &session, options))
            .await?
    } else {
        let gate = state.gate.clone();
        gate.run(move || {
            let session = state.resolve_session(&headers)?;
            list_page(&state, &session, options)
        })
        .await?
    };
    Ok(render(&page))
}

fn list_page(
    state: &AppState,
    session: &SessionContext,
    viewport: CatalogOptions,
) -> Result<CatalogPage> {
    let options = viewport.options(session.user_id);
    let (mut cards, has_next, tag_counts, recommendation): (Vec<PaperCard>, _, _, _) =
        match viewport.rank {
            Rank::Search => {
                let page = search::search(&state.db, &viewport.query.q, options)?;
                let cards = page
                    .hits
                    .into_iter()
                    .map(|hit| {
                        PaperCard::new(papers::PaperDetails {
                            paper: hit.paper,
                            associations: papers::PaperAssociations {
                                authors: hit.authors,
                                categories: hit.categories,
                                tags: hit.tags,
                            },
                        })
                    })
                    .collect::<Result<_>>()?;
                (
                    cards,
                    page.has_next,
                    catalog_tags(state, session)?,
                    Recommendation::default(),
                )
            }
            Rank::Time | Rank::Random => {
                let order = if viewport.rank == Rank::Time {
                    papers::SortOrder::Time
                } else {
                    papers::SortOrder::Random {
                        seed: viewport.seed,
                    }
                };
                let page = papers::list(&state.db, order, options)?;
                let cards = page
                    .papers
                    .into_iter()
                    .map(PaperCard::new)
                    .collect::<Result<_>>()?;
                (
                    cards,
                    page.has_next,
                    catalog_tags(state, session)?,
                    Recommendation::default(),
                )
            }
            Rank::Tags | Rank::Paper => {
                let source = if viewport.rank == Rank::Tags {
                    RecommendationSource::Tags(&viewport.query.tags)
                } else {
                    RecommendationSource::Paper(&viewport.query.pid)
                };
                let mut page =
                    state
                        .recommendations
                        .page(&state.db, source, viewport.svm_c, options)?;
                let cards = std::mem::take(&mut page.papers)
                    .into_iter()
                    .map(|(details, score)| {
                        let mut card = PaperCard::new(details)?;
                        card.score = Some(score);
                        Ok(card)
                    })
                    .collect::<Result<_>>()?;
                (cards, page.has_next, std::mem::take(&mut page.tags), page)
            }
        };
    if state.config.thumbs_enabled && !cards.is_empty() {
        let ids: Vec<_> = cards.iter().map(|card| card.paper_id).collect();
        if let Ok(ready) = state
            .db
            .read_snapshot(|connection| crate::thumbs::ready_for_page(connection, &ids))
        {
            for card in &mut cards {
                if ready.contains(&(card.paper_id, card.version)) {
                    card.thumbnail =
                        Some(super::thumbnails::image_url(card.paper_id, card.version));
                }
            }
        }
    }
    let return_to = viewport.query.page_url(viewport.page)?;
    let next = viewport
        .page
        .checked_add(1)
        .filter(|_| has_next)
        .map(|page| viewport.query.page_url(page))
        .transpose()?;
    let previous = (viewport.page > 1)
        .then(|| viewport.query.page_url(viewport.page - 1))
        .transpose()?;
    Ok(CatalogPage {
        query: viewport.query,
        cards,
        tag_counts,
        recommendation: recommendation.status.map(recommendation_message),
        missing_tags: recommendation.missing_tags,
        positive_weights: recommendation.positive_weights,
        negative_weights: recommendation.negative_weights,
        viewer: Viewer::from_session(state, session),
        previous,
        next,
        page_number: viewport.page,
        return_to,
        max_query_chars: search::MAX_QUERY_CHARS,
        max_tag_chars: MAX_TAG_CHARS,
    })
}

fn catalog_tags(state: &AppState, session: &SessionContext) -> Result<Vec<accounts::TagCount>> {
    match session.user_id {
        Some(user_id) => state
            .db
            .read(|connection| accounts::tags_for_user(connection, user_id)),
        None => Ok(Vec::new()),
    }
}

#[derive(Deserialize)]
pub(super) struct InspectQuery {
    pid: String,
}

pub(super) async fn inspect(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: std::result::Result<Query<InspectQuery>, QueryRejection>,
) -> WebResult<Response> {
    let Query(query) = query.map_err(|err| WebError::Form(err.status()))?;
    if query.pid.len() > 128 || !is_canonical_arxiv_id(&query.pid) {
        return Err(AppError::validation("Enter a versionless arXiv identifier.").into());
    }
    let gate = state.gate.clone();
    let (page, cookie) = gate
        .run(move || {
            let session = state.resolve_session(&headers)?;
            let (details, keywords, thumbnail_state) = state.db.read_snapshot(|connection| {
                let details = papers::detail(connection, &query.pid, session.user_id)?
                    .ok_or_else(|| AppError::not_found("That arXiv paper is unavailable."))?;
                let keywords = state
                    .recommendations
                    .keywords(connection, details.paper.paper_id)?;
                let thumbnail_state = if state.config.thumbs_enabled {
                    crate::thumbs::status(connection, details.paper.paper_id, details.paper.version)
                        .unwrap_or("missing")
                } else {
                    "missing"
                };
                Ok((details, keywords, thumbnail_state))
            })?;
            let mut paper = PaperCard::new(details)?;
            let thumbnail_state = if thumbnail_state == "ready"
                && crate::thumbs::read(&state.config, &state.db, paper.paper_id, paper.version)
                    .ok()
                    .flatten()
                    .is_none()
            {
                "failed"
            } else {
                thumbnail_state
            };
            if thumbnail_state == "ready" {
                paper.thumbnail = Some(super::thumbnails::image_url(paper.paper_id, paper.version));
            }
            let thumbnail_request =
                session.user_id.is_some() && crate::thumbs::availability(&state.config) == "ready";
            let (reading, cookie) = super::ai::panel(&state, &headers, &session)?;
            Ok((
                DetailPage {
                    return_to: paper.detail.clone(),
                    paper,
                    viewer: Viewer::from_session(&state, &session),
                    max_tag_chars: MAX_TAG_CHARS,
                    reading,
                    thumbnail_request,
                    thumbnail_state,
                    keywords: keywords.map_err(keyword_message),
                },
                cookie,
            ))
        })
        .await?;
    Ok(with_cookie(render(&page), cookie.as_deref()))
}

fn recommendation_message(status: Status) -> &'static str {
    match status {
        Status::SignIn => "Sign in to use your tags for recommendations.",
        Status::SelectTags => "Enter one or more tags, or use all to select every tag.",
        Status::SelectPaper => {
            "Enter an arXiv ID or choose Similar papers from a paper in the catalog."
        }
        Status::UnknownTags => "None of the selected tags is available.",
        Status::MissingPaper => "That arXiv paper is unavailable for recommendations.",
        Status::Pending => "Recommendations are being prepared for the current corpus.",
        Status::InvalidArtifact => {
            "The recommendation feature file could not be verified. Arxide will try to rebuild it."
        }
        Status::EmptyCorpus => "Add papers to the corpus to use recommendations.",
        Status::EmptyVocabulary => {
            "The current corpus has no terms that meet the recommendation frequency thresholds."
        }
        Status::EmptyRow => "This paper has no nonzero features in the current vocabulary.",
        Status::NoPositiveSamples => "The selected tags contain no papers for training.",
        Status::NoNegativeSamples => {
            "The selection covers the entire corpus. Choose a smaller selection for training."
        }
        Status::InvalidC => "SVM C is too small or too large for these training samples.",
        Status::DidNotConverge => {
            "SVM training did not converge. Try a lower SVM C or a different selection."
        }
    }
}

fn keyword_message(status: Status) -> &'static str {
    match status {
        Status::Pending => "TF-IDF weights are being prepared for the current corpus.",
        Status::InvalidArtifact => {
            "The TF-IDF feature file could not be verified. Arxide will try to rebuild it."
        }
        _ => recommendation_message(status),
    }
}

pub(super) async fn stats(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> WebResult<Response> {
    let gate = state.gate.clone();
    let page = gate
        .run(move || {
            let signed_in = state.resolve_session(&headers)?.user_id.is_some();
            let data = papers::stats(&state.db, unix_now())?;
            Ok(StatsPage {
                total: data.total,
                oldest: data.oldest.and_then(DateText::from_unix),
                newest: data.newest.and_then(DateText::from_unix),
                recent: data.recent,
                signed_in,
            })
        })
        .await?;
    Ok(render(&page))
}

pub(super) async fn about(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> WebResult<Response> {
    let gate = state.gate.clone();
    let signed_in = gate
        .run(move || Ok(state.resolve_session(&headers)?.user_id.is_some()))
        .await?;
    Ok(render(&AboutPage { signed_in }))
}

fn query_url(path: &str, query: &impl Serialize) -> Result<String> {
    let query = serde_urlencoded::to_string(query)
        .map_err(|err| AppError::internal(format!("encode page link: {err}")))?;
    Ok(format!("{path}?{query}"))
}
