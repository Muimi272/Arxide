//! Shared Askama rendering and user-facing form errors.

use askama::Template;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::AppError;

pub(super) type WebResult<T> = std::result::Result<T, WebError>;

pub(super) enum WebError {
    App(AppError),
    SignIn,
    Csrf,
    Form(StatusCode),
}

impl From<AppError> for WebError {
    fn from(error: AppError) -> Self {
        Self::App(error)
    }
}

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage<'a> {
    title: &'static str,
    message: &'a str,
}

impl IntoResponse for WebError {
    fn into_response(self) -> Response {
        let (status, title, message) = match self {
            Self::SignIn => (
                StatusCode::UNAUTHORIZED,
                "Sign in required",
                "Open your account page to sign in.".to_owned(),
            ),
            Self::Csrf => (
                StatusCode::FORBIDDEN,
                "Form expired",
                "Reload the page and submit the form again.".to_owned(),
            ),
            Self::Form(status) if status == StatusCode::PAYLOAD_TOO_LARGE => (
                status,
                "Form too large",
                "Shorten the input and try again.".to_owned(),
            ),
            Self::Form(_) => (
                StatusCode::BAD_REQUEST,
                "Invalid request",
                "Check the form fields and try again.".to_owned(),
            ),
            Self::App(AppError::Validation { message }) => {
                (StatusCode::BAD_REQUEST, "Invalid request", message)
            }
            Self::App(AppError::NotFound { message }) => {
                (StatusCode::NOT_FOUND, "Paper not found", message)
            }
            Self::App(error) => {
                tracing::error!(error.code = error.code(), error.detail = %error.detail(), "page request failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Page unavailable",
                    "The request could not be completed.".to_owned(),
                )
            }
        };
        (
            status,
            render(&ErrorPage {
                title,
                message: &message,
            }),
        )
            .into_response()
    }
}

pub(super) fn render(template: &impl Template) -> Response {
    match template.render() {
        Ok(markup) => Html(markup).into_response(),
        Err(error) => {
            tracing::error!(error = %error, "render page failed");
            (StatusCode::INTERNAL_SERVER_ERROR, "Page unavailable").into_response()
        }
    }
}

pub(super) fn with_cookie(mut response: Response, cookie: Option<&str>) -> Response {
    if let Some(cookie) = cookie {
        response.headers_mut().append(
            header::SET_COOKIE,
            HeaderValue::from_str(cookie).expect("server-generated cookie is a valid header value"),
        );
    }
    response
}

pub(super) struct DateText {
    pub datetime: String,
    pub date: String,
}

impl DateText {
    pub fn from_unix(seconds: i64) -> Option<Self> {
        let instant = OffsetDateTime::from_unix_timestamp(seconds).ok()?;
        let datetime = instant.format(&Rfc3339).ok()?;
        Some(Self {
            datetime,
            date: instant.date().to_string(),
        })
    }

    pub fn timestamp(&self) -> String {
        self.datetime.replace('T', " ").replace('Z', " UTC")
    }
}
