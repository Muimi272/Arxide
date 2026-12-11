//! Versioned, forward-only schema migrations.
//!
//! Migrations are discovered from a directory of `NNNN_name.sql` files or taken
//! from the files embedded at build time. Every applied migration records its
//! version, name, SHA-256 checksum of the file bytes and application time in
//! `schema_migrations`, and mirrors the current version into
//! `instance_settings.schema_version`. Each migration runs in its own
//! transaction, so a failure leaves the database at the previous version.
//!
//! Released migration files are never modified; a recorded checksum that no
//! longer matches the file on disk is reported as incompatible by
//! [`check`] and refused by [`apply`]. The three migrations released before
//! the LF checkout rule accept either of their exact released byte hashes.

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::error::{AppError, Result};

use super::unix_now;

/// Directory that holds the migration files when running from a source tree.
pub const MIGRATIONS_DIR: &str = "migrations";

const EMBEDDED: &[(&str, &[u8])] = &[
    (
        "0001_initial.sql",
        include_bytes!("../../migrations/0001_initial.sql"),
    ),
    (
        "0002_paper_fts.sql",
        include_bytes!("../../migrations/0002_paper_fts.sql"),
    ),
    (
        "0003_legacy_account_claims.sql",
        include_bytes!("../../migrations/0003_legacy_account_claims.sql"),
    ),
    (
        "0004_authors_name_index.sql",
        include_bytes!("../../migrations/0004_authors_name_index.sql"),
    ),
    (
        "0005_recommendation_features.sql",
        include_bytes!("../../migrations/0005_recommendation_features.sql"),
    ),
    (
        "0006_ai_reading.sql",
        include_bytes!("../../migrations/0006_ai_reading.sql"),
    ),
    (
        "0007_operations.sql",
        include_bytes!("../../migrations/0007_operations.sql"),
    ),
];

// The previous release stored the hash of the checkout bytes, which could
// differ between Windows and Linux. Only these exact released files are
// interchangeable across the two line endings. Keep recorded hashes intact.
const RELEASED_LINE_ENDING_HASHES: &[(&str, &str, &str)] = &[
    (
        "0001_initial.sql",
        "db41d8bfe4de6aaa521de289d14cc02c0cf6047eb7d4281b3c1a49d3f472e37c",
        "0f69b791dd36085fff16b3c8268131ff9da4086c1cb4499b5c6a989dbed884d7",
    ),
    (
        "0002_paper_fts.sql",
        "ec6b34f53b69d0a2ec5c0f381c13ee43b2da1775f2571c5f7d5ecaba98ca7990",
        "8013ecf63384c1edd7f876a08998023b2883e5a4a579a654e02a0577e20547d1",
    ),
    (
        "0003_legacy_account_claims.sql",
        "ae07e896df283a0be057731ee59d63f0c10de6cc91714562c9fddbae1420fd01",
        "43f06f12795277b6c8a5e044ca0685a9d287ebc6ff7e30e2e3385befaa98d3de",
    ),
];

/// One migration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    /// Monotonically increasing version taken from the file name.
    pub version: i64,
    /// Name taken from the file name.
    pub name: String,
    /// Full file name, for diagnostics.
    pub file_name: String,
    /// Lowercase hex SHA-256 of the file bytes.
    pub checksum: String,
    /// SQL executed inside the migration transaction.
    pub sql: String,
}

impl Migration {
    fn from_bytes(file_name: &str, bytes: &[u8]) -> Result<Self> {
        let stem = file_name.strip_suffix(".sql").ok_or_else(|| {
            AppError::migration(format!("migration file `{file_name}` must end with `.sql`"))
        })?;
        let (version_part, name) = stem.split_once('_').ok_or_else(|| {
            AppError::migration(format!(
                "migration file `{file_name}` must be named `NNNN_name.sql`"
            ))
        })?;
        let version: i64 = version_part.parse().map_err(|_| {
            AppError::migration(format!(
                "migration file `{file_name}` must start with a numeric version"
            ))
        })?;
        if name.is_empty() {
            return Err(AppError::migration(format!(
                "migration file `{file_name}` must have a name after the version"
            )));
        }
        let sql = String::from_utf8(bytes.to_vec()).map_err(|_| {
            AppError::migration(format!("migration file `{file_name}` is not valid UTF-8"))
        })?;
        Ok(Self {
            version,
            name: name.to_string(),
            file_name: file_name.to_string(),
            checksum: sha256_hex(bytes),
            sql,
        })
    }

    fn checksum_matches(&self, recorded: &str) -> bool {
        self.checksum == recorded
            || RELEASED_LINE_ENDING_HASHES.iter().any(|&(name, lf, crlf)| {
                self.file_name == name
                    && ((self.checksum == lf && recorded == crlf)
                        || (self.checksum == crlf && recorded == lf))
            })
    }
}

