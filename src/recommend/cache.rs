//! An LRU of finished fits and one in-flight fit per key.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use crate::{AppError, Result};

use super::artifact::{Artifact, Pointer};
use super::svm::{self, Fit};

const CAPACITY: usize = 8;

#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) enum Scope {
    User(i64),
    Paper(i64),
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) struct Key {
    pub instance: String,
    pub generation: i64,
    pub pointer: Pointer,
    pub scope: Scope,
    pub tag_revision: i64,
    pub positives: Vec<i64>,
    pub c_bits: u64,
}

#[derive(Default)]
pub(super) struct ModelCache {
    fitting: Mutex<()>,
    entries: Mutex<Entries>,
}

#[derive(Default)]
struct Entries {
    in_flight: HashMap<Arc<Key>, Arc<Flight>>,
    ready: VecDeque<(Arc<Key>, Arc<Fit>)>,
}

#[derive(Default)]
struct Flight {
    result: Mutex<FlightResult>,
    finished: Condvar,
}

#[derive(Default)]
enum FlightResult {
    #[default]
    Waiting,
    Ready(Arc<Fit>),
    Failed,
}

impl Flight {
    fn wait(&self) -> Result<Arc<Fit>> {
        let result = lock(&self.result)?;
        let result = self
            .finished
            .wait_while(result, |result| matches!(result, FlightResult::Waiting))
            .map_err(|_| poisoned())?;
        match &*result {
            FlightResult::Ready(fit) => Ok(Arc::clone(fit)),
            _ => Err(AppError::internal("shared SVM fit failed")),
        }
    }
}

impl ModelCache {
    pub fn get(&self, key: Key, artifact: &Artifact) -> Result<Arc<Fit>> {
        self.get_or_fit(key, |key| {
            let began = std::time::Instant::now();
            let fit = svm::fit(
                &artifact.features,
                &key.positives,
                f64::from_bits(key.c_bits),
            );
            let status = fit
                .as_ref()
                .err()
                .map(|status| super::service::Status::from(*status).code())
                .unwrap_or("converged");
            tracing::info!(
                status,
                generation = key.generation,
                elapsed_ms = began.elapsed().as_millis(),
                "SVM fit finished"
            );
            Ok(fit)
        })
    }

    pub fn counts(&self, generation: i64) -> Result<(usize, usize)> {
        let entries = lock(&self.entries)?;
        let ready = entries
            .ready
            .iter()
            .filter(|(key, result)| key.generation == generation && result.is_ok())
            .count();
        let fitting = entries
            .in_flight
            .keys()
            .filter(|key| key.generation == generation)
            .count();
        Ok((ready, fitting))
    }

    fn get_or_fit(&self, key: Key, run: impl FnOnce(&Key) -> Result<Fit>) -> Result<Arc<Fit>> {
        let (key, flight) = {
            let mut entries = lock(&self.entries)?;
            if let Some(index) = entries.ready.iter().position(|(entry, _)| **entry == key) {
                let hit = entries.ready.remove(index).expect("position in ready LRU");
                let result = Arc::clone(&hit.1);
                entries.ready.push_back(hit);
                return Ok(result);
            }
            if let Some(flight) = entries.in_flight.get(&key).cloned() {
                drop(entries);
                return flight.wait();
            }
            let key = Arc::new(key);
            let flight = Arc::new(Flight::default());
            entries
                .in_flight
                .insert(Arc::clone(&key), Arc::clone(&flight));
            (key, flight)
        };

        let mut owner = FlightOwner {
            entries: &self.entries,
            key,
            flight,
        };
        // Only one CPU-intensive fit at a time. All callers are already in
        // the dedicated blocking pool gate, with no web DB permit held.
        let fit = {
            let _permit = lock(&self.fitting)?;
            Arc::new(run(&owner.key)?)
        };
        owner.complete(Arc::clone(&fit))?;
        Ok(fit)
    }
}

struct FlightOwner<'a> {
    entries: &'a Mutex<Entries>,
    key: Arc<Key>,
    flight: Arc<Flight>,
}

impl FlightOwner<'_> {
    fn complete(&mut self, fit: Arc<Fit>) -> Result<()> {
        {
            let mut entries = lock(self.entries)?;
            entries
                .ready
                .push_back((Arc::clone(&self.key), Arc::clone(&fit)));
            if entries.ready.len() > CAPACITY {
                entries.ready.pop_front();
            }
            entries.in_flight.remove(&self.key);
        }
        *lock(&self.flight.result)? = FlightResult::Ready(fit);
        self.flight.finished.notify_all();
        Ok(())
    }
}

