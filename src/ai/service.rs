//! Shared execution for one preview advance or one backend worker attempt.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, interval, timeout_at};

use crate::Result;
use crate::config::Config;
use crate::db::{BlockingGate, Db, unix_now};
use crate::worker::{self, Code, Failure, Job, Limits, Mode, Reservation};

use super::pdf::{ArxivPdf, PaperText};
use super::provider::{self, Credentials, HttpProvider, ProviderTransport};
use super::{input, settings};

#[derive(Clone)]
pub(crate) struct AiService {
    inner: Arc<Runtime>,
}

struct Runtime {
    config: Arc<Config>,
    db: Arc<Db>,
    store_gate: BlockingGate,
    permits: Arc<Semaphore>,
    provider: Arc<dyn ProviderTransport>,
    pdf: Arc<dyn PaperText>,
    heartbeat: AtomicI64,
}

impl AiService {
    pub fn new(config: Arc<Config>, db: Arc<Db>) -> Self {
        Self::with_pdf(config, db, Arc::new(ArxivPdf::default()))
    }

    pub(crate) fn with_pdf(config: Arc<Config>, db: Arc<Db>, pdf: Arc<ArxivPdf>) -> Self {
        Self::with_adapters(config, db, Arc::new(HttpProvider), pdf)
    }

    pub(crate) fn with_adapters(
        config: Arc<Config>,
        db: Arc<Db>,
        provider: Arc<dyn ProviderTransport>,
        pdf: Arc<dyn PaperText>,
    ) -> Self {
        let permits = Arc::new(Semaphore::new(config.llm_max_concurrency));
        Self {
            inner: Arc::new(Runtime {
                config,
                db,
                store_gate: BlockingGate::new(2),
                permits,
                provider,
                pdf,
                heartbeat: AtomicI64::new(0),
            }),
        }
    }

    pub fn mode(&self) -> Mode {
        Mode::from_preview(self.inner.config.enable_preview_mode)
    }

    pub(crate) fn heartbeat(&self) -> Option<i64> {
        let timestamp = self.inner.heartbeat.load(Ordering::Relaxed);
        (timestamp != 0).then_some(timestamp)
    }

    pub fn try_permit(&self) -> Option<OwnedSemaphorePermit> {
        self.inner.permits.clone().try_acquire_owned().ok()
    }

    pub fn deadline(&self) -> Instant {
        Instant::now() + Duration::from_millis(self.inner.config.llm_request_timeout_ms)
    }

    pub fn lease_until(&self, now: i64) -> i64 {
        let seconds = self.inner.config.llm_request_timeout_ms.div_ceil(1000) as i64;
        now.saturating_add(seconds).saturating_add(1)
    }

