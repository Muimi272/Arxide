//! Session storage and signed session cookies.
//!
//! The cookie only carries the signed session identifier; every session is a
//! revocable row of `sessions` with an expiry. All writes go through
//! [`Db::write_tx`](crate::db::Db::write_tx) so they never touch the corpus
//! generation.
//!
//! A cookie value is `<session_id>.<key_id>.<signature>` where the signature is
//! HMAC-SHA256 over `<session_id>.<key_id>` and is compared in constant time.
//! `SESSION_SECRET` holds a key ring `kid1=<base64url key>,kid2=<base64url
//! key>`; the first entry signs new cookies and every entry verifies, which is
//! what makes key rotation possible. A single `kid=<key>` is also valid.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderMap, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::config::Config;
use crate::db::{Db, unix_now};
use crate::domain::identity::{DEV_LOGIN_ISSUER, Identity, IdentityOutcome, Role};
use crate::error::{AppError, Result};

/// Name of the session cookie.
pub const SESSION_COOKIE_NAME: &str = "arxide_session";
/// Number of CSPRNG bytes in a session identifier.
pub const SESSION_ID_BYTES: usize = 32;
/// Minimum number of bytes of a session signing key.
pub const MIN_SESSION_KEY_BYTES: usize = 32;

const MAX_KEY_ID_LEN: usize = 64;

type HmacSha256 = Hmac<Sha256>;

/// An opaque, revocable session identifier: 32 CSPRNG bytes encoded as
/// unpadded base64url.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SessionId(String);

impl SessionId {
    /// Draw a new identifier from the operating system CSPRNG.
    pub fn generate() -> Result<Self> {
        let mut bytes = [0u8; SESSION_ID_BYTES];
        getrandom::fill(&mut bytes).map_err(|err| {
            AppError::internal(format!("session id could not be generated: {err}"))
        })?;
        Ok(Self(URL_SAFE_NO_PAD.encode(bytes)))
    }

    /// Parse an identifier; anything that is not the canonical encoding of
    /// [`SESSION_ID_BYTES`] bytes is rejected.
    pub fn parse(raw: &str) -> Option<Self> {
        let decoded = URL_SAFE_NO_PAD.decode(raw).ok()?;
        if decoded.len() != SESSION_ID_BYTES || URL_SAFE_NO_PAD.encode(&decoded) != raw {
            return None;
        }
        Some(Self(raw.to_string()))
    }

    /// The identifier as stored in `sessions.session_id`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One row of `sessions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    /// Session identifier.
    pub session_id: SessionId,
    /// Owner, absent for anonymous sessions.
    pub user_id: Option<i64>,
    /// Whether the session belongs to an anonymous visitor.
    pub is_anonymous: bool,
    /// Creation time, UTC unix seconds.
    pub created_at: i64,
    /// Expiry time, UTC unix seconds.
    pub expires_at: i64,
    /// Revocation time, UTC unix seconds.
    pub revoked_at: Option<i64>,
    /// Last time the session was seen, UTC unix seconds.
    pub last_seen_at: Option<i64>,
}

/// Session state resolved for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionContext {
    /// Resolved session, absent when no valid cookie was presented.
    pub session_id: Option<SessionId>,
    /// Whether the resolved session belongs to an anonymous visitor.
    pub is_anonymous: bool,
    /// Owner of the resolved session.
    pub user_id: Option<i64>,
    /// Roles of an identified request.
    pub roles: Vec<Role>,
}

impl SessionContext {
    /// Context of a request without a valid session.
    pub fn anonymous() -> Self {
        Self {
            session_id: None,
            is_anonymous: true,
            user_id: None,
            roles: Vec::new(),
        }
    }

    /// Map an adapter outcome to a context that has no stored session yet.
    pub fn from_identity(outcome: &IdentityOutcome) -> Self {
        match outcome {
            IdentityOutcome::Anonymous => Self::anonymous(),
            IdentityOutcome::Identified(identity) => Self {
                session_id: None,
                is_anonymous: false,
                user_id: None,
                roles: identity.roles.clone(),
            },
        }
    }

    /// Whether the context carries `role`.
    pub fn has_role(&self, role: Role) -> bool {
        self.roles.contains(&role)
    }

    /// Whether the context carries the admin role.
    pub fn is_admin(&self) -> bool {
        self.has_role(Role::Admin)
    }
}

/// A resolved session together with the cookie that has to be set for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnsuredSession {
    /// Resolved or newly created context.
    pub context: SessionContext,
    /// `Set-Cookie` value when this call created the session.
    pub set_cookie: Option<String>,
}

/// One entry of a [`SessionKeyRing`].
#[derive(Clone)]
struct SessionKey {
    id: String,
    key: Vec<u8>,
}

