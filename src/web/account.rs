//! Profile, trusted login and CSRF-protected user mutations.

use std::net::SocketAddr;

use askama::Template;
use axum::Form;
use axum::extract::{
    ConnectInfo, Query, State,
    rejection::{ExtensionRejection, FormRejection, QueryRejection},
};
use axum::http::{HeaderMap, Uri};
use axum::response::{IntoResponse, Redirect, Response};
use rusqlite::{Connection, params};
use serde::Deserialize;

use crate::db::{accounts, unix_now};
use crate::domain::identity::{
    DEV_LOGIN_ISSUER, Identity, IdentityOutcome, MAX_USERNAME_CHARS, RequestContext, Role,
    valid_username,
};
use crate::domain::paper::is_canonical_arxiv_id;
use crate::domain::user::{MAX_EMAIL_LEN, valid_email};
use crate::{AppError, Result};

use super::AppState;
use super::session::{SessionId, SessionStore, cookie_value};
use super::views::{WebError, WebResult, render, with_cookie};

pub(super) const MAX_TAG_CHARS: usize = 128;
const MAX_FORM_TAG_CHARS: usize = 1024;

#[derive(Template)]
#[template(path = "profile.html")]
struct ProfilePage {
    user: Option<accounts::AccountProfile>,
    csrf: String,
    proxy_login: bool,
    dev_login: bool,
    is_admin: bool,
    show_llm_settings: bool,
    email_saved: bool,
    max_email_len: usize,
    max_username_chars: usize,
}

#[derive(Deserialize)]
pub(super) struct ProfileQuery {
    saved: Option<String>,
}

pub(super) async fn profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    query: std::result::Result<Query<ProfileQuery>, QueryRejection>,
) -> WebResult<Response> {
    let Query(query) = query.map_err(|err| WebError::Form(err.status()))?;
    let proxy_login = state.config.trusted_proxy.is_some();
    let dev_login = state.config.enable_dev_login;
    let gate = state.gate.clone();
    let (page, cookie) = gate
        .run(move || {
            let (session, cookie) = if proxy_login || dev_login {
                let ensured = state.ensure_session(&headers)?;
                (ensured.context, ensured.set_cookie)
            } else {
                (state.resolve_session(&headers)?, None)
            };
            let user = session
                .user_id
                .map(|id| accounts::profile(&state.db, id))
                .transpose()?
                .flatten();
            let csrf = session
                .session_id
                .as_ref()
                .map(|id| state.sessions.keys().csrf_token(id))
                .unwrap_or_default();
            Ok((
                ProfilePage {
                    user,
                    csrf,
                    proxy_login,
                    dev_login,
                    is_admin: session.is_admin(),
                    show_llm_settings: session.is_admin() && !state.config.enable_preview_mode,
                    email_saved: session.user_id.is_some()
                        && query.saved.as_deref() == Some("email"),
                    max_email_len: MAX_EMAIL_LEN,
                    max_username_chars: MAX_USERNAME_CHARS,
                },
                cookie,
            ))
        })
        .await?;
    Ok(with_cookie(render(&page), cookie.as_deref()))
}

#[derive(Deserialize)]
pub(super) struct LoginForm {
    csrf: String,
    username: Option<String>,
}

pub(super) async fn login(
    State(state): State<AppState>,
    peer: std::result::Result<ConnectInfo<SocketAddr>, ExtensionRejection>,
    headers: HeaderMap,
    form: std::result::Result<Form<LoginForm>, FormRejection>,
) -> WebResult<Response> {
    let Form(form) = read_form(form)?;
    let previous = signed_form_session(&state.sessions, &headers, &form.csrf)?;
    let identity = match form.username {
        Some(username) if state.config.enable_dev_login && !state.config.is_production() => {
            let username = username.trim();
            if !valid_username(username) {
                return Err(
                    AppError::validation("Enter a username of up to 128 characters.").into(),
                );
            }
            Identity {
                issuer: DEV_LOGIN_ISSUER.to_owned(),
                subject: username.to_owned(),
                username: username.to_owned(),
                email: None,
                roles: vec![Role::User],
            }
        }
        Some(_) => return Err(WebError::SignIn),
        None => {
            let ConnectInfo(addr) = peer.map_err(|_| WebError::SignIn)?;
            let context = RequestContext {
                peer_addr: addr.ip(),
                headers,
            };
            let IdentityOutcome::Identified(identity) = state.identity.identify(&context) else {
                return Err(WebError::SignIn);
            };
            identity
        }
    };
    let ttl = state.config.session_ttl();
    let sessions = state.sessions.clone();
    let id = state
        .gate
        .run(move || sessions.rotate_for_login(&previous, &identity, ttl))
        .await?
        .ok_or(WebError::Csrf)?;
    let cookie = state
        .sessions
        .set_cookie_value(&id, ttl, state.config.is_production());
    Ok(with_cookie(
        Redirect::to("/profile").into_response(),
        Some(&cookie),
    ))
}

#[derive(Deserialize)]
pub(super) struct LogoutForm {
    csrf: String,
}

pub(super) async fn logout(
    State(state): State<AppState>,
    headers: HeaderMap,
    form: std::result::Result<Form<LogoutForm>, FormRejection>,
) -> WebResult<Response> {
    let Form(form) = read_form(form)?;
    let session = signed_form_session(&state.sessions, &headers, &form.csrf)?;
    let session_for_write = session.clone();
    state
        .write_as_user(session, move |connection, _| {
            connection.execute(
                "UPDATE sessions SET revoked_at = ?2 WHERE session_id = ?1",
                params![session_for_write.as_str(), unix_now()],
            )?;
            Ok(())
        })
        .await?;
    Ok(with_cookie(
        Redirect::to("/profile").into_response(),
        Some(SessionStore::clear_cookie_value(
            state.config.is_production(),
        )),
    ))
}

