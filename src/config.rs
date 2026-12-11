//! Immutable process configuration.
//!
//! Values are resolved with the precedence CLI overrides > environment >
//! config file > built-in default. The config file is a dotenv style
//! `KEY=VALUE` file; its path comes from `ARXIDE_CONFIG_FILE`, otherwise
//! `./.env` is used when it exists. No variable expansion and no escape
//! processing is applied to values. An empty value in the environment or in the
//! config file is treated as unset except for `ARXIV_CATEGORIES`, where an
//! explicitly empty list is invalid for fetch.
//!
//! `EnablePreviewMode` is resolved once at process start and never changes
//! afterwards; the web layer and the in-process worker share the same
//! `Arc<Config>`.
//!
//! Secrets are wrapped in [`SecretString`], whose `Debug` and `Display` only
//! print `***`. Startup logs report presence only, see
//! [`Config::secret_presence_report`].

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use axum::http::HeaderName;
use ipnet::IpNet;

use crate::domain::identity::DEV_LOGIN_ISSUER;
use crate::error::{AppError, Result};

/// Environment variable that points at the config file.
pub const CONFIG_FILE_ENV: &str = "ARXIDE_CONFIG_FILE";
/// Config file used when [`CONFIG_FILE_ENV`] is not set and the file exists.
pub const DEFAULT_CONFIG_FILE: &str = ".env";

const DEFAULT_BIND_ADDR: &str = "127.0.0.1:8080";
const DEFAULT_DATA_DIR: &str = "./data";
const DEFAULT_DATABASE_FILE: &str = "arxide.db";
const DEFAULT_ARXIV_CATEGORIES: &str = "cs.CV,cs.LG,cs.CL,cs.AI,cs.NE,cs.RO";
const DEFAULT_ARXIV_MIN_INTERVAL_MS: u64 = 3_000;
const DEFAULT_RUST_LOG: &str = "info,arxide=info";
const DEFAULT_DB_POOL_SIZE: usize = 4;
const DEFAULT_SESSION_TTL_SECONDS: u64 = 1_209_600;
const DEFAULT_LLM_DAILY_CALL_LIMIT: u64 = 200;
const DEFAULT_LLM_OWNER_DAILY_CALL_LIMIT: u64 = 20;
const DEFAULT_LLM_PREVIEW_TTL_SECONDS: u64 = 86_400;
const DEFAULT_LLM_MAX_CONCURRENCY: usize = 2;
const DEFAULT_LLM_PROVIDER_TIMEOUT_MS: u64 = 45_000;
const DEFAULT_LLM_REQUEST_TIMEOUT_MS: u64 = 60_000;
const DEFAULT_MAIL_SMTP_PORT: u16 = 587;

/// Deployment environment of the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Environment {
    /// Production deployment; requires an explicit session secret.
    Production,
    /// Local or test deployment.
    Development,
}

impl Environment {
    /// Whether this is the production environment.
    pub fn is_production(self) -> bool {
        matches!(self, Self::Production)
    }

    /// Configuration spelling of this environment.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Production => "production",
            Self::Development => "development",
        }
    }
}

impl fmt::Display for Environment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Log record encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    /// Human readable single line records.
    Human,
    /// One JSON object per record.
    Json,
}

impl LogFormat {
    /// Configuration spelling of this format.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Json => "json",
        }
    }
}

impl fmt::Display for LogFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A secret configuration value.
///
/// `Debug` and `Display` print `***` so that secrets cannot leak through
/// derived formatting, log fields or error messages.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    /// Wrap a raw secret value.
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Presence check that is safe to log.
    pub fn is_set(&self) -> bool {
        !self.0.is_empty()
    }

    /// Raw secret value. Never log or format the result into user-facing text.
    pub fn expose_secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// Presence of a secret, the only thing startup logs may report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretPresence {
    /// The secret is configured.
    Set,
    /// The secret is absent or unusable.
    Unset,
}

impl SecretPresence {
    /// Configuration spelling of this presence.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Set => "set",
            Self::Unset => "unset",
        }
    }
}