/// Signing keys of the session cookie; the first entry signs, all verify.
#[derive(Clone)]
pub struct SessionKeyRing {
    keys: Vec<SessionKey>,
}

impl SessionKeyRing {
    /// Parse `kid=<base64url key>[,<kid>=<base64url key>...]`. Malformed rings
    /// are rejected so that startup fails instead of silently weakening cookie
    /// signatures.
    pub fn parse(raw: &str) -> Result<Self> {
        let mut keys: Vec<SessionKey> = Vec::new();
        for entry in raw.split(',') {
            let entry = entry.trim();
            if entry.is_empty() {
                return Err(AppError::config(
                    "SESSION_SECRET contains an empty key ring entry",
                ));
            }
            let Some((id, encoded)) = entry.split_once('=') else {
                return Err(AppError::config(
                    "SESSION_SECRET entries must be `kid=<base64url key>`",
                ));
            };
            let id = id.trim();
            if !is_valid_key_id(id) {
                return Err(AppError::config(format!(
                    "SESSION_SECRET key id `{id}` must be 1 to {MAX_KEY_ID_LEN} characters from A-Z a-z 0-9 - _"
                )));
            }
            let key = URL_SAFE_NO_PAD.decode(encoded.trim()).map_err(|_| {
                AppError::config(format!(
                    "SESSION_SECRET key `{id}` is not unpadded base64url"
                ))
            })?;
            if key.len() < MIN_SESSION_KEY_BYTES {
                return Err(AppError::config(format!(
                    "SESSION_SECRET key `{id}` decodes to {} bytes, at least {MIN_SESSION_KEY_BYTES} are required",
                    key.len()
                )));
            }
            if keys.iter().any(|existing| existing.id == id) {
                return Err(AppError::config(format!(
                    "SESSION_SECRET repeats key id `{id}`"
                )));
            }
            keys.push(SessionKey {
                id: id.to_string(),
                key,
            });
        }
        if keys.is_empty() {
            return Err(AppError::config("SESSION_SECRET key ring is empty"));
        }
        Ok(Self { keys })
    }

    /// A random single key for development runs without `SESSION_SECRET`.
    /// Sessions do not survive a restart.
    pub fn ephemeral() -> Result<Self> {
        let mut key = vec![0u8; MIN_SESSION_KEY_BYTES];
        getrandom::fill(&mut key).map_err(|err| {
            AppError::internal(format!("session key could not be generated: {err}"))
        })?;
        Ok(Self {
            keys: vec![SessionKey {
                id: "ephemeral".to_string(),
                key,
            }],
        })
    }

    /// Key ring configured in `config`. Production without a key is an error.
    pub fn from_config(config: &Config) -> Result<Self> {
        match config
            .session_secret
            .as_ref()
            .filter(|secret| secret.is_set())
        {
            Some(secret) => Self::parse(secret.expose_secret()),
            None if config.is_production() => Err(AppError::config(
                "ARXIDE_ENV=production requires SESSION_SECRET; there is no default session secret",
            )),
            None => {
                tracing::warn!(
                    "SESSION_SECRET is not set; using an ephemeral development key, sessions do not survive a restart"
                );
                Self::ephemeral()
            }
        }
    }

    /// Key id used to sign new cookies.
    pub fn signing_key_id(&self) -> &str {
        &self.keys[0].id
    }

    /// Signed cookie value for `session_id`.
    pub fn sign(&self, session_id: &SessionId) -> String {
        let key = &self.keys[0];
        let payload = format!("{}.{}", session_id.as_str(), key.id);
        let signature = mac(&key.key, payload.as_bytes());
        format!("{payload}.{}", URL_SAFE_NO_PAD.encode(signature))
    }

    /// Session id of a signed cookie value, `None` when the value is malformed
    /// or the signature does not verify under any key of the ring.
    pub fn verify(&self, value: &str) -> Option<SessionId> {
        let mut parts = value.split('.');
        let session_id = parts.next()?;
        let key_id = parts.next()?;
        let signature = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let session_id = SessionId::parse(session_id)?;
        let key = self.keys.iter().find(|key| key.id == key_id)?;
        let provided = URL_SAFE_NO_PAD.decode(signature).ok()?;
        let expected = mac(
            &key.key,
            format!("{}.{key_id}", session_id.as_str()).as_bytes(),
        );
        if provided.len() != expected.len() || !bool::from(provided.ct_eq(&expected)) {
            return None;
        }
        Some(session_id)
    }

    pub(crate) fn csrf_token(&self, session_id: &SessionId) -> String {
        let key = &self.keys[0];
        let signature = csrf_mac(key, session_id);
        format!("{}.{}", key.id, URL_SAFE_NO_PAD.encode(signature))
    }

