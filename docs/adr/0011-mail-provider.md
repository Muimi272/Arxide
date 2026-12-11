# ADR-0011 — Optional Mail Provider

[简体中文](../zh-CN/adr/0011-mail-provider.md)

- Status — Accepted (phase 0)
- Date — 2026-12-10

## Context

The development plan lists recommendation emails as an optional operations feature (P2, AC-201). Administrators need a dry run that generates previews. Recipients must have valid email addresses and meet the minimum tagged-paper count. Failed sends must support individual retries without duplicate delivery, and logs must omit full email addresses and provider keys. Upstream uses SendGrid. The deployment owner selected standard SMTP.

## Decision

- Use `lettre` with Tokio and rustls for SMTP, with mandatory STARTTLS and authentication. Obtain credentials from the configuration layer (`MAIL_SMTP_HOST`, `MAIL_SMTP_PORT`, `MAIL_SMTP_USERNAME`, `MAIL_SMTP_PASSWORD`, `MAIL_FROM`). Connections and transfers have bounded timeouts and a concurrency limit of one. Without SMTP configuration, or when `MAIL_ENABLED=false`, the service stops claiming mail jobs and keeps core functions available.
- Follow the upstream recommendation structure. Read the TF-IDF artifact for the same generation and use the production tag model cache. Train a separate class-balanced SVM (`C=0.01`) for each nonempty user tag. Filter by the `[from,to)` window first, then exclude papers already in any of the user's tags. For papers returned by multiple tags, keep the highest score. Sort stably by descending score and `paper_id`, then take the first 20. The user needs at least one distinct tagged paper, and the email address must pass the existing account validation.
- `arxide mail digest --dry-run [--from UTC --to UTC]` works without SMTP configuration. It uses a read-only database to generate numbered Askama HTML previews. The default window uses UTC dates and covers the preceding three complete calendar days. The command performs no outbound network requests, writes no jobs, and omits recipient addresses from its output.
- Send jobs are unique by `(user_id, window start, window end)`. Write `sending`, the attempt, and the lease in one transaction. Check the lease again outside the transaction before connecting to SMTP. Known failures during message construction, connection, TLS, or authentication are `failed`. An administrator or cron can retry that job with `--retry <job_id>`. A final SMTP `250` response confirms `sent`. `lettre::send` errors do not identify the stage at which the server rejected the message, so transfer rejection, timeouts, disconnects, and unexpected responses are all `unknown`. Lease recovery also marks the previous send as unknown and prevents stale attempts from updating the result. Specific retries are rejected for `sent` and `unknown` jobs.
- Logs and metrics record only job state, error category, and redacted identifiers. Exclude full email addresses, provider keys, and message bodies.

## Alternatives

- **SendGrid HTTP API** matches upstream but ties the deployment to one vendor. The deployment owner selected standard SMTP.
- **Omit email support.** The plan makes email optional, and the workflow and CLI contract already include `arxide mail digest --dry-run`, so the implementation stays in scope.

## Consequences

- SMTP credentials become deployment secrets and require the same protections as the master key.
- Phase 7 delivers mail sending. Phase 0 defines the interface and configuration only.

## Verification

Phase 0 established the design without a prototype. Phase 7 verified delivery behavior with dry runs and a fake sender, with no connection to a production mail service.
