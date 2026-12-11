//! Read published thumbnails and accept an explicit signed-in build request.

use axum::Form;
use axum::extract::{
    Path, State,
    rejection::{FormRejection, PathRejection},
};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;

use crate::db::unix_now;
use crate::domain::paper::is_canonical_arxiv_id;
use crate::{AppError, thumbs};

use super::AppState;
use super::account::signed_form_session;
use super::views::{WebError, WebResult};

pub(super) fn image_url(id: i64, version: i64) -> String {
    format!("/thumbnails/{id}/{version}.png")
}

pub(super) async fn image(
    State(state): State<AppState>,
    path: std::result::Result<Path<(i64, String)>, PathRejection>,
) -> WebResult<Response> {
    let Path((id, image)) = path.map_err(|_| missing())?;
    let version = image
        .strip_suffix(".png")
        .and_then(|version| version.parse::<i64>().ok())
        .filter(|version| *version > 0)
        .ok_or_else(missing)?;
    let gate = state.gate.clone();
    let bytes = gate
        .run(move || thumbs::read(&state.config, &state.db, id, version))
        .await?
        .ok_or_else(missing)?;
    Ok(([(header::CONTENT_TYPE, "image/png")], bytes).into_response())
}

fn missing() -> WebError {
    AppError::not_found("This thumbnail is unavailable.").into()
}

#[derive(Deserialize)]
pub(super) struct GenerateForm {
    paper_id: String,
    csrf: String,
}

pub(super) async fn generate(
    State(state): State<AppState>,
    headers: HeaderMap,
    form: std::result::Result<Form<GenerateForm>, FormRejection>,
) -> WebResult<Redirect> {
    let Form(form) = form.map_err(|error| WebError::Form(error.status()))?;
    if form.paper_id.len() > 128 || !is_canonical_arxiv_id(&form.paper_id) {
        return Err(AppError::validation("Enter a versionless arXiv identifier.").into());
    }
    let id = signed_form_session(&state.sessions, &headers, &form.csrf)?;
    let config = state.config.clone();
    let arxiv_id = form.paper_id.clone();
    let status = state
        .write_as_user(id, move |connection, _user| {
            thumbs::request(connection, &config, &arxiv_id, unix_now())
        })
        .await?;
    match status {
        "not_found" => return Err(missing()),
        "ready" | "queued" | "running" => {}
        _ => return Err(AppError::validation("Thumbnail generation is unavailable.").into()),
    }
    let query = serde_urlencoded::to_string([("pid", form.paper_id)])
        .map_err(|_| AppError::internal("encode thumbnail return link"))?;
    Ok(Redirect::to(&format!("/inspect?{query}#paper-thumbnail")))
}
