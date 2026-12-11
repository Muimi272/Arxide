//! AI reading API, signed-session authorization, and backend settings.

#[cfg(test)]
mod tests;

use askama::Template;
use axum::extract::{
    FromRequest, Path, Query, Request, State as ExtractState,
    rejection::{JsonRejection, QueryRejection},
};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde::Deserialize;
use serde_json::json;
use tokio::time::{Instant, timeout_at};

use crate::AppError;
use crate::ai::{OutputMode, provider, schema, service::AiService, settings};
use crate::db::unix_now;
use crate::domain::paper::is_canonical_arxiv_id;
use crate::worker::{self, Code, Job, JobView, Mode, Owner, State, Submission, Submitted};

use super::AppState;
use super::session::{SessionContext, SessionId};
use super::views::{DateText, WebError, WebResult, render};

const CSRF_HEADER: &str = "x-csrf-token";
const IDEMPOTENCY_HEADER: &str = "idempotency-key";

#[derive(Clone)]
pub(super) struct AiState {
    web: AppState,
    service: AiService,
}

pub(super) fn routes<S: Clone + Send + Sync + 'static>(
    web: AppState,
    service: AiService,
) -> Router<S> {
    Router::new()
        .route("/api/ai/jobs", get(list).post(submit_backend))
        .route("/api/ai/jobs/{id}", get(status))
        .route("/api/ai/jobs/{id}/cancel", post(cancel))
        .route("/api/ai/jobs/{id}/labels", post(edit_labels))
        .route("/api/ai/preview/advance", post(advance_preview))
        .route("/settings/llm", get(settings_page).post(save_settings))
        .with_state(AiState { web, service })
}

pub(super) struct ReadingPanel {
    pub message: &'static str,
    pub preview: bool,
    pub enabled: bool,
    pub can_edit: bool,
    pub sign_in: bool,
    pub csrf: String,
    pub topics: &'static [schema::Topic],
}

pub(super) fn panel(
    state: &AppState,
    headers: &HeaderMap,
    context: &SessionContext,
) -> crate::Result<(ReadingPanel, Option<String>)> {
    let config = &state.config;
    let preview = config.enable_preview_mode;
    let sign_in = config.llm_enabled && !preview && context.user_id.is_none();
    let enabled = config.llm_enabled
        && (if preview {
            !config.preview_allowed_hosts.is_empty()
        } else {
            !sign_in
        });
    let message = if !config.llm_enabled {
        "AI reading is disabled on this instance."
    } else if preview && !enabled {
        "Preview AI reading is unavailable on this instance."
    } else if sign_in {
        "Sign in to request AI reading."
    } else if preview {
        "Enter an API key to use AI reading."
    } else {
        "Generate a summary for this paper."
    };
    let (session, cookie) = if enabled && preview && context.session_id.is_none() {
        let ensured = state.ensure_session(headers)?;
        (ensured.context.session_id, ensured.set_cookie)
    } else {
        (context.session_id.clone(), None)
    };
    let csrf = session
        .as_ref()
        .map(|id| state.sessions.keys().csrf_token(id))
        .unwrap_or_default();
    Ok((
        ReadingPanel {
            message,
            preview,
            enabled,
            can_edit: context.user_id.is_some(),
            sign_in,
            csrf,
            topics: schema::topics(),
        },
        cookie,
    ))
}

