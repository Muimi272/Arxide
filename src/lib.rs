//! Arxide library entry point.
//!
//! The module layout follows `docs/DEVELOPMENT_PLAN.md`. Phase 1 provides the
//! foundation layer: configuration, structured logging, errors, the CLI
//! surface, the SQLite connection and corpus write layer, and versioned schema
//! migrations, plus the identity adapter interface, the signed session skeleton
//! and the web layer with the health endpoints and the start page.

pub mod ai;
pub mod cli;
pub mod config;
pub mod db;
pub mod domain;
pub mod error;
pub mod ingest;
pub mod logging;
pub mod mail;
pub mod recommend;
pub mod search;
mod shutdown;
pub mod thumbs;
pub mod web;
pub mod worker;

pub use error::{AppError, Result};

/// Version of the `arxide` crate, taken from `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
