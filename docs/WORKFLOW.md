# Arxide Development and Release Workflow

[简体中文](zh-CN/WORKFLOW.md)

This workflow supports individual development, team collaboration, and public deployments. Link roadmap stages to specific issues. Use the acceptance criteria to verify each stage. PRs and release records must identify which checks were run and which gates are pending. [ACCEPTANCE_CRITERIA.md](ACCEPTANCE_CRITERIA.md)

The documentation index lists configuration, operational commands, and measured results for each stage. [Documentation index](README.md)

## 1. Project Setup

### First Checkout

1. Follow the quick start to install system build dependencies, copy the configuration, create a disposable local database, and start the service. `rust-toolchain.toml` specifies stable Rust, `rustfmt`, and `clippy`. [Quick start](../README.md#quick-start)
2. Run `cargo build --workspace --locked` and `cargo test --workspace --locked`. Run `cargo run --locked -- serve --help` to view service parameters. The background worker starts with the Web process and shares its run mode.
3. Confirm that `/health/ready` succeeds, the list page opens, and FTS finds fetched or imported papers.

### Local Configuration Conventions

- The application defaults to `EnablePreviewMode=false`. To test browser polling with credentials locally, enable preview explicitly through the CLI or environment and leave the shared configuration file in place.
- CI uses an in-process mock provider, synthetic credentials, and disposable SQLite databases.
- Before connecting to a live provider, check that its host is on the development allowlist. Remove temporary local keys after testing.
- The configuration layer supplies the run mode, SQLite path, external host allowlist, LLM limits, encryption master key, and session secret. Startup logs indicate only whether each setting is present.

## 2. Requirements and Plan Updates

1. Link each feature issue to a roadmap stage and one or more acceptance checks, such as `AC-003` and `AC-008`.
2. Describe user behavior, storage impact, failure states, permission boundaries, and reproducible verification.
3. If implementation calls for a change to mode semantics, the SQLite schema, API contracts, cache keys, deployment configuration, or performance gates, report the relevant requirement, reproduction evidence, and impact to the planning lead. The planning lead updates the development plan and related acceptance criteria. Implement against the revised version.
4. Add an ADR when changing a key crate, database strategy, mode behavior, encryption format, or migration approach. Record the context, decision, alternatives, and consequences.
5. Scope each issue so it can be verified independently within one PR. For features spanning multiple stages, define module contracts and mergeable vertical slices first.

## 3. Branches and Commits

- Create short-lived branches from the default main branch. Use `feat/`, `fix/`, `docs/`, `refactor/`, or `test/` followed by a short subject.
- Focus each commit on one change and write a readable imperative summary. Commit schema migrations, Rust code, test fixtures, and user documentation together when they form one logical change.
- Keep real data directories, generated personal paper databases, secrets, API payloads, real email address lists, and sensitive model response content out of commits.
- Keep unrelated formatting, dependency upgrades, and UI redesigns out of feature implementations.

## 4. Local Verification for Each Change

Run the applicable checks and include the exact commands and results in the PR description.

```text
cargo fmt --all -- --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
cargo run --locked -- db migrate --check
```

Run targeted verification for the affected modules.

| Change | Required targeted verification |
| --- | --- |
| SQL or data model | Migrate an empty database and upgrade a current release database. Test atomic corpus and generation commits, rollback on failure, foreign keys, and constraints |
| arXiv ingestion | Use a mock transport and fixed clock to test category watermarks, backfill, pagination and window splitting, rate limits, and recovery after cancellation. Check CLI JSON, exit codes, and committed statistics. [AC-101](ACCEPTANCE_CRITERIA.md#ac-101-arxiv-data-updates) |
| FTS queries | Text parsing unit tests, Unicode/phrase/prefix integration tests, `EXPLAIN QUERY PLAN`, and JSON, exit codes, and transaction rollback for the audit and rebuild CLI |
| TF-IDF or SVM | Fixed reference corpus tests, comparisons against legacy output, edge cases for positive and negative samples and empty corpora, and the 30k benchmark |
| Web/API | Handler integration tests, authorization/CSRF/input validation tests, error responses, and combinations of paging and filtering |
| Identity/sessions | Trusted proxy integration, client identity header stripping, login, session revocation, and cross-user isolation |
| Frontend/CSS | Browser smoke tests, 360/390/768/1280 viewport screenshots, keyboard focus, and horizontal overflow checks |
| LLM/provider/jobs | Provider mock tests, agreement between Schema and taxonomy IDs, PDF full text, excerpts, and original abstract fallback, job recovery, rate limits, and deduplication |
| `EnablePreviewMode` | Independent runs of both startup modes, backend encryption round trips and tamper detection, canary secret scans, skipping missing keys, and failing fast on invalid keys |
| Email | Test with dry-run or a fake sender only, with no connection to the production sending service |

When a change affects persistence, network requests, or recovery, check that existing integration tests cover success and the affected failure paths. Add cases for any gaps.

## 5. PR Review and Merge

Record the delivery scope and verification evidence in the PR description.

- Related issues, roadmap stages, and acceptance IDs.
- User-visible behavior and required configuration changes.
- SQLite migrations, data compatibility, and rollback impact.
- Which checks were run and their results.
- Desktop and phone screenshots or Playwright results for UI changes.
- Provider mock, job state, and sensitive-value scan results for LLM changes.
- Pending acceptance checks, known limitations, and follow-up issues.

Before merging, verify applicable CI gates and acceptance evidence. Include upgrade tests for database changes and record version changes for models, prompts, or AI Schema. Check request and storage boundaries for changes involving permissions, credentials, or cross-user isolation.

## 6. Verification of Both LLM Modes

### Startup Isolation

Start each mode with a disposable database. Inject a DNS resolver and mock transport in-process to verify allowlists, destination addresses, and request construction. Verify provider behavior with mock responses. Test doubles are injected only in test builds. Use an allowlisted HTTPS test provider for live network verification.

### Preview Polling Checks

1. Verify `POST /api/ai/preview/advance` in a browser using synthetic credentials. The first POST submits `paper_id` and `Idempotency-Key`. Later POST requests submit `job_id` and use `next_attempt` from the latest response as `expected_attempt`. Every advance sends the Base URL, key, and model in the body. Status GET reads only jobs for the current session or user.
2. Test missing, `null`, empty, and whitespace-only keys in both the UI and advance API. Confirm that browsing, tags, FTS search, and TF-IDF + SVM remain available. A direct request returns HTTP 200 with `llm_skipped_no_key`. Verify the skip using the job table and download and mock call counts.
3. Have the mock provider return 401 or 403. Verify that the advance returns HTTP 502 with `invalid_api_key` and automatic polling stops. Verify the HTTP 400 branch using an invalid authentication header value. Correct the input, explicitly start a new job, and verify success.
4. Simulate concurrent advances, network retries, and 429 responses. Check call counts, owner isolation, `next_attempt`, and `Retry-After`. Simulate interruptions before and after dispatch and verify that startup and periodic maintenance reclaim expired leases. Use a read-only GET to read the retryable state or `result_unknown`. Verify zero external calls from reads and maintenance.
5. Simulate provider 5xx and post-dispatch timeouts. Check that the current advance returns HTTP 502 with `provider_error` and HTTP 504 with `provider_timeout`, respectively. Verify in both cases that the job is in `result_unknown` and automatic polling stops. Use a new idempotency key for a manual resubmission.
6. Use echo tests and scans for synthetic values to check the SQLite database, WAL, application and proxy logs, tracing, metrics, browser storage, HTML, and error responses. Verify that test reports retain only assertion results.
7. Use the mock resolver to verify HTTPS, canonical hosts, public DNS address restrictions, and TLS target selection. Verify errors for oversized inputs, quota violations, and redirects. Redirect cases should make exactly one outbound request. Apply the production network rules throughout.

### Backend Configuration Checks

1. Configure the Base URL, key, and model as a test administrator. Check persisted ciphertext, per-field nonces, and permissions. Start with a synthetic incorrect master key or a missing historical key version. Verify that AI settings report `llm_config_error` and core features are available. [ADR-0008](adr/0008-aead-credential-storage.md)
2. Submit a job as an ordinary user with different credentials and verify that the worker uses the active SQLite settings. The preview advance route should return 404. Use status GET and verify stable call counts.
3. Update the settings. Verify that unclaimed jobs use the new version, dispatched calls can complete, and jobs waiting to retry against the old configuration report `config_changed`. Simulate 401/403 and verify that status GET returns `invalid_api_key` and the administrator page identifies the affected configuration version.
4. Simulate provider 5xx and post-dispatch timeouts. Verify that GET reports `result_unknown` and the corresponding error code and that the worker stops claiming the job.
5. Retest `llm_skipped_no_key` and SVM using a database with no provider configured. Switch modes twice on the same database and check backend ciphertext and mode isolation.

In each mode, pause text preparation before dispatch, advance the test clock, and run expired lease recovery. Resume the old attempt and verify that its status update is rejected and the mock provider's call count stays at its previous value. Start a valid new attempt in that mode and verify that the job can continue.

## 7. SQLite Migrations and Data Import

### Generate Fixtures and Import Data

1. Add a new monotonically increasing migration for each schema change. Keep released migration files intact.
2. Test upgrades on an empty database and a backup of the previous working schema. For a fresh deployment, generate synthetic legacy databases offline in a temporary directory and test the complete flow with `papers.db` and `dict.db`. Commit the synthetic JSONL and `manifest.json` together with test mappings and expected results to `tests/fixtures/legacy/`. Routine `cargo test --workspace --locked` reads the committed fixtures. If the generator, exporter, or synthetic input changes, regenerate with Python and verify the results. When taking over a legacy instance, stop the old service and background writes, create a consistent snapshot of each source database, and record the checksums. [Stage 2 development plan](DEVELOPMENT_PLAN.md#stage-2--data-import-and-compatibility-migration)
3. The read-only exporter reads trusted synthetic fixtures or source snapshots and emits JSONL and a checksum manifest. The deployment administrator separately prepares a UTF-8 `identity-map.jsonl` with one legacy username and external identity per line. This example uses the issuer and stable subject of the test proxy.

   ```json
   {"legacy_username":"legacy-alice","issuer":"arxide-test-proxy","subject":"alice-stable-id"}
   ```

4. Use `arxide db import --input ./data/legacy-export --identity-map ./data/identity-map.jsonl --dry-run` to review papers, account ownership, unmapped accounts, and anomalous records. Omitting `--identity-map` imports only papers and public metadata.
5. Stop the Web process and background writes for the target database, then create a consistent snapshot of the initialized target as described below. Remove `--dry-run` to import. Check IDs, versions, timestamps, author order, categories, and ownership of personal data according to AC-102. Before a follow-up import, rerun dry-run with the original export package and updated mapping, then follow the same snapshot and import steps.
6. Check FTS with `arxide index audit`. If there are discrepancies, run `arxide index rebuild` and audit again. Verify `MATCH` with fixed terms and check the corpus generation, then run `arxide features build` to rebuild TF-IDF features from the imported papers.

### Reproduce a Second-Batch Write Failure

1. In the Rust test's temporary directory, generate 502 valid JSONL paper records absent from the target database, one per line. For example, records 501 and 502 can be `2401.00501` and `2401.00502`. Include at least one valid mapped user and update the temporary package's record counts and SHA-256. Confirm preflight passes with dry-run.
2. With `rusqlite`, create a `BEFORE INSERT ON papers` trigger in the temporary target database, visible across connections. Match only record 502's `NEW.arxiv_id` and execute `RAISE(ABORT, 'injected import failure')`. Import through the normal CLI entry point. The default batch size is 500, so the second write in the second batch receives the SQLite error.
3. Assert exit code 1 and a report identifying paper batch 2. Verify that the first 500 records committed, the corpus generation increased by 1, records 501 and 502 wrote no papers, associations, or FTS documents, and the user phase did not start. Remove the test trigger and rerun the original package. Verify that the first batch was retained and the later batch was filled. Rerun again to verify no changes. Use only Rust and temporary SQLite databases for the test.

### Create and Restore Consistent Snapshots

The SQLite Backup API reads the main database and committed WAL data into one snapshot. Stage 2 uses Python's standard library `sqlite3.Connection.backup()`. The SQLite CLI can also use `.backup` when installed. The PowerShell example below uses the default target database path. In a deployment, use `DATABASE_PATH` for the source and a fresh snapshot file every time.

```powershell
$arxideSnapshotSource = './data/arxide.db'
$arxideSnapshotFile = './data/snapshots/pre-import.db'
New-Item -ItemType Directory -Force -Path './data/snapshots' | Out-Null
@'
import hashlib
import sqlite3
import sys
from contextlib import closing
from pathlib import Path

source = Path(sys.argv[1]).resolve(strict=True)
snapshot = Path(sys.argv[2]).resolve()
if any(Path(f"{snapshot}{suffix}").exists() for suffix in ("-wal", "-shm", "-journal")):
    raise SystemExit("Snapshot destination has SQLite sidecar files")

with closing(sqlite3.connect(source.as_uri() + "?mode=ro", uri=True)) as reader:
    snapshot.touch(exist_ok=False)
    with closing(sqlite3.connect(snapshot)) as writer:
        reader.backup(writer)
        if writer.execute("PRAGMA journal_mode=DELETE").fetchone() != ("delete",):
            raise SystemExit("Snapshot could not switch to standalone journal mode")
        if writer.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
            raise SystemExit("Snapshot integrity check failed")
        if writer.execute("PRAGMA foreign_key_check").fetchone() is not None:
            raise SystemExit("Snapshot foreign key check failed")

sha256 = hashlib.sha256()
with snapshot.open("rb") as snapshot_file:
    while chunk := snapshot_file.read(1024 * 1024):
        sha256.update(chunk)
print(f"SHA-256 {sha256.hexdigest()}  {snapshot}")
'@ | python - $arxideSnapshotSource $arxideSnapshotFile
if ($LASTEXITCODE -ne 0) { throw 'SQLite snapshot failed' }
```

1. Create the snapshot before installing the test trigger and record the SHA-256 and schema version. Run the Stage 2 drill in a temporary database containing pre-import records and verify that the snapshot restores records committed in the WAL.
2. Run the failure and assertions from the previous section against the same temporary target. Confirm that the current batch rolled back and the first batch committed. Retain the failed database for reconciliation and reimport into the independent restored database below.
3. Check the snapshot SHA-256, then copy it to `arxide.db` in a new data directory. In a separate terminal, point `DATA_DIR` and `DATABASE_PATH` at that directory and database. Run `arxide db migrate --check` to verify the schema. Verify that foreign keys, papers, users, tags, FTS, and the corpus generation match their pre-import values. Keep the original database for failure reconciliation.
4. Reimport into the restored database and verify AC-102. For an actual release rollback, follow Section 10 for user writes already allowed after cutover. When using a restored database, also restore the matching deployment master key version. Rebuild indexes or features once the corresponding derived functionality is available.

Use locks for import and release operations to prevent concurrent execution by multiple administrators. Record application-level progress for recoverable steps or use idempotency keys. If a step cannot be safely retried, restore from a verified snapshot first.

## 8. FTS Benchmarks and Release Candidate Acceptance

### Stage 3 Data Access Benchmarks

On Linux with 2 vCPU, 4 GiB RAM, and SSD storage, run `cargo bench --locked --bench fts` once each for the 30,000-paper and 100,000-paper corpora. Use the corpora and fixed cases from ADR-0010. Attach JSON reports, exact commands, environment details, and dataset checksums. Check p95, error counts, and the FTS5 query plan for each of the 10 first-page queries, along with import, index rebuild, and audit results. Continue running the small correctness fixtures through `cargo test --workspace --locked`. [Benchmark commands and report fields](adr/0010-benchmarks.md#phase-3-fts-benchmark-deliverable)

### Release Candidate Acceptance

The release lead creates a candidate from the target commit and runs the following in a clean environment.

1. Confirm statuses and evidence for all P0 and P1 checks and verify that enabled P2 features have passed.
2. From a clean checkout, build Windows x64 and Linux x64 candidate packages with `python tools/release/package.py --commit <full Git SHA> --out <output directory>`. Verify the version, configuration samples, package and migration checksums, and CycloneDX dependency graph. [Build and verify candidates](OPERATIONS.md#build-and-verify-a-release)
3. Run the full performance matrix from the acceptance criteria. Benchmark search, lists, details, recommendations, AI requests, and concurrency at the scale specified in each row.
4. Run desktop and phone page regression tests, identity and CSRF regression tests, dependency checks, and sensitive information scans.
5. Use synthetic legacy fixtures to dry-run migration, import, reconcile, rebuild the index and features, and rehearse rollback. When taking over a legacy instance, repeat verification on a sanitized snapshot of that instance.
6. Run LLM provider mock tests for rate limiting, missing and invalid keys, timeout, invalid Schema, and recovery.
7. Use a live provider and public paper abstracts to verify strict `json_schema` requests and local validation. Run the quality sampling procedure below. [AC-005](ACCEPTANCE_CRITERIA.md#ac-005-llm-ai-reading-and-classification)
8. In the release, migration, and rollback record template, record the run mode, database backup locations and checksums, how to recover the encryption master key, preview host allowlist, health checks, rollback steps, and on-call owner. [Release record template](RELEASE_RECORD.md#release-migration-and-rollback-template)

The acceptance report includes the commit, database schema version, run mode, benchmark hardware, test data generation, test time, and open issues. A release candidate must pass P0 and P1 before it can receive production traffic.

### LLM Quality Sampling

1. Fix the sample before generation and record its version and selection rules, paper count per primary category, paper IDs and versions, and hashes of the actual model inputs. You can use the existing `arxide-rc-eval-v1` regression sample, which contains three papers from each of the six primary categories. [Sample and input checksums](verification/ac005-live-prompt-v2.json)
2. Have an independent reviewer agent assign reference labels from the actual paper text supplied to the model and the topic definitions. Then show the model output for per-paper comparison. Follow AC-005 to record fidelity scores and source evidence, language and missing-evidence marker checks, and topic label disagreements. When summarizing classification metrics, state which topic IDs are included and how topics with zero support are scored. [Example per-paper records](verification/ac005-live-prompt-v2.md)
3. Record the tested commit, provider adapter ID, model, prompt, Schema, taxonomy, and sample versions in the release record. Include archive locations and checksums for original inputs, outputs, scores, and label records. When citing existing results, verify that the provider and model combination and the tested generation pipeline match the candidate planned for deployment.

## 9. Deployment and Mode Switching

Both modes use trusted proxy authentication for production login in the first release. The proxy clears client identity headers and writes its authentication result. Allow only trusted proxies to reach the application port. Before launch, verify that the application checks the proxy address against the actual TCP peer. Test anonymous browsing, trusted-proxy login, logout, and revocation of old sessions. The public preview supports anonymous browsing and session-authorized AI reading. [ADR-0009](adr/0009-identity.md)

### Deploy Backend Configuration Mode

1. Set `EnablePreviewMode=false` explicitly in the deployment configuration.
2. Configure the session secret. When enabling backend AI, inject the encryption master key from the deployment secret system and verify that existing ciphertext can be recovered.
3. Back up the database, complete required migrations, and start `arxide serve --enable-preview-mode false`. Check readiness, FTS queries, and the provider settings page.
4. Have an administrator save the provider settings on the settings page. Use one test paper to verify submission, worker invocation, and status reads. Check sanitized error-rate, queue, and database lock-wait metrics.

### Cut Over from the Legacy Version

1. Create a candidate instance with an isolated writable database from a snapshot and grant access only to reviewers. Set `LLM_ENABLED=false` and pause candidate ingestion and email schedules. Compare legacy paper details, user tags, links, and recommendation results. Use the Arxide FTS acceptance rules to verify search features and relevance.
2. Pause writes to the legacy service and stop background jobs such as ingestion and email. Save the final consistent snapshot. Export, import, reconcile, and build features on a clean candidate database. Retain independent backups and checksums of both the legacy and candidate databases.
3. Verify readiness, reconciliation, and core workflows before switching traffic. Start with read-only traffic to verify public pages, then allow tag and settings writes and resume ingestion, email, and AI according to the deployment configuration. Record when writes were opened.

### Deploy Public Preview Mode

1. Prepare a separate data directory for the public demo instance and import public papers and any needed demo tags. When reusing an instance, stop `serve` and back up the database before changing startup configuration.
2. Start with `arxide serve --enable-preview-mode true`. Configure the session secret and the needed `PREVIEW_ALLOWED_HOSTS`. Existing backend ciphertext remains in the original SQLite database. The preview instance uses credentials from requests.
3. Check HTTPS, request-body logging, caching, and rate limits. Proxy and client request timeouts should allow enough time for the server to finish an advance response.
4. Follow the preview test procedure to check missing, valid, and invalid keys and rate limiting. Verify release candidates using in-process mocks. After deployment, check connectivity with an allowlisted test provider, then open public access.

### Switch from Preview to Backend Configuration Mode

1. Stop `serve` and back up SQLite, then restart with `EnablePreviewMode=false`. Verify that unfinished jobs from the other mode were cancelled.
2. Restore saved backend settings with the original master key or have an administrator save new settings. Verify that SVM remains available if configuration is temporarily absent.
3. Verify that the preview advance endpoint returns 404, background jobs use SQLite settings, and users can read only data authorized for the current mode. Then reopen access.

If migration fails, follow the recovery steps below. For configuration errors, disable the affected AI endpoint first. Core browsing, search, and recommendations can continue.

## 10. Rollback, Monitoring, and Incident Handling

- Before rollback, pause traffic that writes and background write jobs, record when writes stopped, and create a consistent snapshot of the current database. An old build can take over the current database only after its read, write, and constraint compatibility with the current schema is verified on a copy. Otherwise restore a pre-release snapshot supported by that build.
- If rollback restores a snapshot, reconcile against the current database snapshot and transfer tags, email addresses, and settings added, updated, or deleted after cutover. Verify the transfer using the original paper and user mappings. Record differences that need manual handling. Verify core workflows and write consistency in the restored instance before reopening traffic.
- Retain current release artifacts, the migration manifest, backup checksums, and index and model artifact generations.
- Alert on arXiv ingestion errors, FTS audit discrepancies, SQLite busy timeouts, job backlog, worker heartbeats, provider error rates, invalid keys, job retries, and email failures.
- Use status codes, error categories, and sanitized modes as metric labels. Exclude user input, Base URLs, keys, email addresses, and complete arXiv text from metric dimensions.
- If a credential leak is suspected, first disable the affected LLM endpoints, rotate affected keys, and retain sanitized logs and database inspection reports. Then assess the scope of notification and cleanup.
- If paper or tag data is inconsistent, freeze writes and create a database copy and diagnostic report. Restore from the latest verified backup, then audit foreign keys, counts, FTS, and derived artifacts.