#[derive(Deserialize)]
struct BackendRequest {
    paper_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewRequest {
    paper_id: Option<String>,
    job_id: Option<i64>,
    expected_attempt: Option<i64>,
    base_url: Option<String>,
    api_key: Option<String>,
    model: Option<String>,
    #[serde(default)]
    output_mode: OutputMode,
}

#[derive(Deserialize)]
struct PaperQuery {
    paper_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LabelRequest {
    labels: Vec<String>,
}

async fn status(
    ExtractState(state): ExtractState<AiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let id = parse_job_id(&id)?;
    Ok(job_reply(
        StatusCode::OK,
        state.job_status(&headers, id).await?,
    ))
}

async fn list(
    ExtractState(state): ExtractState<AiState>,
    headers: HeaderMap,
    query: std::result::Result<Query<PaperQuery>, QueryRejection>,
) -> ApiResult<Response> {
    let Query(query) = query.map_err(|_| ApiError::input(Code::InvalidRequest))?;
    valid_paper(&query.paper_id)?;
    let Some(id) = state.web.session_id(&headers) else {
        return Ok(Json(json!({"jobs":[]})).into_response());
    };
    let mode = state.service.mode();
    let web = state.web.clone();
    let jobs = state
        .service
        .read(move |connection| {
            let context = web.session_in(connection, &id)?;
            let Some(owner) = owner(&context, mode) else {
                return Ok(Vec::new());
            };
            worker::list(connection, mode, &owner, &query.paper_id, unix_now())
        })
        .await?;
    Ok(Json(json!({"jobs":jobs})).into_response())
}

async fn submit_backend(
    ExtractState(state): ExtractState<AiState>,
    request: Request,
) -> ApiResult<Response> {
    state.expect_mode(Mode::Backend)?;
    if !state.web.config.llm_enabled {
        return Ok(skipped(Code::LlmDisabled));
    }
    let headers = request.headers().clone();
    let id = state.mutation_session(&headers).await?;
    let key = operation_key(&headers)?.to_owned();
    let body = body::<BackendRequest>(&state, request).await?;
    valid_paper(&body.paper_id)?;
    let web = state.web.clone();
    let submitted = state
        .service
        .write(move |connection| {
            let Some(owner) = owner(&web.session_in(connection, &id)?, Mode::Backend) else {
                return Ok(None);
            };
            let submission = Submission {
                arxiv_id: &body.paper_id,
                idempotency_key: &key,
                output_mode: OutputMode::JsonSchema,
            };
            let now = unix_now();
            if let Some(existing) =
                worker::existing_submission(connection, Mode::Backend, &owner, &submission, now)?
            {
                return Ok(Some(Ok(existing)));
            }
            let Some(active) = settings::view(connection)? else {
                return Ok(Some(Err(Code::LlmSkippedNoKey)));
            };
            if active.auth_failed {
                return Ok(Some(Err(Code::InvalidApiKey)));
            }
            if let Err(code) = settings::load(connection, &web.config, active.version)? {
                return Ok(Some(Err(code)));
            }
            Ok(Some(Ok(worker::submit(
                connection,
                Mode::Backend,
                &owner,
                &submission,
                now,
                None,
            )?)))
        })
        .await?
        .ok_or(ApiError::Auth)?;
    match submitted {
        Err(Code::LlmSkippedNoKey) => Ok(skipped(Code::LlmSkippedNoKey)),
        Err(code) => Err(ApiError::Code(StatusCode::SERVICE_UNAVAILABLE, code)),
        Ok(Submitted::Created(id)) => Ok(job_reply(
            StatusCode::ACCEPTED,
            state.job_status(&headers, id).await?,
        )),
        Ok(Submitted::Existing(id)) => Ok(job_reply(
            StatusCode::OK,
            state.job_status(&headers, id).await?,
        )),
        Ok(Submitted::Conflict) => Err(ApiError::Conflict),
        Ok(Submitted::MissingPaper) => Err(ApiError::Missing),
    }
}

async fn advance_preview(
    ExtractState(state): ExtractState<AiState>,
    request: Request,
) -> ApiResult<Response> {
    state.expect_mode(Mode::Preview)?;
    if !state.web.config.llm_enabled {
        return Ok(skipped(Code::LlmDisabled));
    }
    let deadline = state.service.deadline();
    timeout_at(deadline, advance_preview_until(state, request, deadline))
        .await
        .map_err(|_| ApiError::Code(StatusCode::GATEWAY_TIMEOUT, Code::RequestTimeout))?
}

async fn advance_preview_until(
    state: AiState,
    request: Request,
    deadline: Instant,
) -> ApiResult<Response> {
    let headers = request.headers().clone();
    let session = state.mutation_session(&headers).await?;
    let body = body::<PreviewRequest>(&state, request).await?;
    let key = body.api_key.as_deref().unwrap_or_default();
    if let Err(error) = provider::validate_key(key) {
        return if error == Code::LlmSkippedNoKey {
            Ok(skipped(error))
        } else {
            Err(ApiError::input(error))
        };
    }
    let credentials = provider::Credentials::validate(
        body.base_url.as_deref().unwrap_or_default(),
        key,
        body.model.as_deref().unwrap_or_default(),
        body.output_mode,
        &state.web.config.preview_allowed_hosts,
    )
    .map_err(ApiError::input)?;
    let advance = match (body.paper_id, body.job_id, body.expected_attempt) {
        (Some(paper), None, None) => {
            valid_paper(&paper)?;
            let operation = operation_key(&headers)?;
            if credentials.echoes(operation) {
                return Err(ApiError::input(Code::InvalidRequest));
            }
            Advance::First {
                paper,
                key: operation.to_owned(),
                output_mode: body.output_mode,
            }
        }
        (None, Some(id), Some(attempt))
            if id > 0 && (1..=worker::MAX_ATTEMPTS).contains(&attempt) =>
        {
            Advance::Again { id, attempt }
        }
        _ => return Err(ApiError::input(Code::InvalidRequest)),
    };
    let permit = state.service.try_permit();
    let has_permit = permit.is_some();
    let web = state.web.clone();
    let service = state.service.clone();
    let claim = state
        .service
        .write(move |connection| {
            let Some(owner) = owner(&web.session_in(connection, &session)?, Mode::Preview) else {
                return Ok(Claim::Unauthenticated);
            };
            let now = unix_now();
            let ttl = web.config.llm_preview_ttl_seconds as i64;
            let (id, expected) = match advance {
                Advance::First {
                    paper,
                    key,
                    output_mode,
                } => {
                    let request = Submission {
                        arxiv_id: &paper,
                        idempotency_key: &key,
                        output_mode,
                    };
                    match worker::submit(
                        connection,
                        Mode::Preview,
                        &owner,
                        &request,
                        now,
                        Some(now.saturating_add(ttl)),
                    )? {
                        Submitted::Created(id) => (id, 1),
                        Submitted::Existing(id) => return Ok(Claim::Read(id)),
                        Submitted::Conflict => return Ok(Claim::Conflict),
                        Submitted::MissingPaper => return Ok(Claim::Missing),
                    }
                }
                Advance::Again { id, attempt } => {
                    let Some(stored_mode) =
                        worker::preview_output_mode(connection, &owner, id, now)?
                    else {
                        return Ok(Claim::Missing);
                    };
                    if stored_mode != body.output_mode {
                        return Ok(Claim::Conflict);
                    }
                    (id, attempt)
                }
            };
            if has_permit && Instant::now() < deadline {
                if let Some(job) = worker::claim_preview(
                    connection,
                    &owner,
                    id,
                    expected,
                    now,
                    service.lease_until(now),
                )? {
                    return Ok(Claim::Execute(Box::new(job)));
                }
                return Ok(Claim::Read(id));
            }
            Ok(Claim::Busy(id))
        })
        .await?;
    match claim {
        Claim::Execute(job) => {
            let id = job.id;
            state
                .service
                .execute(
                    *job,
                    credentials,
                    deadline,
                    permit.expect("claim reserves a permit"),
                )
                .await?;
            let view = state.job_status(&headers, id).await?;
            Ok(job_reply(preview_status(&view), view))
        }
        Claim::Read(id) => {
            let view = state.job_status(&headers, id).await?;
            let status = if view.status == State::Running {
                StatusCode::ACCEPTED
            } else {
                StatusCode::OK
            };
            Ok(job_reply(status, view))
        }
        Claim::Busy(id) => {
            let mut view = state.job_status(&headers, id).await?;
            if view.status != State::Queued && view.status != State::RetryWait {
                let status = if view.status == State::Running {
                    StatusCode::ACCEPTED
                } else {
                    StatusCode::OK
                };
                return Ok(job_reply(status, view));
            }
            view.retry_after = Some(view.retry_after.unwrap_or(1).max(1));
            if view.error.is_none() {
                view.error = Some(worker::PublicError {
                    code: Code::ProviderBusy,
                    message: Code::ProviderBusy.message(),
                    retryable: true,
                    upstream_status: None,
                });
            }
            Ok(job_reply(StatusCode::TOO_MANY_REQUESTS, view))
        }
        Claim::Conflict => Err(ApiError::Conflict),
        Claim::Missing => Err(ApiError::Missing),
        Claim::Unauthenticated => Err(ApiError::Auth),
    }
}

enum Advance {
    First {
        paper: String,
        key: String,
        output_mode: OutputMode,
    },
    Again {
        id: i64,
        attempt: i64,
    },
}

enum Claim {
    Read(i64),
    Execute(Box<Job>),
    Busy(i64),
    Conflict,
    Missing,
    Unauthenticated,
}

fn preview_status(view: &JobView) -> StatusCode {
    match view.error.as_ref().map(|error| error.code) {
        Some(
            Code::InvalidApiKey
            | Code::ProviderError
            | Code::ProviderUnavailable
            | Code::InvalidOutputMalformedJson
            | Code::InvalidOutputSchema
            | Code::InvalidOutputLength
            | Code::InvalidOutputLabel
            | Code::InvalidOutputCredentialEcho,
        ) => StatusCode::BAD_GATEWAY,
        Some(Code::ProviderTimeout) => StatusCode::GATEWAY_TIMEOUT,
        Some(Code::RateLimited | Code::QuotaExceeded) => StatusCode::TOO_MANY_REQUESTS,
        Some(Code::InvalidBaseUrl) => StatusCode::BAD_REQUEST,
        Some(Code::InputBudgetExceeded) => StatusCode::UNPROCESSABLE_ENTITY,
        _ if view.status == State::Running => StatusCode::ACCEPTED,
        _ => StatusCode::OK,
    }
}

async fn cancel(
    ExtractState(state): ExtractState<AiState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let id = parse_job_id(&id)?;
    let session = state.mutation_session(&headers).await?;
    let web = state.web.clone();
    let mode = state.service.mode();
    let found = state
        .service
        .write(move |connection| {
            let Some(owner) = owner(&web.session_in(connection, &session)?, mode) else {
                return Ok(false);
            };
            worker::cancel(connection, mode, &owner, id, unix_now())
        })
        .await?;
    if !found {
        return Err(ApiError::Missing);
    }
    Ok(job_reply(
        StatusCode::OK,
        state.job_status(&headers, id).await?,
    ))
}

async fn edit_labels(
    ExtractState(state): ExtractState<AiState>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let id = parse_job_id(&id)?;
    let headers = request.headers().clone();
    let session = state.mutation_session(&headers).await?;
    let body = body::<LabelRequest>(&state, request).await?;
    schema::validate_labels(&body.labels).map_err(|error| ApiError::input(error.into()))?;
    let web = state.web.clone();
    let mode = state.service.mode();
    let found = state
        .service
        .write(move |connection| {
            let Some(user) = web.session_in(connection, &session)?.user_id else {
                return Ok(false);
            };
            worker::edit_labels(connection, mode, user, id, &body.labels, unix_now())
        })
        .await?;
    if !found {
        return Err(ApiError::Missing);
    }
    Ok(job_reply(
        StatusCode::OK,
        state.job_status(&headers, id).await?,
    ))
}

impl AiState {
    fn expect_mode(&self, mode: Mode) -> ApiResult<()> {
        if self.service.mode() != mode {
            return Err(ApiError::Missing);
        }
        Ok(())
    }

