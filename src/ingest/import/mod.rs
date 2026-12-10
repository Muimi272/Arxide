//! Legacy export import: package precheck, paper batches, account claims and
//! the reconciliation report.
//!
//! `arxide db import` reads an export package (see [`package`]) and an optional
//! identity map (see [`identity_map`]), validates both completely and then
//! either predicts the outcome (`--dry-run`, read-only) or applies it.
//!
//! Batching and error semantics:
//!
//! - The whole package and the identity map are prechecked before anything is
//!   written. A format, checksum, record count or mapping problem is a
//!   validation error: exit code 2, zero committed batches.
//! - `papers.jsonl` is processed in line order, [`PAPER_BATCH_SIZE`] records per
//!   corpus transaction. A record the target database already holds with the
//!   same or a newer `(version, updated_at)` is skipped but still occupies its
//!   batch position. A batch without changes opens no write transaction.
//! - Accounts are processed after every paper batch, one transaction per mapped
//!   account, writing the claim and all personal data together.
//! - Source data problems, unmapped accounts and orphan favorites are counted
//!   in the report and never stop the run.
//! - A SQLite or file I/O failure during the run rolls back the current batch,
//!   keeps the committed batches and reports the failing file, batch number and
//!   line range. The CLI turns it into exit code 1.

mod identity_map;
mod package;
mod report;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

use crate::db::{Db, unix_now};
use crate::error::{AppError, Result};

pub use identity_map::{IdentityMap, IdentityMapping};
pub use package::{
    CategoryRecord, ExportIssue, ExportPackage, ISSUES_FILE, PAPERS_FILE, PaperRecord, USERS_FILE,
    UserRecord, UserTag,
};
pub use report::{
    BatchReport, ClaimAction, ClaimReport, EmailReport, FailureReport, FavoriteReport,
    GenerationReport, ImportMode, ImportReport, OrphanFavorite, PackageSummary, PaperReport,
    REPORT_FORMAT_VERSION, SkippedStatus, SkippedUserReport, SourceIssueReport, TagReport,
    UserReport,
};

/// Number of `papers.jsonl` records per corpus transaction.
pub const PAPER_BATCH_SIZE: usize = 500;

/// Result of one import run.
#[derive(Debug)]
pub struct ImportOutcome {
    /// Reconciliation report, complete even when the run failed.
    pub report: ImportReport,
    /// Runtime failure that stopped the run, if any.
    pub runtime_error: Option<AppError>,
}

impl ImportOutcome {
    /// Whether a runtime failure stopped the run.
    pub fn failed(&self) -> bool {
        self.runtime_error.is_some()
    }
}

/// Precheck the package and the identity map against `db` and then predict or
/// apply the import.
pub fn run(
    db: &Db,
    package: &ExportPackage,
    map: &IdentityMap,
    mode: ImportMode,
) -> Result<ImportOutcome> {
    precheck_database(db, package, map)?;

    let generation_before = db.corpus_generation()?;
    let mut report = ImportReport {
        format_version: REPORT_FORMAT_VERSION,
        mode,
        package: PackageSummary {
            format_version: package.format_version,
            papers: package.papers.len(),
            users: package.users.len(),
            export_issues: package.issues.len(),
        },
        papers: PaperReport {
            legacy_records: package.papers.len(),
            ..PaperReport::default()
        },
        users: UserReport {
            legacy_records: package.users.len(),
            ..UserReport::default()
        },
        tags: TagReport::default(),
        favorites: FavoriteReport::default(),
        emails: EmailReport::default(),
        source_issues: source_issue_report(package),
        corpus_generation: GenerationReport {
            before: generation_before,
            after: generation_before,
            batches_committed: 0,
        },
        failure: None,
    };

    let mut runtime_error = None;
    import_papers(db, package, mode, &mut report, &mut runtime_error);
    if runtime_error.is_none() {
        let package_ids: HashSet<&str> = package
            .papers
            .iter()
            .map(|record| record.arxiv_id.as_str())
            .collect();
        import_users(
            db,
            package,
            map,
            mode,
            &package_ids,
            &mut report,
            &mut runtime_error,
        );
    }

    report.corpus_generation.after = db.corpus_generation()?;
    report.corpus_generation.batches_committed = report.papers.committed_batches;

    Ok(ImportOutcome {
        report,
        runtime_error,
    })
}

