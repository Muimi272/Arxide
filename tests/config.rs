//! Configuration tests: precedence, `EnablePreviewMode`, production secrets,
//! the LLM master key and secret-safe rendering.

use arxide::config::{
    Config, ConfigOverrides, Environment, LlmMasterKey, MapEnv, SecretPresence, parse_dotenv,
};
use tempfile::TempDir;

fn write_config_file(directory: &TempDir, body: &str) -> std::path::PathBuf {
    let path = directory.path().join("arxide.env");
    std::fs::write(&path, body).expect("write config file");
    path
}

#[test]
fn precedence_is_cli_then_env_then_file_then_default() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let file = write_config_file(
        &directory,
        "ENABLE_PREVIEW_MODE=true\nBIND_ADDR=10.0.0.1:9000\n",
    );

    let defaults =
        Config::from_sources(&ConfigOverrides::default(), &MapEnv::new(), None).expect("defaults");
    assert!(!defaults.enable_preview_mode);
    assert_eq!(defaults.bind_addr.to_string(), "127.0.0.1:8080");

    let from_file = Config::from_sources(
        &ConfigOverrides::default(),
        &MapEnv::new(),
        Some(file.as_path()),
    )
    .expect("file beats default");
    assert!(from_file.enable_preview_mode);
    assert_eq!(from_file.bind_addr.to_string(), "10.0.0.1:9000");

    let env = MapEnv::new()
        .with("ENABLE_PREVIEW_MODE", "false")
        .with("BIND_ADDR", "10.0.0.1:9100");
    let from_env =
        Config::from_sources(&ConfigOverrides::default(), &env, Some(file.as_path())).expect("env");
    assert!(!from_env.enable_preview_mode);
    assert_eq!(from_env.bind_addr.to_string(), "10.0.0.1:9100");

    let overrides = ConfigOverrides {
        enable_preview_mode: Some(true),
        bind_addr: Some("10.0.0.1:9200".to_string()),
    };
    let from_cli = Config::from_sources(&overrides, &env, Some(file.as_path())).expect("cli");
    assert!(from_cli.enable_preview_mode);
    assert_eq!(from_cli.bind_addr.to_string(), "10.0.0.1:9200");

    let empty_env = MapEnv::new().with("ENABLE_PREVIEW_MODE", "");
    let from_empty = Config::from_sources(
        &ConfigOverrides::default(),
        &empty_env,
        Some(file.as_path()),
    )
    .expect("empty value is unset");
    assert!(from_empty.enable_preview_mode);
}

#[test]
fn enable_preview_mode_defaults_to_false_and_accepts_explicit_values() {
    let defaults =
        Config::from_sources(&ConfigOverrides::default(), &MapEnv::new(), None).expect("defaults");
    assert!(!defaults.enable_preview_mode);

    let env = MapEnv::new().with("ENABLE_PREVIEW_MODE", "true");
    let from_env = Config::from_sources(&ConfigOverrides::default(), &env, None).expect("env");
    assert!(from_env.enable_preview_mode);

    let overrides = ConfigOverrides {
        enable_preview_mode: Some(false),
        bind_addr: None,
    };
    let from_cli = Config::from_sources(&overrides, &env, None).expect("cli");
    assert!(!from_cli.enable_preview_mode);
}

#[test]
fn production_without_session_secret_fails() {
    let env = MapEnv::new().with("ARXIDE_ENV", "production");
    let err = Config::from_sources(&ConfigOverrides::default(), &env, None)
        .expect_err("production without a session secret must fail");
    assert_eq!(err.code(), "config_error");
    assert!(err.to_string().contains("SESSION_SECRET"));

    let env = env.with("SESSION_SECRET", "local-test-secret");
    let config = Config::from_sources(&ConfigOverrides::default(), &env, None).expect("config");
    assert!(config.is_production());
    assert_eq!(config.environment, Environment::Production);
    assert!(config.session_secret.is_some());
}

