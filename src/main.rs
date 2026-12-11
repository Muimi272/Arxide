//! `arxide` binary entry point.
//!
//! Startup only: parse the CLI, load the configuration, initialise logging,
//! dispatch the subcommand and map errors to exit codes.

use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use arxide::cli::{
    Cli, Command, DbCommand, FeaturesCommand, FetchArgs, IndexCommand, MailCommand,
    ThumbnailCommand,
};
use arxide::config::{Config, ConfigOverrides};
use arxide::db::migrations::{self, MigrationStatus};
use arxide::db::{self, Db, TaskLock, TaskLockKind, fts};
use arxide::error::{AppError, Result};
use arxide::ingest::{
    fetch,
    import::{self, ExportPackage, IdentityMap, ImportMode},
};
use arxide::recommend;
use arxide::web::server;
use arxide::{logging, mail, thumbs};
use clap::Parser;
use serde::Serialize;

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("error [{}]: {}", err.code(), err);
            tracing::error!(error.code = err.code(), "command failed");
            ExitCode::from(err.exit_code())
        }
    }
}

fn run(cli: &Cli) -> Result<u8> {
    let config = Arc::new(Config::load(&config_overrides(&cli.command))?);
    logging::init(&config)?;
    logging::log_startup(&config);
    dispatch(&cli.command, &config)
}

fn config_overrides(command: &Command) -> ConfigOverrides {
    match command {
        Command::Serve(args) => ConfigOverrides {
            enable_preview_mode: args.enable_preview_mode,
            bind_addr: args.bind.clone(),
        },
        _ => ConfigOverrides::default(),
    }
}

fn dispatch(command: &Command, config: &Arc<Config>) -> Result<u8> {
    match command {
        Command::Serve(_) => runtime()?
            .block_on(server::serve(Arc::clone(config)))
            .map(|()| 0),
        Command::Db { command } => match command {
            DbCommand::Migrate { check } => db_migrate(config, *check),
            DbCommand::Import {
                input,
                dry_run,
                identity_map,
            } => db_import(config, input, *dry_run, identity_map.as_deref()),
        }
        .map(|()| 0),
        Command::Fetch(args) => run_fetch(config, args),
        Command::Index { command } => index(config, command),
        Command::Features { command } => match command {
            FeaturesCommand::Build => build_features(config),
        },
        Command::Mail { command } => match command {
            MailCommand::Digest {
                retry: Some(id), ..
            } => {
                let report = mail::retry(config, *id)?;
                print_json(&report)?;
                Ok(report.exit_code())
            }
            MailCommand::Digest {
                dry_run,
                from,
                to,
                retry: None,
            } => {
                let window = mail::Window::parse(from.as_deref(), to.as_deref())?;
                let report = mail::digest(config, window, *dry_run)?;
                print_json(&report)?;
                Ok(report.exit_code())
            }
        },
        Command::Thumbs { command } => {
            let (action, paper) = match command {
                ThumbnailCommand::Build(paper) => (thumbs::Action::Build, paper),
                ThumbnailCommand::Clean(paper) => (thumbs::Action::Clean, paper),
                ThumbnailCommand::Rebuild(paper) => (thumbs::Action::Rebuild, paper),
            };
            let report = thumbs::manage(config, action, &paper.paper)?;
            print_json(&report)?;
            Ok(report.exit_code())
        }
    }
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| AppError::internal(format!("tokio runtime could not be created: {err}")))
}

fn run_fetch(config: &Config, args: &FetchArgs) -> Result<u8> {
    let report = runtime()?.block_on(fetch::execute(
        config,
        args.from.as_deref(),
        args.to.as_deref(),
    ))?;
    print_json(&report)?;
    Ok(report.exit_code())
}

fn index(config: &Config, command: &IndexCommand) -> Result<u8> {
    if let IndexCommand::Rebuild { paper } = command {
        fts::validate_rebuild_id(paper.as_deref())?;
    }
    check_schema(config)?;
    let db = Db::open(config)?;
    match command {
        IndexCommand::Audit => {
            let report = fts::audit(&db)?;
            fts::record_audit(&db, &report);
            print_json(&report)?;
            Ok(if report.is_clean() { 0 } else { 7 })
        }
        IndexCommand::Rebuild { paper } => {
            let report = fts::rebuild(&db, paper.as_deref())?;
            fts::record_rebuild(&db, &report);
            print_json(&report)?;
            Ok(0)
        }
    }
}

