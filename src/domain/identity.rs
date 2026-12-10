//! Identity abstraction of ADR-0009.
//!
//! An [`IdentityAdapter`] turns the trusted part of a request into an
//! [`IdentityOutcome`]. Only the login endpoint passes request headers to the
//! trusted proxy adapter.

use std::net::IpAddr;

use axum::http::{HeaderMap, HeaderName};

use crate::config::TrustedProxyConfig;

use super::user::{MAX_EMAIL_LEN, valid_email};

/// A reserved issuer for development-only accounts.
pub const DEV_LOGIN_ISSUER: &str = "arxide-development";
pub const MAX_USERNAME_CHARS: usize = 128;

/// What an [`IdentityAdapter`] is allowed to look at.
#[derive(Debug, Clone)]
pub struct RequestContext {
    /// Actual TCP peer address of the connection, never a forwarded header.
    pub peer_addr: IpAddr,
    /// Request headers as received.
    pub headers: HeaderMap,
}

/// Result of [`IdentityAdapter::identify`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityOutcome {
    /// The request carries no trusted identity.
    Anonymous,
    /// A trusted source identified the request.
    Identified(Identity),
}

/// An externally authenticated identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// Deployment configured issuer; the pair `(issuer, subject)` is stable.
    pub issuer: String,
    /// Stable subject identifier inside `issuer`.
    pub subject: String,
    /// Display name.
    pub username: String,
    /// Optional mail address.
    pub email: Option<String>,
    /// Roles mapped by the deployment, never hard coded.
    pub roles: Vec<Role>,
}

/// Role of an identified user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    /// Regular user.
    User,
    /// Instance administrator.
    Admin,
}

/// Resolves the identity of a request.
pub trait IdentityAdapter: Send + Sync {
    /// Identify `ctx`, or report it as anonymous.
    fn identify(&self, ctx: &RequestContext) -> IdentityOutcome;
}

/// Adapter that never identifies a request.
#[derive(Debug, Clone, Copy, Default)]
pub struct AnonymousAdapter;

impl IdentityAdapter for AnonymousAdapter {
    fn identify(&self, _ctx: &RequestContext) -> IdentityOutcome {
        IdentityOutcome::Anonymous
    }
}

/// Identity from a reverse proxy that authenticated the user and replaced
/// the configured headers.
#[derive(Debug, Clone)]
pub struct TrustedProxyAdapter(pub TrustedProxyConfig);

impl IdentityAdapter for TrustedProxyAdapter {
    fn identify(&self, ctx: &RequestContext) -> IdentityOutcome {
        let proxy = &self.0;
        let peer = ctx.peer_addr;
        if !proxy
            .cidrs
            .iter()
            .any(|network| network.contains(&peer) || network.contains(&peer.to_canonical()))
        {
            return IdentityOutcome::Anonymous;
        }
        let (Ok(Some(subject)), Ok(username), Ok(email)) = (
            single_header(&ctx.headers, &proxy.subject_header, 256),
            single_header(&ctx.headers, &proxy.username_header, MAX_USERNAME_CHARS * 4),
            single_header(&ctx.headers, &proxy.email_header, MAX_EMAIL_LEN),
        ) else {
            return IdentityOutcome::Anonymous;
        };
        let username = username.unwrap_or(subject);
        if !valid_username(username) {
            return IdentityOutcome::Anonymous;
        }
        IdentityOutcome::Identified(Identity {
            issuer: proxy.issuer.clone(),
            subject: subject.to_owned(),
            username: username.to_owned(),
            email: email.filter(|email| valid_email(email)).map(str::to_owned),
            roles: proxy.roles_for(subject),
        })
    }
}

impl TrustedProxyConfig {
    pub fn roles_for(&self, subject: &str) -> Vec<Role> {
        let mut roles = vec![Role::User];
        if self.admin_subjects.iter().any(|admin| admin == subject) {
            roles.push(Role::Admin);
        }
        roles
    }
}

pub(crate) fn valid_username(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= MAX_USERNAME_CHARS
        && !name.chars().any(char::is_control)
}

// A proxy may concatenate duplicate values with a comma. Reject either form
// and allow only unambiguous UTF-8 values from the identified network peer.
fn single_header<'a>(
    headers: &'a HeaderMap,
    name: &HeaderName,
    max_bytes: usize,
) -> Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    let value = std::str::from_utf8(value.as_bytes())
        .map_err(|_| ())?
        .trim_matches([' ', '\t']);
    if values.next().is_some()
        || value.is_empty()
        || value.len() > max_bytes
        || value.contains(',')
        || value.chars().any(char::is_control)
    {
        return Err(());
    }
    Ok(Some(value))
}
