//! Publish verified, immutable feature files behind a SQLite generation pointer.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use tokio::sync::watch;

use crate::db::{Db, TaskLock, TaskLockKind, unix_now};
use crate::{AppError, Result};

use super::format::{self, FileStamp};
use super::tfidf::{self, FeatureParameters, Features};

const KIND: &str = "tfidf";
const PROBE_INTERVAL: Duration = Duration::from_secs(2);
const VERIFY_INTERVAL: Duration = Duration::from_secs(30);

/// A feature build either published, verified the current file, or lost a
/// generation race. A superseded build leaves the previous pointer intact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildStatus {
    Built,
    Current,
    Superseded,
}

#[derive(Debug, Serialize)]
pub struct BuildReport {
    pub status: BuildStatus,
    pub generation: i64,
    pub format_version: u32,
    pub papers: usize,
    pub terms: usize,
    pub nonzero: usize,
    pub bytes: u64,
}

impl BuildReport {
    pub fn exit_code(&self) -> u8 {
        u8::from(self.status == BuildStatus::Superseded)
    }
}

pub fn build_features(db: &Db, data_dir: &Path) -> Result<BuildReport> {
    ArtifactStore::new(data_dir).maintain(db)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct Pointer {
    pub name: String,
    pub checksum: String,
    pub format_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Head {
    pub instance: String,
    pub generation: i64,
    pub pointer: Option<Pointer>,
}

impl Head {
    pub fn read(connection: &Connection) -> Result<Self> {
        let (instance, generation) = corpus_identity(connection)?;
        let pointer = connection
            .prepare_cached(
                "SELECT path, checksum, format_version FROM derived_artifacts
                 WHERE kind = ?1 AND generation = ?2",
            )?
            .query_row(params![KIND, generation], |row| {
                let version: i64 = row.get(2)?;
                Ok(Pointer {
                    name: row.get(0)?,
                    checksum: row.get(1)?,
                    // Versions outside u32 are incompatible and get rebuilt.
                    format_version: u32::try_from(version).unwrap_or(0),
                })
            })
            .optional()?;
        Ok(Self {
            instance,
            generation,
            pointer,
        })
    }

    fn filename_prefix(&self) -> String {
        format!("{KIND}-{}-", self.instance)
    }

    fn matches_filename(&self, filename: &str) -> bool {
        owned_filename(filename, &self.filename_prefix())
            .is_some_and(|(generation, temporary)| generation == self.generation && !temporary)
    }
}

fn corpus_identity(connection: &Connection) -> Result<(String, i64)> {
    let (instance, generation): (String, i64) = connection.query_row(
        "SELECT instance_id, corpus_generation FROM instance_settings WHERE singleton = 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if !is_hex(&instance, 32) || generation < 0 {
        return Err(AppError::migration(
            "database instance identity or corpus generation is invalid",
        ));
    }
    Ok((instance, generation))
}

pub(super) struct Artifact {
    pub head: Head,
    pub features: Features,
}

impl Artifact {
    fn report(&self, status: BuildStatus, bytes: u64) -> BuildReport {
        BuildReport {
            status,
            generation: self.head.generation,
            format_version: format::VERSION,
            papers: self.features.paper_ids.len(),
            terms: self.features.terms.len(),
            nonzero: self.features.values.len(),
            bytes,
        }
    }
}

#[derive(Clone)]
struct Loaded {
    artifact: Arc<Artifact>,
    stamp: FileStamp,
    verified: Instant,
}

enum State {
    Pending,
    Invalid(Head),
    Ready(Loaded),
}

pub(super) enum Available {
    Pending,
    Invalid,
    Ready(Arc<Artifact>),
}

pub(super) struct ArtifactStore {
    data_dir: PathBuf,
    state: RwLock<State>,
}

impl ArtifactStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            state: RwLock::new(State::Pending),
        }
    }

    pub fn get(&self, head: &Head) -> Result<Available> {
        let state = self.state.read().map_err(|_| state_poisoned())?;
        Ok(match &*state {
            State::Ready(loaded) if &loaded.artifact.head == head => {
                Available::Ready(Arc::clone(&loaded.artifact))
            }
            State::Invalid(invalid) if invalid == head => Available::Invalid,
            _ => Available::Pending,
        })
    }

    pub fn load_only(&self, db: &Db) -> Result<()> {
        let _lock = TaskLock::acquire(&self.data_dir, TaskLockKind::Features)?;
        let head = db.read_dedicated_snapshot(Head::read)?;
        if self.load_current(&head)?.is_some() {
            Ok(())
        } else {
            Err(AppError::validation(
                "build the current TF-IDF file with `arxide features build`",
            ))
        }
    }

    /// Verify a persisted generation for a read-only digest snapshot.
    pub(super) fn load_snapshot(&self, head: &Head) -> Result<Available> {
        self.load_current(head)?;
        self.get(head)
    }

    pub async fn run(self: Arc<Self>, db: Arc<Db>, mut stop: watch::Receiver<bool>) {
        let mut ticker = tokio::time::interval(PROBE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                _ = ticker.tick() => {}
            }
            let store = Arc::clone(&self);
            let db = Arc::clone(&db);
            match tokio::task::spawn_blocking(move || store.maintain(&db)).await {
                Ok(Ok(report)) => {
                    if report.status == BuildStatus::Built {
                        tracing::info!(
                            generation = report.generation,
                            papers = report.papers,
                            terms = report.terms,
                            "published TF-IDF features"
                        );
                    }
                }
                Ok(Err(AppError::Lock { .. })) => {}
                Ok(Err(error)) => {
                    tracing::warn!(error.code = error.code(), "TF-IDF maintenance failed")
                }
                Err(_) => tracing::error!("TF-IDF maintenance task failed"),
            }
        }
    }

    fn maintain(&self, db: &Db) -> Result<BuildReport> {
        self.maintain_with(db, || Ok(()))
    }

    fn maintain_with(
        &self,
        db: &Db,
        before_publish: impl FnOnce() -> Result<()>,
    ) -> Result<BuildReport> {
        let _lock = TaskLock::acquire(&self.data_dir, TaskLockKind::Features)?;
        let head = db.read_dedicated_snapshot(Head::read)?;
        self.cleanup(db, &head);
        if let Some(loaded) = self.load_current(&head)? {
            let latest = db.read_dedicated_snapshot(Head::read)?;
            let status = if latest == head {
                BuildStatus::Current
            } else {
                BuildStatus::Superseded
            };
            return Ok(loaded.artifact.report(status, loaded.stamp.bytes));
        }

        // The generation and TF-IDF input are read from this same snapshot.
        let (mut head, builder) = db.read_dedicated_snapshot(|connection| {
            let head = Head::read(connection)?;
            Ok((head, tfidf::read_counts(connection)?))
        })?;
        let features = builder.finish(FeatureParameters::default());
        let directory = self.directory();
        fs::create_dir_all(&directory)
            .map_err(|error| AppError::io("create feature directory", error))?;
        ensure_directory(&directory)
            .map_err(|error| AppError::io("check feature directory", error))?;
        let (filename, temporary, mut file) = open_temporary(&directory, &head)?;
        let checksum = format::write(&mut file, head.generation, &features)
            .map_err(|error| AppError::io("write temporary TF-IDF file", error))?;
        drop(file);
        drop(features);
        let (features, stamp) = format::load(&temporary.0, head.generation, &checksum)
            .map_err(|error| AppError::io("verify temporary TF-IDF file", error))?;

        let destination = directory.join(&filename);
        // Name generation and this rename run under the same task lock.
        fs::rename(&temporary.0, destination)
            .map_err(|error| AppError::io("rename verified TF-IDF file", error))?;
        head.pointer = Some(Pointer {
            name: filename,
            checksum,
            format_version: format::VERSION,
        });
        let artifact = Arc::new(Artifact { head, features });

        // A failure here may leave an unreferenced file. The next lock holder
        // compares all names with SQLite before deleting it.
        #[cfg(unix)]
        File::open(&directory)
            .and_then(|file| file.sync_all())
            .map_err(|error| AppError::io("sync feature directory", error))?;
        before_publish()?;
        let switched = publish(db, &artifact.head)?;
        let status = if switched {
            self.set_state(State::Ready(Loaded {
                artifact: Arc::clone(&artifact),
                stamp,
                verified: Instant::now(),
            }))?;
            BuildStatus::Built
        } else {
            BuildStatus::Superseded
        };
        self.cleanup(db, &artifact.head);
        Ok(artifact.report(status, stamp.bytes))
    }

    fn load_current(&self, head: &Head) -> Result<Option<Loaded>> {
        let Some(pointer) = &head.pointer else {
            self.set_state(State::Pending)?;
            return Ok(None);
        };
        let cached = {
            let state = self.state.read().map_err(|_| state_poisoned())?;
            match &*state {
                State::Ready(loaded) if &loaded.artifact.head == head => Some(loaded.clone()),
                _ => None,
            }
        };
        if cached.is_none() {
            self.set_state(State::Pending)?;
        }
        let result = self.verify(head, pointer, cached);
        match result {
            Ok(loaded) => {
                self.set_state(State::Ready(loaded.clone()))?;
                Ok(Some(loaded))
            }
            Err(error) => {
                self.set_state(State::Invalid(head.clone()))?;
                tracing::warn!(generation = head.generation, category = ?error.kind(), "TF-IDF file rejected");
                Ok(None)
            }
        }
    }

    fn verify(&self, head: &Head, pointer: &Pointer, cached: Option<Loaded>) -> io::Result<Loaded> {
        if pointer.format_version != format::VERSION
            || !head.matches_filename(&pointer.name)
            || !is_hex(&pointer.checksum, 64)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid TF-IDF pointer",
            ));
        }
        let directory = self.directory();
        ensure_directory(&directory)?;
        let path = directory.join(&pointer.name);
        if let Some(cached) = cached {
            if FileStamp::read(&path)? == cached.stamp
                && cached.verified.elapsed() < VERIFY_INTERVAL
            {
                return Ok(cached);
            }
            let stamp = format::recheck(&path, &pointer.checksum)?;
            return Ok(Loaded {
                stamp,
                verified: Instant::now(),
                ..cached
            });
        }
        let (features, stamp) = format::load(&path, head.generation, &pointer.checksum)?;
        let artifact = Arc::new(Artifact {
            head: head.clone(),
            features,
        });
        Ok(Loaded {
            artifact,
            stamp,
            verified: Instant::now(),
        })
    }

    fn set_state(&self, state: State) -> Result<()> {
        // Dropping a large old matrix does not hold the state lock.
        let previous = std::mem::replace(
            &mut *self.state.write().map_err(|_| state_poisoned())?,
            state,
        );
        drop(previous);
        Ok(())
    }

    fn directory(&self) -> PathBuf {
        self.data_dir.join("features")
    }

    fn cleanup(&self, db: &Db, head: &Head) {
        let result = (|| {
            let directory = self.directory();
            match ensure_directory(&directory) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error.into()),
            }
            let referenced = db.read_dedicated_snapshot(|connection| {
                let mut statement =
                    connection.prepare("SELECT path FROM derived_artifacts WHERE kind = ?1")?;
                let paths = statement.query_map([KIND], |row| row.get::<_, String>(0))?;
                Ok(paths.collect::<rusqlite::Result<HashSet<_>>>()?)
            })?;
            let prefix = head.filename_prefix();
            for entry in fs::read_dir(&directory)? {
                let entry = entry?;
                let name = entry.file_name();
                if let Some(name) = name.to_str()
                    && let Some((_, temporary)) = owned_filename(name, &prefix)
                    && (temporary || !referenced.contains(name))
                    && !entry.file_type()?.is_dir()
                {
                    fs::remove_file(entry.path())?;
                }
            }
            Ok::<_, AppError>(())
        })();
        if let Err(error) = result {
            tracing::warn!(
                error.code = error.code(),
                "could not clean old TF-IDF files"
            );
        }
    }
}