impl fmt::Display for SecretPresence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One line of [`Config::secret_presence_report`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecretPresenceEntry {
    /// Configuration key of the secret.
    pub key: &'static str,
    /// Whether the secret is configured.
    pub presence: SecretPresence,
}

impl SecretPresenceEntry {
    fn new(key: &'static str, secret: Option<&SecretString>) -> Self {
        Self {
            key,
            presence: match secret {
                Some(secret) if secret.is_set() => SecretPresence::Set,
                _ => SecretPresence::Unset,
            },
        }
    }
}

impl fmt::Display for SecretPresenceEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}={}", self.key, self.presence)
    }
}

/// State of the backend LLM master key.
///
/// An invalid key never stops startup; it only disables the backend LLM
/// provider configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlmMasterKey {
    /// `LLM_MASTER_KEY` is not configured.
    Absent,
    /// `LLM_MASTER_KEY` is configured but unusable.
    Invalid {
        /// Why the key was rejected; never contains the key itself.
        reason: String,
    },
    /// `LLM_MASTER_KEY` is usable for AEAD encryption.
    Valid(SecretString),
}

impl LlmMasterKey {
    /// The secret, only for a valid key.
    pub fn secret(&self) -> Option<&SecretString> {
        match self {
            Self::Valid(secret) => Some(secret),
            _ => None,
        }
    }

    /// Whether a usable key is configured.
    pub fn is_valid(&self) -> bool {
        matches!(self, Self::Valid(_))
    }

    /// Rejection reason for an invalid key.
    pub fn invalid_reason(&self) -> Option<&str> {
        match self {
            Self::Invalid { reason } => Some(reason),
            _ => None,
        }
    }
}

/// Read access to environment variables, so tests can inject values.
pub trait EnvSource {
    /// Value of `key`, if the variable is present.
    fn get(&self, key: &str) -> Option<String>;
}

/// The process environment.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemEnv;

impl EnvSource for SystemEnv {
    fn get(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }
}

/// An in-memory environment used by tests and tools.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MapEnv {
    entries: BTreeMap<String, String>,
}

impl MapEnv {
    /// An empty environment.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add one variable, builder style.
    pub fn with(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.entries.insert(key.into(), value.into());
        self
    }
}

impl EnvSource for MapEnv {
    fn get(&self, key: &str) -> Option<String> {
        self.entries.get(key).cloned()
    }
}

/// Values that the command line contributes to the configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigOverrides {
    /// `--enable-preview-mode true|false`; fixed for the process lifetime.
    pub enable_preview_mode: Option<bool>,
    /// `--bind <addr>`.
    pub bind_addr: Option<String>,
}

/// Identity headers that the designated reverse proxies set after authentication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedProxyConfig {
    pub cidrs: Vec<IpNet>,
    pub issuer: String,
    pub subject_header: HeaderName,
    pub username_header: HeaderName,
    pub email_header: HeaderName,
    pub admin_subjects: Vec<String>,
}

