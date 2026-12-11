//! SQLite connection handling, the bounded reader pool, the atomic corpus
//! write interface, health checks and process locks.
//!
//! One writer connection sits behind a mutex and readers come from a small
//! hand-rolled pool. Every connection enables `journal_mode=WAL`,
//! `foreign_keys=ON`, `busy_timeout=5000` and `synchronous=NORMAL`.
//!
//! Corpus writes go through [`Db::write`], which opens one immediate
//! transaction, hands out a [`CorpusTx`] and increments
//! `instance_settings.corpus_generation` inside the same transaction. Papers,
//! author and category relations, the FTS document and the generation therefore
//! commit or roll back together.
//!
//! Every other write (sessions, tags, settings) goes through [`Db::write_tx`],
//! which uses one transaction and leaves the corpus generation untouched.

pub(crate) mod accounts;
pub mod fts;
pub mod migrations;
pub mod papers;

use std::collections::HashMap;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use fs2::FileExt;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use tokio::sync::Semaphore;

use crate::config::Config;
use crate::domain::{CategoryInput, PaperInput};
use crate::error::{AppError, Result};

use migrations::{ApplyReport, MigrationSet, MigrationStatus};

/// Busy timeout applied to every connection, in milliseconds.
pub const BUSY_TIMEOUT_MS: u64 = 5_000;
/// File name of the process wide instance lock inside the data directory.
pub const INSTANCE_LOCK_FILE: &str = "arxide.lock";

const CONNECTION_PRAGMAS: &str = "PRAGMA journal_mode = WAL;
     PRAGMA foreign_keys = ON;
     PRAGMA busy_timeout = 5000;
     PRAGMA synchronous = NORMAL;";

/// Pragmas of a read-only connection. `journal_mode` is verified instead of set
/// and `synchronous` is left at its default because a read-only connection must
/// not touch the database file.
const READ_ONLY_PRAGMAS: &str = "PRAGMA foreign_keys = ON;
     PRAGMA busy_timeout = 5000;";

/// A SQLite database with one writer connection and a bounded reader pool.
pub struct Db {
    path: PathBuf,
    writer: Mutex<Connection>,
    readers: ReaderPool,
    read_only: bool,
}

impl Db {
    /// Open the database configured in `config`.
    pub fn open(config: &Config) -> Result<Self> {
        Self::open_path(&config.database_path, config.db_pool_size)
    }

    /// Open the database at `path` with `pool_size` reader connections.
    ///
    /// The parent directory must exist; a missing directory is an explicit
    /// error instead of a silently created database.
    pub fn open_path(path: &Path, pool_size: usize) -> Result<Self> {
        if pool_size == 0 {
            return Err(AppError::validation("reader pool size must be at least 1"));
        }
        if let Some(directory) = path.parent().filter(|dir| !dir.as_os_str().is_empty())
            && !directory.is_dir()
        {
            return Err(AppError::io(
                format!("database directory does not exist: {}", directory.display()),
                std::io::Error::from(std::io::ErrorKind::NotFound),
            ));
        }
        let writer = Connection::open(path)?;
        configure(&writer)?;
        let readers = ReaderPool::new(path, pool_size, open_connection)?;
        Ok(Self {
            path: path.to_path_buf(),
            writer: Mutex::new(writer),
            readers,
            read_only: false,
        })
    }

    /// Open the database at `path` for reading only.
    ///
    /// Used by `arxide db import --dry-run`. Every write entry point of the
    /// handle fails, so a dry run cannot change data, FTS documents, the corpus
    /// generation or the schema. The database file must already exist.
    pub fn open_read_only(path: &Path, pool_size: usize) -> Result<Self> {
        if pool_size == 0 {
            return Err(AppError::validation("reader pool size must be at least 1"));
        }
        if !path.is_file() {
            return Err(AppError::migration(format!(
                "database file does not exist: {}; run `arxide db migrate`",
                path.display()
            )));
        }
        let writer = open_read_only_connection(path)?;
        let readers = ReaderPool::new(path, pool_size, open_read_only_connection)?;
        Ok(Self {
            path: path.to_path_buf(),
            writer: Mutex::new(writer),
            readers,
            read_only: true,
        })
    }

