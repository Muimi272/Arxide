//! Application error type and result alias.
//!
//! Every variant exposes a stable machine readable [`AppError::code`]. The
//! `Display` implementation is the user-facing message: database and internal
//! failures deliberately keep their details out of it. Use
//! [`AppError::detail`] for logs, traces and diagnostics instead.

use std::error::Error;
use std::io;

/// Result alias used across the crate.
pub type Result<T> = std::result::Result<T, AppError>;

/// Errors produced by the Arxide foundation layer.
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// Invalid or missing configuration.
    #[error("configuration error: {message}")]
    Config { message: String },

    /// Filesystem or process level failure.
    #[error("io error: {message}")]
    Io {
        message: String,
        #[source]
        source: io::Error,
    },

    /// SQLite failure. The user-facing message stays generic on purpose.
    #[error("database error")]
    Database {
        message: String,
        #[source]
        source: rusqlite::Error,
    },

    /// Schema migration failure or incompatible schema state.
    #[error("migration error: {message}")]
    Migration { message: String },

    /// Startup or readiness health check failure.
    #[error("health check failed: {message}")]
    Health { message: String },

    /// A required instance or task lock is already held.
    #[error("lock unavailable: {message}")]
    Lock { message: String },

    /// Request or input validation failure.
    #[error("validation error: {message}")]
    Validation { message: String },

    /// A requested resource does not exist.
    #[error("not found: {message}")]
    NotFound { message: String },

    /// The command exists in the CLI surface but is not implemented yet.
    #[error("not implemented: {message}")]
    NotImplemented { message: String },

    /// Unexpected internal failure. The user-facing message stays generic.
    #[error("internal error")]
    Internal { message: String },
}

impl AppError {
    /// Build a configuration error.
    pub fn config(message: impl Into<String>) -> Self {
        Self::Config {
            message: message.into(),
        }
    }

    /// Build an io error with the operation that failed.
    pub fn io(message: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            message: message.into(),
            source,
        }
    }

    /// Build a database error with the operation that failed.
    pub fn database(message: impl Into<String>, source: rusqlite::Error) -> Self {
        crate::logging::record_sqlite_error(&source);
        Self::Database {
            message: message.into(),
            source,
        }
    }

    /// Build a migration error.
    pub fn migration(message: impl Into<String>) -> Self {
        Self::Migration {
            message: message.into(),
        }
    }

    /// Build a health check error.
    pub fn health(message: impl Into<String>) -> Self {
        Self::Health {
            message: message.into(),
        }
    }

    /// Build a lock error.
    pub fn lock(message: impl Into<String>) -> Self {
        Self::Lock {
            message: message.into(),
        }
    }

    /// Build a validation error.
    pub fn validation(message: impl Into<String>) -> Self {
        Self::Validation {
            message: message.into(),
        }
    }

    /// Build a not-found error.
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound {
            message: message.into(),
        }
    }

    /// Build a not-implemented error.
    pub fn not_implemented(message: impl Into<String>) -> Self {
        Self::NotImplemented {
            message: message.into(),
        }
    }

    /// Build an internal error.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal {
            message: message.into(),
        }
    }

    /// Stable snake_case code for this variant.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Config { .. } => "config_error",
            Self::Io { .. } => "io_error",
            Self::Database { .. } => "database_error",
            Self::Migration { .. } => "migration_error",
            Self::Health { .. } => "health_check_failed",
            Self::Lock { .. } => "instance_locked",
            Self::Validation { .. } => "validation_error",
            Self::NotFound { .. } => "not_found",
            Self::NotImplemented { .. } => "not_implemented",
            Self::Internal { .. } => "internal_error",
        }
    }

    /// Full diagnostic text, including the source chain. For logs only.
    pub fn detail(&self) -> String {
        let mut text = match self {
            Self::Database { message, .. } | Self::Internal { message } => message.clone(),
            other => other.to_string(),
        };
        let mut source = Error::source(self);
        while let Some(err) = source {
            text.push_str(": ");
            text.push_str(&err.to_string());
            source = err.source();
        }
        text
    }

    /// Process exit status used when this error reaches `main`.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Config { .. } | Self::Validation { .. } => 2,
            Self::NotFound { .. } => 3,
            Self::Lock { .. } => 4,
            Self::Migration { .. } | Self::Health { .. } => 5,
            Self::NotImplemented { .. } => 6,
            Self::Io { .. } | Self::Database { .. } | Self::Internal { .. } => 1,
        }
    }
}

impl From<io::Error> for AppError {
    fn from(source: io::Error) -> Self {
        Self::io("io operation failed", source)
    }
}

impl From<rusqlite::Error> for AppError {
    fn from(source: rusqlite::Error) -> Self {
        Self::database("sqlite operation failed", source)
    }
}
