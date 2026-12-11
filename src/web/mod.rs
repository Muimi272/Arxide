//! HTTP layer: server-rendered pages, scoped user actions and health endpoints.
//!
//! Every response carries `Cache-Control: no-store`. Health endpoints never
//! create sessions and never expose secrets, the database path or the instance
//! id.

mod account;
mod ai;
mod catalog;
mod diagnostics;
pub mod server;
pub mod session;
mod thumbnails;
mod views;

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;

use crate::ai::service::AiService;
use crate::config::Config;
use crate::db::{BlockingGate, Db, InstanceLock};
use crate::domain::identity::{DEV_LOGIN_ISSUER, IdentityAdapter, Role};
use crate::error::{AppError, Result};
use crate::recommend::RecommendationService;

use session::{EnsuredSession, SessionContext, SessionId, SessionStore, cookie_value};
use views::{WebError, WebResult};

/// State shared by every handler.
#[derive(Clone)]
pub struct AppState {
    /// Immutable process configuration.
    pub config: Arc<Config>,
    /// SQLite handle.
    pub db: Arc<Db>,
    /// Bounds how many blocking database jobs run at the same time.
    pub gate: BlockingGate,
    /// Revocable sessions and cookie signing keys.
    pub sessions: SessionStore,
    /// Identity adapter consulted only by the login endpoint.
    pub identity: Arc<dyn IdentityAdapter>,
    /// Generation-matched features and recommendation fits.
    pub recommendations: RecommendationService,
    /// Instance lock held by this process, `None` when no lock is held.
    pub instance_lock: Option<Arc<InstanceLock>>,
}

impl AppState {
    /// Resolve the session of a request from its cookie.
    ///
    /// A missing, malformed, tampered, expired or revoked cookie resolves to an
    /// anonymous context. This never writes. Callers must run it on the
    /// blocking pool, for example through [`BlockingGate::run`].
    pub fn resolve_session(&self, headers: &HeaderMap) -> Result<SessionContext> {
        let Some(session_id) = self.session_id(headers) else {
            return Ok(SessionContext::anonymous());
        };
        self.db
            .read_snapshot(|connection| self.session_in(connection, &session_id))
    }

    fn session_id(&self, headers: &HeaderMap) -> Option<SessionId> {
        self.sessions.verify_cookie(&cookie_value(headers)?)
    }

    fn session_in(
        &self,
        connection: &Connection,
        session_id: &SessionId,
    ) -> Result<SessionContext> {
        let Some(record) = SessionStore::load_in(connection, session_id)? else {
            return Ok(SessionContext::anonymous());
        };
        let mut roles = Vec::new();
        if let Some(user_id) = record.user_id {
            let identity = connection
                .query_row(
                    "SELECT issuer, subject FROM users WHERE user_id = ?1",
                    [user_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            let Some((issuer, subject)) = identity else {
                return Ok(SessionContext::anonymous());
            };
            if issuer == DEV_LOGIN_ISSUER && !self.dev_login_allowed() {
                return Ok(SessionContext::anonymous());
            }
            roles = self
                .config
                .trusted_proxy
                .as_ref()
                .filter(|proxy| proxy.issuer == issuer)
                .map_or_else(|| vec![Role::User], |proxy| proxy.roles_for(&subject));
        }
        Ok(SessionContext {
            session_id: Some(record.session_id),
            is_anonymous: record.is_anonymous,
            user_id: record.user_id,
            roles,
        })
    }

    /// Resolve the session and create an anonymous one when there is none.
    ///
    /// Handlers call this explicitly; health endpoints must never call it.
    pub fn ensure_session(&self, headers: &HeaderMap) -> Result<EnsuredSession> {
        let context = self.resolve_session(headers)?;
        if context.session_id.is_some() {
            return Ok(EnsuredSession {
                context,
                set_cookie: None,
            });
        }
        let ttl = self.config.session_ttl();
        let session_id = self.sessions.create_anonymous(ttl)?;
        let set_cookie =
            self.sessions
                .set_cookie_value(&session_id, ttl, self.config.is_production());
        Ok(EnsuredSession {
            context: SessionContext {
                session_id: Some(session_id),
                is_anonymous: true,
                user_id: None,
                roles: Vec::new(),
            },
            set_cookie: Some(set_cookie),
        })
    }

    fn dev_login_allowed(&self) -> bool {
        self.config.enable_dev_login && !self.config.is_production()
    }

    async fn write_as_user<T: Send + 'static>(
        &self,
        id: SessionId,
        operation: impl FnOnce(&Connection, i64) -> Result<T> + Send + 'static,
    ) -> WebResult<T> {
        let sessions = self.sessions.clone();
        let dev_login_allowed = self.dev_login_allowed();
        self.gate
            .run(move || sessions.write_authenticated(&id, dev_login_allowed, operation))
            .await?
            .ok_or(WebError::SignIn)
    }
}

/// Build the health, catalog and account routes.
pub fn router(state: AppState) -> Router {
    let service = AiService::new(state.config.clone(), state.db.clone());
    router_with_ai(state, service)
}

pub(super) fn router_with_ai(state: AppState, service: AiService) -> Router {
    Router::new()
        .route("/health/live", get(health_live))
        .route("/health/ready", get(health_ready))
        .route("/", get(catalog::index))
        .route("/inspect", get(catalog::inspect))
        .route("/profile", get(account::profile))
        .route("/stats", get(catalog::stats))
        .route("/about", get(catalog::about))
        .route("/thumbnails", post(thumbnails::generate))
        .route("/thumbnails/{id}/{image}", get(thumbnails::image))
        .route("/login", post(account::login))
        .route("/logout", post(account::logout))
        .route("/register_email", post(account::update_email))
        .route("/add", post(account::add_tag))
        .route("/sub", post(account::remove_tagged_paper))
        .route("/del", post(account::delete_tag))
        .merge(diagnostics::routes(state.clone(), service.clone()))
        .merge(ai::routes(state.clone(), service))
        .route("/static/{*path}", get(static_asset))
        .fallback(not_found)
        .layer(DefaultBodyLimit::max(32 * 1024))
        .layer(middleware::from_fn(response_headers))
        .with_state(state)
}

#[derive(Debug, Serialize)]
struct LiveBody {
    status: &'static str,
}

async fn health_live() -> Json<LiveBody> {
    Json(LiveBody { status: "live" })
}

#[derive(Debug, Serialize)]
struct ReadyBody {
    status: &'static str,
    mode: &'static str,
    schema_version: i64,
    corpus_generation: i64,
    checks: BTreeMap<&'static str, bool>,
}

async fn health_ready(State(state): State<AppState>) -> Response {
    let db = Arc::clone(&state.db);
    let probed = state
        .gate
        .run(move || {
            let report = db.health();
            let schema_version = db.schema_version().unwrap_or(0);
            let corpus_generation = db.corpus_generation().unwrap_or(0);
            Ok((report, schema_version, corpus_generation))
        })
        .await;

    let mut checks = BTreeMap::new();
    let (schema_version, corpus_generation) = match probed {
        Ok((Ok(report), schema_version, corpus_generation)) => {
            checks.insert("database", true);
            checks.insert("schema_current", report.schema_current);
            checks.insert("fts5_available", report.fts5_available);
            checks.insert("foreign_keys_on", report.foreign_keys_on);
            checks.insert("writable", report.writable);
            (schema_version, corpus_generation)
        }
        Ok((Err(_), schema_version, corpus_generation)) => {
            checks.insert("database", false);
            (schema_version, corpus_generation)
        }
        Err(_) => {
            checks.insert("database", false);
            (0, 0)
        }
    };
    checks.insert("instance_lock", state.instance_lock.is_some());

    let ready = checks.values().all(|passed| *passed);
    let body = ReadyBody {
        status: if ready { "ready" } else { "not_ready" },
        mode: run_mode(&state.config),
        schema_version,
        corpus_generation,
        checks,
    };
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(body)).into_response()
}

