//! `arxide` binary entry point.
//!
//! Startup only: parse the CLI, load the configuration, initialise logging,
//! dispatch the subcommand and map errors to exit codes.

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use arxide::cli::{Cli, Command, DbCommand, FeaturesCommand, IndexCommand, MailCommand, ServeArgs};
use arxide::config::{Config, ConfigOverrides};
use arxide::db::migrations::{self, MigrationStatus};
use arxide::db::{self, Db, TaskLock, TaskLockKind};
use arxide::error::{AppError, Result};
use arxide::ingest::import::{self, ExportPackage, IdentityMap, ImportMode};
use arxide::logging;
use arxide::web::server;
use clap::Parser;

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error [{}]: {}", err.code(), err);
            tracing::error!(
                error.code = err.code(),
                error.detail = %err.detail(),
                "command failed"
            );
            ExitCode::from(err.exit_code())
        }
    }
}

fn run(cli: &Cli) -> Result<()> {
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

fn dispatch(command: &Command, config: &Arc<Config>) -> Result<()> {
    match command {
        Command::Serve(args) => serve(args, config),
        Command::Db { command } => match command {
            DbCommand::Migrate { check } => db_migrate(config, *check),
            DbCommand::Import {
                input,
                dry_run,
                identity_map,
            } => db_import(config, input, *dry_run, identity_map.as_deref()),
        },
        Command::Fetch => Err(AppError::not_implemented("fetch is implemented in phase 3")),
        Command::Index { command } => match command {
            IndexCommand::Audit => Err(AppError::not_implemented(
                "index audit is implemented in phase 3",
            )),
            IndexCommand::Rebuild { paper } => Err(AppError::not_implemented(match paper {
                Some(arxiv_id) => {
                    format!("index rebuild --paper {arxiv_id} is implemented in phase 3")
                }
                None => "index rebuild is implemented in phase 3".to_string(),
            })),
        },
        Command::Features { command } => match command {
            FeaturesCommand::Build => Err(AppError::not_implemented(
                "features build is implemented in phase 5",
            )),
        },
        Command::Mail { command } => match command {
            MailCommand::Digest { dry_run } => Err(AppError::not_implemented(format!(
                "mail digest (dry_run={dry_run}) is implemented in phase 7"
            ))),
        },
    }
}

fn serve(_args: &ServeArgs, config: &Arc<Config>) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| AppError::internal(format!("tokio runtime could not be created: {err}")))?;
    runtime.block_on(server::serve(Arc::clone(config)))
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
    let set = migrations::default_set()?;
    let status = migrations::check_path(&config.database_path, &set)?;
    if !status.is_clean() {
        return Err(AppError::migration(
            "recorded schema does not match the migration set; run `arxide db migrate`",
        ));
    }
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
