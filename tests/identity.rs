//! Identity adapter skeleton: the anonymous adapter and the mapping of an
//! identified outcome to a session context.

use std::net::{IpAddr, Ipv4Addr};

use arxide::domain::identity::{
    AnonymousAdapter, Identity, IdentityAdapter, IdentityOutcome, RequestContext, Role,
};
use arxide::web::session::SessionContext;
use axum::http::{HeaderMap, HeaderValue};

fn request_context(headers: HeaderMap) -> RequestContext {
    RequestContext {
        peer_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
        headers,
    }
}

#[test]
fn the_anonymous_adapter_always_yields_anonymous() {
    let adapter = AnonymousAdapter;

    assert_eq!(
        adapter.identify(&request_context(HeaderMap::new())),
        IdentityOutcome::Anonymous
    );

    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-user", HeaderValue::from_static("mallory"));
    assert_eq!(
        adapter.identify(&request_context(headers)),
        IdentityOutcome::Anonymous,
        "phase 1 must not trust any identity header"
    );
}

#[test]
fn an_identified_outcome_maps_to_a_session_context_with_roles() {
    let identity = Identity {
        issuer: "trusted-proxy".to_string(),
        subject: "subject-1".to_string(),
        username: "ada".to_string(),
        email: Some("ada@example.org".to_string()),
        roles: vec![Role::User, Role::Admin],
    };

    let context = SessionContext::from_identity(&IdentityOutcome::Identified(identity));
    assert!(!context.is_anonymous);
    assert_eq!(context.session_id, None);
    assert_eq!(context.user_id, None);
    assert_eq!(context.roles, vec![Role::User, Role::Admin]);
    assert!(context.has_role(Role::User));
    assert!(context.has_role(Role::Admin));
    assert!(context.is_admin());

    let anonymous = SessionContext::from_identity(&IdentityOutcome::Anonymous);
    assert!(anonymous.is_anonymous);
    assert!(anonymous.roles.is_empty());
    assert!(!anonymous.is_admin());
}

#[test]
fn a_user_without_the_admin_role_is_not_an_admin() {
    let identity = Identity {
        issuer: "trusted-proxy".to_string(),
        subject: "subject-2".to_string(),
        username: "grace".to_string(),
        email: None,
        roles: vec![Role::User],
    };

    let context = SessionContext::from_identity(&IdentityOutcome::Identified(identity));
    assert!(context.has_role(Role::User));
    assert!(!context.is_admin());
}

#[test]
fn the_identity_adapter_is_object_safe() {
    let adapter: std::sync::Arc<dyn IdentityAdapter> = std::sync::Arc::new(AnonymousAdapter);
    assert_eq!(
        adapter.identify(&request_context(HeaderMap::new())),
        IdentityOutcome::Anonymous
    );
}
