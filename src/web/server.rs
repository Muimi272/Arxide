//! `arxide serve` bootstrap.
//!
//! Startup order: required directories, instance lock, database, startup health
//! checks, session keys, router, bind, startup summary. A second `serve` on the
//! same data directory or database fails with the instance lock error. Both
//! locks are held until the server stops.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::ai::pdf::ArxivPdf;
use crate::ai::service::AiService;
use crate::config::{Config, SecretPresenceEntry};
use crate::db::{self, BlockingGate, Db, InstanceLock};
use crate::domain::identity::{AnonymousAdapter, IdentityAdapter, TrustedProxyAdapter};
use crate::error::{AppError, Result};
use crate::recommend::RecommendationService;

use super::session::{SessionKeyRing, SessionStore};
use super::{AppState, router_with_ai};

/// A bound server that owns the instance lock until it stops.
pub struct Server {
    state: AppState,
    ai: AiService,
    pdf: Arc<ArxivPdf>,
    listener: TcpListener,
    local_addr: SocketAddr,
}

impl Server {
    /// Address the server listens on; the resolved port when `BIND_ADDR` uses
    /// port `0`.
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// The state the router was built from.
    pub fn state(&self) -> &AppState {
        &self.state
    }

    /// Serve until `shutdown` resolves, then let in-flight requests finish.
    /// Dropping the returned future and this server releases the instance lock.
    pub async fn run(self, shutdown: impl Future<Output = ()> + Send + 'static) -> Result<()> {
        let (stop, receiver) = watch::channel(false);
        let worker = self.ai.clone();
        let worker_receiver = receiver.clone();
        let worker_lock = self.state.instance_lock.clone();
        let ai_worker = tokio::spawn(async move {
            let _lock = worker_lock;
            worker.run(worker_receiver).await;
        });
        let mail_lock = self.state.instance_lock.clone();
        let mail_config = self.state.config.clone();
        let mail_db = self.state.db.clone();
        let mail_stop = receiver.clone();
        let mail_worker = tokio::spawn(async move {
            let _lock = mail_lock;
            crate::mail::run(mail_config, mail_db, mail_stop).await;
        });
        let thumbnail_lock = self.state.instance_lock.clone();
        let thumbnail_config = self.state.config.clone();
        let thumbnail_db = self.state.db.clone();
        let thumbnail_stop = receiver.clone();
        let thumbnail_worker = tokio::spawn(async move {
            let _lock = thumbnail_lock;
            crate::thumbs::run(thumbnail_config, thumbnail_db, self.pdf, thumbnail_stop).await;
        });
        let maintenance = tokio::spawn(
            self.state
                .recommendations
                .clone()
                .maintain(Arc::clone(&self.state.db), receiver),
        );
        let stop_on_shutdown = stop.clone();
        let app = router_with_ai(self.state.clone(), self.ai);
        let result = axum::serve(
            self.listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            shutdown.await;
            let _ = stop_on_shutdown.send(true);
        })
        .await;
        let _ = stop.send(true);
        if let Err(_error) = maintenance.await {
            tracing::error!("TF-IDF maintenance stopped unexpectedly");
        }
        if ai_worker.await.is_err() {
            tracing::error!("AI worker stopped unexpectedly");
        }
        if mail_worker.await.is_err() {
            tracing::error!("mail worker stopped unexpectedly");
        }
        if thumbnail_worker.await.is_err() {
            tracing::error!("thumbnail worker stopped unexpectedly");
        }
        result.map_err(|err| AppError::internal(format!("http server failed: {err}")))
    }
}

impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

/// Prepare everything `arxide serve` needs and bind the listener.
///
/// Fails fast with an explicit error when a required directory is missing,
/// another process holds the instance lock, the database cannot be opened or a
/// startup health check is not green.
pub async fn prepare(config: Arc<Config>) -> Result<Server> {
    db::ensure_required_directories(&config)?;
    let lock = InstanceLock::acquire_for_database(&config.data_dir, &config.database_path)?;
    let db = Arc::new(Db::open(&config)?);

    let report = db.health()?;
    for detail in &report.details {
        let category = if detail.contains("FTS5") {
            "fts5"
        } else if detail.contains("foreign key") {
            "foreign_keys"
        } else if detail.contains("writable") {
            "writable"
        } else if detail.contains("schema") {
            "schema"
        } else {
            "database"
        };
        tracing::info!(category, "startup health check");
    }
    report.ensure_healthy()?;

    let sessions = SessionStore::new(Arc::clone(&db), SessionKeyRing::from_config(&config)?);
    let identity: Arc<dyn IdentityAdapter> = match &config.trusted_proxy {
        Some(proxy) => Arc::new(TrustedProxyAdapter(proxy.clone())),
        None => Arc::new(AnonymousAdapter),
    };
    let state = AppState {
        config: Arc::clone(&config),
        db,
        gate: BlockingGate::new(config.db_pool_size),
        sessions,
        identity,
        recommendations: RecommendationService::new(&config.data_dir),
        instance_lock: Some(Arc::new(lock)),
    };
    let pdf = Arc::new(ArxivPdf::default());
    let ai = AiService::with_pdf(state.config.clone(), state.db.clone(), pdf.clone());

    let listener = TcpListener::bind(config.bind_addr)
        .await
        .map_err(|err| AppError::io(format!("bind {}", config.bind_addr), err))?;
    let local_addr = listener
        .local_addr()
        .map_err(|err| AppError::io("read the bound address", err))?;

    let schema_version = state.db.schema_version()?;
    let corpus_generation = state.db.corpus_generation()?;
    ai.startup().await?;
    log_startup_summary(&state.config, local_addr, schema_version, corpus_generation);

    Ok(Server {
        state,
        ai,
        pdf,
        listener,
        local_addr,
    })
}

/// Run `arxide serve`: prepare, then serve until Ctrl-C or SIGTERM.
pub async fn serve(config: Arc<Config>) -> Result<()> {
    let server = prepare(config).await?;
    server.run(crate::shutdown::signal()).await
}

fn log_startup_summary(
    config: &Config,
    local_addr: SocketAddr,
    schema_version: i64,
    corpus_generation: i64,
) {
    let secrets = config
        .secret_presence_report()
        .iter()
        .map(SecretPresenceEntry::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    tracing::info!(
        mode = if config.enable_preview_mode {
            "preview"
        } else {
            "backend"
        },
        bind_addr = %local_addr,
        schema_version,
        corpus_generation,
        secrets = %secrets,
        "arxide serve is listening"
    );
}
