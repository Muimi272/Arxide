//! Export package reading and validation.
//!
//! A package is a directory with `papers.jsonl`, `users.jsonl`,
//! `export_issues.jsonl` and `manifest.json`. Every JSONL file is UTF-8 without
//! a byte order mark, uses LF line endings, holds one compact JSON object per
//! line and ends with a newline. `manifest.json` pins the record count and the
//! SHA-256 of the raw bytes of each JSONL file.
//!
//! Loading validates the whole package before anything is written: format
//! version, required files, checksums, record counts, JSON structure and field
//! values. Any violation is a [`crate::error::AppError::Validation`], which the
//! CLI maps to exit code 2 with zero committed batches.

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::path::Path;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use crate::domain::{CategoryInput, PaperInput};
use crate::error::{AppError, Result};

/// Only supported `format_version` of a package manifest.
pub const PACKAGE_FORMAT_VERSION: i64 = 1;
/// Paper records.
pub const PAPERS_FILE: &str = "papers.jsonl";
/// Legacy account records.
pub const USERS_FILE: &str = "users.jsonl";
/// Source data problems recorded by the exporter.
pub const ISSUES_FILE: &str = "export_issues.jsonl";
/// Manifest file name.
pub const MANIFEST_FILE: &str = "manifest.json";

/// Issue kinds of format version 1.
pub const ISSUE_KINDS: [&str; 10] = [
    "corrupt_record",
    "invalid_record",
    "key_mismatch",
    "version_mismatch",
    "time_mismatch",
    "missing_meta",
    "orphan_meta",
    "orphan_favorite",
    "duplicate_canonical_id",
    "duplicate_category",
];

/// Issue sources of format version 1.
pub const ISSUE_SOURCES: [&str; 5] = ["papers", "metas", "tags", "email", "last_active"];

const ABS_URL_PREFIX: &str = "https://arxiv.org/abs/";
const PDF_URL_PREFIX: &str = "https://arxiv.org/pdf/";

/// One paper record of `papers.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaperRecord {
    /// Canonical arXiv identifier without the version suffix.
    pub arxiv_id: String,
    /// Key the record had in the legacy `papers` table.
    pub legacy_key: String,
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
    /// arXiv PDF URL of this version.
    pub pdf_url: String,
    /// Author display names in their original order.
    pub authors: Vec<String>,
    /// Categories with the primary flag.
    pub categories: Vec<CategoryRecord>,
}

impl PaperRecord {
    /// Corpus input for [`crate::db::CorpusTx::upsert_paper`].
    pub fn to_paper_input(&self) -> PaperInput {
        PaperInput {
            arxiv_id: self.arxiv_id.clone(),
            version: self.version,
            title: self.title.clone(),
            abstract_text: self.abstract_text.clone(),
            submitted_at: self.submitted_at,
            updated_at: self.updated_at,
            abs_url: self.abs_url.clone(),
            pdf_url: self.pdf_url.clone(),
            authors: self.authors.clone(),
            categories: self
                .categories
                .iter()
                .map(|category| CategoryInput {
                    code: category.code.clone(),
                    name: None,
                    is_primary: category.is_primary,
                })
                .collect(),
        }
    }

    /// Categories as a comparable set of `(code, is_primary)`.
    pub fn category_set(&self) -> BTreeSet<(String, bool)> {
        self.categories
            .iter()
            .map(|category| (category.code.clone(), category.is_primary))
            .collect()
    }
}

/// One category of a [`PaperRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryRecord {
    /// arXiv category code.
    pub code: String,
    /// Whether this is the primary category.
    pub is_primary: bool,
}

/// One legacy account record of `users.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRecord {
    /// Account name as stored in the legacy `tags`, `email` and `last_active`
    /// tables.
    pub legacy_username: String,
    /// Mail address, `None` when the account had none.
    pub email: Option<String>,
    /// Last activity time, UTC unix seconds.
    pub last_active_at: Option<i64>,
    /// Tags with their favorites.
    pub tags: Vec<UserTag>,
}