/// Immutable configuration shared by the web layer and the in-process worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// Deployment environment.
    pub environment: Environment,
    /// Address the HTTP server binds to.
    pub bind_addr: SocketAddr,
    /// Runtime data directory; holds the database and the lock files.
    pub data_dir: PathBuf,
    /// SQLite database file.
    pub database_path: PathBuf,
    /// Session signing secret; required in production.
    pub session_secret: Option<SecretString>,
    /// Lifetime of a new session and of its cookie `Max-Age`, in seconds.
    pub session_ttl_seconds: u64,
    /// Trusted reverse proxy identity settings, absent for anonymous-only deployments.
    pub trusted_proxy: Option<TrustedProxyConfig>,
    /// Allow explicitly configured username login in development.
    pub enable_dev_login: bool,
    /// `EnablePreviewMode`, fixed at process start.
    pub enable_preview_mode: bool,
    /// Exact HTTPS hosts the preview mode may call.
    pub preview_allowed_hosts: Vec<String>,
    /// Whether any AI entry point is enabled.
    pub llm_enabled: bool,
    /// Master key for AEAD encryption of backend provider settings.
    pub llm_master_key: LlmMasterKey,
    pub(crate) llm_master_key_version: u16,
    pub(crate) llm_master_key_history: BTreeMap<u16, SecretString>,
    /// Exact HTTPS hosts for the backend provider.
    pub llm_allowed_hosts: Vec<String>,
    /// Instance level daily provider call limit.
    pub llm_daily_call_limit: u64,
    /// Daily provider call limit per signed-in user or anonymous session.
    pub llm_owner_daily_call_limit: u64,
    /// Retention for preview jobs and their results.
    pub llm_preview_ttl_seconds: u64,
    /// Instance level provider concurrency limit.
    pub llm_max_concurrency: usize,
    /// Timeout of a single provider call.
    pub llm_provider_timeout_ms: u64,
    /// Timeout of a whole request that drives a provider call.
    pub llm_request_timeout_ms: u64,
    /// arXiv categories fetched by default.
    pub arxiv_categories: Vec<String>,
    /// Minimum interval between arXiv API requests.
    pub arxiv_min_interval_ms: u64,
    /// Whether optional mail digests are enabled.
    pub mail_enabled: bool,
    /// SMTP host; absent means mail is not configured.
    pub mail_smtp_host: Option<String>,
    /// SMTP port.
    pub mail_smtp_port: u16,
    /// SMTP user name.
    pub mail_smtp_username: Option<String>,
    /// SMTP password.
    pub mail_smtp_password: Option<SecretString>,
    /// Sender address of digest mails.
    pub mail_from: Option<String>,
    /// Whether optional thumbnail generation is enabled.
    pub thumbs_enabled: bool,
    /// Administrator-provided absolute path to `pdftoppm`.
    pub thumbs_pdftoppm: Option<PathBuf>,
    /// `tracing` filter directive, from `RUST_LOG`.
    pub rust_log: String,
    /// Log record encoding.
    pub log_format: LogFormat,
    /// Size of the bounded reader connection pool.
    pub db_pool_size: usize,
}

impl Config {
    /// Load the configuration from the process environment and the config file
    /// discovered through `ARXIDE_CONFIG_FILE` or `./.env`.
    pub fn load(overrides: &ConfigOverrides) -> Result<Self> {
        let env = SystemEnv;
        let config_file = match env.get(CONFIG_FILE_ENV) {
            Some(raw) if !raw.trim().is_empty() => Some(PathBuf::from(raw.trim())),
            _ => {
                let default = PathBuf::from(DEFAULT_CONFIG_FILE);
                if default.is_file() {
                    Some(default)
                } else {
                    None
                }
            }
        };
        Self::from_sources(overrides, &env, config_file.as_deref())
    }