    async fn mutation_session(&self, headers: &HeaderMap) -> ApiResult<SessionId> {
        let id = self.web.session_id(headers).ok_or(ApiError::Auth)?;
        let csrf = single_header(headers, CSRF_HEADER).ok_or(ApiError::Csrf)?;
        if !self.web.sessions.keys().verify_csrf(&id, csrf) {
            return Err(ApiError::Csrf);
        }
        let check = id.clone();
        let web = self.web.clone();
        let mode = self.service.mode();
        let allowed = self
            .service
            .read(move |connection| Ok(owner(&web.session_in(connection, &check)?, mode).is_some()))
            .await?;
        if !allowed {
            return Err(ApiError::Auth);
        }
        Ok(id)
    }

    async fn job_status(&self, headers: &HeaderMap, id: i64) -> ApiResult<JobView> {
        let session = self.web.session_id(headers).ok_or(ApiError::Missing)?;
        let web = self.web.clone();
        let mode = self.service.mode();
        self.service
            .read(move |connection| {
                let Some(owner) = owner(&web.session_in(connection, &session)?, mode) else {
                    return Ok(None);
                };
                worker::status(connection, mode, &owner, id, unix_now())
            })
            .await?
            .ok_or(ApiError::Missing)
    }
}

fn owner(context: &SessionContext, mode: Mode) -> Option<Owner> {
    if let Some(id) = context.user_id {
        Some(Owner::User(id))
    } else if mode == Mode::Preview && context.is_anonymous {
        context
            .session_id
            .as_ref()
            .map(|id| Owner::Session(id.as_str().to_owned()))
    } else {
        None
    }
}

fn single_header<'a>(headers: &'a HeaderMap, name: &'static str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    Some(value)
}

fn operation_key(headers: &HeaderMap) -> ApiResult<&str> {
    single_header(headers, IDEMPOTENCY_HEADER)
        .filter(|key| {
            (1..=128).contains(&key.len()) && key.bytes().all(|byte| byte.is_ascii_graphic())
        })
        .ok_or(ApiError::input(Code::InvalidRequest))
}

fn parse_job_id(raw: &str) -> ApiResult<i64> {
    raw.parse::<i64>()
        .ok()
        .filter(|&id| id > 0)
        .ok_or(ApiError::Missing)
}

fn valid_paper(id: &str) -> ApiResult<()> {
    if id.len() > 128 || !is_canonical_arxiv_id(id) {
        return Err(ApiError::input(Code::InvalidRequest));
    }
    Ok(())
}

async fn body<T: serde::de::DeserializeOwned>(state: &AiState, request: Request) -> ApiResult<T> {
    let Json(fields) =
        Json::<T>::from_request(request, state)
            .await
            .map_err(|error: JsonRejection| {
                let status = if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    error.status()
                } else {
                    StatusCode::BAD_REQUEST
                };
                ApiError::Code(status, Code::InvalidRequest)
            })?;
    Ok(fields)
}

