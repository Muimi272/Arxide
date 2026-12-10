//! arXiv API ingestion, version handling and rate control, plus the phase 2
//! legacy import.
//!
//! Phase 3 fills the arXiv API part. [`import`] holds the legacy export import
//! that phase 2 delivers.

pub mod import;