#[derive(Deserialize)]
pub(super) struct EmailForm {
    csrf: String,
    email: String,
}

pub(super) async fn update_email(
    State(state): State<AppState>,
    headers: HeaderMap,
    form: std::result::Result<Form<EmailForm>, FormRejection>,
) -> WebResult<Redirect> {
    let Form(form) = read_form(form)?;
    let session = signed_form_session(&state.sessions, &headers, &form.csrf)?;
    let email = form.email.trim().to_string();
    if !email.is_empty() && !valid_email(&email) {
        return Err(
            AppError::validation("Enter a valid email address or leave the field blank.").into(),
        );
    }
    state
        .write_as_user(session, move |connection, user_id| {
            accounts::save_email(
                connection,
                user_id,
                (!email.is_empty()).then_some(email.as_str()),
            )
        })
        .await?;
    Ok(Redirect::to("/profile?saved=email"))
}

#[derive(Deserialize)]
pub(super) struct TagForm {
    csrf: String,
    pid: String,
    tag: String,
    return_to: Option<String>,
}

pub(super) async fn add_tag(
    State(state): State<AppState>,
    headers: HeaderMap,
    form: std::result::Result<Form<TagForm>, FormRejection>,
) -> WebResult<Redirect> {
    tag_mutation(state, headers, read_form(form)?.0, true, accounts::add_tag).await
}

pub(super) async fn remove_tagged_paper(
    State(state): State<AppState>,
    headers: HeaderMap,
    form: std::result::Result<Form<TagForm>, FormRejection>,
) -> WebResult<Redirect> {
    tag_mutation(
        state,
        headers,
        read_form(form)?.0,
        false,
        accounts::remove_tagged_paper,
    )
    .await
}

async fn tag_mutation(
    state: AppState,
    headers: HeaderMap,
    form: TagForm,
    adding: bool,
    change: fn(&Connection, i64, &str, &str) -> Result<()>,
) -> WebResult<Redirect> {
    let session = signed_form_session(&state.sessions, &headers, &form.csrf)?;
    let tag = form.tag.trim().to_string();
    validate_tag(&tag)?;
    if !is_canonical_arxiv_id(&form.pid) || form.pid.len() > 128 {
        return Err(AppError::validation("Enter a versionless arXiv identifier.").into());
    }
    let return_to = destination(form.return_to.as_deref(), "/");
    state
        .write_as_user(session, move |connection, user_id| {
            if adding && tag.chars().count() > MAX_TAG_CHARS {
                let existing: bool = connection.query_row(
                    "SELECT EXISTS (SELECT 1 FROM tags WHERE user_id = ?1 AND name = ?2)",
                    params![user_id, tag],
                    |row| row.get(0),
                )?;
                if !existing {
                    return Err(AppError::validation(
                        "Enter a tag name of up to 128 characters.",
                    ));
                }
            }
            change(connection, user_id, &form.pid, &tag)
        })
        .await?;
    Ok(Redirect::to(&return_to))
}

#[derive(Deserialize)]
pub(super) struct DeleteTagForm {
    csrf: String,
    tag: String,
    return_to: Option<String>,
}

pub(super) async fn delete_tag(
    State(state): State<AppState>,
    headers: HeaderMap,
    form: std::result::Result<Form<DeleteTagForm>, FormRejection>,
) -> WebResult<Redirect> {
    let Form(form) = read_form(form)?;
    let session = signed_form_session(&state.sessions, &headers, &form.csrf)?;
    let tag = form.tag.trim().to_string();
    validate_tag(&tag)?;
    let return_to = destination(form.return_to.as_deref(), "/profile");
    state
        .write_as_user(session, move |connection, user_id| {
            accounts::remove_tag(connection, user_id, &tag)
        })
        .await?;
    Ok(Redirect::to(&return_to))
}

fn validate_tag(tag: &str) -> Result<()> {
    if tag.is_empty()
        || tag.chars().count() > MAX_FORM_TAG_CHARS
        || tag.chars().any(char::is_control)
    {
        return Err(AppError::validation("Enter a valid tag name."));
    }
    if matches!(tag, "all" | "null") {
        return Err(AppError::validation(
            "Choose a different name. The tags all and null are reserved.",
        ));
    }
    Ok(())
}

pub(super) fn signed_form_session(
    sessions: &SessionStore,
    headers: &HeaderMap,
    csrf: &str,
) -> WebResult<SessionId> {
    let session = cookie_value(headers)
        .and_then(|cookie| sessions.verify_cookie(&cookie))
        .ok_or(WebError::SignIn)?;
    if !sessions.keys().verify_csrf(&session, csrf) {
        return Err(WebError::Csrf);
    }
    Ok(session)
}

fn read_form<T>(form: std::result::Result<Form<T>, FormRejection>) -> WebResult<Form<T>> {
    form.map_err(|err| WebError::Form(err.status()))
}

// Only the existing pages can receive the redirect. The explicit path match
// also rejects scheme-relative URLs and browser-normalized backslashes.
fn destination(raw: Option<&str>, fallback: &str) -> String {
    raw.filter(|raw| raw.len() <= 8192)
        .and_then(|raw| raw.parse::<Uri>().ok())
        .filter(|uri| {
            uri.scheme().is_none()
                && uri.authority().is_none()
                && matches!(uri.path(), "/" | "/inspect" | "/profile")
        })
        .map_or_else(|| fallback.to_owned(), |uri| uri.to_string())
}