fn job_reply(status: StatusCode, view: JobView) -> Response {
    let retry = view.retry_after;
    let mut response = (status, Json(view)).into_response();
    if let Some(retry) = retry {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(retry));
    }
    response
}

fn skipped(code: Code) -> Response {
    Json(json!({"status":"skipped", "error":{"code":code,"message":code.message(),"retryable":false}})).into_response()
}

type ApiResult<T> = std::result::Result<T, ApiError>;

enum ApiError {
    Code(StatusCode, Code),
    App(AppError),
    Missing,
    Conflict,
    Auth,
    Csrf,
}

impl ApiError {
    fn input(code: Code) -> Self {
        Self::Code(StatusCode::BAD_REQUEST, code)
    }
}

impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        Self::App(error)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            Self::Code(status, code) => (status, code.as_str(), code.message()),
            Self::App(error) => {
                tracing::error!(code = error.code(), "AI request failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "The request could not be completed.",
                )
            }
            Self::Missing => (
                StatusCode::NOT_FOUND,
                "not_found",
                "The requested resource is unavailable.",
            ),
            Self::Conflict => (
                StatusCode::CONFLICT,
                "operation_conflict",
                "This operation has different request options.",
            ),
            Self::Auth => (
                StatusCode::UNAUTHORIZED,
                "sign_in_required",
                "Open the paper page to renew access.",
            ),
            Self::Csrf => (
                StatusCode::FORBIDDEN,
                "csrf_invalid",
                "Reload the page and try again.",
            ),
        };
        (status, Json(json!({"status":"failed","error":{"code":code,"message":message,"retryable":false}}))).into_response()
    }
}

