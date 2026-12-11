//! Read-only, administrator-scoped operational health details.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;

use crate::ai::service::AiService;
use crate::db::{fts, unix_now};
use crate::ingest::fetch;
use crate::{logging, mail, thumbs, worker};

use super::AppState;

#[derive(Clone)]
struct DiagnosticsState {
    web: AppState,
    ai: AiService,
}

pub(super) fn routes<S: Clone + Send + Sync + 'static>(web: AppState, ai: AiService) -> Router<S> {
    Router::new()
        .route("/health/diagnostics", get(read))
        .with_state(DiagnosticsState { web, ai })
}

async fn read(State(state): State<DiagnosticsState>, headers: HeaderMap) -> Response {
    let Some(session) = state.web.session_id(&headers) else {
        return super::not_found().await.into_response();
    };
    let mode = state.ai.mode();
    let heartbeat = state.ai.heartbeat();
    let web = state.web;
    let report = state.ai.read(move |connection| {
        if !web.session_in(connection, &session)?.is_admin() { return Ok(None) }
        let now = unix_now();
        Ok(Some(json!({
            "mode": mode.as_str(),
            "fetch": fetch::diagnostics(connection, &web.config.arxiv_categories)?,
            "fts": {
                "audit": fts::last_operation(connection, "audit")?,
                "rebuild": fts::last_operation(connection, "rebuild")?,
            },
            "sqlite": {"busy_or_locked_since_start": logging::sqlite_busy_count()},
            "recommendations": web.recommendations.diagnostics(connection)?,
            "ai": {
                "enabled": web.config.llm_enabled,
                "queue": worker::metrics(connection, mode, now)?,
                "attempts_last_24h": worker::attempt_metrics(connection, mode, now - 86_400)?,
                "heartbeat_at": heartbeat,
            },
            "mail": {"status": mail::availability(&web.config), "queue": mail::counts(connection)?},
            "thumbnails": {"status": thumbs::availability(&web.config), "queue": thumbs::counts(connection)?},
        })))
    }).await;
    match report {
        Ok(Some(report)) => Json(report).into_response(),
        Ok(None) => super::not_found().await.into_response(),
        Err(error) => {
            tracing::warn!(code = error.code(), "diagnostics snapshot failed");
            (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error": {"code": "diagnostics_unavailable", "message": "Operational diagnostics are temporarily unavailable."}}))).into_response()
        }
    }
}
