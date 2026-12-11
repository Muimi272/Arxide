# Arxide operations

[简体中文](zh-CN/OPERATIONS.md)

To try Arxide locally from source, follow the quick start to configure the service and populate the paper database. [Quick start](../README.md#quick-start) · [Documentation index](README.md)

## Deployment configuration

- Create `.env` from `.env.example`. To use a different location, set the `ARXIDE_CONFIG_FILE` environment variable to that file. In descending order of precedence, Arxide uses command-line arguments, environment variables, the configuration file, and built-in defaults. The default listen address is `127.0.0.1:8080`. To change it, set `BIND_ADDR` or run `arxide serve --bind 127.0.0.1:8081`.
- `DATA_DIR` points to the service data directory and `DATABASE_PATH` points to the SQLite database. When moving the data directory, update `DATABASE_PATH` as well or leave it unset to use `<DATA_DIR>/arxide.db`. Create the data directory in advance and grant the service account read and write access. Use the same configuration for migrations, fetching, and serving.
- Set `ARXIDE_ENV=production` for production instances and inject `SESSION_SECRET` through the deployment environment. Each key has the form `kid=<base64url key>`, with unpadded Base64URL encoding and at least 32 decoded bytes. When rotating keys, use the first entry to sign new cookies and retain previous entries to verify existing cookies. Production session cookies require HTTPS.
- To enable sign-in, set both `TRUSTED_PROXY_CIDRS` and `TRUSTED_PROXY_ISSUER` and limit access to the application port to trusted proxies. The proxy strips client-supplied identity headers and sets a stable subject identifier, plus an optional username and email address, from the authentication result. Set `TRUSTED_PROXY_ADMIN_SUBJECTS` to the administrators' subject identifiers from the same issuer. [Identity and sessions](adr/0009-identity.md) · [Deployment and mode changes](WORKFLOW.md#9-deployment-and-mode-switching)

See the repository's example configuration for the complete setting names, defaults, and value formats. [.env.example](../.env.example)

## Build and verify a release

On each native target platform, use Git, Python 3.11 or later, and the Rust toolchain to run `python tools/release/package.py --commit <full Git SHA> --out <output directory>`. The packaging tool takes a source snapshot from a clean checkout at the candidate's HEAD, runs `cargo build --locked --release --package arxide --bin arxide`, and checks `arxide --version`. It then uses an empty temporary database to compare the byte-level checksums of the embedded migrations with the packaged SQL. Use `--target-dir` to reuse a Cargo cache for the same platform. The default is `CARGO_TARGET_DIR` or the checkout's `target` directory.

Each platform produces a ZIP and a `.zip.sha256` sidecar. On Linux, verify the ZIP from the output directory with `sha256sum -c <archive name>.zip.sha256`, then use `unzip <archive name>.zip` to preserve executable permissions. Verify the extracted files with `sha256sum -c SHA256SUMS` from the extracted directory. On Windows, compare `Get-FileHash -Algorithm SHA256 <ZIP path>` against the sidecar, then extract the ZIP with `Expand-Archive`. The top-level directory is named after the ZIP. It contains the binary, configuration, documentation, license, per-file `SHA256SUMS`, `VERSION.json` with the commit and toolchain, `MIGRATIONS.json` with the schema version and each SQL checksum, and the CycloneDX 1.6 `SBOM.cdx.json`. The SBOM lists the embedded fonts and the Cargo dependencies that are built for that platform and reachable from the application package. Crate checksums come from `Cargo.lock`.

Release downloads include both documentation languages. The release record also links to the earlier engineering candidate and live provider evidence. [GitHub Releases](https://github.com/Muimi272/Arxide/releases) · [Release record](RELEASE_RECORD.md) · [Release candidate acceptance](WORKFLOW.md#release-candidate-acceptance)

## Start from a release package

Verify the ZIP checksum, then run these commands from the extracted directory for a first-time start. If you are upgrading an existing instance, take a consistent snapshot using the migration procedure and reuse the deployment configuration. [Data, migration, and recovery](#data-migration-and-recovery)

Linux shell

```sh
cp .env.example .env
mkdir -p data
./arxide --version
./arxide db migrate
./arxide db migrate --check
./arxide fetch
./arxide index audit
./arxide serve
```

Windows PowerShell

```powershell
Copy-Item .env.example .env
New-Item -ItemType Directory -Path data -Force | Out-Null
.\arxide.exe --version
.\arxide.exe db migrate
.\arxide.exe db migrate --check
.\arxide.exe fetch
.\arxide.exe index audit
.\arxide.exe serve
```

If you've already imported the papers you need, skip `fetch`. Update `.env` to suit the deployment and restart the service. After startup, check `/health/live` and `/health/ready`, then use a trusted administrator account to open `/health/diagnostics`. [Diagnostics and troubleshooting](#diagnostics-logs-and-troubleshooting)

## AI modes

With `LLM_ENABLED=true`, administrators save the provider configuration in backend mode. Set `ENABLE_PREVIEW_MODE=false`, `LLM_MASTER_KEY`, and `LLM_ALLOWED_HOSTS`. From `/profile`, open `/settings/llm` and configure an allowed HTTPS base URL, API key, and model. When rotating keys, set a new `LLM_MASTER_KEY_VERSION` and use `LLM_MASTER_KEY_HISTORY` to retain key versions that older configurations need. [Encrypted storage and key rotation](adr/0008-aead-credential-storage.md)

For preview mode, set `ENABLE_PREVIEW_MODE=true` and `PREVIEW_ALLOWED_HOSTS`. Guests can request AI reading with credentials supplied in the current request. Preview jobs and results expire 24 hours after creation by default. Use HTTPS on public instances and disable capture of preview advance request bodies and outbound credentials in proxies, the application, and monitoring systems. To change modes, stop `serve`, take a backup, and start the service with the new configuration. [Preview credentials](adr/0007-preview-credentials.md) · [Mode changes](WORKFLOW.md#9-deployment-and-mode-switching)

## Optional service configuration

Keep existing keys and allowlist settings when updating the configuration. Email and thumbnails are disabled by default. See the example in the repository root for the full list of environment variables. [.env.example](../.env.example)

| Setting | Default | Purpose |
| --- | --- | --- |
| `MAIL_ENABLED` | `false` | Control whether workers claim mail jobs and deliver email. Web, fetching, and recommendation features are available with email disabled |
| `MAIL_SMTP_HOST` / `MAIL_SMTP_PORT` | Unset / `587` | SMTP host and port. The connection requires STARTTLS and certificates are verified against the public webpki roots |
| `MAIL_SMTP_USERNAME` / `MAIL_SMTP_PASSWORD` | Unset | Authenticate after STARTTLS |
| `MAIL_FROM` | Unset | Sender address that passes the application's email address validation |
| `THUMBS_ENABLED` | `false` | Enable explicitly requested thumbnail jobs |
| `THUMBS_PDFTOPPM` | Unset | Absolute path to the local Poppler `pdftoppm` executable |

If any required mail setting is missing, the core service still starts and diagnostics and queue commands report `smtp_unconfigured`. Run `arxide mail digest --dry-run` to read local recommendation artifacts and render Askama HTML without SMTP. The dry run renders the previews locally, leaves the queue untouched, and omits recipient addresses from the report. Rendering requires existing `data/features/` artifacts that match the current corpus generation. Run `arxide features build` to replace missing or invalid artifacts.

Inject SMTP credentials through the deployment environment and store `.env` files only on controlled hosts. The web worker claims jobs only when `MAIL_ENABLED=true` and all required settings are present. `arxide mail digest --retry <job_id>` accepts only confirmed failures while composing the message, connecting, negotiating STARTTLS, or authenticating. The worker marks a message `sent` after receiving the final SMTP `250` reply. `lettre::send` cannot establish whether a rejection occurred before or after the message body was transmitted. The worker records delivery rejections, disconnects, unexpected replies, and timeouts as `unknown`. For `unknown` outcomes, check the SMTP provider's delivery audit and confirm the delivery status before scheduling a later window.

Thumbnail generation requires a local `pdftoppm` configured with an absolute path. On Windows, use an administrator-controlled `.exe`. On Unix, set the executable bit. Downloads are capped at 25 MiB. Before rendering, PDF parsing shares a concurrency slot with AI full-text extraction and can wait up to 5 seconds for it. Invalid documents and documents with zero or more than 40 pages fail with fixed error codes. The subprocess renders the first page with a sanitized environment, a maximum dimension of 320 px, a 1 MiB image size limit, and a 10-second rendering limit.

Versioned PNGs are stored at `DATA_DIR/thumbs/<arxiv-id-sha256>/<version>.png`. With `THUMBS_ENABLED` set, backend and preview mode share public-paper thumbnail jobs and cache entries. Signed-in users request thumbnail generation from the paper detail page, and Arxide validates each request for CSRF. Any visitor can view a validated thumbnail for the current version. A missing or invalid cache entry returns the same 404 response.

```text
arxide thumbs build --paper 2401.00001
arxide thumbs rebuild --paper hep-th/9901001
arxide thumbs clean --paper hep-th/9901001
```

`build` and `rebuild` enqueue jobs. The web worker downloads and renders the PDF. `clean` removes all cached versions for the canonical ID. If a cache entry is corrupt, the paper text remains available and the detail page provides a retry button. Use the data directory for application-managed subdirectories and keep unverified file links out of the cache.

## Data, migration, and recovery

Candidate `0.1.0-rc.1` uses database schema v7. To upgrade, pause writes, run `arxide db migrate`, and verify the result with `arxide db migrate --check`. `serve` holds `DATA_DIR/arxide.lock` and `<database filename>.serve.lock` next to the SQLite file. These locks allow only one write-enabled service even if two data directories point to the same SQLite file.

An instance typically stores the following data.

| Location | Contents | Backup and recovery |
| --- | --- | --- |
| `DATABASE_PATH` and its SQLite WAL | Papers, sessions, email addresses, jobs, submission and abstract snapshots, AI results, and encrypted provider credentials | Take a consistent snapshot with the SQLite Backup API so it includes committed WAL changes |
| `DATA_DIR/features/` | TF-IDF artifacts verified against the corpus generation | Rebuild from papers and tags. Record checksums and the corpus generation for reference |
| `DATA_DIR/thumbs/` | PNGs derived from PDFs | Delete cached PNGs or rebuild them per paper |
| `SESSION_SECRET` | Session signing keys | Restore through deployment secret management |
| `LLM_MASTER_KEY` and historical key versions | Keys for AES-256-GCM ciphertext containing the backend base URL and API key | Restore with the database snapshot and retain every `LLM_MASTER_KEY_VERSION` referenced by the ciphertext. Use `LLM_MASTER_KEY_HISTORY=version=key,...` for historical keys |
| SMTP environment secrets | Mail authentication | Back up separately from the database and rotate according to deployment policy |

For backups, follow the SQLite Backup API snapshot procedure in section 7 of the workflow. Record the snapshot SHA-256, schema version, and generation of derived artifacts. Restore the database to a new directory, retain a copy of the original, and run `arxide db migrate --check`. Run `PRAGMA foreign_key_check`, verify paper, user, and tag counts, then audit FTS. Run `arxide features build` to rebuild artifacts for the current corpus. The database retains the tags and papers needed to fit SVM models again. Rebuild thumbnails as needed. After restoring, confirm that the required historical LLM key versions can decrypt the settings and check `/health/diagnostics` as a trusted administrator.

Enable writes in only one instance while working with two restore directories. Follow the workflow for backup recovery and master key rollback. [Workflow section 7](WORKFLOW.md#7-sqlite-migrations-and-data-import) · [Rollback and incident response](WORKFLOW.md#10-rollback-monitoring-and-incident-handling)

## Email and API quotas

The default email window is the three full days ending at today's midnight UTC, expressed as the half-open interval `[from,to)`. When the scheduler runs `arxide mail digest` each day, jobs are keyed by user and UTC window. Repeating the same dates leaves the queue free of duplicates. Supply both endpoints for a custom window and use whole-second UTC RFC 3339 timestamps.

```text
arxide mail digest --from 2026-12-01T00:00:00Z --to 2026-12-04T00:00:00Z
arxide mail digest --retry 42
```

The backend LLM uses `LLM_DAILY_CALL_LIMIT`, `LLM_OWNER_DAILY_CALL_LIMIT`, and `LLM_MAX_CONCURRENCY` to cap calls at 200 per instance per day, 20 per user per day, and 2 concurrent calls by default. PDFs, excerpts, and requests each have fixed size limits. The usage table counts calls that reach provider dispatch. Thumbnail generation runs one job at a time and fetches the PDF without calling a model.

## Diagnostics, logs, and troubleshooting

Use `/health/live` to check that the process is running and `/health/ready` to check database and FTS readiness. Signed-in trusted administrators can use `GET /health/diagnostics` to see fetch status and the last successful fetch time, FTS audit and rebuild status, SQLite busy and locked counts, TF-IDF artifact and fitting status, AI attempts and queue activity in the last 24 hours, and mail and thumbnail queues for the current mode. The endpoint is read-only and returns the same not-found response to anonymous users and non-admins. It omits file paths, full upstream category source details, usernames, email addresses, paper content, and deployment secrets.

Use `RUST_LOG=info,arxide=info` to capture standard statuses and error categories, and set `ARXIDE_LOG_FORMAT=json` for structured logs. Fetch reports contain the pagination statistics needed by the CLI. Error logs omit raw HTTP responses, request URLs, email addresses, AI inputs, and provider secrets. Keep trace logging disabled for `reqwest`, SMTP, hyper, rustls, and PDF parser dependencies when debugging.

| Symptom | What to check |
| --- | --- |
| Mail reports `disabled` | Check `MAIL_ENABLED` |
| Mail reports `smtp_unconfigured` | Verify the host, port, SMTP authentication credentials, and sender address. Use a server that supports STARTTLS |
| Delivery reports `unknown` | Check the recipient and time in the SMTP service before deciding whether to schedule a new delivery window. Leave the original job out of the queue |
| The preview reports `features_pending` or `invalid_artifact` | Run `arxide features build` with the current paper database and verify that the service account can read and write `DATA_DIR/features` |
| A thumbnail reports `renderer_unconfigured` | Verify that thumbnails are enabled and `THUMBS_PDFTOPPM` is an absolute path to an executable |
| A thumbnail reports `pdf_page_limit` / `pdf_invalid_document` / `pdf_validation_timeout` | Check that the original PDF for that paper version is parseable and has 1 to 40 pages. If parsing times out, you can retry from the detail page |
| Thumbnails keep failing or an image returns 404 | Check the status in `GET /health/diagnostics` and available space in the data directory, then run `arxide thumbs rebuild --paper <ID>` |
| The AI queue grows, the provider returns errors, or a key is invalid | Check the per-mode counts, attempt error categories, and instance heartbeat in admin diagnostics. Verify the configuration version on the admin settings page. Usage counters roll over by UTC date |
| SQLite busy or locked counts rise | Check for concurrent maintenance writes and queue buildup. Keep WAL mode, the busy timeout, and instance locks in place, and use the application to access a running instance's database |
| FTS diagnostics report differences | Keep a consistent snapshot, then run `arxide index rebuild` and verify with `arxide index audit` |

During incident response, keep a consistent snapshot of the original database and the release artifact. Verify that diagnostics and logs contain no credentials before repairing the service. If you suspect a key was exposed, disable the affected entry point and rotate the deployment keys independently. When restoring an older release, use a snapshot with a schema the older binary supports.