    /// Load the configuration from explicit sources. `config_file` is read when
    /// given; a missing file is an error.
    pub fn from_sources(
        overrides: &ConfigOverrides,
        env: &dyn EnvSource,
        config_file: Option<&Path>,
    ) -> Result<Self> {
        let file_values = match config_file {
            Some(path) => parse_dotenv_file(path)?,
            None => BTreeMap::new(),
        };
        let source = Source {
            env,
            file: &file_values,
        };

        let environment = match source.optional("ARXIDE_ENV") {
            Some(raw) => parse_environment(&raw)?,
            None => Environment::Development,
        };

        let data_dir = PathBuf::from(source.string("DATA_DIR", DEFAULT_DATA_DIR));
        let database_path = match source.optional("DATABASE_PATH") {
            Some(raw) => PathBuf::from(raw),
            None => data_dir.join(DEFAULT_DATABASE_FILE),
        };

        let bind_addr = match overrides.bind_addr.as_deref() {
            Some(raw) => parse_bind_addr(raw)?,
            None => match source.optional("BIND_ADDR") {
                Some(raw) => parse_bind_addr(&raw)?,
                None => parse_bind_addr(DEFAULT_BIND_ADDR)?,
            },
        };

        let enable_preview_mode = match overrides.enable_preview_mode {
            Some(value) => value,
            None => source.bool("ENABLE_PREVIEW_MODE", false)?,
        };

        let session_secret = source.optional("SESSION_SECRET").map(SecretString::new);
        if environment.is_production() && session_secret.is_none() {
            return Err(AppError::config(
                "ARXIDE_ENV=production requires SESSION_SECRET; there is no default session secret",
            ));
        }
        let session_ttl_seconds =
            source.number("SESSION_TTL_SECONDS", DEFAULT_SESSION_TTL_SECONDS)?;
        if session_ttl_seconds == 0 {
            return Err(AppError::config("SESSION_TTL_SECONDS must be at least 1"));
        }
        let enable_dev_login = source.bool("ENABLE_DEV_LOGIN", false)?;
        if enable_dev_login && environment.is_production() {
            return Err(AppError::config(
                "ENABLE_DEV_LOGIN requires ARXIDE_ENV=development",
            ));
        }
        let trusted_proxy = parse_trusted_proxy(&source)?;

        let llm_enabled = source.bool("LLM_ENABLED", true)?;
        let llm_master_key = match source.optional("LLM_MASTER_KEY") {
            Some(raw) => validate_master_key(&raw),
            None => LlmMasterKey::Absent,
        };
        let (llm_master_key, llm_master_key_version, llm_master_key_history) =
            read_key_versions(&source, llm_master_key);
        let llm_daily_call_limit =
            source.number("LLM_DAILY_CALL_LIMIT", DEFAULT_LLM_DAILY_CALL_LIMIT)?;
        let llm_owner_daily_call_limit = source.number(
            "LLM_OWNER_DAILY_CALL_LIMIT",
            DEFAULT_LLM_OWNER_DAILY_CALL_LIMIT,
        )?;
        let llm_preview_ttl_seconds =
            source.number("LLM_PREVIEW_TTL_SECONDS", DEFAULT_LLM_PREVIEW_TTL_SECONDS)?;
        if llm_preview_ttl_seconds == 0 || llm_preview_ttl_seconds > i64::MAX as u64 {
            return Err(AppError::config("LLM_PREVIEW_TTL_SECONDS is out of range"));
        }
        let llm_max_concurrency =
            source.number("LLM_MAX_CONCURRENCY", DEFAULT_LLM_MAX_CONCURRENCY)?;
        if !(1..=tokio::sync::Semaphore::MAX_PERMITS).contains(&llm_max_concurrency) {
            return Err(AppError::config("LLM_MAX_CONCURRENCY is out of range"));
        }
        let llm_provider_timeout_ms =
            source.number("LLM_PROVIDER_TIMEOUT_MS", DEFAULT_LLM_PROVIDER_TIMEOUT_MS)?;
        let llm_request_timeout_ms =
            source.number("LLM_REQUEST_TIMEOUT_MS", DEFAULT_LLM_REQUEST_TIMEOUT_MS)?;

        let db_pool_size = source.number("ARXIDE_DB_POOL_SIZE", DEFAULT_DB_POOL_SIZE)?;
        if db_pool_size == 0 {
            return Err(AppError::config("ARXIDE_DB_POOL_SIZE must be at least 1"));
        }

        let rust_log = source.string("RUST_LOG", DEFAULT_RUST_LOG);
        let log_format = match source.optional("ARXIDE_LOG_FORMAT") {
            Some(raw) => parse_log_format(&raw)?,
            None => LogFormat::Human,
        };

        Ok(Self {
            environment,
            bind_addr,
            data_dir,
            database_path,
            session_secret,
            session_ttl_seconds,
            trusted_proxy,
            enable_dev_login,
            enable_preview_mode,
            preview_allowed_hosts: split_hosts(
                &source.optional("PREVIEW_ALLOWED_HOSTS").unwrap_or_default(),
            ),
            llm_enabled,
            llm_master_key,
            llm_master_key_version,
            llm_master_key_history,
            llm_allowed_hosts: split_hosts(
                &source
                    .defined("LLM_ALLOWED_HOSTS")
                    .unwrap_or_else(|| "api.openai.com".to_owned()),
            ),
            llm_daily_call_limit,
            llm_owner_daily_call_limit,
            llm_preview_ttl_seconds,
            llm_max_concurrency,
            llm_provider_timeout_ms,
            llm_request_timeout_ms,
            arxiv_categories: split_list(
                &source
                    .defined("ARXIV_CATEGORIES")
                    .unwrap_or_else(|| DEFAULT_ARXIV_CATEGORIES.to_string()),
            ),
            arxiv_min_interval_ms: source
                .number("ARXIV_MIN_INTERVAL_MS", DEFAULT_ARXIV_MIN_INTERVAL_MS)?,
            mail_enabled: source.bool("MAIL_ENABLED", false)?,
            mail_smtp_host: source.optional("MAIL_SMTP_HOST"),
            mail_smtp_port: source
                .number("MAIL_SMTP_PORT", DEFAULT_MAIL_SMTP_PORT)
                .unwrap_or(0),
            mail_smtp_username: source.optional("MAIL_SMTP_USERNAME"),
            mail_smtp_password: source.optional("MAIL_SMTP_PASSWORD").map(SecretString::new),
            mail_from: source.optional("MAIL_FROM"),
            thumbs_enabled: source.bool("THUMBS_ENABLED", false)?,
            thumbs_pdftoppm: source.optional("THUMBS_PDFTOPPM").map(PathBuf::from),
            rust_log,
            log_format,
            db_pool_size,
        })
    }