    /// Whether this handle refuses every write.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Path of the database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Run `f` on a pooled reader connection.
    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let connection = self.readers.checkout()?;
        f(connection.connection())
    }

    /// Read multiple queries from one SQLite snapshot.
    pub fn read_snapshot<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.read(|connection| read_snapshot(connection, f))
    }

    /// Read a snapshot on a separate read-only connection. Bounded feature
    /// construction and recommendation jobs use this without taking a reader
    /// from the pool that serves browse, search and health checks.
    pub(crate) fn read_dedicated_snapshot<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        read_snapshot(&open_read_only_connection(&self.path)?, f)
    }

    /// Run `f` inside one immediate corpus transaction.
    ///
    /// A successful commit increments `instance_settings.corpus_generation`
    /// exactly once. Any error rolls back papers, relations, FTS documents and
    /// the generation together. Never call `write` from inside `write`.
    ///
    /// `write` is reserved for corpus changes. Session, tag and settings writes
    /// must use [`Db::write_tx`], which leaves the corpus generation alone.
    pub fn write<T>(&self, f: impl FnOnce(&mut CorpusTx<'_>) -> Result<T>) -> Result<T> {
        let mut writer = self.lock_writer()?;
        let connection: &mut Connection = &mut writer;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let generation = read_corpus_generation(&transaction)?;
        let mut corpus = CorpusTx {
            transaction,
            generation,
            authors: HashMap::new(),
            categories: HashMap::new(),
        };
        let value = f(&mut corpus)?;
        corpus.transaction.execute(
            "UPDATE instance_settings
             SET corpus_generation = corpus_generation + 1, updated_at = ?1
             WHERE singleton = 1",
            [unix_now()],
        )?;
        corpus.transaction.commit()?;
        Ok(value)
    }

    /// Commit one corpus transaction. `f` returns `(value, features_changed)`.
    /// The generation increments only when paper membership or TF-IDF input
    /// changed. Metadata and FTS changes can commit without a new generation.
    pub fn write_if_changed<T>(
        &self,
        f: impl FnOnce(&mut CorpusTx<'_>) -> Result<(T, bool)>,
    ) -> Result<T> {
        let mut writer = self.lock_writer()?;
        let connection: &mut Connection = &mut writer;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let generation = read_corpus_generation(&transaction)?;
        let mut corpus = CorpusTx {
            transaction,
            generation,
            authors: HashMap::new(),
            categories: HashMap::new(),
        };
        let (value, features_changed) = f(&mut corpus)?;
        if features_changed {
            corpus.transaction.execute(
                "UPDATE instance_settings
                 SET corpus_generation = corpus_generation + 1, updated_at = ?1
                 WHERE singleton = 1",
                [unix_now()],
            )?;
        }
        corpus.transaction.commit()?;
        Ok(value)
    }

    /// Run `f` inside one immediate transaction that is not a corpus write.
    ///
    /// Session, tag and settings writes must use `write_tx`: it commits or rolls
    /// back as one unit and never touches `instance_settings.corpus_generation`.
    /// [`Db::write`] is reserved for corpus changes. Any error rolls the whole
    /// transaction back.
    pub fn write_tx<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut writer = self.lock_writer()?;
        let connection: &mut Connection = &mut writer;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&transaction)?;
        transaction.commit()?;
        Ok(value)
    }

    fn inspect_writer<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let mut writer = self.lock_writer()?;
        let transaction = writer.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&transaction)?;
        transaction.rollback()?;
        Ok(value)
    }

    /// Schema version recorded in `instance_settings`, `0` when the schema is
    /// not installed yet.
    pub fn schema_version(&self) -> Result<i64> {
        self.read(|connection| {
            if !migrations::table_exists(connection, "instance_settings")? {
                return Ok(0);
            }
            let version = connection
                .query_row(
                    "SELECT schema_version FROM instance_settings WHERE singleton = 1",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            Ok(version.unwrap_or(0))
        })
    }

    /// Unique instance identifier of this database, generated by the initial
    /// migration. The AEAD associated data of ADR-0008 is bound to it.
    pub fn instance_id(&self) -> Result<String> {
        self.read(|connection| {
            if !migrations::table_exists(connection, "instance_settings")? {
                return Err(AppError::migration(
                    "instance id requires the current schema; run `arxide db migrate`",
                ));
            }
            connection
                .query_row(
                    "SELECT instance_id FROM instance_settings WHERE singleton = 1",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .map_err(|err| match err {
                    rusqlite::Error::QueryReturnedNoRows => {
                        AppError::migration("instance_settings row is missing")
                    }
                    other => AppError::database("read instance id", other),
                })
        })
    }

    /// Current corpus generation recorded in `instance_settings`.
    pub fn corpus_generation(&self) -> Result<i64> {
        self.read(read_corpus_generation)
    }

    /// Apply every pending migration of the default migration set.
    pub fn migrate(&self) -> Result<ApplyReport> {
        self.migrate_with(&migrations::default_set()?)
    }

    /// Apply every pending migration of `set`.
    pub fn migrate_with(&self, set: &MigrationSet) -> Result<ApplyReport> {
        self.with_writer(|connection| migrations::apply(connection, set))
    }

    /// Compare the recorded schema state with the default migration set.
    pub fn check_migrations(&self) -> Result<MigrationStatus> {
        self.check_migrations_with(&migrations::default_set()?)
    }

    /// Compare the recorded schema state with `set`. Read-only.
    pub fn check_migrations_with(&self, set: &MigrationSet) -> Result<MigrationStatus> {
        self.read(|connection| migrations::check(connection, set))
    }

    /// Run the startup and readiness checks.
    pub fn health(&self) -> Result<HealthReport> {
        let mut details = Vec::new();

        let status = self.check_migrations()?;
        let schema_current = status.is_clean();
        details.push(format!(
            "schema_version={} latest={}",
            status.current_version, status.latest_version
        ));

        let fts5_compiled = self.read(|connection| {
            let count: i64 = connection.query_row(
                "SELECT count(*) FROM pragma_compile_options
                 WHERE compile_options = 'ENABLE_FTS5'",
                [],
                |row| row.get(0),
            )?;
            Ok(count > 0)
        })?;
        let paper_fts_present =
            self.read(|connection| migrations::table_exists(connection, "paper_fts"))?;
        let paper_fts_queryable = self
            .read(|connection| {
                let count: i64 =
                    connection.query_row("SELECT count(*) FROM paper_fts", [], |row| row.get(0))?;
                Ok(count)
            })
            .is_ok();
        let fts5_available = fts5_compiled && paper_fts_present && paper_fts_queryable;
        details.push(format!(
            "fts5_compiled={fts5_compiled} paper_fts_present={paper_fts_present} paper_fts_queryable={paper_fts_queryable}"
        ));

        let writer_foreign_keys =
            self.with_writer(|connection| pragma_flag(connection, "foreign_keys"))?;
        let reader_foreign_keys =
            self.read(|connection| pragma_flag(connection, "foreign_keys"))?;
        let foreign_keys_on = writer_foreign_keys && reader_foreign_keys;
        details.push(format!(
            "foreign_keys writer={writer_foreign_keys} reader={reader_foreign_keys}"
        ));

        let journal_mode = self.read(|connection| {
            let mode: String =
                connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
            Ok(mode)
        })?;
        details.push(format!("journal_mode={journal_mode}"));

        let (writable, write_detail) = self.probe_writable();
        details.push(write_detail);

        if let Ok(generation) = self.read(read_corpus_generation) {
            details.push(format!("corpus_generation={generation}"));
        }

        Ok(HealthReport {
            schema_current,
            fts5_available,
            foreign_keys_on,
            writable,
            details,
        })
    }

    fn probe_writable(&self) -> (bool, String) {
        let probe = self.with_writer(|connection| {
            let user_version: i64 =
                connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
            let transaction =
                connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            transaction.pragma_update(None, "user_version", user_version)?;
            transaction.rollback()?;
            Ok(())
        });
        match probe {
            Ok(()) => (true, "write_probe=ok".to_string()),
            Err(err) => (false, format!("write_probe=failed ({})", err.detail())),
        }
    }

    fn lock_writer(&self) -> Result<MutexGuard<'_, Connection>> {
        if self.read_only {
            return Err(AppError::validation(
                "database handle is read-only; writes are refused",
            ));
        }
        self.writer
            .lock()
            .map_err(|_| AppError::internal("writer connection mutex is poisoned"))
    }

    fn with_writer<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut guard = self.lock_writer()?;
        f(&mut guard)
    }
}

