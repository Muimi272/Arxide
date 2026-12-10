//! Session skeleton: anonymous round trip through the signed cookie, tampered,
//! expired and revoked cookies, key rotation and cookie attributes.

mod common;

use std::sync::Arc;
use std::time::Duration;

use arxide::config::{Config, Environment, SecretString};
use arxide::db::Db;
use arxide::web::AppState;
use arxide::web::session::{SESSION_COOKIE_NAME, SessionContext, SessionId, SessionKeyRing};

use common::{session_cookie_headers, session_key_ring, web_config, web_state};

const TTL: Duration = Duration::from_secs(3_600);

fn build(extra: &[(&str, &str)], ring: &str) -> (AppState, Arc<Db>, tempfile::TempDir) {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let mut entries = vec![("SESSION_SECRET", ring.to_string())];
    entries.extend(extra.iter().map(|(key, value)| (*key, value.to_string())));
    let borrowed: Vec<(&str, &str)> = entries
        .iter()
        .map(|(key, value)| (*key, value.as_str()))
        .collect();
    let config = web_config(directory.path(), &borrowed);
    let keys = SessionKeyRing::parse(ring).expect("key ring");
    let (state, db) = web_state(config, keys);
    (state, db, directory)
}

fn default_state() -> (AppState, Arc<Db>, tempfile::TempDir) {
    build(&[], &session_key_ring(&[("k1", 1)]))
}

#[test]
fn an_anonymous_session_round_trips_through_the_signed_cookie() {
    let (state, _db, _dir) = default_state();

    let session_id = state
        .sessions
        .create_anonymous(TTL)
        .expect("create an anonymous session");
    assert_eq!(session_id.as_str().len(), 43);
    assert_eq!(
        SessionId::parse(session_id.as_str()),
        Some(session_id.clone())
    );

    let record = state
        .sessions
        .load(&session_id)
        .expect("load the session")
        .expect("the session must exist");
    assert!(record.is_anonymous);
    assert_eq!(record.user_id, None);
    assert!(record.revoked_at.is_none());
    assert!(record.expires_at > record.created_at);

    let headers = session_cookie_headers(&state.sessions.sign_cookie(&session_id));
    let context = state.resolve_session(&headers).expect("resolve the cookie");
    assert_eq!(context.session_id, Some(session_id.clone()));
    assert!(context.is_anonymous);
    assert_eq!(context.user_id, None);
    assert!(context.roles.is_empty());
    assert!(!context.is_admin());
}

#[test]
fn a_request_without_a_cookie_resolves_to_anonymous() {
    let (state, _db, _dir) = default_state();
    let context = state
        .resolve_session(&axum::http::HeaderMap::new())
        .expect("resolve without a cookie");
    assert_eq!(context, SessionContext::anonymous());
    assert_eq!(common::count_rows(&state.db, "sessions"), 0);
}

#[test]
fn a_tampered_or_malformed_cookie_does_not_resolve() {
    let (state, _db, _dir) = default_state();
    let session_id = state
        .sessions
        .create_anonymous(TTL)
        .expect("create an anonymous session");
    let signed = state.sessions.sign_cookie(&session_id);
    let other = state
        .sessions
        .create_anonymous(TTL)
        .expect("create a second session");
    let other_signature = state
        .sessions
        .sign_cookie(&other)
        .rsplit('.')
        .next()
        .expect("signature part")
        .to_string();
    let own_signature = signed
        .rsplit('.')
        .next()
        .expect("signature part")
        .to_string();

    let forged_signature = format!("{}.k1.{other_signature}", session_id.as_str());
    let forged_session = format!("{}.k1.{own_signature}", other.as_str());

    for value in [
        forged_signature.as_str(),
        forged_session.as_str(),
        "not-a-cookie",
        "a.b",
        "a.b.c.d",
        "",
    ] {
        let headers = session_cookie_headers(value);
        let context = state.resolve_session(&headers).expect("resolve the cookie");
        assert_eq!(
            context,
            SessionContext::anonymous(),
            "cookie `{value}` must not resolve"
        );
    }

    assert_eq!(
        state
            .resolve_session(&session_cookie_headers(&signed))
            .expect("resolve the valid cookie")
            .session_id,
        Some(session_id)
    );
}