fn publish(db: &Db, head: &Head) -> Result<bool> {
    let pointer = head
        .pointer
        .as_ref()
        .ok_or_else(|| AppError::internal("TF-IDF pointer missing before publication"))?;
    db.write_tx(|connection| {
        if corpus_identity(connection)? != (head.instance.clone(), head.generation) {
            return Ok(false);
        }
        connection.execute(
            "INSERT INTO derived_artifacts (kind, generation, path, checksum, created_at, format_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(kind, generation) DO UPDATE SET path = excluded.path,
                 checksum = excluded.checksum, created_at = excluded.created_at, format_version = excluded.format_version",
            params![KIND, head.generation, pointer.name, pointer.checksum, unix_now(), pointer.format_version],
        )?;
        connection.execute("DELETE FROM derived_artifacts WHERE kind = ?1 AND generation <> ?2", params![KIND, head.generation])?;
        Ok(true)
    })
}

struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn open_temporary(directory: &Path, head: &Head) -> Result<(String, Temporary, File)> {
    let mut random = [0; 16];
    getrandom::fill(&mut random)
        .map_err(|error| AppError::internal(format!("generate TF-IDF filename: {error}")))?;
    let nonce = u128::from_le_bytes(random);
    let stem = format!("{}{}-{nonce:032x}", head.filename_prefix(), head.generation);
    let filename = format!("{stem}.bin");
    if directory.join(&filename).symlink_metadata().is_ok() {
        return Err(AppError::internal("TF-IDF output name already exists"));
    }
    let temporary = directory.join(format!("{stem}.tmp"));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| AppError::io("create temporary TF-IDF file", error))?;
    Ok((filename, Temporary(temporary), file))
}