impl fmt::Debug for Db {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Db")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// Result of [`Db::health`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthReport {
    /// Recorded schema matches the migration set.
    pub schema_current: bool,
    /// FTS5 is compiled in and `paper_fts` is queryable.
    pub fts5_available: bool,
    /// Foreign key enforcement is on for the writer and the readers.
    pub foreign_keys_on: bool,
    /// A write transaction on the database succeeds.
    pub writable: bool,
    /// Human readable diagnostic lines, safe to log.
    pub details: Vec<String>,
}

impl HealthReport {
    /// Whether every check passed.
    pub fn is_healthy(&self) -> bool {
        self.schema_current && self.fts5_available && self.foreign_keys_on && self.writable
    }

    /// Turn every failed check into one explicit error.
    pub fn ensure_healthy(&self) -> Result<()> {
        let mut problems = Vec::new();
        if !self.schema_current {
            problems.push("schema version is not current; run `arxide db migrate`");
        }
        if !self.fts5_available {
            problems.push("SQLite FTS5 or the paper_fts index is unavailable");
        }
        if !self.foreign_keys_on {
            problems.push("foreign key enforcement is off");
        }
        if !self.writable {
            problems.push("database is not writable");
        }
        if problems.is_empty() {
            return Ok(());
        }
        Err(AppError::health(format!(
            "{} ({})",
            problems.join("; "),
            self.details.join(" | ")
        )))
    }
}