#[test]
fn expired_and_revoked_sessions_do_not_resolve() {
    let (state, _db, _dir) = default_state();

    let expired = state
        .sessions
        .create_anonymous(Duration::ZERO)
        .expect("create an expired session");
    assert!(
        state.sessions.load(&expired).expect("load").is_none(),
        "an expired session must not load"
    );
    let headers = session_cookie_headers(&state.sessions.sign_cookie(&expired));
    assert_eq!(
        state.resolve_session(&headers).expect("resolve"),
        SessionContext::anonymous()
    );

    let revoked = state
        .sessions
        .create_anonymous(TTL)
        .expect("create a session");
    state.sessions.revoke(&revoked).expect("revoke the session");
    assert!(state.sessions.load(&revoked).expect("load").is_none());
    let headers = session_cookie_headers(&state.sessions.sign_cookie(&revoked));
    assert_eq!(
        state.resolve_session(&headers).expect("resolve"),
        SessionContext::anonymous()
    );
}

#[test]
fn key_rotation_keeps_cookies_of_the_previous_key_valid() {
    let old_ring = SessionKeyRing::parse(&session_key_ring(&[("k1", 1)])).expect("old ring");
    let rotated =
        SessionKeyRing::parse(&session_key_ring(&[("k2", 2), ("k1", 1)])).expect("rotated ring");
    assert_eq!(old_ring.signing_key_id(), "k1");
    assert_eq!(rotated.signing_key_id(), "k2");

    let session_id = SessionId::generate().expect("session id");
    let old_cookie = old_ring.sign(&session_id);
    assert_eq!(old_ring.verify(&old_cookie), Some(session_id.clone()));
    assert_eq!(rotated.verify(&old_cookie), Some(session_id.clone()));

    let new_cookie = rotated.sign(&session_id);
    assert!(new_cookie.contains(".k2."));
    assert_eq!(rotated.verify(&new_cookie), Some(session_id.clone()));
    assert_eq!(
        old_ring.verify(&new_cookie),
        None,
        "a cookie signed with the new key must not verify under the old ring"
    );

    let (state, _db, _dir) = build(&[], &session_key_ring(&[("k2", 2), ("k1", 1)]));
    let stored = state
        .sessions
        .create_anonymous(TTL)
        .expect("create a session");
    let headers = session_cookie_headers(&old_ring.sign(&stored));
    assert_eq!(
        state
            .resolve_session(&headers)
            .expect("resolve a cookie of the previous key")
            .session_id,
        Some(stored)
    );
}

#[test]
fn cookie_attributes_are_http_only_lax_and_secure_in_production() {
    let (state, _db, _dir) = default_state();
    let session_id = state
        .sessions
        .create_anonymous(TTL)
        .expect("create a session");

    let development = state.sessions.set_cookie_value(&session_id, TTL, false);
    assert!(development.starts_with(&format!("{SESSION_COOKIE_NAME}=")));
    assert!(development.contains("HttpOnly"));
    assert!(development.contains("SameSite=Lax"));
    assert!(development.contains("Path=/"));
    assert!(development.contains("Max-Age=3600"));
    assert!(!development.contains("Secure"));

    let secure = state.sessions.set_cookie_value(&session_id, TTL, true);
    assert!(secure.contains("; Secure"));

    let ensured = state
        .ensure_session(&axum::http::HeaderMap::new())
        .expect("ensure a session");
    let cookie = ensured.set_cookie.expect("a new session sets a cookie");
    assert!(cookie.contains("HttpOnly"));
    assert!(cookie.contains("SameSite=Lax"));
    assert!(!cookie.contains("Secure"));
    let created = ensured.context.session_id.expect("session id");

    let pair = cookie.split(';').next().expect("cookie pair").to_string();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::COOKIE,
        axum::http::HeaderValue::from_str(&pair).expect("cookie header"),
    );
    let reused = state.ensure_session(&headers).expect("reuse the session");
    assert_eq!(reused.context.session_id, Some(created));
    assert!(reused.set_cookie.is_none());

    let (production, _db, _dir) = build(
        &[("ARXIDE_ENV", "production")],
        &session_key_ring(&[("k1", 1)]),
    );
    let ensured = production
        .ensure_session(&axum::http::HeaderMap::new())
        .expect("ensure a production session");
    let cookie = ensured.set_cookie.expect("a new session sets a cookie");
    assert!(cookie.contains("HttpOnly"));
    assert!(cookie.contains("SameSite=Lax"));
    assert!(cookie.contains("; Secure"));
}

