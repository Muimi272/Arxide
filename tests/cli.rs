//! CLI surface tests: the clap definition is valid, help renders everywhere and
//! the documented subcommands parse.

use std::path::PathBuf;

use arxide::cli::{Cli, Command, DbCommand, FeaturesCommand, IndexCommand, MailCommand};
use clap::{CommandFactory, Parser};

#[test]
fn the_cli_definition_is_valid() {
    Cli::command().debug_assert();
}

#[test]
fn every_command_renders_help() {
    for path in [
        vec![],
        vec!["serve"],
        vec!["db"],
        vec!["db", "migrate"],
        vec!["db", "import"],
        vec!["fetch"],
        vec!["index"],
        vec!["index", "audit"],
        vec!["index", "rebuild"],
        vec!["features"],
        vec!["features", "build"],
        vec!["mail"],
        vec!["mail", "digest"],
        vec!["thumbs"],
        vec!["thumbs", "build"],
        vec!["thumbs", "clean"],
        vec!["thumbs", "rebuild"],
    ] {
        let mut command = Cli::command();
        for name in &path {
            command = command
                .find_subcommand(name)
                .unwrap_or_else(|| panic!("missing subcommand {name}"))
                .clone();
        }
        let help = command.render_help().to_string();
        assert!(help.contains("Usage:"), "no usage line for {path:?}");
    }
}

#[test]
fn serve_takes_an_explicit_preview_mode_value() {
    let cli = Cli::try_parse_from(["arxide", "serve", "--enable-preview-mode", "true"])
        .expect("parse true");
    match cli.command {
        Command::Serve(args) => {
            assert_eq!(args.enable_preview_mode, Some(true));
            assert_eq!(args.bind, None);
        }
        other => panic!("unexpected command {other:?}"),
    }

    let cli = Cli::try_parse_from([
        "arxide",
        "serve",
        "--enable-preview-mode",
        "false",
        "--bind",
        "127.0.0.1:9000",
    ])
    .expect("parse false with bind");
    match cli.command {
        Command::Serve(args) => {
            assert_eq!(args.enable_preview_mode, Some(false));
            assert_eq!(args.bind.as_deref(), Some("127.0.0.1:9000"));
        }
        other => panic!("unexpected command {other:?}"),
    }

    assert!(Cli::try_parse_from(["arxide", "serve", "--enable-preview-mode"]).is_err());
    assert!(Cli::try_parse_from(["arxide", "serve", "--enable-preview-mode", "maybe"]).is_err());
}

#[test]
fn the_documented_subcommand_surface_parses() {
    let cli = Cli::try_parse_from(["arxide", "db", "migrate", "--check"]).expect("db migrate");
    assert!(matches!(
        cli.command,
        Command::Db {
            command: DbCommand::Migrate { check: true }
        }
    ));

    let cli = Cli::try_parse_from(["arxide", "db", "import", "--input", "export", "--dry-run"])
        .expect("db import");
    match cli.command {
        Command::Db {
            command:
                DbCommand::Import {
                    input,
                    dry_run,
                    identity_map,
                },
        } => {
            assert_eq!(input, PathBuf::from("export"));
            assert!(dry_run);
            assert_eq!(identity_map, None);
        }
        other => panic!("unexpected command {other:?}"),
    }

    let cli = Cli::try_parse_from([
        "arxide",
        "db",
        "import",
        "--input",
        "export",
        "--identity-map",
        "map.jsonl",
    ])
    .expect("db import with an identity map");
    match cli.command {
        Command::Db {
            command:
                DbCommand::Import {
                    dry_run,
                    identity_map,
                    ..
                },
        } => {
            assert!(!dry_run);
            assert_eq!(identity_map, Some(PathBuf::from("map.jsonl")));
        }
        other => panic!("unexpected command {other:?}"),
    }

    assert!(matches!(
        Cli::try_parse_from(["arxide", "fetch"])
            .expect("fetch")
            .command,
        Command::Fetch(_)
    ));

    assert!(matches!(
        Cli::try_parse_from(["arxide", "fetch", "--from", "2026-11-01T00:00:00Z", "--to", "2026-11-08T00:00:00Z"])
            .expect("fetch backfill").command,
        Command::Fetch(args) if args.from.is_some() && args.to.is_some()
    ));
    assert!(Cli::try_parse_from(["arxide", "fetch", "--from", "2026-11-01T00:00:00Z"]).is_err());

    assert!(matches!(
        Cli::try_parse_from(["arxide", "index", "audit"])
            .expect("index audit")
            .command,
        Command::Index {
            command: IndexCommand::Audit
        }
    ));

    let cli = Cli::try_parse_from(["arxide", "index", "rebuild", "--paper", "2401.00001"])
        .expect("index rebuild");
    match cli.command {
        Command::Index {
            command: IndexCommand::Rebuild { paper },
        } => assert_eq!(paper.as_deref(), Some("2401.00001")),
        other => panic!("unexpected command {other:?}"),
    }

    assert!(matches!(
        Cli::try_parse_from(["arxide", "features", "build"])
            .expect("features build")
            .command,
        Command::Features {
            command: FeaturesCommand::Build
        }
    ));

    assert!(matches!(
        Cli::try_parse_from(["arxide", "mail", "digest", "--dry-run"])
            .expect("mail digest")
            .command,
        Command::Mail {
            command: MailCommand::Digest { dry_run: true, .. }
        }
    ));
}
