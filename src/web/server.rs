//! `arxide serve` bootstrap.
//!
//! Startup order: required directories, instance lock, database, startup health
//! checks, session keys, router, bind, startup summary. A second `serve` on the
//! same data directory fails with the instance lock error. The lock is held
//! until the server stops.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use tokio::net::TcpListener;

use crate::config::{Config, SecretPresenceEntry};
use crate::db::{self, BlockingGate, Db, InstanceLock};
use crate::domain::identity::AnonymousAdapter;
use crate::error::{AppError, Result};

use super::session::{SessionKeyRing, SessionStore};
use super::{AppState, router};

/// A bound server that owns the instance lock until it stops.
pub struct Server {
    state: AppState,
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
        let app = router(self.state.clone());
        axum::serve(self.listener, app)
            .with_graceful_shutdown(shutdown)
            .await
            .map_err(|err| AppError::internal(format!("http server failed: {err}")))?;
        Ok(())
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
    let lock = InstanceLock::acquire(&config.data_dir)?;
    let db = Arc::new(Db::open(&config)?);

    let report = db.health()?;
    for detail in &report.details {
        tracing::info!(detail = %detail, "startup health check");
    }
    report.ensure_healthy()?;

    let sessions = SessionStore::new(Arc::clone(&db), SessionKeyRing::from_config(&config)?);
    let state = AppState {
        config: Arc::clone(&config),
        db,
        gate: BlockingGate::new(config.db_pool_size),
        sessions,
        identity: Arc::new(AnonymousAdapter),
        instance_lock: Some(Arc::new(lock)),
    };

    let listener = TcpListener::bind(config.bind_addr)
        .await
        .map_err(|err| AppError::io(format!("bind {}", config.bind_addr), err))?;
    let local_addr = listener
        .local_addr()
        .map_err(|err| AppError::io("read the bound address", err))?;

    let schema_version = state.db.schema_version()?;
    let corpus_generation = state.db.corpus_generation()?;
    log_startup_summary(&state.config, local_addr, schema_version, corpus_generation);

    Ok(Server {
        state,
        listener,
        local_addr,
    })
}

/// Run `arxide serve`: prepare, then serve until Ctrl-C or SIGTERM.
pub async fn serve(config: Arc<Config>) -> Result<()> {
    let server = prepare(config).await?;
    server.run(shutdown_signal()).await
}

async fn shutdown_signal() {
    let interrupt = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %err, "could not listen for Ctrl-C");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => tracing::error!(error = %err, "could not listen for SIGTERM"),
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = interrupt => tracing::info!("received Ctrl-C, shutting down"),
        _ = terminate => tracing::info!("received SIGTERM, shutting down"),
    }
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