#[derive(Template)]
#[template(path = "llm-settings.html")]
struct SettingsPage {
    csrf: String,
    settings: Option<settings::SettingsView>,
    updated: Option<DateText>,
    state: &'static str,
    writable: bool,
}

#[derive(Deserialize)]
struct SettingsForm {
    csrf: String,
    base_url: String,
    api_key: String,
    model: String,
    #[serde(default)]
    output_mode: OutputMode,
}

async fn settings_page(
    ExtractState(state): ExtractState<AiState>,
    headers: HeaderMap,
) -> WebResult<Response> {
    let id = admin_session(&state, &headers)?;
    let csrf = state.web.sessions.keys().csrf_token(&id);
    let web = state.web.clone();
    let page = state
        .service
        .read(move |connection| {
            if !web.session_in(connection, &id)?.is_admin() {
                return Ok(None);
            }
            let settings = settings::view(connection)?;
            let writable = settings::writable(&web.config);
            let state = if !web.config.llm_enabled {
                "AI reading is disabled."
            } else if let Some(settings) = &settings {
                if settings.auth_failed {
                    "The provider rejected this configuration’s API key."
                } else if settings::load(connection, &web.config, settings.version)?.is_err() {
                    "The saved credentials could not be loaded."
                } else {
                    "Provider credentials are configured."
                }
            } else if writable {
                "Provider credentials are needed."
            } else {
                "A valid deployment master key is required."
            };
            let updated = settings
                .as_ref()
                .and_then(|current| DateText::from_unix(current.updated_at));
            Ok(Some(SettingsPage {
                csrf,
                settings,
                updated,
                state,
                writable,
            }))
        })
        .await?
        .ok_or_else(settings_missing)?;
    Ok(render(&page))
}

