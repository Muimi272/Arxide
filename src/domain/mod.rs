//! Domain types for papers, users, tags, recommendations and summaries.
//!
//! Phase 1 only declares the shapes that later phases fill with behaviour. The
//! types mirror the relational schema in `migrations/0001_initial.sql`; all
//! timestamps are UTC unix seconds.
//!
//! The paper abstract column is called `abstract` in SQLite. Because `abstract`
//! is a reserved Rust keyword the field is named `abstract_text` here.

pub mod identity;
pub mod paper;
pub mod user;

use serde::{Deserialize, Serialize};

/// A paper row from `papers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paper {
    /// Surrogate primary key, also the `paper_fts` rowid.
    pub paper_id: i64,
    /// Canonical arXiv identifier without the version suffix.
    pub arxiv_id: String,
    /// arXiv version number.
    pub version: i64,
    /// Paper title.
    pub title: String,
    /// Original arXiv abstract.
    pub abstract_text: String,
    /// First submission time, UTC unix seconds.
    pub submitted_at: i64,
    /// Last metadata update time, UTC unix seconds.
    pub updated_at: i64,
    /// arXiv abstract page URL.
    pub abs_url: String,
    /// arXiv PDF URL for this version.
    pub pdf_url: String,
}

/// Input for one atomic corpus upsert.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaperInput {
    /// Canonical arXiv identifier without the version suffix.
    pub arxiv_id: String,
    /// arXiv version number.
    pub version: i64,
    /// Paper title.
    pub title: String,
    /// Original arXiv abstract.
    pub abstract_text: String,
    /// First submission time, UTC unix seconds.
    pub submitted_at: i64,
    /// Last metadata update time, UTC unix seconds.
    pub updated_at: i64,
    /// arXiv abstract page URL.
    pub abs_url: String,
    /// arXiv PDF URL for this version.
    pub pdf_url: String,
    /// Author display names in their original order.
    pub authors: Vec<String>,
    /// arXiv categories with the primary flag.
    pub categories: Vec<CategoryInput>,
}

/// One category reference of a [`PaperInput`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryInput {
    /// arXiv category code, for example `cs.CV`.
    pub code: String,
    /// Optional human readable name; the code is used when absent.
    pub name: Option<String>,
    /// Whether this is the primary category of the paper.
    pub is_primary: bool,
}

/// An author row from `authors`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Author {
    /// Surrogate primary key.
    pub author_id: i64,
    /// Name as displayed on the paper.
    pub display_name: String,
    /// Normalised name used for lookup and search.
    pub search_name: String,
}

/// An ordered author of a paper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaperAuthor {
    /// Paper the author belongs to.
    pub paper_id: i64,
    /// Zero based position in the original author order.
    pub position: i64,
    /// Author row.
    pub author_id: i64,
    /// Author display name.
    pub display_name: String,
}

/// A category row from `categories`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    /// Surrogate primary key.
    pub category_id: i64,
    /// arXiv category code.
    pub code: String,
    /// Human readable category name.
    pub name: String,
}

/// A category assigned to a paper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaperCategory {
    /// Paper the category belongs to.
    pub paper_id: i64,
    /// Category row.
    pub category_id: i64,
    /// arXiv category code.
    pub code: String,
    /// Whether this is the primary category.
    pub is_primary: bool,
}

/// A user row from `users`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    /// Stable surrogate primary key.
    pub user_id: i64,
    /// External identity issuer.
    pub issuer: String,
    /// External identity subject.
    pub subject: String,
    /// Display name.
    pub username: String,
    /// Optional mail address for digests.
    pub email: Option<String>,
    /// Creation time, UTC unix seconds.
    pub created_at: i64,
    /// Last activity time, UTC unix seconds.
    pub last_active_at: Option<i64>,
}

/// A revocable session row from `sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    /// Opaque revocable session identifier.
    pub session_id: String,
    /// Owner, absent for anonymous sessions.
    pub user_id: Option<i64>,
    /// Whether the session belongs to an anonymous visitor.
    pub is_anonymous: bool,
    /// Creation time, UTC unix seconds.
    pub created_at: i64,
    /// Expiry time, UTC unix seconds.
    pub expires_at: i64,
    /// Revocation time, UTC unix seconds.
    pub revoked_at: Option<i64>,
    /// Last time the session was seen, UTC unix seconds.
    pub last_seen_at: Option<i64>,
}

/// A private user tag row from `tags`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    /// Surrogate primary key.
    pub tag_id: i64,
    /// Owner of the tag.
    pub user_id: i64,
    /// Tag name, unique per user.
    pub name: String,
    /// Creation time, UTC unix seconds.
    pub created_at: i64,
}

/// A paper saved under a tag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaggedPaper {
    /// Tag the paper is saved under.
    pub tag_id: i64,
    /// Saved paper.
    pub paper_id: i64,
    /// Time the paper was added, UTC unix seconds.
    pub added_at: i64,
}

/// One scored recommendation candidate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recommendation {
    /// Recommended paper.
    pub paper_id: i64,
    /// Decision score; higher is more relevant.
    pub score: f64,
}

/// What a recommendation request is trained from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecommendationScope {
    /// Union of the papers saved under the given tags.
    Tags {
        /// Tag names of the requesting user.
        tags: Vec<String>,
    },
    /// A single paper used as the only positive sample.
    Paper {
        /// Positive sample paper.
        paper_id: i64,
    },
}

/// Text a summary was generated from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryInputSource {
    /// Complete available PDF body text.
    FullText,
    /// Budgeted excerpt of the PDF body text.
    FullTextExcerpt,
    /// Title and original abstract only.
    Abstract,
}

/// Validated structure of a paper summary (JSON Schema v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaperSummary {
    /// One or two sentence summary.
    pub tl_dr: String,
    /// Research question of the paper.
    pub research_question: String,
    /// Proposed method.
    pub method: String,
    /// Main reported results.
    pub key_findings: String,
    /// Limitations stated by the paper.
    pub limitations: String,
    /// Short keywords taken from the paper text.
    pub keywords: Vec<String>,
    /// Topic ids from the versioned topic table.
    pub labels: Vec<String>,
}

/// Provenance and status of one stored summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryRecord {
    /// Surrogate primary key of `paper_ai_results`.
    pub result_id: i64,
    /// Paper the summary belongs to.
    pub paper_id: i64,
    /// Prompt version used for the call.
    pub prompt_version: i64,
    /// JSON Schema version used for validation.
    pub schema_version: i64,
    /// Text the summary was generated from.
    pub input_source: SummaryInputSource,
    /// SHA-256 of the prepared model input.
    pub input_sha256: String,
    /// Server defined provider adapter id.
    pub provider_adapter_id: String,
    /// Model name reported by the provider.
    pub model: String,
    /// Topic table version used for labels.
    pub topic_table_version: i64,
    /// Generation time, UTC unix seconds.
    pub generated_at: i64,
    /// Fixed status string of the stored result.
    pub status: String,
    /// Validated summary content.
    pub summary: PaperSummary,
}
