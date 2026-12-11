use serde::{Deserialize, Serialize};

use crate::ai::{InputSource, OutputMode, schema::Summary};

pub(crate) const MAX_ATTEMPTS: i64 = 3;
pub(crate) const MAX_RETRY_DELAY: u64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Backend,
    Preview,
}

impl Mode {
    pub fn from_preview(preview: bool) -> Self {
        if preview {
            Self::Preview
        } else {
            Self::Backend
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Backend => "backend",
            Self::Preview => "preview",
        }
    }
}

#[derive(Clone)]
pub(crate) enum Owner {
    User(i64),
    Session(String),
}

impl Owner {
    pub fn user(&self) -> Option<i64> {
        match self {
            Self::User(user_id) => Some(*user_id),
            Self::Session(_) => None,
        }
    }

    pub fn session(&self) -> Option<&str> {
        match self {
            Self::Session(session) => Some(session),
            Self::User(_) => None,
        }
    }

    pub fn usage_key(&self) -> (&'static str, String) {
        match self {
            Self::User(user_id) => ("user", user_id.to_string()),
            Self::Session(session) => ("session", session.clone()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Queued,
    Running,
    RetryWait,
    Succeeded,
    Failed,
    FailedInvalidCredentials,
    ResultUnknown,
    Cancelled,
    ConfigChanged,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::RetryWait => "retry_wait",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::FailedInvalidCredentials => "failed_invalid_credentials",
            Self::ResultUnknown => "result_unknown",
            Self::Cancelled => "cancelled",
            Self::ConfigChanged => "config_changed",
        }
    }

    pub fn from_db(value: &str) -> Option<Self> {
        match value {
            "queued" => Some(Self::Queued),
            "running" => Some(Self::Running),
            "retry_wait" => Some(Self::RetryWait),
            "succeeded" => Some(Self::Succeeded),
            "failed" => Some(Self::Failed),
            "failed_invalid_credentials" => Some(Self::FailedInvalidCredentials),
            "result_unknown" => Some(Self::ResultUnknown),
            "cancelled" => Some(Self::Cancelled),
            "config_changed" => Some(Self::ConfigChanged),
            _ => None,
        }
    }

    pub fn active(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::RetryWait)
    }
}

/// Fixed error codes and public messages. Never carry provider diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Code {
    LlmSkippedNoKey,
    LlmDisabled,
    LlmConfigError,
    InvalidApiKey,
    InvalidBaseUrl,
    InvalidModel,
    InvalidRequest,
    InputBudgetExceeded,
    RateLimited,
    QuotaExceeded,
    ProviderBusy,
    ProviderError,
    ProviderTimeout,
    RequestTimeout,
    ProviderUnavailable,
    InvalidOutputMalformedJson,
    InvalidOutputSchema,
    InvalidOutputLength,
    InvalidOutputLabel,
    InvalidOutputCredentialEcho,
    LeaseExpired,
    ConfigChanged,
    ResultUnknown,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LlmSkippedNoKey => "llm_skipped_no_key",
            Self::LlmDisabled => "llm_disabled",
            Self::LlmConfigError => "llm_config_error",
            Self::InvalidApiKey => "invalid_api_key",
            Self::InvalidBaseUrl => "invalid_base_url",
            Self::InvalidModel => "invalid_model",
            Self::InvalidRequest => "invalid_request",
            Self::InputBudgetExceeded => "input_budget_exceeded",
            Self::RateLimited => "rate_limited",
            Self::QuotaExceeded => "quota_exceeded",
            Self::ProviderBusy => "provider_busy",
            Self::ProviderError => "provider_error",
            Self::ProviderTimeout => "provider_timeout",
            Self::RequestTimeout => "request_timeout",
            Self::ProviderUnavailable => "provider_unavailable",
            Self::InvalidOutputMalformedJson => "invalid_output_malformed_json",
            Self::InvalidOutputSchema => "invalid_output_schema",
            Self::InvalidOutputLength => "invalid_output_length",
            Self::InvalidOutputLabel => "invalid_output_label",
            Self::InvalidOutputCredentialEcho => "invalid_output_credential_echo",
            Self::LeaseExpired => "lease_expired",
            Self::ConfigChanged => "config_changed",
            Self::ResultUnknown => "result_unknown",
        }
    }

    pub fn from_db(value: &str) -> Option<Self> {
        [
            Self::LlmSkippedNoKey,
            Self::LlmDisabled,
            Self::LlmConfigError,
            Self::InvalidApiKey,
            Self::InvalidBaseUrl,
            Self::InvalidModel,
            Self::InvalidRequest,
            Self::InputBudgetExceeded,
            Self::RateLimited,
            Self::QuotaExceeded,
            Self::ProviderBusy,
            Self::ProviderError,
            Self::ProviderTimeout,
            Self::RequestTimeout,
            Self::ProviderUnavailable,
            Self::InvalidOutputMalformedJson,
            Self::InvalidOutputSchema,
            Self::InvalidOutputLength,
            Self::InvalidOutputLabel,
            Self::InvalidOutputCredentialEcho,
            Self::LeaseExpired,
            Self::ConfigChanged,
            Self::ResultUnknown,
        ]
        .into_iter()
        .find(|code| code.as_str() == value)
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::LlmSkippedNoKey => "AI reading needs an API key.",
            Self::LlmDisabled => "AI reading is disabled on this instance.",
            Self::LlmConfigError => "Contact an administrator to check AI reading settings.",
            Self::InvalidApiKey => "The API key is invalid or lacks permission.",
            Self::InvalidBaseUrl => "Enter a supported HTTPS API base URL.",
            Self::InvalidModel => "Enter a valid model name.",
            Self::InvalidRequest => "Check the request fields and try again.",
            Self::InputBudgetExceeded => "This paper’s title and abstract exceed the input budget.",
            Self::RateLimited => "The provider is limiting requests.",
            Self::QuotaExceeded => "The daily AI reading allowance has been reached.",
            Self::ProviderBusy => "AI reading has reached its concurrent request limit.",
            Self::ProviderError => "The provider returned an error.",
            Self::ProviderTimeout => "The provider request timed out.",
            Self::RequestTimeout => {
                "The request timed out. Check the task status before continuing."
            }
            Self::ProviderUnavailable => "The provider could not be reached.",
            Self::InvalidOutputMalformedJson
            | Self::InvalidOutputSchema
            | Self::InvalidOutputLength
            | Self::InvalidOutputLabel
            | Self::InvalidOutputCredentialEcho => "The provider returned an unusable summary.",
            Self::LeaseExpired => "This attempt expired during preparation.",
            Self::ConfigChanged => {
                "The provider settings changed. Start a new request to continue."
            }
            Self::ResultUnknown => "The outcome of the provider request is unknown.",
        }
    }
}