fn build_features(config: &Config) -> Result<u8> {
    check_schema(config)?;
    db::ensure_required_directories(config)?;
    let db = Db::open(config)?;
    let report = recommend::build_features(&db, &config.data_dir)?;
    tracing::info!(status = ?report.status, generation = report.generation, papers = report.papers, terms = report.terms, "TF-IDF build finished");
    print_json(&report)?;
    Ok(report.exit_code())
}

fn print_json(report: &impl Serialize) -> Result<()> {
    let mut stdout = io::stdout().lock();
    let json = serde_json::to_vec(report)
        .map_err(|err| AppError::internal(format!("serialise CLI report: {err}")))?;
    stdout.write_all(&json)?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}

fn db_migrate(config: &Config, check: bool) -> Result<()> {
    let set = migrations::default_set()?;
    if check {
        let status = migrations::check_path(&config.database_path, &set)?;
        print_migration_status(&config.database_path, &status);
        if !status.is_clean() {
            return Err(AppError::migration(
                "recorded schema does not match the migration set; run `arxide db migrate`",
            ));
        }
        return Ok(());
    }

    if let Some(directory) = config
        .database_path
        .parent()
        .filter(|directory| !directory.as_os_str().is_empty())
    {
        std::fs::create_dir_all(directory).map_err(|err| {
            AppError::io(
                format!("create database directory {}", directory.display()),
                err,
            )
        })?;
    }
    let db = Db::open(config)?;
    let report = db.migrate_with(&set)?;
    println!("database: {}", config.database_path.display());
    println!("applied migrations: {}", format_versions(&report.applied));
    println!(
        "schema version: {} (latest {})",
        report.current_version, report.latest_version
    );
    Ok(())
}

fn db_import(
    config: &Config,
    input: &Path,
    dry_run: bool,
    identity_map: Option<&Path>,
) -> Result<()> {
    check_schema(config)?;
    db::ensure_required_directories(config)?;
    let _lock = TaskLock::acquire(&config.data_dir, TaskLockKind::Import)?;

    let package = ExportPackage::load(input)?;
    let map = match identity_map {
        Some(path) => IdentityMap::load(path)?,
        None => IdentityMap::empty(),
    };
    let mode = if dry_run {
        ImportMode::DryRun
    } else {
        ImportMode::Import
    };
    tracing::info!(
        input = %input.display(),
        mode = ?mode,
        papers = package.papers.len(),
        users = package.users.len(),
        mapped_users = map.mappings().len(),
        "legacy import starting"
    );

    let outcome = if dry_run {
        let db = Db::open_read_only(&config.database_path, config.db_pool_size)?;
        import::run(&db, &package, &map, mode)?
    } else {
        let db = Db::open(config)?;
        import::run(&db, &package, &map, mode)?
    };

    let report = serde_json::to_string_pretty(&outcome.report).map_err(|err| {
        AppError::internal(format!("import report could not be serialised: {err}"))
    })?;
    println!("{report}");

    match outcome.runtime_error {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

fn check_schema(config: &Config) -> Result<()> {
    let set = migrations::default_set()?;
    if migrations::check_path(&config.database_path, &set)?.is_clean() {
        Ok(())
    } else {
        Err(AppError::migration(
            "recorded schema does not match the migration set; run `arxide db migrate`",
        ))
    }
}

fn print_migration_status(path: &Path, status: &MigrationStatus) {
    println!("database: {}", path.display());
    if status.database_missing {
        println!("database file: missing");
    }
    println!(
        "schema version: {} (latest {})",
        status.current_version, status.latest_version
    );
    println!("pending migrations: {}", format_versions(&status.pending));
    let incompatible = if status.incompatible.is_empty() {
        "none".to_string()
    } else {
        status
            .incompatible
            .iter()
            .map(|entry| {
                format!(
                    "{:04} (recorded {}..., file {}...)",
                    entry.version,
                    short_checksum(&entry.recorded_checksum),
                    short_checksum(&entry.file_checksum)
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    println!("incompatible migrations: {incompatible}");
    println!(
        "unknown applied versions: {}",
        format_versions(&status.unknown_applied)
    );
    println!(
        "instance_settings.schema_version: {}",
        match status.settings_schema_version {
            Some(version) => version.to_string(),
            None => "absent".to_string(),
        }
    );
    println!(
        "result: {}",
        if status.is_clean() {
            "ok"
        } else {
            "not up to date"
        }
    );
}

fn format_versions(versions: &[i64]) -> String {
    if versions.is_empty() {
        return "none".to_string();
    }
    versions
        .iter()
        .map(|version| format!("{version:04}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn short_checksum(checksum: &str) -> &str {
    match checksum.char_indices().nth(12) {
        Some((index, _)) => &checksum[..index],
        None => checksum,
    }
}
