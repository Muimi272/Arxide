//! Structured logging initialisation and secret-safe helpers.
//!
//! The subscriber filter comes from `RUST_LOG` (default `info,arxide=info`) and
//! records are encoded as JSON when `ARXIDE_LOG_FORMAT=json`. Records go to
//! stderr so that stdout stays reserved for machine readable command output
//! such as the `db import` reconciliation report. Startup logs report secret
//! presence only and never print secret values, cookies or full user input.

use std::sync::atomic::{AtomicU64, Ordering};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt;
use tracing_subscriber::prelude::*;

use crate::config::{Config, LogFormat, SecretPresenceEntry};
use crate::error::{AppError, Result};

/// Maximum number of characters of user input that may appear in a log record.
pub const MAX_LOG_INPUT_CHARS: usize = 64;

static SQLITE_BUSY: AtomicU64 = AtomicU64::new(0);

pub(crate) fn record_sqlite_error(error: &rusqlite::Error) {
    let Some(code) = error.sqlite_error_code() else {
        return;
    };
    let category = match code {
        rusqlite::ErrorCode::DatabaseBusy => "busy",
        rusqlite::ErrorCode::DatabaseLocked => "locked",
        _ => return,
    };
    SQLITE_BUSY.fetch_add(1, Ordering::Relaxed);
    tracing::warn!(category, "SQLite contention surfaced");
}

pub(crate) fn sqlite_busy_count() -> u64 {
    SQLITE_BUSY.load(Ordering::Relaxed)
}

/// Install the global `tracing` subscriber for `config`.
pub fn init(config: &Config) -> Result<()> {
    let filter = EnvFilter::try_new(&config.rust_log).map_err(|err| {
        AppError::config(format!(
            "RUST_LOG `{}` is not a valid filter directive: {err}",
            config.rust_log
        ))
    })?;
    let registry =
        tracing_subscriber::registry()
            .with(filter)
            .with(tracing_subscriber::filter::filter_fn(|metadata| {
                // Transport internals and spawned connection tasks can log URLs,
                // headers and frames at trace level. Record only Arxide's fixed
                // diagnostics for outbound network operations.
                let module = metadata.target().split("::").next().unwrap_or_default();
                !matches!(
                    module,
                    "reqwest"
                        | "hyper"
                        | "hyper_util"
                        | "h2"
                        | "rustls"
                        | "tokio_rustls"
                        | "hyper_rustls"
                        | "rustls_platform_verifier"
                        | "tower_http"
                        | "aws_lc_rs"
                        | "tokio_util"
                        | "lopdf"
                        | "pdf_extract"
                        | "adobe_cmap_parser"
                )
            }));
    let output = fmt::layer().with_writer(std::io::stderr);
    let result = match config.log_format {
        LogFormat::Human => registry.with(output).try_init(),
        LogFormat::Json => registry.with(output.json()).try_init(),
    };
    result.map_err(|err| {
        AppError::internal(format!("logging subscriber could not be installed: {err}"))
    })
}

/// Shorten user input for a log record: at most [`MAX_LOG_INPUT_CHARS`]
/// characters plus the original length.
pub fn truncate_for_log(input: &str) -> String {
    let total = input.chars().count();
    if total <= MAX_LOG_INPUT_CHARS {
        return input.to_string();
    }
    let head: String = input.chars().take(MAX_LOG_INPUT_CHARS).collect();
    format!("{head}... [truncated, original_length={total}]")
}

/// Emit the startup summary of `config`. Only secret presence is reported.
pub fn log_startup(config: &Config) {
    let secrets = config
        .secret_presence_report()
        .iter()
        .map(SecretPresenceEntry::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    tracing::info!(
        environment = %config.environment,
        preview_mode = config.enable_preview_mode,
        bind_addr = %config.bind_addr,
        db_pool_size = config.db_pool_size,
        log_format = %config.log_format,
        llm_enabled = config.llm_enabled,
        backend_llm_config = config.backend_llm_config_enabled(),
        secrets = %secrets,
        "configuration loaded"
    );
    if let Some(reason) = config.llm_master_key.invalid_reason() {
        tracing::warn!(
            reason = %reason,
            "LLM_MASTER_KEY is invalid; backend LLM provider configuration is disabled"
        );
    }
}
