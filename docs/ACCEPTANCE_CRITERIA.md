# Arxide Acceptance Criteria

[简体中文](zh-CN/ACCEPTANCE_CRITERIA.md)

This checklist defines the common gates for completing development, cutting over to a release, and running regression tests. P0 covers the rewrite goals and data correctness. P1 covers major upstream capabilities and maintainability. P2 covers optional operations features. The final release requires all P0 and P1 checks and the P2 checks for any enabled features to pass.

Stage acceptance reports record actual results. The release record tracks the current release decision. [Stage acceptance reports](verification/README.md) · [Release record](RELEASE_RECORD.md)

## P0 — Required

### AC-001 Rust Build and Service Startup

- [ ] A clean checkout builds, tests, and starts with the Rust toolchain specified in the project documentation.
- [ ] Startup checks the configuration, SQLite schema version, FTS5, foreign keys, write permissions, and required directories, with clear error messages.
- [ ] The service and independent features start normally when optional LLM, email, or thumbnail configuration is missing.
- [ ] Production configuration has no default session secret. Logs exclude secrets, cookies, and full user input.

### AC-002 Normalized SQLite Data

- [ ] Papers, authors, author order, paper categories, users, tags, tag-paper associations, and email addresses use named relational tables with explicit column types.
- [ ] User tags have foreign key and uniqueness constraints. Repeated additions produce a single association.
- [ ] Paper update times, ingestion metadata, and user activity times are queried through named columns without relying on SqliteDict-style serialized key-value tables.
- [ ] Ingestion, import, and deletion atomically commit papers, associations, FTS documents, and any required corpus generation increment. Use fault injection to verify that rollback preserves the original values of all four and that old feature artifacts fail to match the new generation after commit even if the process exits.
- [ ] Migrations initialize an empty database, upgrade sequentially from every released schema version, and roll back to a transaction boundary on failure.
- [ ] Rebuildable TF-IDF files include a format version, corpus generation, and checksum. Reject corrupt or mismatched files and support rebuilding them.

### AC-003 Inverted-Index Search