impl From<crate::ai::schema::OutputError> for Code {
    fn from(error: crate::ai::schema::OutputError) -> Self {
        use crate::ai::schema::OutputError;
        match error {
            OutputError::MalformedJson => Self::InvalidOutputMalformedJson,
            OutputError::Schema => Self::InvalidOutputSchema,
            OutputError::Length => Self::InvalidOutputLength,
            OutputError::Label => Self::InvalidOutputLabel,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Failure {
    pub code: Code,
    pub upstream_status: Option<u16>,
    pub effect: Effect,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Effect {
    Fail,
    Authentication,
    Retry { delay: Option<u64> },
    Unknown,
    ConfigChanged,
}

impl Failure {
    pub fn permanent(code: Code) -> Self {
        Self {
            code,
            upstream_status: None,
            effect: Effect::Fail,
        }
    }

    pub fn transition(self, attempt: i64, now: i64) -> (State, Option<i64>) {
        let state = match self.effect {
            Effect::Fail => State::Failed,
            Effect::Authentication => State::FailedInvalidCredentials,
            Effect::Unknown => State::ResultUnknown,
            Effect::ConfigChanged => State::ConfigChanged,
            Effect::Retry { delay } => {
                let delay = retry_delay(delay, attempt);
                if attempt < MAX_ATTEMPTS && delay <= MAX_RETRY_DELAY {
                    return (State::RetryWait, Some(now.saturating_add(delay as i64)));
                }
                State::Failed
            }
        };
        (state, None)
    }

    pub fn rate_limit_delay(self, attempt: i64) -> Option<i64> {
        match (self.code, self.effect) {
            (Code::RateLimited, Effect::Retry { delay }) => {
                Some(i64::try_from(retry_delay(delay, attempt)).unwrap_or(i64::MAX))
            }
            _ => None,
        }
    }
}

fn retry_delay(delay: Option<u64>, attempt: i64) -> u64 {
    delay.unwrap_or(if attempt <= 1 { 2 } else { 4 })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PaperSnapshot {
    pub arxiv_id: String,
    pub title: String,
    pub abstract_text: String,
}

pub(crate) struct Job {
    pub id: i64,
    pub mode: Mode,
    pub owner: Owner,
    pub paper_id: i64,
    pub paper_version: i64,
    pub paper: PaperSnapshot,
    pub attempt: i64,
    pub config_version: Option<i64>,
    pub expires_at: Option<i64>,
}

#[derive(Serialize)]
pub(crate) struct JobView {
    pub job_id: i64,
    pub status: State,
    pub paper_version: i64,
    pub output_mode: OutputMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_attempt: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<PublicError>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<ResultView>,
}

#[derive(Serialize)]
pub(crate) struct PublicError {
    pub code: Code,
    pub message: &'static str,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_status: Option<u16>,
}

#[derive(Serialize)]
pub(crate) struct ResultView {
    pub input_source: String,
    pub paper_version: i64,
    pub model: String,
    pub generated_at: i64,
    pub prompt_version: i64,
    pub schema_version: i64,
    pub topic_table_version: i64,
    pub provider_adapter_id: String,
    pub summary: Summary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_labels: Option<Vec<String>>,
}

pub(crate) struct InputIdentity {
    pub source: InputSource,
    pub sha256: String,
    pub model: String,
}