    pub async fn read<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&rusqlite::Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let db = self.inner.db.clone();
        self.inner
            .store_gate
            .run(move || db.read_snapshot(operation))
            .await
    }

    pub async fn write<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&rusqlite::Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let db = self.inner.db.clone();
        self.inner
            .store_gate
            .run(move || db.write_tx(operation))
            .await
    }

    pub async fn startup(&self) -> Result<()> {
        let mode = self.mode();
        self.write(move |connection| worker::maintenance(connection, mode, unix_now(), true))
            .await
    }

    pub async fn run(self, mut stop: watch::Receiver<bool>) {
        let mut poll = interval(Duration::from_millis(250));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut cleanup = interval(Duration::from_secs(2));
        cleanup.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut metrics = interval(Duration::from_secs(60));
        metrics.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut tasks = JoinSet::new();
        let mode = self.mode();
        loop {
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                Some(result) = tasks.join_next(), if !tasks.is_empty() => log_worker_result(result),
                _ = cleanup.tick() => {
                    if self.write(move |connection| worker::maintenance(connection, mode, unix_now(), false)).await.is_err() {
                        tracing::warn!("AI job maintenance failed");
                    }
                }
                _ = metrics.tick() => {
                    let now = unix_now();
                    if let Ok(counts) = self.read(move |connection| worker::metrics(connection, mode, now)).await {
                        self.inner.heartbeat.store(now, Ordering::Relaxed);
                        tracing::info!(mode = mode.as_str(), queued = counts.queued, running = counts.running,
                            retry_wait = counts.retry_wait, utc_day_calls = counts.utc_day_calls, heartbeat_at = now, "AI queue metrics");
                    }
                }
                _ = poll.tick(), if mode == Mode::Backend && self.inner.config.llm_enabled => {
                    if let Err(error) = self.poll_backend(&mut tasks).await {
                        tracing::warn!(code = error.code(), "AI job polling failed");
                    }
                }
            }
        }
        while let Some(result) = tasks.join_next().await {
            log_worker_result(result);
        }
    }

    async fn poll_backend(&self, tasks: &mut JoinSet<Result<()>>) -> Result<()> {
        while let Some(permit) = self.try_permit() {
            let deadline = self.deadline();
            let svc = self.clone();
            let job = self
                .write(move |connection| {
                    let now = unix_now();
                    worker::claim_backend(connection, now, svc.lease_until(now))
                })
                .await?;
            let Some(job) = job else { return Ok(()) };
            let service = self.clone();
            tasks.spawn(async move {
                let config = service.inner.config.clone();
                let version = job
                    .config_version
                    .expect("claimed backend job has a configuration");
                let credentials = service
                    .read(move |c| settings::load(c, &config, version))
                    .await?;
                match credentials {
                    Ok(credentials) => service.execute(job, credentials, deadline, permit).await,
                    Err(code) => service.finish_failure(job, Failure::permanent(code)).await,
                }
            });
        }
        Ok(())
    }

    pub async fn execute(
        &self,
        job: Job,
        credentials: Credentials,
        deadline: Instant,
        _permit: OwnedSemaphorePermit,
    ) -> Result<()> {
        // Leave time for the completion transaction and preview status read.
        let completion_budget =
            Duration::from_millis((self.inner.config.llm_request_timeout_ms / 10).min(1000));
        let deadline = deadline - completion_budget;
        let preflight = match input::prepare(&job.paper, None, &credentials) {
            Ok(preflight) if job.paper_version > 0 => preflight,
            Ok(_) => {
                return self
                    .finish_failure(job, Failure::permanent(Code::InvalidRequest))
                    .await;
            }
            Err(code) => return self.finish_failure(job, Failure::permanent(code)).await,
        };
        let addresses = match timeout_at(
            deadline,
            provider::resolve(self.inner.provider.as_ref(), &credentials),
        )
        .await
        {
            Ok(Ok(addresses)) => addresses,
            Ok(Err(failure)) => return self.finish_failure(job, failure).await,
            Err(_) => {
                return self
                    .finish_failure(job, provider::retry_unavailable())
                    .await;
            }
        };
        let provider_limit = Duration::from_millis(self.inner.config.llm_provider_timeout_ms);
        let pdf_deadline = deadline
            .checked_sub(provider_limit)
            .unwrap_or_else(Instant::now);
        let full_text = if Instant::now() < pdf_deadline {
            timeout_at(
                pdf_deadline,
                self.inner
                    .pdf
                    .body(&job.paper, job.paper_version, pdf_deadline),
            )
            .await
            .ok()
            .flatten()
        } else {
            None
        };
        let prepared = if let Some(text) = full_text {
            match input::prepare(&job.paper, Some(&text), &credentials) {
                Ok(prepared) => prepared,
                Err(code) => return self.finish_failure(job, Failure::permanent(code)).await,
            }
        } else {
            preflight
        };
        let limits = Limits {
            instance_daily: self.inner.config.llm_daily_call_limit,
            owner_daily: self.inner.config.llm_owner_daily_call_limit,
        };
        let job = Arc::new(job);
        let current_job = job.clone();
        let identity = Arc::new(prepared.identity);
        let current_identity = identity.clone();
        let reservation = self
            .write(move |connection| {
                if Instant::now() >= deadline {
                    worker::fail(
                        connection,
                        &current_job,
                        provider::retry_unavailable(),
                        unix_now(),
                    )?;
                    return Ok(Reservation::Settled);
                }
                worker::reserve(
                    connection,
                    &current_job,
                    &current_identity,
                    limits,
                    unix_now(),
                )
            })
            .await?;
        if reservation != Reservation::Dispatch {
            return Ok(());
        }

        // The committed dispatch mark fences both recovery and result storage.
        let timeout = provider_limit.min(deadline.saturating_duration_since(Instant::now()));
        let result = if timeout.is_zero() {
            Err(provider::retry_unavailable())
        } else {
            let request = provider::Request::new(&credentials, addresses, prepared.body);
            match timeout_at(
                Instant::now() + timeout,
                self.inner.provider.send(request, timeout),
            )
            .await
            {
                Ok(Ok(reply)) => provider::interpret(reply, &credentials),
                Ok(Err(failure)) => Err(failure),
                Err(_) => Err(provider::unknown_timeout()),
            }
        };
        let reason = result.as_ref().err().map(|failure| failure.code.as_str());
        let mode = job.mode.as_str();
        let committed = self
            .write(move |connection| match result {
                Ok(summary) => worker::complete(connection, &job, &identity, &summary, unix_now()),
                Err(failure) => worker::fail(connection, &job, failure, unix_now()),
            })
            .await?;
        tracing::info!(
            mode,
            adapter = super::schema::ADAPTER_ID,
            committed,
            code = reason.unwrap_or("succeeded"),
            "AI attempt finished"
        );
        Ok(())
    }

    async fn finish_failure(&self, job: Job, failure: Failure) -> Result<()> {
        self.write(move |connection| worker::fail(connection, &job, failure, unix_now()))
            .await?;
        Ok(())
    }
}

fn log_worker_result(result: std::result::Result<Result<()>, tokio::task::JoinError>) {
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(code = error.code(), "AI worker operation failed"),
        Err(_) => tracing::warn!("AI worker task stopped unexpectedly"),
    }
}