impl Drop for FlightOwner<'_> {
    fn drop(&mut self) {
        let mut result = self
            .flight
            .result
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if matches!(*result, FlightResult::Waiting) {
            *result = FlightResult::Failed;
            self.flight.finished.notify_all();
            self.entries
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .in_flight
                .remove(&self.key);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    mutex.lock().map_err(|_| poisoned())
}

fn poisoned() -> AppError {
    AppError::internal("recommendation model cache lock is poisoned")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recommend::svm::FitStatus;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    fn key() -> Key {
        Key {
            instance: "test".to_owned(),
            generation: 2,
            pointer: Pointer {
                name: "test.bin".to_owned(),
                checksum: "identical".to_owned(),
                format_version: 1,
            },
            scope: Scope::User(1),
            tag_revision: 7,
            positives: vec![8, 9],
            c_bits: 0.01f64.to_bits(),
        }
    }

    #[test]
    fn simultaneous_same_key_requests_wait_for_one_fit() {
        let cache = ModelCache::default();
        let (entered_send, entered) = mpsc::channel();
        let (release, release_recv) = mpsc::channel();
        let timeout = Duration::from_secs(5);
        thread::scope(|scope| {
            let shared_cache = &cache;
            let owner = scope.spawn(move || {
                shared_cache
                    .get_or_fit(key(), |_| {
                        entered_send.send(()).unwrap();
                        release_recv.recv_timeout(timeout).unwrap();
                        Ok(Err(FitStatus::NoPositiveSamples))
                    })
                    .unwrap()
            });
            entered.recv_timeout(timeout).unwrap();
            let waiters: Vec<_> = (0..3)
                .map(|_| {
                    scope.spawn(|| {
                        cache
                            .get_or_fit(key(), |_| panic!("duplicate fit for the same key"))
                            .unwrap()
                    })
                })
                .collect();
            let deadline = Instant::now() + timeout;
            let arrived = loop {
                let count = cache
                    .entries
                    .lock()
                    .unwrap()
                    .in_flight
                    .get(&key())
                    .map(Arc::strong_count);
                if count == Some(5) || Instant::now() >= deadline {
                    break count;
                }
                thread::yield_now();
            };
            release.send(()).unwrap();
            assert_eq!(arrived, Some(5));
            let result = owner.join().unwrap();
            for waiter in waiters {
                assert!(Arc::ptr_eq(&result, &waiter.join().unwrap()));
            }
        });
    }

    #[test]
    fn changed_inputs_miss_and_completed_fits_are_bounded() {
        let cache = ModelCache::default();
        let compute = |_: &Key| Ok(Err(FitStatus::NoPositiveSamples));
        let held = cache.get_or_fit(key(), compute).unwrap();
        let hit = cache
            .get_or_fit(key(), |_| panic!("cache hit must not refit"))
            .unwrap();
        assert!(Arc::ptr_eq(&hit, &held));
        for different in [
            Key {
                tag_revision: 8,
                ..key()
            },
            Key {
                generation: 3,
                ..key()
            },
            Key {
                positives: vec![8],
                ..key()
            },
            Key {
                c_bits: 0.02f64.to_bits(),
                ..key()
            },
            Key {
                scope: Scope::Paper(8),
                ..key()
            },
            Key {
                scope: Scope::User(2),
                ..key()
            },
            Key {
                pointer: Pointer {
                    format_version: 2,
                    ..key().pointer
                },
                ..key()
            },
            Key {
                pointer: Pointer {
                    name: "rebuilt.bin".to_owned(),
                    ..key().pointer
                },
                ..key()
            },
        ] {
            assert!(!Arc::ptr_eq(
                &held,
                &cache.get_or_fit(different, compute).unwrap()
            ));
        }
        assert_eq!(cache.entries.lock().unwrap().ready.len(), CAPACITY);
        assert!(!Arc::ptr_eq(
            &held,
            &cache.get_or_fit(key(), compute).unwrap()
        ));
    }

    #[test]
    fn failed_fit_releases_its_entry_and_the_training_permit() {
        let cache = ModelCache::default();
        assert!(
            cache
                .get_or_fit(key(), |_| Err(AppError::internal("injected fit failure")))
                .is_err()
        );
        assert_eq!(cache.entries.lock().unwrap().in_flight.len(), 0);
        assert!(matches!(
            &*cache
                .get_or_fit(key(), |_| Ok(Err(FitStatus::NoPositiveSamples)))
                .unwrap(),
            Err(FitStatus::NoPositiveSamples),
        ));
    }
}
