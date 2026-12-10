//! Identity abstraction of ADR-0009.
//!
//! An [`IdentityAdapter`] turns the trusted part of a request into an
//! [`IdentityOutcome`]. Phase 1 fixes the interface and ships
//! [`AnonymousAdapter`] as the only implementation; the trusted proxy adapter
//! and the login, logout and CSRF flows arrive in phase 4. There are no login
//! endpoints yet.

use std::net::IpAddr;

use axum::http::HeaderMap;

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