/// Check that the directories required at startup exist.
pub fn ensure_required_directories(config: &Config) -> Result<()> {
    let database_directory = config
        .database_path
        .parent()
        .map(Path::to_path_buf)
        .filter(|dir| !dir.as_os_str().is_empty());
    for directory in [Some(config.data_dir.clone()), database_directory]
        .into_iter()
        .flatten()
    {
        if !directory.is_dir() {
            return Err(AppError::health(format!(
                "required directory is missing: {}",
                directory.display()
            )));
        }
    }
    Ok(())
}

/// One corpus write transaction.
///
/// The generation is read when the transaction starts; a successful commit
/// publishes `corpus_generation() + 1`.
pub struct CorpusTx<'a> {
    transaction: Transaction<'a>,
    generation: i64,
    authors: HashMap<(String, String), i64>,
    categories: HashMap<String, i64>,
}

impl CorpusTx<'_> {
    /// Corpus generation this transaction is based on.
    pub fn corpus_generation(&self) -> i64 {
        self.generation
    }

    /// The transaction as a connection, for statements the corpus helpers do
    /// not cover.
    pub fn connection(&self) -> &Connection {
        &self.transaction
    }

    /// Insert or update one paper together with its authors, categories and
    /// FTS document. Existing tag relations are preserved.
    pub fn upsert_paper(&mut self, paper: &PaperInput) -> Result<i64> {
        let existing: Option<i64> = self
            .transaction
            .query_row(
                "SELECT paper_id FROM papers WHERE arxiv_id = ?1",
                [&paper.arxiv_id],
                |row| row.get(0),
            )
            .optional()?;
        self.write_paper(paper, existing)
    }

    /// Insert or update a paper and record whether its TF-IDF input changed.
    pub(crate) fn upsert_paper_with_feature_change(&mut self, paper: &PaperInput) -> Result<bool> {
        let previous = self
            .transaction
            .prepare_cached("SELECT paper_id, title, abstract FROM papers WHERE arxiv_id = ?1")?
            .query_row([&paper.arxiv_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .optional()?;
        let (paper_id, features_changed) = match previous {
            None => (None, true),
            Some((paper_id, title, abstract_text)) => {
                let changed = title != paper.title
                    || abstract_text != paper.abstract_text
                    || fts::author_names(&self.transaction, paper_id)? != paper.authors;
                (Some(paper_id), changed)
            }
        };
        self.write_paper(paper, paper_id)?;
        Ok(features_changed)
    }

    fn write_paper(&mut self, paper: &PaperInput, existing: Option<i64>) -> Result<i64> {
        validate_paper(paper)?;
        let paper_id = match existing {
            Some(paper_id) => {
                self.transaction.execute(
                    "UPDATE papers
                     SET version = ?2, title = ?3, abstract = ?4, submitted_at = ?5,
                         updated_at = ?6, abs_url = ?7, pdf_url = ?8
                     WHERE paper_id = ?1",
                    params![
                        paper_id,
                        paper.version,
                        paper.title,
                        paper.abstract_text,
                        paper.submitted_at,
                        paper.updated_at,
                        paper.abs_url,
                        paper.pdf_url
                    ],
                )?;
                paper_id
            }
            None => {
                self.transaction.execute(
                    "INSERT INTO papers
                        (arxiv_id, version, title, abstract, submitted_at, updated_at, abs_url, pdf_url)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        paper.arxiv_id,
                        paper.version,
                        paper.title,
                        paper.abstract_text,
                        paper.submitted_at,
                        paper.updated_at,
                        paper.abs_url,
                        paper.pdf_url
                    ],
                )?;
                self.transaction.last_insert_rowid()
            }
        };

        self.transaction
            .execute("DELETE FROM paper_authors WHERE paper_id = ?1", [paper_id])?;
        self.transaction.execute(
            "DELETE FROM paper_categories WHERE paper_id = ?1",
            [paper_id],
        )?;

        for (position, display_name) in paper.authors.iter().enumerate() {
            let author_id = self.author_id(display_name)?;
            self.transaction.execute(
                "INSERT INTO paper_authors (paper_id, position, author_id)
                 VALUES (?1, ?2, ?3)",
                params![paper_id, position as i64, author_id],
            )?;
        }

        for category in &paper.categories {
            let category_id = self.category_id(category)?;
            self.transaction.execute(
                "INSERT INTO paper_categories (paper_id, category_id, is_primary)
                 VALUES (?1, ?2, ?3)",
                params![paper_id, category_id, i64::from(category.is_primary)],
            )?;
        }

        self.rewrite_fts_doc(paper_id)?;
        Ok(paper_id)
    }

    /// Delete one paper. Relations cascade and the FTS document is removed.
    /// Deleting an unknown paper is a no-op.
    pub fn delete_paper(&mut self, paper_id: i64) -> Result<()> {
        self.transaction
            .execute("DELETE FROM paper_fts WHERE rowid = ?1", [paper_id])?;
        self.transaction
            .execute("DELETE FROM papers WHERE paper_id = ?1", [paper_id])?;
        Ok(())
    }

    /// Rewrite the FTS document of `paper_id` from the source tables.
    pub fn rewrite_fts_doc(&mut self, paper_id: i64) -> Result<()> {
        fts::rewrite_document(&self.transaction, paper_id)
    }

    fn author_id(&mut self, display_name: &str) -> Result<i64> {
        let search_name = normalize_author_name(display_name);
        let key = (display_name.to_string(), search_name.clone());
        if let Some(author_id) = self.authors.get(&key) {
            return Ok(*author_id);
        }
        let existing: Option<i64> = self
            .transaction
            .query_row(
                "SELECT author_id FROM authors
                 WHERE display_name = ?1 AND search_name = ?2
                 ORDER BY author_id LIMIT 1",
                params![display_name, search_name],
                |row| row.get(0),
            )
            .optional()?;
        let author_id = match existing {
            Some(author_id) => author_id,
            None => {
                self.transaction.execute(
                    "INSERT INTO authors (display_name, search_name) VALUES (?1, ?2)",
                    params![display_name, search_name],
                )?;
                self.transaction.last_insert_rowid()
            }
        };
        self.authors.insert(key, author_id);
        Ok(author_id)
    }

    fn category_id(&mut self, category: &CategoryInput) -> Result<i64> {
        if let Some(category_id) = self.categories.get(&category.code) {
            return Ok(*category_id);
        }
        let name = category
            .name
            .clone()
            .unwrap_or_else(|| category.code.clone());
        self.transaction.execute(
            "INSERT INTO categories (code, name) VALUES (?1, ?2)
             ON CONFLICT (code) DO NOTHING",
            params![category.code, name],
        )?;
        let category_id: i64 = self.transaction.query_row(
            "SELECT category_id FROM categories WHERE code = ?1",
            [&category.code],
            |row| row.get(0),
        )?;
        self.categories.insert(category.code.clone(), category_id);
        Ok(category_id)
    }
}