async fn static_asset(Path(path): Path<String>) -> Response {
    let (content_type, content): (&str, &[u8]) = match path.as_str() {
        "style.css" => (
            "text/css; charset=utf-8",
            include_bytes!("../../static/style.css"),
        ),
        "ai-reading.js" => (
            "text/javascript; charset=utf-8",
            include_bytes!("../../static/ai-reading.js"),
        ),
        "arxide.png" => ("image/png", include_bytes!("../../static/arxide.png")),
        "fonts/instrument-sans-latin.woff2" => (
            "font/woff2",
            include_bytes!("../../static/fonts/instrument-sans-latin.woff2"),
        ),
        "fonts/instrument-sans-latin-ext.woff2" => (
            "font/woff2",
            include_bytes!("../../static/fonts/instrument-sans-latin-ext.woff2"),
        ),
        "fonts/instrument-serif-latin.woff2" => (
            "font/woff2",
            include_bytes!("../../static/fonts/instrument-serif-latin.woff2"),
        ),
        "fonts/instrument-serif-latin-ext.woff2" => (
            "font/woff2",
            include_bytes!("../../static/fonts/instrument-serif-latin-ext.woff2"),
        ),
        _ => return not_found().await.into_response(),
    };
    ([(header::CONTENT_TYPE, content_type)], content).into_response()
}

async fn not_found() -> AppError {
    AppError::not_found("the requested resource does not exist")
}

async fn response_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; script-src 'self'; connect-src 'self'; style-src 'self'; font-src 'self'; img-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"),
    );
    response
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Debug, Serialize)]
struct ErrorDetail {
    code: &'static str,
    message: String,
}

impl IntoResponse for AppError {
    /// JSON body `{"error":{"code":..,"message":..}}`. The message is the
    /// user-safe `Display` text; [`AppError::detail`] is never rendered.
    fn into_response(self) -> Response {
        let status = match &self {
            AppError::Validation { .. } => StatusCode::BAD_REQUEST,
            AppError::NotFound { .. } => StatusCode::NOT_FOUND,
            AppError::NotImplemented { .. } => StatusCode::NOT_IMPLEMENTED,
            AppError::Health { .. } | AppError::Lock { .. } => StatusCode::SERVICE_UNAVAILABLE,
            AppError::Config { .. }
            | AppError::Io { .. }
            | AppError::Database { .. }
            | AppError::Migration { .. }
            | AppError::Internal { .. } => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let body = ErrorBody {
            error: ErrorDetail {
                code: self.code(),
                message: self.to_string(),
            },
        };
        (status, Json(body)).into_response()
    }
}

fn run_mode(config: &Config) -> &'static str {
    if config.enable_preview_mode {
        "preview"
    } else {
        "backend"
    }
}