#[test]
fn an_invalid_llm_master_key_only_disables_the_backend_llm_configuration() {
    let invalid = Config::from_sources(
        &ConfigOverrides::default(),
        &MapEnv::new().with("LLM_MASTER_KEY", "not-a-key"),
        None,
    )
    .expect("an invalid key must not stop startup");

    assert!(invalid.llm_enabled);
    assert!(!invalid.backend_llm_config_enabled());
    assert!(invalid.llm_master_key.secret().is_none());
    assert!(invalid.llm_master_key.invalid_reason().is_some());
    assert!(matches!(
        invalid.llm_master_key,
        LlmMasterKey::Invalid { .. }
    ));
    assert_eq!(invalid.llm_daily_call_limit, 200);
    assert_eq!(invalid.llm_max_concurrency, 2);
    assert!(!invalid.enable_preview_mode);
    assert!(!invalid.mail_enabled);

    let short_base64 = Config::from_sources(
        &ConfigOverrides::default(),
        &MapEnv::new().with("LLM_MASTER_KEY", "MDEyMzQ1Njc4OWFi"),
        None,
    )
    .expect("config");
    assert!(!short_base64.backend_llm_config_enabled());
    assert!(
        short_base64
            .llm_master_key
            .invalid_reason()
            .expect("reason")
            .contains("12 bytes")
    );

    let hex = "0123456789abcdef".repeat(4);
    let valid_hex = Config::from_sources(
        &ConfigOverrides::default(),
        &MapEnv::new().with("LLM_MASTER_KEY", hex),
        None,
    )
    .expect("config");
    assert!(valid_hex.backend_llm_config_enabled());

    let base64 = "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";
    let valid_base64 = Config::from_sources(
        &ConfigOverrides::default(),
        &MapEnv::new().with("LLM_MASTER_KEY", base64),
        None,
    )
    .expect("config");
    assert!(valid_base64.backend_llm_config_enabled());

    let disabled = Config::from_sources(
        &ConfigOverrides::default(),
        &MapEnv::new()
            .with("LLM_MASTER_KEY", base64)
            .with("LLM_ENABLED", "false"),
        None,
    )
    .expect("config");
    assert!(!disabled.backend_llm_config_enabled());
}

#[test]
fn secrets_are_never_rendered_and_presence_is_reported() {
    let env = MapEnv::new()
        .with("SESSION_SECRET", "super-secret-session")
        .with("MAIL_SMTP_PASSWORD", "super-secret-mail");
    let config = Config::from_sources(&ConfigOverrides::default(), &env, None).expect("config");

    let rendered = format!("{config:?}");
    assert!(!rendered.contains("super-secret-session"));
    assert!(!rendered.contains("super-secret-mail"));
    assert!(rendered.contains("***"));

    let secret = config.session_secret.as_ref().expect("session secret");
    assert_eq!(format!("{secret}"), "***");
    assert_eq!(format!("{secret:?}"), "***");
    assert!(secret.is_set());
    assert_eq!(secret.expose_secret(), "super-secret-session");

    let report = config.secret_presence_report();
    assert_eq!(report.len(), 3);
    let session = report
        .iter()
        .find(|entry| entry.key == "SESSION_SECRET")
        .expect("session entry");
    assert_eq!(session.presence, SecretPresence::Set);
    assert_eq!(session.to_string(), "SESSION_SECRET=set");
    let master_key = report
        .iter()
        .find(|entry| entry.key == "LLM_MASTER_KEY")
        .expect("master key entry");
    assert_eq!(master_key.presence, SecretPresence::Unset);

    let joined = report
        .iter()
        .map(|entry| entry.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(!joined.contains("super-secret"));

    let empty = Config::from_sources(&ConfigOverrides::default(), &MapEnv::new(), None)
        .expect("empty config");
    assert!(
        empty
            .secret_presence_report()
            .iter()
            .all(|entry| entry.presence == SecretPresence::Unset)
    );
}

#[test]
fn dotenv_values_stay_literal() {
    let values = parse_dotenv(
        "# comment\n\nA=1\nexport B = two words \nC=\"quoted # value\"\nD='single'\nE=${A}\nF=value # trailing comment\n",
    )
    .expect("parse config text");

    assert_eq!(values.get("A").map(String::as_str), Some("1"));
    assert_eq!(values.get("B").map(String::as_str), Some("two words"));
    assert_eq!(values.get("C").map(String::as_str), Some("quoted # value"));
    assert_eq!(values.get("D").map(String::as_str), Some("single"));
    assert_eq!(values.get("E").map(String::as_str), Some("${A}"));
    assert_eq!(values.get("F").map(String::as_str), Some("value"));

    let err = parse_dotenv("NOT_A_PAIR\n").expect_err("a line without `=` must fail");
    assert_eq!(err.code(), "config_error");
}

#[test]
fn an_unknown_environment_or_log_format_is_rejected() {
    let err = Config::from_sources(
        &ConfigOverrides::default(),
        &MapEnv::new().with("ARXIDE_ENV", "staging"),
        None,
    )
    .expect_err("unknown environment");
    assert_eq!(err.code(), "config_error");

    let err = Config::from_sources(
        &ConfigOverrides::default(),
        &MapEnv::new().with("ARXIDE_LOG_FORMAT", "xml"),
        None,
    )
    .expect_err("unknown log format");
    assert_eq!(err.code(), "config_error");

    let err = Config::from_sources(
        &ConfigOverrides::default(),
        &MapEnv::new().with("ARXIDE_DB_POOL_SIZE", "0"),
        None,
    )
    .expect_err("empty reader pool");
    assert_eq!(err.code(), "config_error");
}