fn owned_filename(name: &str, prefix: &str) -> Option<(i64, bool)> {
    let (stem, extension) = name.strip_prefix(prefix)?.rsplit_once('.')?;
    let (generation, nonce) = stem.split_once('-')?;
    let number = generation.parse::<i64>().ok()?;
    if number < 0 || number.to_string() != generation || !is_hex(nonce, 32) {
        return None;
    }
    match extension {
        "bin" => Some((number, false)),
        "tmp" => Some((number, true)),
        _ => None,
    }
}

fn is_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn ensure_directory(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "feature directory must be a regular directory",
        ))
    }
}

fn state_poisoned() -> AppError {
    AppError::internal("TF-IDF state lock is poisoned")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::PaperInput;

    fn setup() -> (tempfile::TempDir, Db, ArtifactStore) {
        let directory = tempfile::tempdir().unwrap();
        let db = Db::open_path(&directory.path().join("features.db"), 1).unwrap();
        db.migrate().unwrap();
        let store = ArtifactStore::new(directory.path());
        (directory, db, store)
    }

    fn add_paper(db: &Db, index: i64) {
        let id = format!("2401.{index:05}");
        db.write(|transaction| {
            transaction.upsert_paper(&PaperInput {
                arxiv_id: id.clone(),
                version: 1,
                title: "Stochastic proof".to_owned(),
                abstract_text: "Subgradient optimization".to_owned(),
                submitted_at: 0,
                updated_at: 1,
                abs_url: format!("https://arxiv.org/abs/{id}v1"),
                pdf_url: format!("https://arxiv.org/pdf/{id}v1"),
                authors: Vec::new(),
                categories: Vec::new(),
            })?;
            Ok(())
        })
        .unwrap();
    }

    fn head(db: &Db) -> Head {
        db.read_snapshot(Head::read).unwrap()
    }

    fn files(store: &ArtifactStore) -> HashSet<String> {
        fs::read_dir(store.directory())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn generation_race_and_publish_failure_leave_the_previous_artifact_intact() {
        let (_directory, db, store) = setup();
        let first = store.maintain(&db).unwrap();
        assert_eq!(first.status, BuildStatus::Built);
        assert_eq!(first.papers, 0);
        let old = head(&db);
        let Available::Ready(retained) = store.get(&old).unwrap() else {
            panic!("initial features")
        };
        let old_name = old.pointer.as_ref().unwrap().name.clone();
        add_paper(&db, 1);
        let race = store
            .maintain_with(&db, || {
                add_paper(&db, 2);
                Ok(())
            })
            .unwrap();
        assert_eq!(race.status, BuildStatus::Superseded);
        assert_eq!(race.exit_code(), 1);
        assert_eq!(race.generation, 1);
        let latest = head(&db);
        assert_eq!(latest.generation, 2);
        assert!(latest.pointer.is_none());
        assert!(matches!(store.get(&latest).unwrap(), Available::Pending));
        assert_eq!(files(&store), HashSet::from([old_name.clone()]));

        db.write_tx(|connection| {
            connection.execute_batch(
                "CREATE TRIGGER failing_feature_publish BEFORE INSERT ON derived_artifacts
                 BEGIN SELECT RAISE(ABORT, 'injected TF-IDF publication failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
        assert!(matches!(
            store.maintain(&db),
            Err(AppError::Database { .. })
        ));
        assert!(head(&db).pointer.is_none());
        assert!(store.directory().join(&old_name).exists());
        db.write_tx(|connection| {
            connection.execute_batch("DROP TRIGGER failing_feature_publish")?;
            Ok(())
        })
        .unwrap();
        let next = store.maintain(&db).unwrap();
        assert_eq!(next.status, BuildStatus::Built);
        assert_eq!((next.papers, next.terms, next.generation), (2, 0, 2));
        assert_eq!(
            files(&store),
            HashSet::from([head(&db).pointer.unwrap().name])
        );
        assert_eq!(retained.head, old);
        assert!(retained.features.paper_ids.is_empty());
        assert_eq!(store.maintain(&db).unwrap().status, BuildStatus::Current);
    }

    #[test]
    fn same_generation_damage_and_incompatible_metadata_get_rebuilt() {
        let (directory, db, store) = setup();
        add_paper(&db, 1);
        assert_eq!(store.maintain(&db).unwrap().status, BuildStatus::Built);
        let original = head(&db);
        let Available::Ready(retained) = store.get(&original).unwrap() else {
            panic!("initial features")
        };
        let original_pointer = original.pointer.as_ref().unwrap();
        let path = store.directory().join(&original_pointer.name);
        fs::remove_file(&path).unwrap();
        let restart = ArtifactStore::new(directory.path());
        let missing = restart.maintain(&db).unwrap();
        assert_eq!(missing.status, BuildStatus::Built);
        assert_eq!(missing.generation, original.generation);
        let replacement = head(&db);
        let replacement_pointer = replacement.pointer.as_ref().unwrap();
        assert_ne!(replacement_pointer.name, original_pointer.name);
        assert_eq!(replacement_pointer.checksum, original_pointer.checksum);
        assert_eq!(retained.features.paper_ids, [1]);

        let path = restart.directory().join(&replacement_pointer.name);
        let mut damaged = fs::read(&path).unwrap();
        // Keep the length and file metadata matching the cache so that the
        // periodic streaming checksum, not the quick probe, catches the edit.
        let len = damaged.len();
        damaged[len - 1] ^= 1;
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, damaged).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        {
            let mut state = restart.state.write().unwrap();
            let State::Ready(loaded) = &mut *state else {
                panic!("loaded after rebuild")
            };
            assert_eq!(loaded.stamp, FileStamp::read(&path).unwrap());
            loaded.verified = Instant::now() - VERIFY_INTERVAL;
        }
        let regenerated = restart
            .maintain_with(&db, || {
                assert!(matches!(
                    restart.get(&replacement).unwrap(),
                    Available::Invalid
                ));
                Ok(())
            })
            .unwrap();
        assert_eq!(regenerated.status, BuildStatus::Built);
        assert_ne!(head(&db), replacement);
        assert!(!path.exists());

        let foreign = format!("tfidf-{}-1-{}.bin", "0".repeat(32), "1".repeat(32));
        let unrelated = directory.path().join("keep.txt");
        fs::write(restart.directory().join(&foreign), "another instance").unwrap();
        fs::write(&unrelated, "keep").unwrap();
        fs::write(
            restart.directory().join(format!(
                "{}1-{}.tmp",
                original.filename_prefix(),
                "9".repeat(32)
            )),
            "incomplete",
        )
        .unwrap();
        db.write_tx(|connection| {
            connection.execute(
                "UPDATE derived_artifacts SET path = '../keep.txt', format_version = 0",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        let recovered = restart.maintain(&db).unwrap();
        assert_eq!(recovered.status, BuildStatus::Built);
        assert_eq!(fs::read_to_string(unrelated).unwrap(), "keep");
        assert_eq!(
            files(&restart),
            HashSet::from([foreign, head(&db).pointer.unwrap().name])
        );
    }

    #[test]
    fn feature_lock_excludes_another_builder() {
        let (directory, db, store) = setup();
        let lock = TaskLock::acquire(directory.path(), TaskLockKind::Features).unwrap();
        assert!(matches!(store.maintain(&db), Err(AppError::Lock { .. })));
        assert!(head(&db).pointer.is_none());
        drop(lock);
        assert_eq!(store.maintain(&db).unwrap().status, BuildStatus::Built);
    }
}
