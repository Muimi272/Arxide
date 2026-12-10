//! HTTP layer: router, health endpoints, start page and error responses.
//!
//! Every response carries `Cache-Control: no-store`. Health endpoints never
//! create sessions and never expose secrets, the database path or the instance
//! id. The paper interface arrives in phase 4; phase 1 only serves the start
//! page and the two health endpoints.

pub mod server;
pub mod session;

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;

use crate::config::Config;
use crate::db::{BlockingGate, Db, InstanceLock};
use crate::domain::identity::IdentityAdapter;
use crate::error::{AppError, Result};

use session::{EnsuredSession, SessionContext, SessionStore, cookie_value};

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
    /// Identity adapter; [`crate::domain::identity::AnonymousAdapter`] in phase 1.
    pub identity: Arc<dyn IdentityAdapter>,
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
        let Some(value) = cookie_value(headers) else {
            return Ok(SessionContext::anonymous());
        };
        let Some(session_id) = self.sessions.verify_cookie(&value) else {
            return Ok(SessionContext::anonymous());
        };
        let Some(record) = self.sessions.load(&session_id)? else {
            return Ok(SessionContext::anonymous());
        };
        Ok(SessionContext {
            session_id: Some(record.session_id),
            is_anonymous: record.is_anonymous,
            user_id: record.user_id,
            roles: Vec::new(),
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
}

/// Build the phase 1 router.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health/live", get(health_live))
        .route("/health/ready", get(health_ready))
        .route("/", get(start_page))
        .fallback(not_found)
        .layer(middleware::from_fn(no_store))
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

async fn start_page(State(state): State<AppState>) -> Response {
    let db = Arc::clone(&state.db);
    let schema_version = match state.gate.run(move || db.schema_version()).await {
        Ok(version) => version,
        Err(err) => return err.into_response(),
    };
    let mode = run_mode(&state.config);
    let html = format!(
        "<!DOCTYPE html>\n\
         <html lang=\"en\">\n\
         <head>\n\
         <meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>Arxide</title>\n\
         </head>\n\
         <body>\n\
         <h1>Arxide</h1>\n\
         <p>Run mode: <strong>{mode}</strong></p>\n\
         <p>Schema version: <strong>{schema_version}</strong></p>\n\
         <p>The paper interface arrives in a later phase.</p>\n\
         </body>\n\
         </html>\n",
        mode = escape_html(mode),
        schema_version = escape_html(&schema_version.to_string())
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

async fn not_found() -> AppError {
    AppError::not_found("the requested resource does not exist")
}

async fn no_store(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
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

fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}