/// Bound how many blocking database or model jobs run at the same time.
#[derive(Clone)]
pub struct BlockingGate {
    semaphore: Arc<Semaphore>,
}

impl BlockingGate {
    /// Create a gate that allows `permits` concurrent blocking jobs. A value
    /// below one is treated as one.
    pub fn new(permits: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(permits.max(1))),
        }
    }

    /// Run `f` on the blocking pool while holding a permit.
    pub async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| AppError::internal("blocking gate semaphore is closed"))?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            f()
        })
        .await
        .map_err(|err| AppError::internal(format!("blocking task failed: {err}")))?
    }
}

/// Exclusive advisory locks for a serving data directory and its database.
pub struct InstanceLock {
    inner: FileLock,
    database: Option<FileLock>,
}

impl InstanceLock {
    /// Take the instance lock. A second acquire while the lock is held fails
    /// with [`AppError::Lock`].
    pub fn acquire(data_dir: &Path) -> Result<Self> {
        Ok(Self {
            inner: FileLock::acquire(data_dir, INSTANCE_LOCK_FILE)?,
            database: None,
        })
    }

    /// Lock the serving data directory and a sidecar next to the canonical database.
    pub(crate) fn acquire_for_database(data_dir: &Path, database_path: &Path) -> Result<Self> {
        let mut locks = Self::acquire(data_dir)?;
        let path = match database_path.canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let file = database_path
                    .file_name()
                    .ok_or_else(|| AppError::config("DATABASE_PATH needs a file name"))?;
                let parent = database_path
                    .parent()
                    .filter(|path| !path.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
                parent
                    .canonicalize()
                    .map_err(|error| AppError::io("resolve database directory", error))?
                    .join(file)
            }
            Err(error) => return Err(AppError::io("resolve database path", error)),
        };
        let mut name = path.into_os_string();
        name.push(".serve.lock");
        locks.database = Some(FileLock::at_path(PathBuf::from(name))?);
        Ok(locks)
    }

    /// Path of the lock file.
    pub fn path(&self) -> &Path {
        &self.inner.path
    }
}