    pub(crate) fn verify_csrf(&self, session_id: &SessionId, token: &str) -> bool {
        let Some((key_id, signature)) = token.split_once('.') else {
            return false;
        };
        let Some(key) = self.keys.iter().find(|key| key.id == key_id) else {
            return false;
        };
        if signature.len() != 43 {
            return false;
        }
        let Ok(provided) = URL_SAFE_NO_PAD.decode(signature) else {
            return false;
        };
        bool::from(provided.ct_eq(&csrf_mac(key, session_id)))
    }
}

impl fmt::Debug for SessionKeyRing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionKeyRing")
            .field(
                "key_ids",
                &self
                    .keys
                    .iter()
                    .map(|key| key.id.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

/// Revocable sessions in `sessions` plus the cookie signing keys.
#[derive(Clone)]
pub struct SessionStore {
    db: Arc<Db>,
    keys: SessionKeyRing,
}

impl SessionStore {
    /// Store over `db` that signs cookies with `keys`.
    pub fn new(db: Arc<Db>, keys: SessionKeyRing) -> Self {
        Self { db, keys }
    }

    /// The cookie signing keys.
    pub fn keys(&self) -> &SessionKeyRing {
        &self.keys
    }

    /// Create an anonymous session that expires after `ttl`.
    pub fn create_anonymous(&self, ttl: Duration) -> Result<SessionId> {
        self.insert(None, true, ttl)
    }

    /// Create a session for `user_id` that expires after `ttl`.
    pub fn create_for_user(&self, user_id: i64, ttl: Duration) -> Result<SessionId> {
        self.insert(Some(user_id), false, ttl)
    }

    /// Load an active session. Expired and revoked sessions resolve to `None`.
    pub fn load(&self, session_id: &SessionId) -> Result<Option<SessionRecord>> {
        self.db
            .read(|connection| Self::load_in(connection, session_id))
    }

    pub(super) fn load_in(
        connection: &Connection,
        session_id: &SessionId,
    ) -> Result<Option<SessionRecord>> {
        let record = connection
            .query_row(
                "SELECT user_id, is_anonymous, created_at, expires_at, revoked_at, last_seen_at
                     FROM sessions WHERE session_id = ?1",
                [session_id.as_str()],
                |row| {
                    Ok(SessionRecord {
                        session_id: session_id.clone(),
                        user_id: row.get(0)?,
                        is_anonymous: row.get::<_, i64>(1)? != 0,
                        created_at: row.get(2)?,
                        expires_at: row.get(3)?,
                        revoked_at: row.get(4)?,
                        last_seen_at: row.get(5)?,
                    })
                },
            )
            .optional()?;
        Ok(record.filter(|record| record.revoked_at.is_none() && record.expires_at > unix_now()))
    }

    /// Revoke `session_id`; revoking an unknown or already revoked session is a
    /// no-op.
    pub fn revoke(&self, session_id: &SessionId) -> Result<()> {
        self.db.write_tx(|connection| {
            connection.execute(
                "UPDATE sessions SET revoked_at = ?2
                 WHERE session_id = ?1 AND revoked_at IS NULL",
                params![session_id.as_str(), unix_now()],
            )?;
            Ok(())
        })
    }

    /// Atomically authenticate an external identity and rotate a live session.
    /// Existing identity records keep the fields imported or edited locally.
    pub(crate) fn rotate_for_login(
        &self,
        previous: &SessionId,
        identity: &Identity,
        ttl: Duration,
    ) -> Result<Option<SessionId>> {
        let id = SessionId::generate()?;
        self.db.write_tx(|connection| {
            let now = unix_now();
            let revoked = connection.execute(
                "UPDATE sessions SET revoked_at = ?2
                 WHERE session_id = ?1 AND revoked_at IS NULL AND expires_at > ?2",
                params![previous.as_str(), now],
            )?;
            if revoked != 1 {
                return Ok(None);
            }
            let user_id = connection.query_row(
                "INSERT INTO users (issuer, subject, username, email, created_at, last_active_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)
                 ON CONFLICT (issuer, subject) DO UPDATE SET last_active_at = excluded.last_active_at
                 RETURNING user_id",
                params![identity.issuer, identity.subject, identity.username, identity.email, now],
                |row| row.get(0),
            )?;
            insert_session(connection, &id, Some(user_id), false, ttl, now)?;
            Ok(Some(id))
        })
    }

    /// Authorize and apply a write in the same transaction. Revocation and
    /// expiry are checked again after acquiring the SQLite writer.
    pub(crate) fn write_authenticated<T>(
        &self,
        session_id: &SessionId,
        dev_login_allowed: bool,
        operation: impl FnOnce(&Connection, i64) -> Result<T>,
    ) -> Result<Option<T>> {
        self.db.write_tx(|connection| {
            let user_id = connection
                .query_row(
                    "SELECT s.user_id FROM sessions s JOIN users u ON u.user_id = s.user_id
                 WHERE s.session_id = ?1 AND s.is_anonymous = 0 AND s.revoked_at IS NULL
                   AND s.expires_at > ?2 AND (?3 OR u.issuer != ?4)",
                    params![
                        session_id.as_str(),
                        unix_now(),
                        dev_login_allowed,
                        DEV_LOGIN_ISSUER
                    ],
                    |row| row.get(0),
                )
                .optional()?;
            user_id
                .map(|user_id| operation(connection, user_id))
                .transpose()
        })
    }

    /// Record that `session_id` was seen now.
    pub fn touch(&self, session_id: &SessionId) -> Result<()> {
        self.db.write_tx(|connection| {
            connection.execute(
                "UPDATE sessions SET last_seen_at = ?2 WHERE session_id = ?1",
                params![session_id.as_str(), unix_now()],
            )?;
            Ok(())
        })
    }

    /// Delete every session that expired at or before `now` and report how many
    /// rows were removed.
    pub fn purge_expired(&self, now: i64) -> Result<usize> {
        self.db.write_tx(|connection| {
            let removed =
                connection.execute("DELETE FROM sessions WHERE expires_at <= ?1", [now])?;
            Ok(removed)
        })
    }

    /// Signed cookie value for `session_id`.
    pub fn sign_cookie(&self, session_id: &SessionId) -> String {
        self.keys.sign(session_id)
    }

    /// Session id of a signed cookie value, `None` when it does not verify.
    pub fn verify_cookie(&self, value: &str) -> Option<SessionId> {
        self.keys.verify(value)
    }

    /// `Set-Cookie` value for `session_id`: `HttpOnly`, `SameSite=Lax`,
    /// `Path=/`, `Max-Age` from `ttl` and `Secure` when `secure` is set.
    pub fn set_cookie_value(&self, session_id: &SessionId, ttl: Duration, secure: bool) -> String {
        let mut value = format!(
            "{SESSION_COOKIE_NAME}={}; Max-Age={}; Path=/; HttpOnly; SameSite=Lax",
            self.sign_cookie(session_id),
            ttl.as_secs()
        );
        if secure {
            value.push_str("; Secure");
        }
        value
    }

    pub(crate) fn clear_cookie_value(secure: bool) -> &'static str {
        if secure {
            "arxide_session=; Max-Age=0; Path=/; HttpOnly; SameSite=Lax; Secure"
        } else {
            "arxide_session=; Max-Age=0; Path=/; HttpOnly; SameSite=Lax"
        }
    }

    fn insert(&self, user_id: Option<i64>, is_anonymous: bool, ttl: Duration) -> Result<SessionId> {
        let session_id = SessionId::generate()?;
        self.db.write_tx(|connection| {
            insert_session(
                connection,
                &session_id,
                user_id,
                is_anonymous,
                ttl,
                unix_now(),
            )
        })?;
        Ok(session_id)
    }
}

fn insert_session(
    connection: &Connection,
    session_id: &SessionId,
    user_id: Option<i64>,
    is_anonymous: bool,
    ttl: Duration,
    now: i64,
) -> Result<()> {
    let expires_at = now.saturating_add(i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX));
    connection.execute(
        "INSERT INTO sessions (session_id, user_id, is_anonymous, created_at, expires_at, last_seen_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?4)",
        params![session_id.as_str(), user_id, i64::from(is_anonymous), now, expires_at],
    )?;
    Ok(())
}

impl fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionStore")
            .field("keys", &self.keys)
            .finish_non_exhaustive()
    }
}

/// Raw value of the session cookie in `headers`, if present.
pub fn cookie_value(headers: &HeaderMap) -> Option<String> {
    let mut found = None;
    for value in headers.get_all(header::COOKIE) {
        let Ok(text) = value.to_str() else {
            continue;
        };
        for pair in text.split(';') {
            let Some((name, value)) = pair.split_once('=') else {
                continue;
            };
            if name.trim() == SESSION_COOKIE_NAME {
                if found.is_some() {
                    return None;
                }
                found = Some(value.trim().to_string());
            }
        }
    }
    found
}

fn csrf_mac(key: &SessionKey, session_id: &SessionId) -> Vec<u8> {
    mac(
        &key.key,
        format!("arxide-csrf\0{}", session_id.as_str()).as_bytes(),
    )
}

fn mac(key: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts keys of any size");
    mac.update(payload);
    mac.finalize().into_bytes().to_vec()
}

fn is_valid_key_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_KEY_ID_LEN
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}