async fn save_settings(
    ExtractState(state): ExtractState<AiState>,
    request: Request,
) -> WebResult<Redirect> {
    let id = admin_session(&state, request.headers())?;
    let web = state.web.clone();
    let read_id = id.clone();
    if !state
        .service
        .read(move |connection| Ok(web.session_in(connection, &read_id)?.is_admin()))
        .await?
    {
        return Err(settings_missing());
    }
    let Form(form) = Form::<SettingsForm>::from_request(request, &state)
        .await
        .map_err(|error| WebError::Form(error.status()))?;
    if !state.web.sessions.keys().verify_csrf(&id, &form.csrf) {
        return Err(WebError::Csrf);
    }
    if !settings::writable(&state.web.config) {
        return Err(AppError::validation("Provider settings are unavailable.").into());
    }
    let credentials = provider::Credentials::validate(
        &form.base_url,
        &form.api_key,
        &form.model,
        form.output_mode,
        &state.web.config.llm_allowed_hosts,
    )
    .map_err(|code| AppError::validation(code.message()))?;
    let web = state.web.clone();
    let saved = state
        .service
        .write(move |connection| {
            let context = web.session_in(connection, &id)?;
            let Some(admin) = context.user_id.filter(|_| context.is_admin()) else {
                return Ok(false);
            };
            settings::save(connection, &web.config, admin, &credentials, unix_now())?;
            Ok(true)
        })
        .await?;
    if !saved {
        return Err(settings_missing());
    }
    Ok(Redirect::to("/settings/llm"))
}

fn admin_session(state: &AiState, headers: &HeaderMap) -> WebResult<SessionId> {
    if state.service.mode() != Mode::Backend {
        return Err(settings_missing());
    }
    state.web.session_id(headers).ok_or_else(settings_missing)
}

fn settings_missing() -> WebError {
    AppError::not_found("Provider settings are unavailable.").into()
}
