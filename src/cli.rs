//! Command line surface of the `arxide` binary.
//!
//! Every subcommand of the phase 1 contract parses here. Commands whose
//! behaviour belongs to a later phase are dispatched to
//! [`crate::error::AppError::NotImplemented`].

use std::path::PathBuf;

use clap::{ArgAction, Args, Parser, Subcommand};

/// Arxide: a Rust rewrite of arXiv Sanity Lite.
#[derive(Debug, Parser)]
#[command(
    name = "arxide",
    version,
    about = "Arxide: a Rust rewrite of arXiv Sanity Lite"
)]
pub struct Cli {
    /// Subcommand to run.
    #[command(subcommand)]
    pub command: Command,
}

/// Top level subcommands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start the web server and the in-process worker.
    Serve(ServeArgs),
    /// Database schema and import commands.
    Db {
        /// Database subcommand.
        #[command(subcommand)]
        command: DbCommand,
    },
    /// Run one incremental arXiv fetch round or backfill an explicit UTC range.
    Fetch(FetchArgs),
    /// Inspect and repair the FTS5 index.
    Index {
        /// Index subcommand.
        #[command(subcommand)]
        command: IndexCommand,
    },
    /// Build derived feature artifacts.
    Features {
        /// Features subcommand.
        #[command(subcommand)]
        command: FeaturesCommand,
    },
    /// Optional mail commands.
    Mail {
        /// Mail subcommand.
        #[command(subcommand)]
        command: MailCommand,
    },
    /// Manage the optional PDF thumbnail cache.
    Thumbs {
        #[command(subcommand)]
        command: ThumbnailCommand,
    },
}

/// Arguments of `arxide fetch`.
#[derive(Debug, Args)]
pub struct FetchArgs {
    /// Inclusive start of the backfill range, a whole RFC3339 UTC minute.
    #[arg(long, requires = "to", value_name = "UTC")]
    pub from: Option<String>,
    /// Exclusive end of the backfill range, a whole RFC3339 UTC minute.
    #[arg(long, requires = "from", value_name = "UTC")]
    pub to: Option<String>,
}

/// Arguments of `arxide serve`.
#[derive(Debug, Args)]
pub struct ServeArgs {
    /// Explicitly set EnablePreviewMode; the value is fixed for the process lifetime.
    #[arg(
        long,
        value_name = "true|false",
        action = ArgAction::Set,
        value_parser = clap::value_parser!(bool)
    )]
    pub enable_preview_mode: Option<bool>,
    /// Override BIND_ADDR, for example 127.0.0.1:8080.
    #[arg(long, value_name = "ADDR")]
    pub bind: Option<String>,
}

/// Subcommands of `arxide db`.
#[derive(Debug, Subcommand)]
pub enum DbCommand {
    /// Apply pending schema migrations.
    Migrate {
        /// Report pending and incompatible migrations without writing anything.
        #[arg(long)]
        check: bool,
    },
    /// Import a JSONL export into the target database.
    Import {
        /// Directory that holds the exported JSONL files.
        #[arg(long, value_name = "DIR")]
        input: PathBuf,
        /// Only produce a reconciliation report.
        #[arg(long)]
        dry_run: bool,
        /// JSONL file that maps legacy usernames to `(issuer, subject)`.
        #[arg(long, value_name = "FILE")]
        identity_map: Option<PathBuf>,
    },
}

/// Subcommands of `arxide index`.
#[derive(Debug, Subcommand)]
pub enum IndexCommand {
    /// Compare the source tables with the FTS documents.
    Audit,
    /// Rewrite the FTS documents, optionally for a single paper.
    Rebuild {
        /// Versionless arXiv identifier of the single paper to rebuild.
        #[arg(long, value_name = "ARXIV_ID")]
        paper: Option<String>,
    },
}

/// Subcommands of `arxide features`.
#[derive(Debug, Subcommand)]
pub enum FeaturesCommand {
    /// Build and publish TF-IDF artifacts for the current corpus generation.
    Build,
}

/// Subcommands of `arxide mail`.
#[derive(Debug, Subcommand)]
pub enum MailCommand {
    /// Preview or queue the optional recommendation digest.
    Digest {
        /// Render a local HTML preview for each eligible digest.
        #[arg(long, conflicts_with = "retry")]
        dry_run: bool,
        /// Inclusive RFC3339 UTC start of the recommendation window.
        #[arg(long, requires = "to", conflicts_with = "retry", value_name = "UTC")]
        from: Option<String>,
        /// Exclusive RFC3339 UTC end of the recommendation window.
        #[arg(long, requires = "from", conflicts_with = "retry", value_name = "UTC")]
        to: Option<String>,
        /// Requeue one delivery with a deterministic pre-transfer failure.
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..), value_name = "JOB_ID")]
        retry: Option<i64>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ThumbnailCommand {
    /// Queue a preview of the current paper version.
    Build(ThumbnailPaper),
    /// Remove every cached version of a paper thumbnail.
    Clean(ThumbnailPaper),
    /// Remove cached versions and queue the current version again.
    Rebuild(ThumbnailPaper),
}

#[derive(Debug, Args)]
pub struct ThumbnailPaper {
    /// Versionless arXiv ID.
    #[arg(long, value_name = "ARXIV_ID")]
    pub paper: String,
}