impl fmt::Debug for InstanceLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstanceLock")
            .field("path", &self.inner.path)
            .finish()
    }
}

/// Long running CLI tasks that must not run twice at the same time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskLockKind {
    /// `arxide fetch`.
    Fetch,
    /// `arxide features build`.
    Features,
    /// `arxide db import`.
    Import,
}

impl TaskLockKind {
    /// Lock file name inside the data directory.
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Fetch => "fetch.lock",
            Self::Features => "features.lock",
            Self::Import => "import.lock",
        }
    }
}

/// Exclusive advisory task lock, for example `<data_dir>/fetch.lock`.
pub struct TaskLock {
    inner: FileLock,
}

impl TaskLock {
    /// Take the task lock for `kind`.
    pub fn acquire(data_dir: &Path, kind: TaskLockKind) -> Result<Self> {
        Ok(Self {
            inner: FileLock::acquire(data_dir, kind.file_name())?,
        })
    }

    /// Path of the lock file.
    pub fn path(&self) -> &Path {
        &self.inner.path
    }
}

impl fmt::Debug for TaskLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskLock")
            .field("path", &self.inner.path)
            .finish()
    }
}

struct FileLock {
    file: File,
    path: PathBuf,
}

impl FileLock {
    fn acquire(data_dir: &Path, file_name: &str) -> Result<Self> {
        if !data_dir.is_dir() {
            return Err(AppError::lock(format!(
                "data directory does not exist: {}",
                data_dir.display()
            )));
        }
        Self::at_path(data_dir.join(file_name))
    }

    fn at_path(path: PathBuf) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|err| AppError::io(format!("open lock file {}", path.display()), err))?;
        file.try_lock_exclusive().map_err(|err| {
            AppError::lock(format!("{} is already locked: {err}", path.display()))
        })?;
        Ok(Self { file, path })
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

struct ReaderPool {
    idle: Mutex<Vec<Connection>>,
    available: Condvar,
}