impl UserRecord {
    /// Total number of favorites across all tags.
    pub fn favorite_count(&self) -> usize {
        self.tags.iter().map(|tag| tag.papers.len()).sum()
    }
}

/// One tag of a [`UserRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserTag {
    /// Tag name.
    pub name: String,
    /// Paper identifiers saved under the tag, as written in the package.
    pub papers: Vec<String>,
}

/// One source data problem of `export_issues.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportIssue {
    /// Issue kind.
    pub kind: String,
    /// Legacy table the problem was found in.
    pub source: String,
    /// Legacy key or account name.
    pub key: String,
    /// Fixed description of the problem.
    pub detail: String,
}

/// A validated export package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportPackage {
    /// `format_version` of the manifest.
    pub format_version: i64,
    /// Records of `papers.jsonl` in line order.
    pub papers: Vec<PaperRecord>,
    /// Records of `users.jsonl` in line order.
    pub users: Vec<UserRecord>,
    /// Records of `export_issues.jsonl`.
    pub issues: Vec<ExportIssue>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPaperRecord {
    arxiv_id: String,
    legacy_key: String,
    version: i64,
    title: String,
    #[serde(rename = "abstract")]
    abstract_text: String,
    submitted_at: i64,
    updated_at: i64,
    abs_url: String,
    pdf_url: String,
    authors: Vec<String>,
    categories: Vec<RawCategory>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCategory {
    code: String,
    is_primary: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawUserRecord {
    legacy_username: String,
    email: Option<String>,
    last_active_at: Option<i64>,
    tags: Vec<RawUserTag>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawUserTag {
    name: String,
    papers: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIssue {
    kind: String,
    source: String,
    key: String,
    detail: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    format_version: i64,
    files: Vec<RawManifestFile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifestFile {
    name: String,
    records: i64,
    sha256: String,
}

impl ExportPackage {
    /// Read and validate the package in `directory`.
    ///
    /// Every problem is a validation error: the package is never partially
    /// accepted.
    pub fn load(directory: &Path) -> Result<Self> {
        if !directory.is_dir() {
            return Err(AppError::validation(format!(
                "export package directory does not exist: {}",
                directory.display()
            )));
        }

        let manifest_bytes = read_package_file(directory, MANIFEST_FILE)?;
        let manifest: RawManifest = serde_json::from_slice(&manifest_bytes).map_err(|err| {
            AppError::validation(format!("{MANIFEST_FILE} is not a valid manifest: {err}"))
        })?;
        if manifest.format_version != PACKAGE_FORMAT_VERSION {
            return Err(AppError::validation(format!(
                "{MANIFEST_FILE} has format_version {}, supported is {PACKAGE_FORMAT_VERSION}",
                manifest.format_version
            )));
        }

        let expected = [PAPERS_FILE, USERS_FILE, ISSUES_FILE];
        let mut listed = HashSet::new();
        for entry in &manifest.files {
            if !expected.contains(&entry.name.as_str()) {
                return Err(AppError::validation(format!(
                    "{MANIFEST_FILE} lists unknown file `{}`",
                    entry.name
                )));
            }
            if !listed.insert(entry.name.as_str()) {
                return Err(AppError::validation(format!(
                    "{MANIFEST_FILE} lists `{}` more than once",
                    entry.name
                )));
            }
            if entry.records < 0 {
                return Err(AppError::validation(format!(
                    "{MANIFEST_FILE} has a negative record count for `{}`",
                    entry.name
                )));
            }
            if !is_sha256_hex(&entry.sha256) {
                return Err(AppError::validation(format!(
                    "{MANIFEST_FILE} has a malformed sha256 for `{}`",
                    entry.name
                )));
            }
        }
        for name in expected {
            if !listed.contains(name) {
                return Err(AppError::validation(format!(
                    "{MANIFEST_FILE} does not list required file `{name}`"
                )));
            }
        }

        let papers = read_jsonl::<RawPaperRecord>(directory, PAPERS_FILE, &manifest)?;
        let users = read_jsonl::<RawUserRecord>(directory, USERS_FILE, &manifest)?;
        let issues = read_jsonl::<RawIssue>(directory, ISSUES_FILE, &manifest)?;

        let papers = validate_papers(papers)?;
        let users = validate_users(users)?;
        let issues = validate_issues(issues)?;

        Ok(Self {
            format_version: manifest.format_version,
            papers,
            users,
            issues,
        })
    }
}

fn read_package_file(directory: &Path, name: &str) -> Result<Vec<u8>> {
    let path = directory.join(name);
    if !path.is_file() {
        return Err(AppError::validation(format!(
            "export package is missing required file `{name}`"
        )));
    }
    std::fs::read(&path)
        .map_err(|err| AppError::io(format!("read export package file {}", path.display()), err))
}

fn manifest_entry<'a>(manifest: &'a RawManifest, name: &str) -> Result<&'a RawManifestFile> {
    manifest
        .files
        .iter()
        .find(|entry| entry.name == name)
        .ok_or_else(|| {
            AppError::validation(format!(
                "{MANIFEST_FILE} does not list required file `{name}`"
            ))
        })
}

fn read_jsonl<T: DeserializeOwned>(
    directory: &Path,
    name: &str,
    manifest: &RawManifest,
) -> Result<Vec<T>> {
    let entry = manifest_entry(manifest, name)?;
    let bytes = read_package_file(directory, name)?;

    let digest = Sha256::digest(&bytes);
    let checksum = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if checksum != entry.sha256 {
        return Err(AppError::validation(format!(
            "`{name}` does not match the sha256 recorded in {MANIFEST_FILE}"
        )));
    }

    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err(AppError::validation(format!(
            "`{name}` must not start with a byte order mark"
        )));
    }
    if bytes.contains(&b'\r') {
        return Err(AppError::validation(format!(
            "`{name}` must use LF line endings"
        )));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|err| AppError::validation(format!("`{name}` is not valid UTF-8: {err}")))?;

    let mut records = Vec::new();
    if !text.is_empty() {
        let Some(body) = text.strip_suffix('\n') else {
            return Err(AppError::validation(format!(
                "`{name}` must end with a newline"
            )));
        };
        for (index, line) in body.split('\n').enumerate() {
            let line_number = index + 1;
            if line.is_empty() {
                return Err(AppError::validation(format!(
                    "`{name}` line {line_number} is empty"
                )));
            }
            let record: T = serde_json::from_str(line).map_err(|err| {
                AppError::validation(format!("`{name}` line {line_number} is invalid: {err}"))
            })?;
            records.push(record);
        }
    }

    if records.len() as i64 != entry.records {
        return Err(AppError::validation(format!(
            "`{name}` holds {} records, {MANIFEST_FILE} records {}",
            records.len(),
            entry.records
        )));
    }
    Ok(records)
}

fn validate_papers(records: Vec<RawPaperRecord>) -> Result<Vec<PaperRecord>> {
    let mut seen = HashSet::new();
    let mut papers = Vec::with_capacity(records.len());
    for (index, record) in records.into_iter().enumerate() {
        let line = index + 1;

        require_trimmed(PAPERS_FILE, line, "arxiv_id", &record.arxiv_id)?;
        if !is_canonical_arxiv_id(&record.arxiv_id) {
            return Err(invalid(
                PAPERS_FILE,
                line,
                format_args!(
                    "arxiv_id `{}` is not a canonical arXiv identifier",
                    record.arxiv_id
                ),
            ));
        }
        if !seen.insert(record.arxiv_id.clone()) {
            return Err(invalid(
                PAPERS_FILE,
                line,
                format_args!("arxiv_id `{}` appears more than once", record.arxiv_id),
            ));
        }
        require_trimmed(PAPERS_FILE, line, "legacy_key", &record.legacy_key)?;
        if record.version < 1 {
            return Err(invalid(
                PAPERS_FILE,
                line,
                format_args!("version {} must be at least 1", record.version),
            ));
        }
        require_trimmed(PAPERS_FILE, line, "title", &record.title)?;
        require_trimmed(PAPERS_FILE, line, "abstract", &record.abstract_text)?;
        if record.submitted_at < 0 || record.updated_at < 0 {
            return Err(invalid(
                PAPERS_FILE,
                line,
                "submitted_at and updated_at must not be negative",
            ));
        }
        if record.updated_at < record.submitted_at {
            return Err(invalid(
                PAPERS_FILE,
                line,
                "updated_at is earlier than submitted_at",
            ));
        }
        let expected_abs = format!("{ABS_URL_PREFIX}{}v{}", record.arxiv_id, record.version);
        if record.abs_url != expected_abs {
            return Err(invalid(
                PAPERS_FILE,
                line,
                format_args!("abs_url must be `{expected_abs}`"),
            ));
        }
        let expected_pdf = format!("{PDF_URL_PREFIX}{}v{}", record.arxiv_id, record.version);
        if record.pdf_url != expected_pdf {
            return Err(invalid(
                PAPERS_FILE,
                line,
                format_args!("pdf_url must be `{expected_pdf}`"),
            ));
        }

        for author in &record.authors {
            require_trimmed(PAPERS_FILE, line, "author name", author)?;
        }

        let mut codes = HashSet::new();
        let mut primaries = 0usize;
        let mut categories = Vec::with_capacity(record.categories.len());
        for category in &record.categories {
            require_trimmed(PAPERS_FILE, line, "category code", &category.code)?;
            if !codes.insert(category.code.clone()) {
                return Err(invalid(
                    PAPERS_FILE,
                    line,
                    format_args!("category `{}` appears more than once", category.code),
                ));
            }
            if category.is_primary {
                primaries += 1;
            }
            categories.push(CategoryRecord {
                code: category.code.clone(),
                is_primary: category.is_primary,
            });
        }
        if !categories.is_empty() && primaries != 1 {
            return Err(invalid(
                PAPERS_FILE,
                line,
                format_args!("exactly one category must be primary, found {primaries}"),
            ));
        }

        papers.push(PaperRecord {
            arxiv_id: record.arxiv_id,
            legacy_key: record.legacy_key,
            version: record.version,
            title: record.title,
            abstract_text: record.abstract_text,
            submitted_at: record.submitted_at,
            updated_at: record.updated_at,
            abs_url: record.abs_url,
            pdf_url: record.pdf_url,
            authors: record.authors,
            categories,
        });
    }
    Ok(papers)
}

fn validate_users(records: Vec<RawUserRecord>) -> Result<Vec<UserRecord>> {
    let mut seen = HashSet::new();
    let mut users = Vec::with_capacity(records.len());
    for (index, record) in records.into_iter().enumerate() {
        let line = index + 1;

        require_trimmed(USERS_FILE, line, "legacy_username", &record.legacy_username)?;
        if !seen.insert(record.legacy_username.clone()) {
            return Err(invalid(
                USERS_FILE,
                line,
                format_args!(
                    "legacy_username `{}` appears more than once",
                    record.legacy_username
                ),
            ));
        }
        if let Some(email) = &record.email {
            require_trimmed(USERS_FILE, line, "email", email)?;
        }
        if let Some(last_active_at) = record.last_active_at {
            if last_active_at < 0 {
                return Err(invalid(
                    USERS_FILE,
                    line,
                    "last_active_at must not be negative",
                ));
            }
        }

        let mut tag_names = HashSet::new();
        let mut tags = Vec::with_capacity(record.tags.len());
        for tag in &record.tags {
            require_trimmed(USERS_FILE, line, "tag name", &tag.name)?;
            if !tag_names.insert(tag.name.clone()) {
                return Err(invalid(
                    USERS_FILE,
                    line,
                    format_args!("tag `{}` appears more than once", tag.name),
                ));
            }
            let mut papers = HashSet::new();
            for paper in &tag.papers {
                require_trimmed(USERS_FILE, line, "favorite paper", paper)?;
                if !papers.insert(paper.clone()) {
                    return Err(invalid(
                        USERS_FILE,
                        line,
                        format_args!("tag `{}` saves paper `{paper}` more than once", tag.name),
                    ));
                }
            }
            tags.push(UserTag {
                name: tag.name.clone(),
                papers: tag.papers.clone(),
            });
        }

        users.push(UserRecord {
            legacy_username: record.legacy_username,
            email: record.email,
            last_active_at: record.last_active_at,
            tags,
        });
    }
    Ok(users)
}

fn validate_issues(records: Vec<RawIssue>) -> Result<Vec<ExportIssue>> {
    let mut issues = Vec::with_capacity(records.len());
    for (index, record) in records.into_iter().enumerate() {
        let line = index + 1;

        require_trimmed(ISSUES_FILE, line, "kind", &record.kind)?;
        if !ISSUE_KINDS.contains(&record.kind.as_str()) {
            return Err(invalid(
                ISSUES_FILE,
                line,
                format_args!("unknown issue kind `{}`", record.kind),
            ));
        }
        require_trimmed(ISSUES_FILE, line, "source", &record.source)?;
        if !ISSUE_SOURCES.contains(&record.source.as_str()) {
            return Err(invalid(
                ISSUES_FILE,
                line,
                format_args!("unknown issue source `{}`", record.source),
            ));
        }
        require_trimmed(ISSUES_FILE, line, "key", &record.key)?;
        require_trimmed(ISSUES_FILE, line, "detail", &record.detail)?;

        issues.push(ExportIssue {
            kind: record.kind,
            source: record.source,
            key: record.key,
            detail: record.detail,
        });
    }
    Ok(issues)
}

fn invalid(file: &str, line: usize, message: impl fmt::Display) -> AppError {
    AppError::validation(format!("`{file}` line {line}: {message}"))
}

fn require_trimmed(file: &str, line: usize, field: &str, value: &str) -> Result<()> {
    if value.is_empty() || value.trim() != value {
        return Err(invalid(
            file,
            line,
            format_args!("{field} must be a non-empty string without surrounding whitespace"),
        ));
    }
    Ok(())
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Whether `value` is a canonical arXiv identifier without a version suffix.
///
/// Modern identifiers are `YYMM.NNNN` or `YYMM.NNNNN`, historical ones are
/// `archive[.subject]/YYMMNNN`.
pub fn is_canonical_arxiv_id(value: &str) -> bool {
    if let Some((prefix, digits)) = value.split_once('/') {
        if digits.len() != 7 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
        let mut parts = prefix.split('.');
        let Some(archive) = parts.next() else {
            return false;
        };
        let subject = parts.next();
        if parts.next().is_some() {
            return false;
        }
        if !is_identifier_part(archive) {
            return false;
        }
        match subject {
            Some(subject) => is_identifier_part(subject),
            None => true,
        }
    } else {
        let Some((year_month, number)) = value.split_once('.') else {
            return false;
        };
        year_month.len() == 4
            && year_month.bytes().all(|byte| byte.is_ascii_digit())
            && (number.len() == 4 || number.len() == 5)
            && number.bytes().all(|byte| byte.is_ascii_digit())
    }
}

fn is_identifier_part(value: &str) -> bool {
    let mut bytes = value.bytes();
    match bytes.next() {
        Some(first) if first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}
