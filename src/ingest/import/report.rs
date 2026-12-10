//! Reconciliation report of one import run.
//!
//! The report is the only stdout output of `arxide db import`. It is stable
//! enough to diff: field order is fixed, counts are deterministic and nothing
//! environment specific (paths, timestamps, surrogate keys of rows that do not
//! exist yet) appears in it.

use std::collections::BTreeMap;

use serde::Serialize;

/// Version of the report format.
pub const REPORT_FORMAT_VERSION: u32 = 1;

/// Whether a run only predicted the outcome or applied it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportMode {
    /// Read-only prediction; nothing was written.
    DryRun,
    /// Applied import.
    Import,
}

/// Full reconciliation report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportReport {
    /// Report format version.
    pub format_version: u32,
    /// Whether the run was a prediction or an applied import.
    pub mode: ImportMode,
    /// Record counts of the validated package.
    pub package: PackageSummary,
    /// Paper reconciliation.
    pub papers: PaperReport,
    /// Legacy account reconciliation.
    pub users: UserReport,
    /// Tag reconciliation.
    pub tags: TagReport,
    /// Favorite reconciliation.
    pub favorites: FavoriteReport,
    /// Mail address reconciliation.
    pub emails: EmailReport,
    /// Problems the exporter already recorded in the source data.
    pub source_issues: SourceIssueReport,
    /// Corpus generation before and after the run.
    pub corpus_generation: GenerationReport,
    /// Set when a runtime failure stopped the run.
    pub failure: Option<FailureReport>,
}

/// Validated package record counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackageSummary {
    /// `format_version` of the package manifest.
    pub format_version: i64,
    /// Records in `papers.jsonl`.
    pub papers: usize,
    /// Records in `users.jsonl`.
    pub users: usize,
    /// Records in `export_issues.jsonl`.
    pub export_issues: usize,
}

/// Paper counters and batch boundaries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PaperReport {
    /// Records in `papers.jsonl`, the legacy paper count.
    pub legacy_records: usize,
    /// Papers that were not in the target database.
    pub inserted: usize,
    /// Papers that replaced an older `(version, updated_at)`.
    pub updated: usize,
    /// Papers the target database already holds with the same version and time.
    pub skipped_same: usize,
    /// Papers the target database already holds with a newer version or time.
    pub skipped_newer: usize,
    /// Records whose legacy key differs from the canonical arXiv ID.
    pub id_differences: usize,
    /// Matched papers whose version differs from the target row.
    pub version_differences: usize,
    /// Matched papers whose update time differs from the target row.
    pub time_differences: usize,
    /// Matched papers whose author order or names differ from the target row.
    pub author_differences: usize,
    /// Matched papers whose categories differ from the target row.
    pub category_differences: usize,
    /// Batches whose corpus transaction committed.
    pub committed_batches: usize,
    /// One entry per batch, in line order.
    pub batches: Vec<BatchReport>,
}

/// One paper batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BatchReport {
    /// One based batch number.
    pub index: usize,
    /// First `papers.jsonl` line of the batch, one based.
    pub line_start: usize,
    /// Last `papers.jsonl` line of the batch, one based.
    pub line_end: usize,
    /// Records written by the batch.
    pub written: usize,
    /// Whether the batch's corpus transaction committed.
    pub committed: bool,
}

/// Legacy account counters, claims and skipped accounts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UserReport {
    /// Records in `users.jsonl`.
    pub legacy_records: usize,
    /// Records with an identity mapping.
    pub mapped: usize,
    /// Records without an identity mapping.
    pub unmapped: usize,
    /// Claims that created a new user row.
    pub claimed_new_users: usize,
    /// Claims that reused an existing `(issuer, subject)`.
    pub claimed_existing_users: usize,
    /// Claims whose binding already existed.
    pub already_claimed: usize,
    /// User transactions that committed.
    pub transactions_committed: usize,
    /// One entry per mapped account, in `users.jsonl` order.
    pub claims: Vec<ClaimReport>,
    /// One entry per unmapped account, in `users.jsonl` order.
    pub skipped_unmapped: Vec<SkippedUserReport>,
}

/// What a claim did with the target user row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimAction {
    /// A new user row was created for the mapped identity.
    Created,
    /// An existing user row with the mapped identity was reused.
    Merged,
    /// The claim already existed.
    Reused,
}

/// One mapped legacy account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaimReport {
    /// Legacy account name.
    pub legacy_username: String,
    /// Mapped identity issuer.
    pub issuer: String,
    /// Mapped identity subject.
    pub subject: String,
    /// Target user row, `null` when no row exists yet.
    pub user_id: Option<i64>,
    /// What the claim did with the target user row.
    pub action: ClaimAction,
    /// Whether the legacy mail address was written to the user row.
    pub email_applied: bool,
    /// Whether `last_active_at` was advanced.
    pub last_active_applied: bool,
    /// Tags created for this account.
    pub tags_created: usize,
    /// Favorites created for this account.
    pub favorites_created: usize,
}

/// Fixed status of a skipped legacy account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkippedStatus {
    /// No identity mapping was provided for the account.
    SkippedUnmapped,
}

/// One legacy account that stayed in the export package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedUserReport {
    /// Legacy account name.
    pub legacy_username: String,
    /// Always `skipped_unmapped`.
    pub status: SkippedStatus,
    /// Tags that were not migrated.
    pub tags: usize,
    /// Favorites that were not migrated.
    pub favorites: usize,
    /// Whether the account has a mail address in the package.
    pub has_email: bool,
    /// Whether the account has a last activity time in the package.
    pub has_last_active: bool,
}

/// Tag counters of the mapped accounts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct TagReport {
    /// Tags created by this run.
    pub created: usize,
    /// Tags that already existed.
    pub existing: usize,
}

/// Favorite counters of the mapped accounts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct FavoriteReport {
    /// Favorites created by this run.
    pub created: usize,
    /// Favorites that already existed.
    pub existing: usize,
    /// Favorites whose paper exists neither in the target database nor in this
    /// import.
    pub orphan: usize,
    /// One entry per orphan favorite, in processing order.
    pub orphan_entries: Vec<OrphanFavorite>,
}

/// One favorite that could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrphanFavorite {
    /// Legacy account name.
    pub legacy_username: String,
    /// Tag the favorite belongs to.
    pub tag: String,
    /// Paper identifier as written in the package.
    pub paper: String,
}

/// Mail address counters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct EmailReport {
    /// `users.jsonl` records with a mail address.
    pub legacy_with_email: usize,
    /// Mail addresses written to a user row.
    pub applied: usize,
    /// Mail addresses kept because the user row already had one.
    pub preserved: usize,
}

/// Problems the exporter recorded in the source data.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SourceIssueReport {
    /// Records in `export_issues.jsonl`.
    pub total: usize,
    /// Records per issue kind; only kinds that occur are listed.
    pub by_kind: BTreeMap<String, usize>,
}

/// Corpus generation around the run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct GenerationReport {
    /// Generation before the run.
    pub before: i64,
    /// Generation after the run; equal to `before` for a dry run.
    pub after: i64,
    /// Corpus transactions that committed.
    pub batches_committed: usize,
}

/// Runtime failure that stopped the run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FailureReport {
    /// Package file the failure happened in.
    pub file: String,
    /// One based batch number inside that file.
    pub batch: usize,
    /// First line of the failed batch, one based.
    pub line_start: usize,
    /// Last line of the failed batch, one based.
    pub line_end: usize,
    /// Batches of that file that committed before the failure.
    pub committed_batches: usize,
    /// Error code of the failure.
    pub error_code: String,
}