fn source_issue_report(package: &ExportPackage) -> SourceIssueReport {
    let mut by_kind: BTreeMap<String, usize> = BTreeMap::new();
    for issue in &package.issues {
        *by_kind.entry(issue.kind.clone()).or_insert(0) += 1;
    }
    SourceIssueReport {
        total: package.issues.len(),
        by_kind,
    }
}

/// Reject a mapping that does not fit the package or the bindings already
/// stored in the target database. Runs before the first write.
fn precheck_database(db: &Db, package: &ExportPackage, map: &IdentityMap) -> Result<()> {
    let accounts: HashSet<&str> = package
        .users
        .iter()
        .map(|record| record.legacy_username.as_str())
        .collect();
    for mapping in map.mappings() {
        if !accounts.contains(mapping.legacy_username.as_str()) {
            return Err(AppError::validation(format!(
                "identity map entry `{}` does not match any account in `{USERS_FILE}`",
                mapping.legacy_username
            )));
        }
    }

    db.read(|connection| {
        for mapping in map.mappings() {
            let claim: Option<i64> = connection
                .query_row(
                    "SELECT user_id FROM legacy_account_claims WHERE legacy_username = ?1",
                    [&mapping.legacy_username],
                    |row| row.get(0),
                )
                .optional()?;

            if let Some(bound_user_id) = claim {
                let (issuer, subject): (String, String) = connection.query_row(
                    "SELECT issuer, subject FROM users WHERE user_id = ?1",
                    [bound_user_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                if issuer != mapping.issuer || subject != mapping.subject {
                    return Err(AppError::validation(format!(
                        "legacy account `{}` is already claimed by a different identity",
                        mapping.legacy_username
                    )));
                }
                continue;
            }

            let existing: Option<i64> = connection
                .query_row(
                    "SELECT user_id FROM users WHERE issuer = ?1 AND subject = ?2",
                    params![mapping.issuer, mapping.subject],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(user_id) = existing {
                let other: Option<String> = connection
                    .query_row(
                        "SELECT legacy_username FROM legacy_account_claims WHERE user_id = ?1",
                        [user_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                if let Some(other) = other {
                    return Err(AppError::validation(format!(
                        "identity ({}, {}) is already claimed by legacy account `{other}`",
                        mapping.issuer, mapping.subject
                    )));
                }
            }
        }
        Ok(())
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaperAction {
    Insert,
    Update,
    SkipSame,
    SkipNewer,
}

impl PaperAction {
    fn needs_write(self) -> bool {
        matches!(self, Self::Insert | Self::Update)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PaperClassification {
    action: PaperAction,
    version_differs: bool,
    time_differs: bool,
    authors_differ: bool,
    categories_differ: bool,
}

struct ExistingPaper {
    version: i64,
    updated_at: i64,
    authors: Vec<String>,
    categories: BTreeSet<(String, bool)>,
}

fn import_papers(
    db: &Db,
    package: &ExportPackage,
    mode: ImportMode,
    report: &mut ImportReport,
    runtime_error: &mut Option<AppError>,
) {
    for (index, chunk) in package.papers.chunks(PAPER_BATCH_SIZE).enumerate() {
        let batch = index + 1;
        let line_start = index * PAPER_BATCH_SIZE + 1;
        let line_end = line_start + chunk.len() - 1;

        let predicted = match db.read(|connection| classify_batch(connection, chunk)) {
            Ok(classifications) => classifications,
            Err(err) => {
                report.papers.batches.push(BatchReport {
                    index: batch,
                    line_start,
                    line_end,
                    written: 0,
                    committed: false,
                });
                let committed_batches = report.papers.committed_batches;
                fail(
                    report,
                    runtime_error,
                    PAPERS_FILE,
                    batch,
                    line_start,
                    line_end,
                    committed_batches,
                    err,
                );
                return;
            }
        };

        let (classifications, written, committed) = match mode {
            ImportMode::DryRun => {
                let written = predicted
                    .iter()
                    .filter(|classification| classification.action.needs_write())
                    .count();
                (predicted, written, false)
            }
            ImportMode::Import => {
                if !predicted
                    .iter()
                    .any(|classification| classification.action.needs_write())
                {
                    (predicted, 0, false)
                } else {
                    match db.write_if_changed(|tx| {
                        let classifications = classify_batch(tx.connection(), chunk)?;
                        let mut written = 0usize;
                        let mut features_changed = false;
                        for (record, classification) in chunk.iter().zip(&classifications) {
                            if classification.action.needs_write() {
                                features_changed |=
                                    tx.upsert_paper_with_feature_change(&record.to_paper_input())?;
                                written += 1;
                            }
                        }
                        Ok(((classifications, written), features_changed))
                    }) {
                        Ok((classifications, written)) => (classifications, written, true),
                        Err(err) => {
                            report.papers.batches.push(BatchReport {
                                index: batch,
                                line_start,
                                line_end,
                                written: 0,
                                committed: false,
                            });
                            let committed_batches = report.papers.committed_batches;
                            fail(
                                report,
                                runtime_error,
                                PAPERS_FILE,
                                batch,
                                line_start,
                                line_end,
                                committed_batches,
                                err,
                            );
                            return;
                        }
                    }
                }
            }
        };

        for (record, classification) in chunk.iter().zip(&classifications) {
            match classification.action {
                PaperAction::Insert => report.papers.inserted += 1,
                PaperAction::Update => report.papers.updated += 1,
                PaperAction::SkipSame => report.papers.skipped_same += 1,
                PaperAction::SkipNewer => report.papers.skipped_newer += 1,
            }
            if record.legacy_key != record.arxiv_id {
                report.papers.id_differences += 1;
            }
            if classification.version_differs {
                report.papers.version_differences += 1;
            }
            if classification.time_differs {
                report.papers.time_differences += 1;
            }
            if classification.authors_differ {
                report.papers.author_differences += 1;
            }
            if classification.categories_differ {
                report.papers.category_differences += 1;
            }
        }

        report.papers.batches.push(BatchReport {
            index: batch,
            line_start,
            line_end,
            written,
            committed,
        });
        if committed {
            report.papers.committed_batches += 1;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn fail(
    report: &mut ImportReport,
    runtime_error: &mut Option<AppError>,
    file: &str,
    batch: usize,
    line_start: usize,
    line_end: usize,
    committed_batches: usize,
    err: AppError,
) {
    report.failure = Some(FailureReport {
        file: file.to_string(),
        batch,
        line_start,
        line_end,
        committed_batches,
        error_code: err.code().to_string(),
    });
    *runtime_error = Some(err);
}

fn classify_batch(
    connection: &Connection,
    records: &[PaperRecord],
) -> Result<Vec<PaperClassification>> {
    let ids: Vec<&str> = records
        .iter()
        .map(|record| record.arxiv_id.as_str())
        .collect();
    let existing = load_existing_papers(connection, &ids)?;

    let mut classifications = Vec::with_capacity(records.len());
    for record in records {
        let Some(paper) = existing.get(record.arxiv_id.as_str()) else {
            classifications.push(PaperClassification {
                action: PaperAction::Insert,
                version_differs: false,
                time_differs: false,
                authors_differ: false,
                categories_differ: false,
            });
            continue;
        };

        let version_differs = paper.version != record.version;
        let time_differs = paper.updated_at != record.updated_at;
        let action = if !version_differs && !time_differs {
            PaperAction::SkipSame
        } else if (paper.version, paper.updated_at) > (record.version, record.updated_at) {
            PaperAction::SkipNewer
        } else {
            PaperAction::Update
        };
        classifications.push(PaperClassification {
            action,
            version_differs,
            time_differs,
            authors_differ: paper.authors != record.authors,
            categories_differ: paper.categories != record.category_set(),
        });
    }
    Ok(classifications)
}

fn load_existing_papers(
    connection: &Connection,
    arxiv_ids: &[&str],
) -> Result<HashMap<String, ExistingPaper>> {
    let mut papers: HashMap<String, ExistingPaper> = HashMap::new();
    if arxiv_ids.is_empty() {
        return Ok(papers);
    }

    let mut by_paper_id: HashMap<i64, String> = HashMap::new();
    {
        let sql = format!(
            "SELECT paper_id, arxiv_id, version, updated_at FROM papers
             WHERE arxiv_id IN {}",
            placeholders(arxiv_ids.len())
        );
        let mut statement = connection.prepare(&sql)?;
        let mut rows = statement.query(params_from_iter(arxiv_ids.iter().copied()))?;
        while let Some(row) = rows.next()? {
            let paper_id: i64 = row.get(0)?;
            let arxiv_id: String = row.get(1)?;
            papers.insert(
                arxiv_id.clone(),
                ExistingPaper {
                    version: row.get(2)?,
                    updated_at: row.get(3)?,
                    authors: Vec::new(),
                    categories: BTreeSet::new(),
                },
            );
            by_paper_id.insert(paper_id, arxiv_id);
        }
    }
    if by_paper_id.is_empty() {
        return Ok(papers);
    }

    let paper_ids: Vec<i64> = by_paper_id.keys().copied().collect();
    {
        let sql = format!(
            "SELECT pa.paper_id, a.display_name
             FROM paper_authors pa
             JOIN authors a ON a.author_id = pa.author_id
             WHERE pa.paper_id IN {}
             ORDER BY pa.paper_id, pa.position",
            placeholders(paper_ids.len())
        );
        let mut statement = connection.prepare(&sql)?;
        let mut rows = statement.query(params_from_iter(paper_ids.iter().copied()))?;
        while let Some(row) = rows.next()? {
            let paper_id: i64 = row.get(0)?;
            let display_name: String = row.get(1)?;
            if let Some(arxiv_id) = by_paper_id.get(&paper_id)
                && let Some(paper) = papers.get_mut(arxiv_id)
            {
                paper.authors.push(display_name);
            }
        }
    }
    {
        let sql = format!(
            "SELECT pc.paper_id, c.code, pc.is_primary
             FROM paper_categories pc
             JOIN categories c ON c.category_id = pc.category_id
             WHERE pc.paper_id IN {}",
            placeholders(paper_ids.len())
        );
        let mut statement = connection.prepare(&sql)?;
        let mut rows = statement.query(params_from_iter(paper_ids.iter().copied()))?;
        while let Some(row) = rows.next()? {
            let paper_id: i64 = row.get(0)?;
            let code: String = row.get(1)?;
            let is_primary = row.get::<_, i64>(2)? != 0;
            if let Some(arxiv_id) = by_paper_id.get(&paper_id)
                && let Some(paper) = papers.get_mut(arxiv_id)
            {
                paper.categories.insert((code, is_primary));
            }
        }
    }

    Ok(papers)
}

fn placeholders(count: usize) -> String {
    let mut sql = String::with_capacity(count + 2);
    sql.push('(');
    for index in 0..count {
        if index > 0 {
            sql.push(',');
        }
        sql.push('?');
    }
    sql.push(')');
    sql
}

/// What one mapped account would write, or wrote.
struct UserPlan {
    action: ClaimAction,
    user_id: Option<i64>,
    create_user: bool,
    create_claim: bool,
    email_update: Option<String>,
    last_active_update: Option<i64>,
    email_applied: bool,
    email_preserved: bool,
    last_active_applied: bool,
    tags_to_create: Vec<String>,
    /// Tag name and target `paper_id`. The id is `None` only while predicting
    /// a run: the paper is part of this import and does not exist yet.
    favorites_to_create: Vec<(String, Option<i64>)>,
    tags_existing: usize,
    favorites_existing: usize,
    orphan: Vec<(String, String)>,
}

impl UserPlan {
    fn needs_write(&self) -> bool {
        self.create_user
            || self.create_claim
            || self.email_update.is_some()
            || self.last_active_update.is_some()
            || !self.tags_to_create.is_empty()
            || !self.favorites_to_create.is_empty()
    }
}

struct UserOutcome {
    claim: ClaimReport,
    tags_existing: usize,
    favorites_existing: usize,
    orphan: Vec<(String, String)>,
    email_preserved: bool,
}

fn import_users(
    db: &Db,
    package: &ExportPackage,
    map: &IdentityMap,
    mode: ImportMode,
    package_ids: &HashSet<&str>,
    report: &mut ImportReport,
    runtime_error: &mut Option<AppError>,
) {
    let now = unix_now();
    for (position, record) in package.users.iter().enumerate() {
        let line = position + 1;
        report.emails.legacy_with_email += usize::from(record.email.is_some());

        let Some(mapping) = map.get(&record.legacy_username) else {
            report.users.unmapped += 1;
            report.users.skipped_unmapped.push(SkippedUserReport {
                legacy_username: record.legacy_username.clone(),
                status: SkippedStatus::SkippedUnmapped,
                tags: record.tags.len(),
                favorites: record.favorite_count(),
                has_email: record.email.is_some(),
                has_last_active: record.last_active_at.is_some(),
            });
            continue;
        };
        report.users.mapped += 1;

        let mut committed = false;
        let outcome = match mode {
            ImportMode::DryRun => db
                .read(|connection| plan_user(connection, record, mapping, package_ids))
                .map(|plan| outcome_from_plan(record, mapping, &plan, plan.user_id)),
            ImportMode::Import => {
                match db.read(|connection| plan_user(connection, record, mapping, package_ids)) {
                    Ok(plan) if !plan.needs_write() => {
                        Ok(outcome_from_plan(record, mapping, &plan, plan.user_id))
                    }
                    Ok(_) => {
                        committed = true;
                        db.write_tx(|connection| {
                            let plan = plan_user(connection, record, mapping, package_ids)?;
                            if plan.needs_write() {
                                apply_user_plan(connection, record, mapping, &plan, now)
                            } else {
                                Ok(outcome_from_plan(record, mapping, &plan, plan.user_id))
                            }
                        })
                    }
                    Err(err) => Err(err),
                }
            }
        };

        match outcome {
            Ok(outcome) => {
                if committed {
                    report.users.transactions_committed += 1;
                }
                accumulate_user(report, record, outcome);
            }
            Err(err) => {
                let committed_transactions = report.users.transactions_committed;
                fail(
                    report,
                    runtime_error,
                    USERS_FILE,
                    position + 1,
                    line,
                    line,
                    committed_transactions,
                    err,
                );
                return;
            }
        }
    }
}

fn accumulate_user(report: &mut ImportReport, record: &UserRecord, outcome: UserOutcome) {
    match outcome.claim.action {
        ClaimAction::Created => report.users.claimed_new_users += 1,
        ClaimAction::Merged => report.users.claimed_existing_users += 1,
        ClaimAction::Reused => report.users.already_claimed += 1,
    }
    report.tags.created += outcome.claim.tags_created;
    report.tags.existing += outcome.tags_existing;
    report.favorites.created += outcome.claim.favorites_created;
    report.favorites.existing += outcome.favorites_existing;
    report.favorites.orphan += outcome.orphan.len();
    for (tag, paper) in outcome.orphan {
        report.favorites.orphan_entries.push(OrphanFavorite {
            legacy_username: record.legacy_username.clone(),
            tag,
            paper,
        });
    }
    if outcome.claim.email_applied {
        report.emails.applied += 1;
    }
    if outcome.email_preserved {
        report.emails.preserved += 1;
    }
    report.users.claims.push(outcome.claim);
}

fn outcome_from_plan(
    record: &UserRecord,
    mapping: &IdentityMapping,
    plan: &UserPlan,
    user_id: Option<i64>,
) -> UserOutcome {
    UserOutcome {
        claim: ClaimReport {
            legacy_username: record.legacy_username.clone(),
            issuer: mapping.issuer.clone(),
            subject: mapping.subject.clone(),
            user_id,
            action: plan.action,
            email_applied: plan.email_applied,
            last_active_applied: plan.last_active_applied,
            tags_created: plan.tags_to_create.len(),
            favorites_created: plan.favorites_to_create.len(),
        },
        tags_existing: plan.tags_existing,
        favorites_existing: plan.favorites_existing,
        orphan: plan.orphan.clone(),
        email_preserved: plan.email_preserved,
    }
}

fn plan_user(
    connection: &Connection,
    record: &UserRecord,
    mapping: &IdentityMapping,
    package_ids: &HashSet<&str>,
) -> Result<UserPlan> {
    let claim_user_id: Option<i64> = connection
        .query_row(
            "SELECT user_id FROM legacy_account_claims WHERE legacy_username = ?1",
            [&record.legacy_username],
            |row| row.get(0),
        )
        .optional()?;

    let (action, user_id, create_user, create_claim) = match claim_user_id {
        Some(bound) => (ClaimAction::Reused, Some(bound), false, false),
        None => {
            let existing: Option<i64> = connection
                .query_row(
                    "SELECT user_id FROM users WHERE issuer = ?1 AND subject = ?2",
                    params![mapping.issuer, mapping.subject],
                    |row| row.get(0),
                )
                .optional()?;
            match existing {
                Some(user_id) => (ClaimAction::Merged, Some(user_id), false, true),
                None => (ClaimAction::Created, None, true, true),
            }
        }
    };

    let (existing_email, existing_last_active) = match user_id {
        Some(user_id) => connection.query_row(
            "SELECT email, last_active_at FROM users WHERE user_id = ?1",
            [user_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                ))
            },
        )?,
        None => (None, None),
    };

    let (email_update, email_applied, email_preserved) = if create_user {
        (None, record.email.is_some(), false)
    } else {
        match (&record.email, existing_email) {
            (Some(legacy), None) => (Some(legacy.clone()), true, false),
            (Some(_), Some(_)) => (None, false, true),
            (None, _) => (None, false, false),
        }
    };

    let (last_active_update, last_active_applied) = if create_user {
        (None, record.last_active_at.is_some())
    } else {
        match (record.last_active_at, existing_last_active) {
            (Some(legacy), existing) if existing.is_none_or(|current| legacy > current) => {
                (Some(legacy), true)
            }
            _ => (None, false),
        }
    };

    let mut tags_to_create = Vec::new();
    let mut tags_existing = 0usize;
    let mut favorites_to_create = Vec::new();
    let mut favorites_existing = 0usize;
    let mut orphan = Vec::new();

    for tag in &record.tags {
        let tag_id: Option<i64> = match user_id {
            Some(user_id) => connection
                .query_row(
                    "SELECT tag_id FROM tags WHERE user_id = ?1 AND name = ?2",
                    params![user_id, tag.name],
                    |row| row.get(0),
                )
                .optional()?,
            None => None,
        };
        match tag_id {
            Some(_) => tags_existing += 1,
            None => tags_to_create.push(tag.name.clone()),
        }

        for paper in &tag.papers {
            let paper_id: Option<i64> = connection
                .query_row(
                    "SELECT paper_id FROM papers WHERE arxiv_id = ?1",
                    [paper.as_str()],
                    |row| row.get(0),
                )
                .optional()?;
            // A paper this import adds belongs to the account as well, even
            // though a prediction has not written it yet.
            if paper_id.is_none() && !package_ids.contains(paper.as_str()) {
                orphan.push((tag.name.clone(), paper.clone()));
                continue;
            }
            let already_saved = match (tag_id, paper_id) {
                (Some(tag_id), Some(paper_id)) => connection
                    .query_row(
                        "SELECT 1 FROM tagged_papers WHERE tag_id = ?1 AND paper_id = ?2",
                        params![tag_id, paper_id],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some(),
                _ => false,
            };
            if already_saved {
                favorites_existing += 1;
            } else {
                favorites_to_create.push((tag.name.clone(), paper_id));
            }
        }
    }

    Ok(UserPlan {
        action,
        user_id,
        create_user,
        create_claim,
        email_update,
        last_active_update,
        email_applied,
        email_preserved,
        last_active_applied,
        tags_to_create,
        favorites_to_create,
        tags_existing,
        favorites_existing,
        orphan,
    })
}

fn apply_user_plan(
    connection: &Connection,
    record: &UserRecord,
    mapping: &IdentityMapping,
    plan: &UserPlan,
    now: i64,
) -> Result<UserOutcome> {
    let user_id = if plan.create_user {
        connection.execute(
            "INSERT INTO users (issuer, subject, username, email, created_at, last_active_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                mapping.issuer,
                mapping.subject,
                record.legacy_username,
                record.email,
                now,
                record.last_active_at
            ],
        )?;
        connection.last_insert_rowid()
    } else {
        plan.user_id.ok_or_else(|| {
            AppError::internal("import plan is missing the target user id of an existing account")
        })?
    };

    if plan.create_claim {
        connection.execute(
            "INSERT INTO legacy_account_claims (legacy_username, user_id, claimed_at)
             VALUES (?1, ?2, ?3)",
            params![record.legacy_username, user_id, now],
        )?;
    }
    if let Some(email) = &plan.email_update {
        connection.execute(
            "UPDATE users SET email = ?2 WHERE user_id = ?1",
            params![user_id, email],
        )?;
    }
    if let Some(last_active_at) = plan.last_active_update {
        connection.execute(
            "UPDATE users SET last_active_at = ?2 WHERE user_id = ?1",
            params![user_id, last_active_at],
        )?;
    }

    let mut tag_ids: HashMap<String, i64> = HashMap::new();
    {
        let mut statement =
            connection.prepare("SELECT name, tag_id FROM tags WHERE user_id = ?1")?;
        let mut rows = statement.query([user_id])?;
        while let Some(row) = rows.next()? {
            tag_ids.insert(row.get::<_, String>(0)?, row.get::<_, i64>(1)?);
        }
    }
    for name in &plan.tags_to_create {
        connection.execute(
            "INSERT INTO tags (user_id, name, created_at) VALUES (?1, ?2, ?3)",
            params![user_id, name, now],
        )?;
        tag_ids.insert(name.clone(), connection.last_insert_rowid());
    }
    for (tag_name, paper_id) in &plan.favorites_to_create {
        let tag_id = tag_ids.get(tag_name).copied().ok_or_else(|| {
            AppError::internal(format!("import plan is missing tag `{tag_name}`"))
        })?;
        let paper_id = paper_id.ok_or_else(|| {
            AppError::internal(format!(
                "import plan predicted a paper of tag `{tag_name}` that the target database does not hold"
            ))
        })?;
        connection.execute(
            "INSERT INTO tagged_papers (tag_id, paper_id, added_at) VALUES (?1, ?2, ?3)",
            params![tag_id, paper_id, now],
        )?;
    }

    Ok(outcome_from_plan(record, mapping, plan, Some(user_id)))
}