impl ReaderPool {
    fn new(path: &Path, size: usize, open: fn(&Path) -> Result<Connection>) -> Result<Self> {
        let mut idle = Vec::with_capacity(size);
        for _ in 0..size {
            idle.push(open(path)?);
        }
        Ok(Self {
            idle: Mutex::new(idle),
            available: Condvar::new(),
        })
    }

    fn checkout(&self) -> Result<PooledConnection<'_>> {
        let mut idle = self
            .idle
            .lock()
            .map_err(|_| AppError::internal("reader pool mutex is poisoned"))?;
        loop {
            if let Some(connection) = idle.pop() {
                return Ok(PooledConnection {
                    pool: self,
                    connection: Some(connection),
                });
            }
            idle = self
                .available
                .wait(idle)
                .map_err(|_| AppError::internal("reader pool mutex is poisoned"))?;
        }
    }
}

struct PooledConnection<'a> {
    pool: &'a ReaderPool,
    connection: Option<Connection>,
}

impl PooledConnection<'_> {
    fn connection(&self) -> &Connection {
        match self.connection {
            Some(ref connection) => connection,
            None => unreachable!("a pooled connection is only taken on drop"),
        }
    }
}

impl Drop for PooledConnection<'_> {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take()
            && let Ok(mut idle) = self.pool.idle.lock()
        {
            idle.push(connection);
            self.pool.available.notify_one();
        }
    }
}

fn configure(connection: &Connection) -> Result<()> {
    connection.execute_batch(CONNECTION_PRAGMAS)?;
    let journal_mode: String =
        connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(AppError::health(format!(
            "SQLite journal_mode is `{journal_mode}`, expected `wal`"
        )));
    }
    if !pragma_flag(connection, "foreign_keys")? {
        return Err(AppError::health(
            "SQLite foreign key enforcement could not be enabled",
        ));
    }
    Ok(())
}

fn open_connection(path: &Path) -> Result<Connection> {
    let connection = Connection::open(path)?;
    configure(&connection)?;
    Ok(connection)
}

fn open_read_only_connection(path: &Path) -> Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.execute_batch(READ_ONLY_PRAGMAS)?;
    let journal_mode: String =
        connection.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(AppError::health(format!(
            "SQLite journal_mode is `{journal_mode}`, expected `wal`"
        )));
    }
    if !pragma_flag(&connection, "foreign_keys")? {
        return Err(AppError::health(
            "SQLite foreign key enforcement could not be enabled",
        ));
    }
    Ok(connection)
}

fn pragma_flag(connection: &Connection, name: &str) -> Result<bool> {
    let value: i64 = connection.pragma_query_value(None, name, |row| row.get(0))?;
    Ok(value != 0)
}

fn read_snapshot<T>(
    connection: &Connection,
    f: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    let transaction = connection.unchecked_transaction()?;
    let value = f(&transaction)?;
    transaction.commit()?;
    Ok(value)
}

pub(crate) fn read_corpus_generation(connection: &Connection) -> Result<i64> {
    if !migrations::table_exists(connection, "instance_settings")? {
        return Err(AppError::migration(
            "corpus writes require the current schema; run `arxide db migrate`",
        ));
    }
    connection
        .query_row(
            "SELECT corpus_generation FROM instance_settings WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .map_err(|err| match err {
            rusqlite::Error::QueryReturnedNoRows => {
                AppError::migration("instance_settings row is missing")
            }
            other => AppError::database("read corpus generation", other),
        })
}

fn validate_paper(paper: &PaperInput) -> Result<()> {
    if paper.arxiv_id.trim().is_empty() {
        return Err(AppError::validation("paper arxiv_id must not be empty"));
    }
    let mut seen: Vec<&str> = Vec::new();
    for category in &paper.categories {
        if category.code.trim().is_empty() {
            return Err(AppError::validation(format!(
                "paper {} has an empty category code",
                paper.arxiv_id
            )));
        }
        if seen.contains(&category.code.as_str()) {
            return Err(AppError::validation(format!(
                "paper {} repeats category {}",
                paper.arxiv_id, category.code
            )));
        }
        seen.push(category.code.as_str());
    }
    Ok(())
}

fn normalize_author_name(display_name: &str) -> String {
    display_name.trim().to_lowercase()
}

pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}