    /// Whether this is a production deployment.
    pub fn is_production(&self) -> bool {
        self.environment.is_production()
    }

    /// Lifetime of a new session and of its cookie `Max-Age`.
    pub fn session_ttl(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.session_ttl_seconds)
    }

    /// Whether backend LLM provider settings can be stored and used.
    ///
    /// This needs the AI entry points to be enabled and a valid master key.
    pub fn backend_llm_config_enabled(&self) -> bool {
        self.llm_enabled && self.llm_master_key.is_valid()
    }

    /// Presence of every secret, for the startup log.
    pub fn secret_presence_report(&self) -> Vec<SecretPresenceEntry> {
        vec![
            SecretPresenceEntry::new("SESSION_SECRET", self.session_secret.as_ref()),
            SecretPresenceEntry::new("LLM_MASTER_KEY", self.llm_master_key.secret()),
            SecretPresenceEntry::new("MAIL_SMTP_PASSWORD", self.mail_smtp_password.as_ref()),
        ]
    }
}

fn parse_trusted_proxy(source: &Source<'_>) -> Result<Option<TrustedProxyConfig>> {
    let (networks, issuer) = match (
        source.optional("TRUSTED_PROXY_CIDRS"),
        source.optional("TRUSTED_PROXY_ISSUER"),
    ) {
        (None, None) => return Ok(None),
        (Some(networks), Some(issuer)) => (networks, issuer),
        _ => {
            return Err(AppError::config(
                "TRUSTED_PROXY_CIDRS and TRUSTED_PROXY_ISSUER must be configured together",
            ));
        }
    };
    if issuer.len() > 256 || issuer.chars().any(char::is_control) || issuer == DEV_LOGIN_ISSUER {
        return Err(AppError::config("invalid TRUSTED_PROXY_ISSUER"));
    }
    let cidrs: Vec<IpNet> = split_list(&networks)
        .iter()
        .map(|network| {
            network.parse().map_err(|_| {
                AppError::config("TRUSTED_PROXY_CIDRS must contain IPv4 or IPv6 CIDR networks")
            })
        })
        .collect::<Result<_>>()?;
    if cidrs.is_empty() {
        return Err(AppError::config(
            "TRUSTED_PROXY_CIDRS must contain at least one CIDR network",
        ));
    }
    let parse_header = |key, default| -> Result<HeaderName> {
        let raw = source.string(key, default);
        let name = HeaderName::try_from(raw)
            .map_err(|_| AppError::config(format!("{key} must be a valid HTTP header name")))?;
        if matches!(
            name.as_str(),
            "cookie"
                | "set-cookie"
                | "authorization"
                | "host"
                | "forwarded"
                | "x-forwarded-for"
                | "x-real-ip"
                | "proxy-authorization"
        ) {
            return Err(AppError::config(format!(
                "{key} must identify a dedicated proxy header"
            )));
        }
        Ok(name)
    };
    let subject_header = parse_header("TRUSTED_PROXY_SUBJECT_HEADER", "x-arxide-subject")?;
    let username_header = parse_header("TRUSTED_PROXY_USERNAME_HEADER", "x-arxide-username")?;
    let email_header = parse_header("TRUSTED_PROXY_EMAIL_HEADER", "x-arxide-email")?;
    if subject_header == username_header
        || subject_header == email_header
        || username_header == email_header
    {
        return Err(AppError::config(
            "trusted proxy identity headers must have distinct names",
        ));
    }
    let admin_subjects = split_list(
        &source
            .optional("TRUSTED_PROXY_ADMIN_SUBJECTS")
            .unwrap_or_default(),
    );
    if admin_subjects
        .iter()
        .any(|subject| subject.len() > 256 || subject.chars().any(char::is_control))
    {
        return Err(AppError::config("invalid TRUSTED_PROXY_ADMIN_SUBJECTS"));
    }
    Ok(Some(TrustedProxyConfig {
        cidrs,
        issuer,
        subject_header,
        username_header,
        email_header,
        admin_subjects,
    }))
}