- [ ] The FTS5 index covers titles, authors, abstracts, and category text, and supports multiword queries, phrases, prefixes, case variants, and Unicode accents.
- [ ] Parse search terms and bind parameters. FTS operators, quotes, and special characters cannot inject SQL or produce a 500 error.
- [ ] `EXPLAIN QUERY PLAN` shows search running through the FTS5 virtual table index. The Rust handler avoids loading the full corpus and matching papers individually.
- [ ] BM25 ranking can be combined with time filters, user-tag exclusions, and page size.
- [ ] Paper additions, version updates, author changes, and deletions synchronize FTS documents. An index audit detects deliberately missing rows, and a rebuild repairs them.
- [ ] `index audit` emits JSON. It exits `0` for a clean index and `7` for deliberately missing, extra, or mismatched rows. Counts and samples for all three types match the actual discrepancies. If `integrity-check` finds `SQLITE_CORRUPT_VTAB`, report `failed` and exit `7`. Verify the index, relational tables, and corpus generation after the audit transaction rolls back. Simulated operational failures exit `1`.
- [ ] Full and `--paper` single-paper `index rebuild` both return success JSON with accurate `rebuilt_rows`. A single-paper rebuild changes only the target document. Verify that an invalid ID exits `2`, an absent canonical ID exits `3`, and write or validation failures exit `1` and roll back the whole transaction. After a full rebuild, the audit exits `0` and the corpus generation retains its original value. [Index CLI contract](DEVELOPMENT_PLAN.md#index-audit-and-rebuild)
- [ ] Searches with no matches, empty or oversized queries, and invalid page numbers all return stable responses and appropriate empty states.

### AC-004 TF-IDF and SVM Recommendations

- [ ] Rust feature pipeline tests cover titles, abstracts, authors, stop words, Unicode accents, unigrams and bigrams, `min_df`, `max_df`, `max_features`, sublinear TF, smoothed IDF, and L2 normalization.
- [ ] Train a linear SVM from one or more user tags or use a single paper as a positive sample to find similar papers.
- [ ] Support class balancing, `C` adjustment, stable descending score order, and explanations of positive and negative SVM term weights.
- [ ] Return explicit statuses for empty positive sets, deleted tags, a single positive sample, a corpus without features, corrupt artifacts, and nonconverging training, with the service still running.
- [ ] Term mappings match for the fixed reference corpus. IDF and nonzero components have absolute error ≤ `1e-5` against Python reference values. Nonzero vectors have L2 norms within `1e-5` of 1. Compare at least 10 discriminating tag or paper queries. Each query has Spearman score correlation ≥ `0.90`, and the average Top 20 Jaccard similarity is ≥ `0.75`.
- [ ] Tag changes invalidate the corresponding recommendation cache. When a new generation is written during a build, the old build cannot become the active artifact. The scheduled task detects and builds the new generation after restart.

### AC-005 LLM AI Reading and Classification

- [ ] Users can explicitly start AI reading for each paper. Backend mode produces only one successful result for the same paper version, input source and hash, configuration version, model, prompt, Schema, and taxonomy versions. In preview mode, each explicit start generates independently, and network retries of the same operation are idempotent.
- [ ] If the full text fits the model budget, use the complete usable body text for the job's paper version and label the result **Full text**. If PDF retrieval fails, the byte or page limit is exceeded, extraction times out or panics, or body text is unavailable, use the title and abstract from the job snapshot and label the result **Original abstract**. Both paths display the paper version.
- [ ] Verify **Full text excerpt** with long papers both with and without standard section headings. The input includes the original abstract, opening body text, and paragraphs selected from around the methods and results or supplemented by position. Deduplicate the body text in source order and fit the complete request within the input budget. Identical text and budget yield identical input. If the budget fits only the title and abstract, label the source **Original abstract**. If even those do not fit, report an input budget error with zero model calls. [ADR-0005](adr/0005-pdf-extraction.md)
- [ ] A successful result contains a short summary, research question, method, key findings, limitations, keywords, and controlled topic labels. Mark fields where evidence is missing. Use reserved `unclassified` if no topic matches.
- [ ] Schema v1 and taxonomy v1 use the existing fixtures. The taxonomy has 24 topics and reserved ID `unclassified`. The prompt, Schema enum, and server-side validation use the same IDs. Unknown categories, empty required fields, or structural errors enter a failure state. Before enabling the reference model, use public paper abstracts to verify strict `json_schema` requests and local validation of responses. [ADR-0006](adr/0006-llm-provider-schema.md)
- [ ] The database retains the input hash, text source, server-defined non-sensitive provider adapter ID, model, prompt version, schema version, taxonomy version, and generation time. A hash of the Base URL, host, or key is forbidden as a provider ID. Store manual user edits separately from the original model output.
- [ ] Retry 429 responses and transient failures confirmed to occur before sending with bounded backoff. Invalid JSON enters a failure state. Provider 5xx and post-dispatch timeouts enter terminal `result_unknown` with `provider_error` and `provider_timeout`, respectively. Preview returns HTTP 502 and 504, respectively, from the same advance request. Backend mode reports the corresponding codes through status GET. Verify that call counts stop increasing in both modes.
- [ ] Handle expired leases at startup and during periodic maintenance. Undispatched jobs with attempts left enter `retry_wait`, and dispatched jobs with no definite outcome enter `result_unknown`. Recovery scans and status GET requests make zero provider calls. Pause text preparation until its lease expires and is reclaimed, then resume the old attempt. Verify that it makes no additional provider calls and cannot overwrite state or results. The worker claims ready backend jobs, and an advance POST with credentials claims ready preview jobs.
- [ ] Ingestion, browsing, tags, search, and SVM recommendations keep working with no LLM configuration, `LLM_ENABLED=false`, or a complete provider outage.
- [ ] By default send only public paper text to the provider. Exclude user emails, user tags, and session fields from request payloads. Daily calls and concurrency stay within instance limits.
- [ ] Provider mock integration tests cover success, timeout, 429, 500, invalid output, oversized input, duplicate jobs, and cancellation.
- [ ] Have an independent agent review live model outputs on a fixed small sample of public papers covering the primary ingestion categories. For each paper, the reviewer scores the output against the actual model input using the rubric below and records the evidence. At least 90% of the sample must score 4 or 5 for factual fidelity.
- [ ] Check the output language and missing-evidence markers on the same sample. The reviewer first assigns reference labels from the paper input and taxonomy, then compares them with the model labels and records disagreements for each paper. Report reference topic coverage, label-set exact match, and macro-F1 with its scoring scope. Classification statistics support diagnosis and regression comparisons. Evaluate language, missing-evidence markers, and label issues according to defect severity. [Sampling procedure and evidence](WORKFLOW.md#llm-quality-sampling)

#### Factual Fidelity Rubric

| Score | Assessment |
| --- | --- |
| 5 | All key facts and caveats are grounded in the source and stated accurately |
| 4 | Minor omissions or wording issues occur, with key facts and conclusions accurate |
| 3 | One error or unsupported inference changes the reader's understanding |
| 2 | Multiple key claims lack support or the conclusion goes in the wrong direction |
| 1 | The main content consists of incorrect or fabricated claims |

### AC-008 `EnablePreviewMode` Credentials and Polling

#### Startup Configuration

- [ ] `EnablePreviewMode` defaults to `false`. Set it explicitly with `--enable-preview-mode true|false` or `ENABLE_PREVIEW_MODE=true|false`. Configuration precedence is CLI, environment, configuration file, then defaults.
- [ ] The process sets the mode at startup. User requests and frontend parameters cannot switch it at runtime.
- [ ] The Web server and in-process worker share one startup configuration. A second `serve` process opening the same database cannot acquire the instance lock. Instances with different configurations can run on separate data files.
- [ ] The landing page and health diagnostics show the current mode, with credential values excluded from responses.

#### Default Backend Mode

- [ ] With `EnablePreviewMode=false`, the administrator settings form accepts the Base URL, API key, and model. The server encrypts the Base URL and key separately using AES-256-GCM from RustCrypto `aes-gcm` 0.11 before saving them to SQLite. Verify that every save uses a fresh nonce per field and decryption checks the instance ID, field name, and key version. Cover round-trip decryption, swapped fields, instance mismatch, ciphertext tampering, incorrect keys, and missing key versions. [ADR-0008](adr/0008-aead-credential-storage.md)
- [ ] Only instance administrators can read configuration status or update backend provider settings. Writes use POST, CSRF protection, and audit events free of sensitive values.
- [ ] The administrator page displays the model, configuration status, last update time, and configuration version. With no encryption master key, reject writes and retain the existing configuration.
- [ ] Ordinary job submissions ignore the client-supplied Base URL, key, and model. In backend mode, the preview advance API returns 404. Read-only status GET requests make zero provider calls.
- [ ] Check the outbound URL and authentication header using an in-process mock provider and verify that the worker uses the active SQLite configuration. Test records contain only boolean assertions.
- [ ] Worker jobs reference settings by configuration version. Settings audits store only the configuration version, key version, actor, and change time. Scan jobs, logs, and audits for absence of Base URLs, API keys, and ciphertext copies.
- [ ] After provider settings change, newly claimed jobs use the new configuration version. Dispatched calls keep their original version. Old jobs awaiting retries transition to `config_changed`.
- [ ] A missing backend key returns HTTP 200 with `llm_skipped_no_key` and leaves job and call counts at their prior values. An undecryptable configuration returns `llm_config_error`, and TF-IDF + SVM remains available.
- [ ] If the provider returns 401 or 403 for the backend key, the worker marks the job as an authentication failure immediately and stops further processing. Status GET returns structured `invalid_api_key`, and the administrator page shows authentication failure for that configuration version. There is no automatic retry or silent fallback.

#### Preview Mode

- [ ] With `EnablePreviewMode=true`, the frontend shows Base URL, API key, and model inputs. The values are retained only in memory and must be re-entered after refresh.
- [ ] The browser starts advancing only with a nonempty key. The initial `POST /api/ai/preview/advance` carries `paper_id`, `Idempotency-Key`, `base_url`, `api_key`, and `model`. Advance and status responses include `next_attempt` for jobs eligible to continue. The next advance carries `job_id`, the corresponding `expected_attempt`, and the current provider fields. Status GET is read-only and requires no credentials.
- [ ] Test a missing, `null`, empty, and whitespace-only key separately. The page requests a key and stops advancing. Direct advance requests return HTTP 200 with `llm_skipped_no_key`, create no jobs or AI results, and perform no PDF downloads or provider calls. Existing jobs retain their status. Browsing, tags, FTS search, and TF-IDF + SVM recommendations remain available.
- [ ] An advance request makes at most one provider call. Duplicate initial requests, stale attempt numbers, and concurrent advances do not duplicate calls. The client follows `Retry-After` while waiting to retry.
- [ ] Use an in-process mock provider to verify that the server uses the current request's Base URL and key. Start preview mode with an encrypted backend configuration already present and run through the flow. Verify that the worker's LLM call count is zero and the preview endpoint performed no reads, decryptions, or writes of the backend configuration.
- [ ] An invalid authentication header value returns HTTP 400 with `invalid_api_key`. A provider 401 or 403 returns HTTP 502 with `invalid_api_key` directly from the advance request and marks the job `failed_invalid_credentials`. The response uses safe wording and the upstream status code, with `retryable=false`, and the frontend stops polling. Requests that wait for or continue the old job make no further calls. After correcting the key, the user can explicitly start a new job.
- [ ] The Base URL accepts only exact allowlisted hosts, the default HTTPS port, and an API path. It rejects userinfo, query, fragment, and IP literals with HTTP 400. All DNS results must be public addresses. Connect to a validated address and verify TLS against the original host. An upstream redirect produces a controlled error and is left unfollowed.
- [ ] Test credential echoes of synthetic Base URLs, hosts, and keys on success and failure. Scan the SQLite database, WAL, job data, logs, tracing, error responses, metric labels, and HTML, and verify they contain no credential values. Cover at least 401, 403, 429, timeout, invalid JSON, and an attempted credential echo in responses on error paths.
- [ ] Exclude the Base URL from Arxide URLs, response pages, cookies, LocalStorage, SessionStorage, analytics events, frontend error reports, and page source. It goes to Arxide as part of the advance request body. The API key goes to Arxide only in the advance request body and to the provider in the outbound authentication header. The proxy, application, and APM omit advance request bodies, outbound URLs, and sensitive request headers from logs.
- [ ] SQLite may store recoverable progress and intermediate results for preview jobs. Exclude Base URLs, hosts, API keys, raw credential request bodies, and error text containing credentials.
- [ ] Only the creator can read `preview` jobs and results, and only in preview mode. Verify isolation with different signed-in users, two anonymous sessions, and cross-mode queries. Independent jobs for the same paper generate separately. Duplicate network requests reuse the same operation. Expired jobs and results can be cleaned up together.
- [ ] Users can query their jobs after closing or refreshing the page. After entering credentials, they can resume eligible jobs with `next_attempt` from the status response. Once startup or periodic maintenance is complete, read the reclaimed state with a read-only GET. Users can explicitly start a new job for a `result_unknown` task after seeing the warning about duplicate charges.
- [ ] Reject oversized URLs, keys, request bodies, and over-quota advance requests before model calls. PDFs that exceed the limits use the original abstract path. Usable text that exceeds the model budget uses the excerpt path. The UI displays the corresponding source.

#### Mode Switching

- [ ] Run a `false → true → false` restart test on the same database. Backend configuration ciphertext retains its original value. Preview requests use client credentials, and switching back uses the saved server configuration. Cancel unfinished jobs from another mode. Existing results retain access controls for their original mode and owner.
- [ ] Start either mode with a new database and no provider configuration. Ordinary search and SVM work. With an empty preview allowlist, the page shows the model endpoint as disabled.

### AC-006 Mobile Support and Accessibility

- [ ] The main list, search and filters, paper details, tag management, login/profile, statistics, and About pages fit 360×800, 390×844, 768×1024, and 1280×800 viewports.
- [ ] Main content causes no horizontal scrollbar at those viewports. Paper titles, authors, abstracts, buttons, and filter fields do not overlap.
- [ ] Search works at 360px, filters expand and collapse, and tag actions and pagination work by touch. Interactive targets measure at least 44×44 CSS px or provide equivalent spacing.
- [ ] All interactions work by keyboard, focus is visible, form fields have accessible names, and status feedback uses semantic HTML.
- [ ] Chromium and WebKit browser tests cover search, filters, pagination, tags, details, and AI reading status. Also review narrow-screen screenshots and check desktop at 200% zoom manually.

### AC-007 User Data Security

- [ ] Cookies use `HttpOnly`, `SameSite=Lax`, and `Secure` in production. Load the session signing key from deployment secrets and support rotation. After logout, session validation fails for private resources accessed with the original cookie.
- [ ] Adding, removing, or deleting tags and changing email addresses use POST and validate the current user, CSRF token, input lengths, and protected tag names.
- [ ] Users can read or change only their own tags, email, and settings. Signed-in and anonymous users can search public paper data.
- [ ] SQL uses bound parameters. Templates escape user-editable text by default. External URLs are restricted to valid arXiv addresses or configured site links.
- [ ] The first production identity adapter uses trusted proxy authentication. The application validates the trusted proxy CIDR against the actual TCP peer. The proxy clears client identity headers and sets the authentication result. Verify login through a trusted proxy, that forged identity headers leave a client anonymous, that the same external identity uses a stable `(issuer, subject)`, and that legacy users can only be claimed through trusted administrator-supplied mappings. [ADR-0009](adr/0009-identity.md)
- [ ] Anonymous visitors can view public papers. Backend AI reading jobs that use instance-funded credentials require login and available quota. Preview mode can authorize and rate-limit by anonymous session.
- [ ] Secret scans and dependency vulnerability checks find no unaddressed serious issues. Data directory and key file permissions meet deployment requirements.
- [ ] The preview interface explicitly explains that the key is retained only while the page is running, and that it is sent to the Arxide server, which temporarily forwards it to the selected provider.

## P1 — Upstream Features and Data Lifecycle

### AC-101 arXiv Data Updates

- [ ] The fetcher uses the configured queries and batches to pull from arXiv, parses IDs and versions, and updates paper content and timestamps when it encounters a newer version.
- [ ] Use a fixed clock to verify the first 7 days of incremental ingestion, catch-up from the completed watermark, the current run's whole-minute UTC upper bound, and the one-minute overlap between adjacent windows. Set ordering, duplicates, and surrounding whitespace in category inputs share one `source`. Different sets have separate watermarks. Verify `running`, `idle`, `failed`, `cancelled`, and recovery from `running` after forced termination. Reread pending windows from `start=0` and deduplicate committed papers. Cover four-digit and five-digit arXiv sequence numbers and IDs with slashes. Existing tags remain associated after paper version updates.
- [ ] Backfill requires valid whole-minute UTC `--from` and `--to` as a pair. Write only records with `lastUpdatedDate` in `[from, to)`, rerun idempotently, and preserve incremental state. Simulate exactly 10,000 entries, a first page reporting over 10,000 total entries, splitting a window with an odd number of minutes, overlap across the split, and a minimum window still above capacity. Verify 1,000 requested entries per page, maximum `start` of 9000, earlier subwindows first, complete remaining coverage, and zero probe page writes and counts.
- [ ] Simulate completing the earlier subwindow and failing the later subwindow's first request. Verify that the midpoint watermark was persisted before requesting the later subwindow, its pending bounds were retained, and recovery starts with its first page. Check the watermark after forced termination between window operations, with nested splits, and when the earlier subwindow is empty.
- [ ] Simulate missing, duplicate, and invalid OpenSearch values, incorrect offsets and page sizes, a total that changes mid-window, premature empty or short pages, and out-of-range entry counts. Cover a verified empty first page and short final page. Use out-of-range entries and existing papers to verify pagination advances by raw entries. Duplicate arXiv IDs within or across pages of the same window cause failure. Overlap between adjacent windows succeeds.
- [ ] Use valid XML to simulate missing or duplicate required elements, blank titles or abstracts, invalid IDs or versions, invalid dates or timestamp order, and invalid author names or categories. Verify exit `1` with `invalid_atom_entry`. Verify normalization with valid legacy IDs, an omitted version, timestamps with offsets, and an omitted primary category. Simulate malformed XML and check `invalid_atom_xml`. A failed page writes zero papers or FTS documents. Incremental ingestion retains the completed watermark and pending bounds. [Atom entry validation](DEVELOPMENT_PLAN.md#atom-entry-validation)
- [ ] Use a mock transport and clock to verify throttling, 429 responses, and backoff. Cover the 3000 millisecond minimum interval when configuration is lower and the difference between a `Retry-After` of exactly 300 seconds and one over 300 seconds. When a 429 without `Retry-After` exhausts retries, report `arxiv_request_failed` and `retry_after_seconds=30`. Cancel during a network read, retry wait, and SQLite batch. Verify CLI exit `130` and preservation of committed data and the unfinished window. After cancellation between final-page commit and watermark commit, resume from the window's first page. If the watermark committed, resume from the new watermark.
- [ ] Verify that the actual fetch client sends only the original request on 3xx and reports `arxiv_request_failed`. Simulate a response-body read timeout and verify that retries and backoff treat it as a transport error. [Ingestion constraints](adr/0003-arxiv-ingest-constraints.md)
- [ ] For completion, no-op runs, backfill, failure, and cancellation, verify all fields and `null` values of the single stdout JSON object, committed counts, and stderr logs. Verify that window capacity errors, malformed XML, invalid entries, pagination inconsistencies, and rate-limit waits over the limit each exit `1` and report `failed`, the corresponding error code, window, and page offset. The backfill report has `null` incremental watermark and pending fields. Argument, configuration, lock, and migration preflight failures use their respective exit codes. [Fetch CLI report and exit codes](DEVELOPMENT_PLAN.md#fetch-cli-report-and-exit-codes)
- [ ] When the saved pending upper bound is later than the current run's upper bound, verify `clock_before_pending_window`, exit `1`, zero network requests, zero counts, `requested_range=null`, and matching `error.window` and `pending_window`. Verify the other fields and SQLite state in databases with and without an existing watermark. When the two upper bounds are equal, verify recovery from the pending window's first page.

### AC-102 Legacy Data Migration

- [ ] In Stage 2, generate `papers.db` and `dict.db` offline from fixed synthetic data and use the read-only exporter to produce JSONL. Verify the two source databases, covering valid records, legacy IDs, author order, orphaned associations, corrupt records, and time-zone differences. Commit the synthetic export package, checksum manifest, test mappings, and expected results under `tests/fixtures/legacy/`. Run importer integration tests with `cargo test --workspace --locked` in a Python-free environment.
- [ ] The reconciliation report includes old and new paper counts, differences in paper IDs, versions, timestamps, authors, and categories, mapped and unmapped user counts, and counts for tags, bookmarks, email addresses, and corrupt records. Each skipped legacy user has a `skipped_unmapped` entry with skipped counts in the private report.
- [ ] `db import --identity-map` supports UTF-8 JSONL. Invalid mappings, unknown legacy users, duplicate sources or targets, and attempts to rebind a claimed account return a nonzero status and leave target data intact. Verify mapping to a new account, merging into the correct existing `(issuer, subject)`, omitting the mapping file, partial mapping, and adding mappings later. Unmapped accounts and personal data remain in the source snapshot and export package. The target contains no corresponding users, tags, email addresses, or claims. Verify data ownership by `user_id` after a follow-up import. In Stage 4, verify users can read only their own data after login.
- [ ] Target data, FTS, corpus generation, and version match before and after dry-run. Tampered hashes, counts, JSONL, or identity mappings fail preflight, exit code 2, with zero committed batches. Include source issues, normally skipped accounts, and orphaned bookmarks in reconciliation. Exit code 0 on completion. Legacy `features.p` is outside the migration scope.
- [ ] Use 502 valid new papers in a CLI test to reproduce two write batches. A trigger fails on record 502 and the CLI exits with code 1. Verify that papers, associations, and FTS for the first 500 records committed and the corpus generation increased once. Records 501 and 502 and the subsequent user phase produce no writes. Remove the trigger and rerun to fill the missing batch. Rerun again to verify no changes to papers, FTS, or generation and no repeated migration of personal data for claimed users.
- [ ] Before importing in Stage 2, create a consistent snapshot of the initialized target database that includes committed WAL writes and verify its SHA-256. Use the second-batch failure drill to restore to a new directory. Verify schema, foreign keys, pre-import application data, FTS documents, and corpus generation, then reimport and reconcile. When taking over an existing instance, also verify quiesced snapshots of both source databases. [Failure reproduction and snapshot steps](WORKFLOW.md#7-sqlite-migrations-and-data-import)
- [ ] In Stage 8, rebuild features from the imported database and complete an FTS audit. When taking over an existing instance, the rollback drill also verifies transfer of user writes made after cutover.

### AC-103 Existing Sorting, Filters, and User Tags

- [ ] All five ranking options are available, covering time, random, search, tag SVM, and paper ID SVM.
- [ ] Time windows, `skip_have`, pagination, `svm_c`, multiple tags, and the `all` tag follow the legacy URL semantics.
- [ ] Users can add papers to existing or new tags, remove individual papers from tags, and delete empty and populated tags.
- [ ] After logout, the old session cannot modify personal tags. Signed-out users can browse public papers and see clear login status feedback.

### AC-104 Pages and Paper Information

- [ ] The paper list shows titles, authors, dates, abstracts, original categories, user tags, and arXiv links.
- [ ] Paper details show complete metadata, keyword weights, IDF or an equivalent TF-IDF explanation, and AI reading status.
- [ ] Statistics report the total paper count, the earliest and latest paper dates, and counts for configured time windows.
- [ ] The profile supports logout and email settings. The About page explains search, recommendations, AI input sources, and configuration.

## P2 — Optional Operations Features

### AC-201 Email Recommendations

- [ ] `arxide mail digest --dry-run` works without SMTP configuration and produces a preview using existing read-only feature artifacts, the production SVM, and Askama templates. The command makes no database changes or network connections and excludes email addresses from stdout and error logs.
- [ ] The command accepts paired whole-second RFC3339 UTC `--from/--to` and selects `[from,to)`. Without a window, it uses the last three complete UTC days and creates idempotent daily jobs with fixed UTC bounds.
- [ ] Process only users with a valid email address and at least one distinct tagged paper. Train each nonempty tag separately using class-balanced SVM with `C=0.01`. Filter by time window and exclude any paper tagged by the current user before ranking. Merge scores across tags by taking each paper's maximum score, then select the Top 20 with stable production ordering. Missing or corrupt features and SVM readiness failures have fixed diagnostics.
- [ ] SMTP uses lettre with Tokio rustls, required STARTTLS, and authentication. Connections and transmission have bounded timeouts and limited concurrency. Core services start normally with incomplete configuration or `MAIL_ENABLED=false`, and the CLI shows a fixed status. Tests use a `cfg(test)` fake sender without delivering real email.
- [ ] Delivery jobs are unique by `(user_id, window_start, window_end)` and claimed by the Web worker. Only a final SMTP `250` marks the job `sent`. Only definite failures during message construction, connection, TLS, or authentication can be requeued with `--retry <job_id>`. Transmission errors, unexpected responses, transmission timeouts, and expired sending leases enter `unknown`. Old attempts cannot overwrite status. Unknown, successful, and active jobs reject targeted retries.
- [ ] Logs and CLI summaries exclude email addresses, message bodies, raw SMTP errors, and secrets. Email uses canonical HTTPS arXiv links, and previews and delivery are independent of the site host.

### AC-202 Thumbnails and Derived Cache

- [ ] With `THUMBS_ENABLED=false` or without an absolute executable path in `THUMBS_PDFTOPPM`, the core service runs normally and clearly reports that thumbnails are disabled. When enabled, a signed-in user explicitly starts the CSRF-protected Web action on the detail page. Jobs apply to the current public paper version, and both LLM modes share the queue and cache.
- [ ] The download limit is 25 MiB. Use the same bounded PDF parsing as AI body-text extraction. Only successfully parsed PDFs with 1 to 40 pages reach the renderer. Start the renderer directly as a subprocess with fixed arguments to render the first page, clear its inherited environment, and limit it to 10 seconds and concurrency of 1. Output a PNG with a longest side of at most 320 px and a size of at most 1 MiB. Jobs support leases, fixed error codes, failure retries, and cleanup and rebuild CLI commands.
- [ ] The cache key consists of the SHA-256 of the canonical versionless arXiv ID and a positive version. Reject symlinks and reparse points for the thumbnail cache directory, paper subdirectories, and files within `DATA_DIR`. Verify the complete PNG and its bounds before atomic replacement. Stale attempts and jobs for changed paper versions cannot publish images.
- [ ] Missing or invalid images return only a fixed not-found response, with local paths, cache contents, and database primary keys excluded. Allow explicit requeueing from the detail page. The list fetches only existing images for current versions in a batch. Titles, abstracts, links, search, and filters remain available without cached thumbnails.
- [ ] A fake renderer covers success, invalid PNG, failure, timeout, and lease expiry. Verify valid images, repair of corrupt cache entries, and rejection of writes from old attempts.

## Performance, Capacity, and Stability Gates

Performance reports record the commit, CPU, memory, storage, SQLite build, dataset version, sample size, and cold and warm cache conditions. Warm up data access and HTTP queries first. Measure each fixed input at least 20 times, recording p50, p95, error counts, and query plans.

| Metric | Data scale | Target |
| --- | --- | --- |
| First-page keyword queries | 30,000 and 100,000 papers, with 10 fixed queries each | Warm-cache p95 ≤ 300 ms for each query, up to 25 results, 0 errors |
| Time sorting and pagination | 100,000 papers | Warm-cache p95 ≤ 150 ms, using a time index |
| Paper detail load | 100,000 papers | Warm-cache p95 ≤ 100 ms, with no full database load |
| Full TF-IDF build for 30,000 papers | Fixed benchmark machine | ≤ 60 seconds, RSS ≤ 1.5 GiB |
| Single-tag SVM recommendation training | Fixed sparse corpus of 30,000 papers | ≤ 10 seconds, RSS ≤ 1.5 GiB |
| Backend job submission and read-only status requests in both modes | Any paper | Warm-cache p95 ≤ 500 ms, with the worker handling model calls asynchronously after submission |
| Preview advance requests | One model call | Default provider timeout ≤ 45 seconds and total request timeout ≤ 60 seconds. Return results and errors in the same advance response |
| Concurrent reliability | 20 concurrent reads and 2 background write jobs | Check successful write counts, tag associations, and SQLite integrity. 0 unexpected HTTP 5xx responses |

The reference machine runs Linux with 2 vCPU, 4 GiB RAM, and SSD storage. In Stage 3, `cargo bench --locked --bench fts` calls the production data access layer and passes the first-page search gate and FTS5 `MATCH` query plan checks at both scales. The benchmark report includes the corpus SHA-256, results for each fixed query, import and rebuild times, index and database sizes, and audit results. Development machine numbers serve as a comparison. Retest over HTTP in Stage 8 and for release candidates. [Benchmark execution and artifacts](adr/0010-benchmarks.md#phase-3-fts-benchmark-deliverable)

## Test Matrix and Release Gates

| Test level | Coverage | Gate |
| --- | --- | --- |
| Formatting and static checks | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` | Pass on every PR |
| Unit tests | Query parsing, dates, tokenizer, TF-IDF, Schema, retry strategy, and permission checks | Pass on every PR |
| SQLite integration tests | Migrations, transactions, foreign keys, FTS sync, index audit, concurrent tag operations, and recovery | Pass on every PR |
| HTTP integration tests | Page status codes, input errors, CSRF, session isolation, and combinations of pagination and filters | Pass on every PR |
| AI provider mock | Success, failure, rate limits, timeouts, caching, and job recovery | Pass on every PR |
| Browser tests | Core pages, interactions, horizontal overflow checks, and mobile layouts | Pass for UI changes and release candidates |
| Compatibility tests | Legacy Python reference vectors and SVM rankings | Pass for recommendation changes and release candidates |
| Performance tests | 30k/100k paper scales and concurrent scenarios | Stage 3 passes FTS. Stage 5 passes TF-IDF builds and SVM training. Stage 8 and release candidates pass the full matrix |
| Security checks | Secret scanning, dependency audits, and identity and CSRF regression | Run on every PR. Serious issues block release |
| Independent-agent quality sampling | Factual fidelity, output language, missing-evidence markers, and topic labels on a fixed sample of public papers | Verify for the first release and again when the reference model, prompt, Schema, or taxonomy changes |

## Defect Severity

| Severity | Handling |
| --- | --- |
| Blocker | Data loss, cross-user data access, migration damage, failed production startup, or failed key acceptance checks block merge and release |
| Critical | Core functionality is unavailable or a required acceptance check fails. Fix and verify before release |
| Major | A secondary page or error recovery is affected. Address in the current milestone with an assigned owner and a retest record |
| Minor | Copy issues, minor styling problems, or unlikely edge cases go into a later iteration with an issue for tracking |