/// An ordered set of migrations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationSet {
    migrations: Vec<Migration>,
}

impl MigrationSet {
    /// The migrations embedded at build time.
    pub fn embedded() -> Result<Self> {
        let migrations = EMBEDDED
            .iter()
            .map(|(file_name, bytes)| Migration::from_bytes(file_name, bytes))
            .collect::<Result<Vec<_>>>()?;
        Self::from_migrations(migrations)
    }

    /// The migrations found in `dir`.
    pub fn from_dir(dir: &Path) -> Result<Self> {
        Self::from_migrations(discover(dir)?)
    }

    /// Build a set from explicit migrations; they are sorted by version.
    pub fn from_migrations(migrations: Vec<Migration>) -> Result<Self> {
        let mut migrations = migrations;
        migrations.sort_by_key(|migration| migration.version);
        for pair in migrations.windows(2) {
            if pair[0].version == pair[1].version {
                return Err(AppError::migration(format!(
                    "duplicate migration version {}",
                    pair[0].version
                )));
            }
        }
        Ok(Self { migrations })
    }

    /// Migrations in ascending version order.
    pub fn migrations(&self) -> &[Migration] {
        &self.migrations
    }

    /// Highest version in the set, or `0` for an empty set.
    pub fn latest_version(&self) -> i64 {
        self.migrations
            .last()
            .map(|migration| migration.version)
            .unwrap_or(0)
    }

    /// Migration with `version`, if the set contains it.
    pub fn get(&self, version: i64) -> Option<&Migration> {
        self.migrations
            .iter()
            .find(|migration| migration.version == version)
    }
}

/// Read every `*.sql` file in `dir` as a migration.
pub fn discover(dir: &Path) -> Result<Vec<Migration>> {
    let entries = std::fs::read_dir(dir)
        .map_err(|err| AppError::io(format!("read migrations directory {}", dir.display()), err))?;
    let mut migrations = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| {
            AppError::io(format!("read migrations directory {}", dir.display()), err)
        })?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !file_name.ends_with(".sql") {
            continue;
        }
        let bytes = std::fs::read(&path)
            .map_err(|err| AppError::io(format!("read migration file {}", path.display()), err))?;
        migrations.push(Migration::from_bytes(file_name, &bytes)?);
    }
    if migrations.is_empty() {
        return Err(AppError::migration(format!(
            "no migration files found in {}",
            dir.display()
        )));
    }
    Ok(migrations)
}

/// Migration set used by the CLI: the `migrations/` directory of the working
/// directory when present, otherwise the embedded files.
pub fn default_set() -> Result<MigrationSet> {
    let dir = Path::new(MIGRATIONS_DIR);
    if dir.is_dir() {
        MigrationSet::from_dir(dir)
    } else {
        MigrationSet::embedded()
    }
}

/// A row of `schema_migrations`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMigration {
    /// Recorded version.
    pub version: i64,
    /// Recorded name.
    pub name: String,
    /// Recorded checksum of the applied file.
    pub checksum: String,
    /// Application time, UTC unix seconds.
    pub applied_at: i64,
}

/// Result of one [`apply`] run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyReport {
    /// Versions applied by this run, in ascending order.
    pub applied: Vec<i64>,
    /// Schema version after the run.
    pub current_version: i64,
    /// Highest version in the migration set.
    pub latest_version: i64,
}

impl ApplyReport {
    /// Whether the run had nothing to do.
    pub fn is_noop(&self) -> bool {
        self.applied.is_empty()
    }
}

/// A recorded migration whose file on disk no longer matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncompatibleMigration {
    /// Migration version.
    pub version: i64,
    /// Migration name.
    pub name: String,
    /// Checksum recorded when the migration was applied.
    pub recorded_checksum: String,
    /// Checksum of the current file on disk.
    pub file_checksum: String,
}

/// Read-only comparison of the recorded schema state with a migration set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationStatus {
    /// Whether the database file did not exist; nothing was created.
    pub database_missing: bool,
    /// Highest recorded version, `0` for an empty database.
    pub current_version: i64,
    /// Highest version in the migration set.
    pub latest_version: i64,
    /// Versions that still have to be applied.
    pub pending: Vec<i64>,
    /// Applied migrations whose file checksum changed.
    pub incompatible: Vec<IncompatibleMigration>,
    /// Recorded versions that the migration set does not contain.
    pub unknown_applied: Vec<i64>,
    /// `instance_settings.schema_version`, when the table and row exist.
    pub settings_schema_version: Option<i64>,
}

impl MigrationStatus {
    /// Whether the recorded schema matches the migration set exactly.
    pub fn is_clean(&self) -> bool {
        self.pending.is_empty()
            && self.incompatible.is_empty()
            && self.unknown_applied.is_empty()
            && self.settings_schema_version == Some(self.current_version)
    }
}