/// Parsed key/value pairs of a dotenv style file.
pub fn parse_dotenv(text: &str) -> Result<BTreeMap<String, String>> {
    parse_dotenv_inner(text).map_err(AppError::config)
}

fn parse_dotenv_file(path: &Path) -> Result<BTreeMap<String, String>> {
    let text = std::fs::read_to_string(path)
        .map_err(|err| AppError::io(format!("read config file {}", path.display()), err))?;
    parse_dotenv_inner(&text)
        .map_err(|message| AppError::config(format!("{}: {message}", path.display())))
}

fn parse_dotenv_inner(text: &str) -> std::result::Result<BTreeMap<String, String>, String> {
    let mut values = BTreeMap::new();
    for (index, raw_line) in text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim();
        let Some((key, raw_value)) = line.split_once('=') else {
            return Err(format!("line {}: expected KEY=VALUE", index + 1));
        };
        let key = key.trim();
        if key.is_empty() || key.contains(char::is_whitespace) {
            return Err(format!("line {}: invalid key `{key}`", index + 1));
        }
        values.insert(key.to_string(), parse_dotenv_value(raw_value));
    }
    Ok(values)
}

fn parse_dotenv_value(raw: &str) -> String {
    let trimmed = raw.trim();
    for quote in ['"', '\''] {
        if trimmed.len() >= 2 && trimmed.starts_with(quote) && trimmed.ends_with(quote) {
            return trimmed[1..trimmed.len() - 1].to_string();
        }
    }
    match trimmed.find(" #") {
        Some(position) => trimmed[..position].trim_end().to_string(),
        None => trimmed.to_string(),
    }
}

struct Source<'a> {
    env: &'a dyn EnvSource,
    file: &'a BTreeMap<String, String>,
}

impl Source<'_> {
    fn defined(&self, key: &str) -> Option<String> {
        self.env.get(key).or_else(|| self.file.get(key).cloned())
    }

    fn optional(&self, key: &str) -> Option<String> {
        if let Some(value) = self.env.get(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        self.file
            .get(key)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    }

    fn string(&self, key: &str, default: &str) -> String {
        self.optional(key).unwrap_or_else(|| default.to_string())
    }

    fn bool(&self, key: &str, default: bool) -> Result<bool> {
        match self.optional(key) {
            Some(raw) => parse_bool(key, &raw),
            None => Ok(default),
        }
    }

    fn number<T: FromStr>(&self, key: &str, default: T) -> Result<T> {
        match self.optional(key) {
            Some(raw) => parse_number(key, &raw),
            None => Ok(default),
        }
    }
}

fn parse_environment(raw: &str) -> Result<Environment> {
    match raw {
        "production" => Ok(Environment::Production),
        "development" => Ok(Environment::Development),
        other => Err(AppError::config(format!(
            "ARXIDE_ENV must be `production` or `development`, got `{other}`"
        ))),
    }
}

fn parse_log_format(raw: &str) -> Result<LogFormat> {
    match raw {
        "human" => Ok(LogFormat::Human),
        "json" => Ok(LogFormat::Json),
        other => Err(AppError::config(format!(
            "ARXIDE_LOG_FORMAT must be `human` or `json`, got `{other}`"
        ))),
    }
}

fn parse_bind_addr(raw: &str) -> Result<SocketAddr> {
    raw.parse::<SocketAddr>().map_err(|_| {
        AppError::config(format!(
            "BIND_ADDR must be a socket address such as 127.0.0.1:8080, got `{raw}`"
        ))
    })
}