#[test]
fn sessions_can_be_created_for_a_user_touched_and_purged() {
    let (state, db, _dir) = default_state();
    db.write_tx(|connection| {
        connection.execute(
            "INSERT INTO users (user_id, issuer, subject, username, created_at)
             VALUES (1, 'trusted-proxy', 'subject-1', 'ada', 1)",
            [],
        )?;
        Ok(())
    })
    .expect("insert a user");

    let session_id = state
        .sessions
        .create_for_user(1, TTL)
        .expect("create a user session");
    let record = state
        .sessions
        .load(&session_id)
        .expect("load")
        .expect("the session must exist");
    assert_eq!(record.user_id, Some(1));
    assert!(!record.is_anonymous);

    state.sessions.touch(&session_id).expect("touch");
    let touched = state
        .sessions
        .load(&session_id)
        .expect("load")
        .expect("record");
    assert!(touched.last_seen_at.is_some());

    let expired = state
        .sessions
        .create_anonymous(Duration::ZERO)
        .expect("create an expired session");
    let expired_at = db
        .read(|connection| {
            Ok(connection.query_row(
                "SELECT expires_at FROM sessions WHERE session_id = ?1",
                [expired.as_str()],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .expect("read the expiry of the expired session");
    let purged = state
        .sessions
        .purge_expired(expired_at)
        .expect("purge expired sessions");
    assert_eq!(purged, 1);
    assert!(state.sessions.load(&expired).expect("load").is_none());
    assert!(state.sessions.load(&session_id).expect("load").is_some());
    assert_eq!(common::count_rows(&db, "sessions"), 1);
}

#[test]
fn malformed_key_rings_are_rejected() {
    for raw in [
        "",
        "no-equals-sign",
        "k1=",
        "=AAAA",
        "k1=not base64!",
        "k1=AAAA",
        "k1=AAAA,k1=AAAA",
        "k 1=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    ] {
        let err = SessionKeyRing::parse(raw).expect_err("a malformed ring must be rejected");
        assert_eq!(err.code(), "config_error", "ring `{raw}`");
    }

    assert!(SessionKeyRing::parse(&session_key_ring(&[("k1", 1)])).is_ok());
    assert!(SessionKeyRing::parse(&session_key_ring(&[("k1", 1), ("k2", 2)])).is_ok());
}

#[test]
fn production_without_a_session_key_is_a_startup_error() {
    let directory = tempfile::tempdir().expect("create temporary directory");
    let mut config: Config = web_config(directory.path(), &[]);
    config.environment = Environment::Production;
    config.session_secret = None;

    let err = SessionKeyRing::from_config(&config).expect_err("production needs a key");
    assert_eq!(err.code(), "config_error");

    config.environment = Environment::Development;
    assert!(
        SessionKeyRing::from_config(&config).is_ok(),
        "development falls back to an ephemeral key"
    );

    let mut with_secret = config.clone();
    with_secret.session_secret = Some(SecretString::new(session_key_ring(&[("k1", 1)])));
    assert!(SessionKeyRing::from_config(&with_secret).is_ok());
}