/// Apply every pending migration of `set`, each in its own transaction.
pub fn apply(connection: &mut Connection, set: &MigrationSet) -> Result<ApplyReport> {
    let applied = applied_migrations(connection)?;
    let mut newly_applied = Vec::new();
    for migration in set.migrations() {
        if let Some(record) = applied.get(&migration.version) {
            if !migration.checksum_matches(&record.checksum) {
                return Err(incompatible_error(migration, &record.checksum));
            }
            continue;
        }

        let transaction = connection.transaction()?;
        transaction.execute_batch(&migration.sql).map_err(|err| {
            AppError::migration(format!("migration {} failed: {err}", migration.file_name))
        })?;
        transaction.execute(
            "INSERT INTO schema_migrations (version, name, checksum, applied_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                migration.version,
                migration.name,
                migration.checksum,
                unix_now()
            ],
        )?;
        let mirrored = transaction.execute(
            "UPDATE instance_settings SET schema_version = ?1, updated_at = ?2
             WHERE singleton = 1",
            params![migration.version, unix_now()],
        )?;
        if mirrored != 1 {
            return Err(AppError::migration(format!(
                "migration {} could not mirror schema version into instance_settings",
                migration.file_name
            )));
        }
        transaction.commit()?;
        newly_applied.push(migration.version);
    }

    let current_version = applied
        .keys()
        .next_back()
        .copied()
        .unwrap_or(0)
        .max(newly_applied.last().copied().unwrap_or(0));
    Ok(ApplyReport {
        applied: newly_applied,
        current_version,
        latest_version: set.latest_version(),
    })
}

/// Compare the recorded schema state of `connection` with `set`. Read-only.
pub fn check(connection: &Connection, set: &MigrationSet) -> Result<MigrationStatus> {
    let applied = applied_migrations(connection)?;
    let mut pending = Vec::new();
    let mut incompatible = Vec::new();
    for migration in set.migrations() {
        match applied.get(&migration.version) {
            None => pending.push(migration.version),
            Some(record) if !migration.checksum_matches(&record.checksum) => {
                incompatible.push(IncompatibleMigration {
                    version: migration.version,
                    name: migration.name.clone(),
                    recorded_checksum: record.checksum.clone(),
                    file_checksum: migration.checksum.clone(),
                });
            }
            Some(_) => {}
        }
    }
    let unknown_applied = applied
        .keys()
        .copied()
        .filter(|version| set.get(*version).is_none())
        .collect();
    let settings_schema_version = if table_exists(connection, "instance_settings")? {
        connection
            .query_row(
                "SELECT schema_version FROM instance_settings WHERE singleton = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
    } else {
        None
    };

    Ok(MigrationStatus {
        database_missing: false,
        current_version: applied.keys().next_back().copied().unwrap_or(0),
        latest_version: set.latest_version(),
        pending,
        incompatible,
        unknown_applied,
        settings_schema_version,
    })
}

/// Compare the schema state of the database file at `path` with `set` without
/// writing anything. A missing file is reported as an empty database and is
/// not created.
pub fn check_path(path: &Path, set: &MigrationSet) -> Result<MigrationStatus> {
    if !path.exists() {
        return Ok(MigrationStatus {
            database_missing: true,
            current_version: 0,
            latest_version: set.latest_version(),
            pending: set
                .migrations()
                .iter()
                .map(|migration| migration.version)
                .collect(),
            incompatible: Vec::new(),
            unknown_applied: Vec::new(),
            settings_schema_version: None,
        });
    }
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(std::time::Duration::from_millis(super::BUSY_TIMEOUT_MS))?;
    check(&connection, set)
}

pub(super) fn table_exists(connection: &Connection, name: &str) -> Result<bool> {
    let count: i64 = connection.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

fn applied_migrations(connection: &Connection) -> Result<BTreeMap<i64, AppliedMigration>> {
    let mut applied = BTreeMap::new();
    if !table_exists(connection, "schema_migrations")? {
        return Ok(applied);
    }
    let mut statement = connection.prepare(
        "SELECT version, name, checksum, applied_at FROM schema_migrations ORDER BY version",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(AppliedMigration {
            version: row.get(0)?,
            name: row.get(1)?,
            checksum: row.get(2)?,
            applied_at: row.get(3)?,
        })
    })?;
    for row in rows {
        let record = row?;
        applied.insert(record.version, record);
    }
    Ok(applied)
}

fn incompatible_error(migration: &Migration, recorded_checksum: &str) -> AppError {
    AppError::migration(format!(
        "migration {} was applied with checksum {} but the file now hashes to {}; released migrations must not be modified",
        migration.file_name, recorded_checksum, migration.checksum
    ))
}

fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}