fn parse_bool(key: &str, raw: &str) -> Result<bool> {
    match raw.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        other => Err(AppError::config(format!(
            "{key} must be a boolean (true|false), got `{other}`"
        ))),
    }
}

fn parse_number<T: FromStr>(key: &str, raw: &str) -> Result<T> {
    raw.parse::<T>()
        .map_err(|_| AppError::config(format!("{key} must be an integer, got `{raw}`")))
}

fn split_list(raw: &str) -> Vec<String> {
    let mut items: Vec<String> = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() || items.iter().any(|item| item == trimmed) {
            continue;
        }
        items.push(trimmed.to_string());
    }
    items
}

fn split_hosts(raw: &str) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for part in raw.split(',') {
        let host = part.trim().to_ascii_lowercase();
        if host.is_empty() || hosts.contains(&host) {
            continue;
        }
        hosts.push(host);
    }
    hosts
}

fn validate_master_key(raw: &str) -> LlmMasterKey {
    if raw.len() == 64 && raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return LlmMasterKey::Valid(SecretString::new(raw));
    }
    match decode_standard_base64(raw) {
        Some(bytes) if bytes.len() == 32 => LlmMasterKey::Valid(SecretString::new(raw)),
        Some(bytes) => LlmMasterKey::Invalid {
            reason: format!("Base64 key decodes to {} bytes, expected 32", bytes.len()),
        },
        None => LlmMasterKey::Invalid {
            reason: "key must be 64 hex characters or standard Base64 of 32 bytes".to_string(),
        },
    }
}

fn read_key_versions(
    source: &Source<'_>,
    current: LlmMasterKey,
) -> (LlmMasterKey, u16, BTreeMap<u16, SecretString>) {
    let invalid = || {
        (
            LlmMasterKey::Invalid {
                reason: "master key versions must be unique, positive u16 values with valid keys"
                    .to_owned(),
            },
            1,
            BTreeMap::new(),
        )
    };
    let version = match source.number("LLM_MASTER_KEY_VERSION", 1u16) {
        Ok(version) if version > 0 => version,
        _ => return invalid(),
    };
    let mut history = BTreeMap::new();
    if let Some(raw) = source.optional("LLM_MASTER_KEY_HISTORY") {
        for entry in raw.split(',') {
            let Some((specified, key)) = entry.trim().split_once('=') else {
                return invalid();
            };
            let Ok(previous) = specified.parse::<u16>() else {
                return invalid();
            };
            let LlmMasterKey::Valid(key) = validate_master_key(key.trim()) else {
                return invalid();
            };
            if previous == 0 || previous >= version || history.insert(previous, key).is_some() {
                return invalid();
            }
        }
    }
    (current, version, history)
}

pub(crate) fn decode_llm_key(raw: &str) -> Option<[u8; 32]> {
    if raw.len() == 64 && raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        let mut decoded = [0; 32];
        for (index, target) in decoded.iter_mut().enumerate() {
            *target = u8::from_str_radix(&raw[index * 2..index * 2 + 2], 16).ok()?;
        }
        Some(decoded)
    } else {
        decode_standard_base64(raw)?.try_into().ok()
    }
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decode standard padded Base64. Returns `None` for any invalid input.
fn decode_standard_base64(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    let (groups, remainder) = bytes.as_chunks::<4>();
    if groups.is_empty() || !remainder.is_empty() {
        return None;
    }
    let group_count = groups.len();
    let mut out = Vec::with_capacity(group_count * 3);
    for (index, group) in groups.iter().enumerate() {
        let padding = group.iter().rev().take_while(|&&byte| byte == b'=').count();
        if padding > 2 || (padding > 0 && index + 1 != group_count) {
            return None;
        }
        let mut accumulator: u32 = 0;
        for &byte in group {
            let value = if byte == b'=' { 0 } else { base64_value(byte)? };
            accumulator = (accumulator << 6) | u32::from(value);
        }
        out.push((accumulator >> 16) as u8);
        if padding < 2 {
            out.push((accumulator >> 8) as u8);
        }
        if padding < 1 {
            out.push(accumulator as u8);
        }
    }
    Some(out)
}
