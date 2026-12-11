# ADR-0009 — Identity and Sessions

[简体中文](../zh-CN/adr/0009-identity.md)

- Status — Accepted (phase 0)
- Date — 2026-12-10

## Context

Arxide needs to preserve ownership of legacy tags and let production accounts claim them under stable external subject identifiers. The initial production deployment uses trusted proxy authentication, with permissions mapped in deployment configuration. AC-007 verifies the proxy trust boundary and signed sessions.

## Decision

- Define the `IdentityAdapter` abstraction. Its input is the request context, and it returns `(issuer, subject, username, email, roles)` or an anonymous identity.
- **The production adapter uses trusted proxy authentication.** The proxy clears client-supplied identity headers and sets the configured identity headers from authentication results. The application matches the actual TCP peer address against trusted proxy CIDRs. The login endpoint uses the identity headers to create an Arxide session only on a match. Requests carrying identity headers from any other source are anonymous.
- **The development adapter uses passwordless local username login.** It requires explicit opt-in outside production. Enabling it in production causes startup to fail.
- In phase 4, enabling proxy authentication requires both `TRUSTED_PROXY_CIDRS` and `TRUSTED_PROXY_ISSUER`. Proxy identity headers default to `X-Arxide-Subject`, `X-Arxide-Username`, and `X-Arxide-Email`, overridden by their corresponding `TRUSTED_PROXY_*_HEADER` settings. Subject is required and doubles as the username when no username is supplied. Duplicate or ambiguously merged identity headers result in anonymous access. Development login uses a separate fixed issuer.
- Phase 1 introduces the `IdentityAdapter` abstraction, and phase 4 integrates trusted proxy authentication. A built-in OIDC adapter can implement the same interface when a deployment needs it.
- The user table has a stable `user_id` primary key and a unique `(issuer, subject)` pair. For proxy authentication, `issuer` is a fixed deployment-configured string and `subject` is a stable identifier supplied by the proxy.
- The deployment maps subjects to the `admin` role through configuration, keeping these assignments out of the application code.
- Login reuses or creates an account by `(issuer, subject)`, revokes the old session, and issues a new one, all within one SQLite transaction. A claimed account retains its profile and tags. Session lookup derives roles from the user's stable identity and current deployment mapping. A restart after changing the mapping can revoke previously granted administrator permissions.
- The cookie carries only a signed session identifier. On the server, the `sessions` table stores revocable sessions and expiration times. Signing uses HMAC-SHA256 with deployment-injected session keys and supports rotation by key ID. Production provides no default key and requires a configured key at startup.
- Set `HttpOnly` and `SameSite=Lax` on cookies and enable `Secure` in production. Logout revokes the Arxide session and clears its cookie. The next login creates a new session through the login endpoint.
- Anonymous visitors can browse public papers. Preview mode authorizes and rate-limits by anonymous session ID. Backend AI reading that uses paid instance credentials requires login and available quota.

## Alternatives

- **Implement OIDC directly.** The deployment selected proxy authentication first for faster delivery. OIDC remains an option as a second implementation of the same abstraction.
- **Keep using the upstream username as identity.** This would violate AC-007.
- **Stateless JWT sessions** cannot be revoked immediately, which conflicts with the `sessions` table design.

## Consequences

- Only trusted proxies can connect directly to the application port. Production deployment checks cover proxy address restrictions, removal of client identity headers, and anonymous access paths.
- In phase 2, an administrator supplies account ownership through `db import --identity-map`. On a match, the importer records the binding between the legacy username and the target `user_id`. Profiles and tags for unmapped users remain in the controlled legacy database snapshot and export package. The trusted adapter always determines login identity. [Import and account claim rules](../DEVELOPMENT_PLAN.md#legacy-account-ownership)

## Verification

Phase 0 documented the design. Phase 1 built the session and adapter foundations. Phase 4 completed HTTP integration tests for login, logout, the proxy trust boundary, CSRF, and isolation between users. Phase 8 repeats the deployment configuration and identity workflow checks.

Phase 1 delivered and verified the following.

- The `IdentityAdapter` abstraction and its sole implementation, `AnonymousAdapter`. Identity headers have no effect in phase 1, so requests carrying them still resolve to anonymous users.
- Revocable sessions in `sessions`, including creation, lookup, revocation, `last_seen_at`, and expiry cleanup. The signed cookie has the format `<session_id>.<key_id>.<signature>`, and HMAC-SHA256 signatures are compared in constant time.
- The `SESSION_SECRET` key ring `kid=<base64url key>[,<kid>=<base64url key>…]` uses base64url-encoded keys. The first entry signs new cookies and all entries verify them. Keys must be at least 32 bytes. Invalid formats and duplicate IDs cause startup to fail. Production startup also fails when the key is missing. Development generates an in-process temporary key and logs a warning.
- Cookies use `HttpOnly`, `SameSite=Lax`, `Path=/`, and `Max-Age`, with `Secure` added in production.
- Phase 1 resolves sessions from cookies. Phase 4 verifies the session from the cookie and then restores roles based on the associated user's stable identity and current deployment mapping.
- Tests cover anonymous session round trips, tampered and malformed cookies, expired and revoked sessions, key rotation, cookie attributes, user session creation, updates, and cleanup, malformed key rings, and missing production keys.

## Phase 4 Acceptance Results

Candidate commit `52b5dc3c6f93c241f50deae241005cce152ddb60` met the phase 4 exit criteria. Clean checkouts on Windows with Rust 1.99.1 and Ubuntu 24.04.5 with Rust 1.100.1 both ran `cargo fmt --all -- --check`, `cargo build --workspace --locked`, `cargo build --locked -p arxide`, `cargo clippy --workspace --locked --all-targets -- -D warnings`, and `cargo test --workspace --locked`, with 104 and 105 passing tests, respectively. Empty databases migrated to schema v4 on both platforms, `db migrate --check` passed, and `index audit` reported `clean`. With `umask 077`, Linux verified mode `0700` on the data directory and `0600` on the database.

- AC-006 and the corresponding AC-003, AC-103, and AC-104 checks passed. Playwright 1.65.2 tested Chromium 159 and WebKit 27.2 at 360×800, 390×844, 768×1024, and 1280×800. Checks covered the paper list, accent-insensitive search, filters, random-order pagination and browser back navigation, historical arXiv IDs, AI reading status on the detail page, profile, statistics, and about. Reviewers examined screenshots at all four target viewports. At 360px, the checks covered filter keyboard focus and expansion, and touch interaction with filters, pagination, and tagging. Chromium also checked seven public page routes at native 200% browser zoom. No checks found horizontal overflow in the main content. [Browser results](../verification/phase4-browser.json)
- The applicable phase 4 checks in AC-007 passed. Two synthetic legacy accounts and a proxy connecting from a distinct TCP source address tested removal of client identity headers, trusted-source validation, stable identity claims, email and tag isolation, CSRF rejection, and revocation of the old cookie at logout. Chromium through a local HTTPS test proxy also verified the production cookie's `Secure`, `HttpOnly`, and `SameSite=Lax` attributes and rotation at login. Gitleaks reported zero findings in phase commits. RustSec audit exited with 0 and reported that `ttf-parser`, an existing optional PDF prototype dependency, was unmaintained. [Dependency advisory](https://rustsec.org/advisories/RUSTSEC-2026-0192)
