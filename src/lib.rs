//! Arxide library entry point.
//!
//! Phase 0 keeps this crate empty on purpose: the module layout from
//! `docs/DEVELOPMENT_PLAN.md` is introduced in phase 1. The crate exists now so
//! that the workspace, `Cargo.lock` and the CI pipeline have a real target.

/// Version of the `arxide` crate, taken from `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
