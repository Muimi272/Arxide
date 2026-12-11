# Arxide Development Plan

[简体中文](zh-CN/DEVELOPMENT_PLAN.md)

This plan defines the feature scope, implementation conventions, and exit criteria for each stage. The project home page explains how to use delivered features. Stage acceptance reports record their verification results. [Project home](../README.md) · [Stage acceptance reports](verification/README.md) · [Documentation index](README.md)

## Project Goals

Arxide is a Rust rewrite of arXiv Sanity Lite. It retains paper ingestion, paper search, user tags, and TF-IDF + linear SVM recommendations. The first release adds mobile support, relational SQLite tables and inverted-index search, and on-demand AI reading and topic classification. User tags, arXiv categories, and AI classifications are managed separately.

The functional baseline for this plan is upstream commit `d7a303b410b0246fbd19087e37f1885f7ca8a9dc` of `karpathy/arxiv-sanity-lite`. The upstream README refers to an instance with about 30,000 papers. The roadmap uses 30,000 papers for routine regression testing and a 100,000-paper dataset to verify scalability.

## Default Technical Decisions

Stage 0 validates the following defaults with prototypes and records the decisions and results in architecture decision records (ADRs).

| Area | Default decision |
| --- | --- |
| Runtime | Stable Rust and a Cargo workspace, with no Python dependency in production |
| Web | Axum, Tokio, and Askama server-side rendering, with a small amount of vanilla JavaScript for interactive features |
| SQLite | rusqlite and bundled SQLite with FTS5, versioned SQL migrations, WAL, and foreign keys |
| Search | SQLite FTS5 inverted index with BM25 ranking and optional combinations of time and user-tag filters |
| Recommendations | Implement and validate TF-IDF, sparse vectors, and linear SVM in Rust, preserving the `C` parameter and class weighting behavior |
| LLM | An OpenAI-compatible API adapter, with the `EnablePreviewMode` startup setting controlling credentials and task execution |
| PDF | On-demand extraction of arXiv PDFs at the user's request, with the abstract as fallback on failure or when text is unavailable |
| Identity | Preserve legacy user tag mappings and use signed sessions with `IdentityAdapter`. The first release uses trusted proxy authentication. A built-in OIDC adapter can be implemented when a deployment needs it |
| Operations | One `arxide` binary provides Web and operational subcommands, and the Web process runs the background worker |

`EnablePreviewMode` defaults to `false`. `arxide serve` takes `--enable-preview-mode true|false`, and the environment variable is `ENABLE_PREVIEW_MODE`. Resolve settings in order of command line, environment, configuration file, and defaults. After startup, the Web server and in-process worker share the same immutable configuration. Restart the process to change modes. Public demo deployments use `true`, and `PREVIEW_ALLOWED_HOSTS` specifies the provider hosts they can call. Browsing, search, and SVM recommendations can start with an empty allowlist.

Technical validation focuses on FTS5 build availability, sparse linear SVM quality and speed, PDF text extraction quality, JSON Schema support in the target LLM, and browser-driven polling for preview tasks. If validation calls for a different crate or invocation method, retain the module interfaces and acceptance targets and record the reason in an ADR.

## Feature Scope

### Upstream Features

- Fetch and update papers on a schedule through the arXiv API. Preserve versions, update times, authors, abstracts, categories, and arXiv links.
- Display paper lists, details, authors, and abstracts with time and random sorting, page navigation, and time filters.
- Support keyword search, recommendations trained on tags, and similarity search based on a single paper.
- Support adding and removing personal tags on papers, deleting tags, recommending across all tags, and excluding tagged papers.
- Retain inspection of TF-IDF term weights and explanations of positive and negative SVM weights.
- Retain the profile, email settings, statistics, and About pages, along with the optional email recommendations workflow.
- Carry over the directory conventions for thumbnails and cached resources. Thumbnail generation runs as an optional background task so core reads, writes, and recommendations can proceed independently.

### New Features

- Support mobile as a first-class interface. Collapse filters on narrow screens and make paper cards, tag actions, and pagination usable by touch and keyboard.
- Store papers, authors, categories, users, user tags, and metadata in SQLite relational tables with constraints.
- Use FTS5 to build an inverted index of paper titles, authors, abstracts, and categories. Support multiword queries, phrases, prefixes, and BM25 relevance ranking.
- Generate AI reading results with a short summary, research question, method, key findings, limitations, and keywords.
- Produce multi-label classifications using a versioned topic taxonomy. Record the model, taxonomy and prompt versions, text source, and generation time.
- Run arXiv ingestion and feature builds as scheduled tasks. In backend mode, a SQLite queue schedules AI reading and optional email. In preview mode, the browser sends advance requests in sequence and the interface shows progress while waiting for the model response.

## Target Architecture

```text
src/
  main.rs                  Server startup and configuration loading
  lib.rs                   Application entry point for integration tests
  cli.rs                   CLI subcommands
  config.rs                Environment variables, defaults, and secret loading
  web/                     Routes, request validation, sessions, and Askama pages
  domain/                  paper, user, tag, recommendation, and summary types
  db/                      SQLite connections, query repositories, and transactions
  ingest/                  arXiv API, version updates, and rate control
  search/                  FTS5 query construction, filtering, and result ranking
  recommend/               Tokenizer, TF-IDF, sparse matrices, linear SVM, and caching
  ai/                      Providers, prompts, structure validation, and result storage
  worker/                  Claiming, retrying, backing off, and updating recoverable jobs
  mail/                    Optional email provider and templates
templates/                 Askama page templates
static/                    CSS, JavaScript, and icons
migrations/                Ordered, forward-only schema migrations
tests/
  fixtures/                Small sanitized paper collections, tags, and model reference results
  *.rs                     Cargo-discovered integration tests for SQLite, search, migrations, and HTTP
```

HTTP handlers validate requests before calling domain services. Bind parameters in SQLite queries and run database calls and model training in bounded thread pools. Enable foreign keys and set `busy_timeout` on every connection. Enable WAL on the database. Claim jobs and commit status changes in short transactions. Make network requests and extract PDFs outside transactions.

### CLI Contract

| Command | Responsibility |
| --- | --- |
| `arxide serve` | Start the Web server and in-process worker. Serve `/health/live` and `/health/ready` |
| `arxide db migrate` | Apply schema migrations in order. `--check` reads the version and migration checksums without writing. It returns a nonzero status for pending or incompatible migrations |
| `arxide db import --input <directory>` | Import JSONL into the target database. `--identity-map <file>` assigns legacy accounts. Omitting it imports only papers and public metadata. `--dry-run` validates the same input and emits a reconciliation report without modifying the target database |
| `arxide fetch` | Run one incremental fetch, or backfill historical data by passing both `--from <UTC>` and `--to <UTC>`. Follow the fetch CLI contract for JSON output and exit codes |
| `arxide index audit` | Check consistency between FTS documents and relational tables and emit JSON. Exit `0` on success and `7` on discrepancies |
| `arxide index rebuild [--paper <arXiv ID>]` | Atomically rebuild FTS documents for the entire database or a specified paper from the source tables and emit JSON. Exit `0` on success and `3` if the canonical paper ID is absent |
| `arxide features build` | Build and publish TF-IDF artifacts for the current corpus generation |
| `arxide mail digest [--dry-run] [--from <UTC> --to <UTC>]` | Preview email with dry-run or enqueue delivery for users when SMTP is configured. The default covers the last three complete UTC days |
| `arxide mail digest --retry <job_id>` | Requeue only definite failures before transmission. Excludes successful and unknown deliveries |
| `arxide thumbs build --paper <ARXIV_ID>` | Enqueue an on-demand first-page thumbnail for the current paper version |
| `arxide thumbs clean --paper <ARXIV_ID>` | Remove thumbnails for all versions of the paper |
| `arxide thumbs rebuild --paper <ARXIV_ID>` | Remove old versions and enqueue the current paper version |

`GET /health/diagnostics` provides read-only operational diagnostics to instance administrators with signed sessions. The core service can start with optional providers disabled or unconfigured.

Operations run backups and restores independently using the SQLite Backup API. [Snapshot and restore steps](WORKFLOW.md#7-sqlite-migrations-and-data-import)

## SQLite Data Model

| Table | Key fields and responsibilities |
| --- | --- |
| `papers` | An integer `paper_id` primary key, unique versionless arXiv ID, version, title, abstract, submission and update times (UTC), and abstract page and PDF URLs |
| `authors` | Author display and search names. Identical names indicate a shared display value only |
| `paper_authors` | Identify authors uniquely by `(paper_id, position)` and preserve original author order |
| `categories` | Original arXiv category codes and names |
| `paper_categories` | Paper-category associations and a primary category flag |
| `users` | Stable user ID, unique external identity `(issuer, subject)`, username, email, and creation and last activity times |
| `legacy_user_claims` | Added by a new migration in Stage 2. The legacy username is the primary key and a unique `user_id` foreign key points to the confirmed target account |
| `sessions` | Revocable session IDs, associated users or anonymous sessions, and expiry times |
| `tags` | User-private tags with unique `(user_id, name)` |
| `tagged_papers` | Tag-paper associations and the time they were added. A composite primary key prevents duplicate associations |
| `instance_settings` | Instance ID, current corpus generation, and instance metadata for migrations and operation |
| `ingest_state` | Ingestion source, completed and pending windows, last successful time, and run state |
| `paper_ai_results` | Paper version, run mode, server-defined provider adapter ID, model, input source and hash, prompt and Schema versions, taxonomy version, AI reading result, and generation time. Preview results include an owner. Backend results include a configuration version |
| `paper_ai_label_edits` | User edits to topic labels on AI reading results. Store the original model output separately |
| `llm_provider_settings` | Encrypted Base URL and API key fields, model, configuration version, and encryption key version for the active configuration |
| `jobs` | Job type, run mode, owner, idempotency key, status, paper version and title/abstract snapshot, next run time, and lease |
| `ai_job_attempts` | Job ID, attempt number, dispatch state, and fixed error code |
| `derived_artifacts` | TF-IDF vocabulary and matrix versions, corpus generation, file checksums, and build state |

Columns such as `papers.updated_at` directly serve the purpose of the legacy `metas` table. Author, category, and tag associations use foreign keys and cascade on paper deletion. Ingestion, import, and deletion share a corpus write transaction that updates papers, associations, and FTS documents. When corpus membership or TF-IDF inputs change, increment the corpus generation in that transaction. Core indexes support `(updated_at DESC, paper_id DESC)`, user tags and reverse lookups of tagged papers, and job modes and due times. Record reconciliation for key-value migration and import separately.

In default backend mode, encrypt the Base URL and API key in `llm_provider_settings` separately with RustCrypto `aes-gcm` 0.11 (AES-256-GCM). Generate a fresh random nonce for each field on every encryption. Associated data binds the instance ID, field name, and key version. Follow ADR-0008 for the ciphertext format and rotation. The deployment system injects the master key through a channel outside SQLite. Audit records include only the configuration version, key version, actor, and change time. [ADR-0008](adr/0008-aead-credential-storage.md)

`serve` holds a process-level instance lock in the local SQLite data directory. Only one `serve` instance runs jobs against a database. Ingestion and feature builds can run as standalone CLI commands with their own task locks and SQLite transactions. Filter AI reading job reads and writes by run mode. The worker claims backend AI reading jobs only in backend mode. When switching modes, mark unfinished AI jobs from the other mode in the same database as `cancelled`. Existing results remain subject to mode and owner restrictions.

Validate the owner and run mode when querying, advancing, or cancelling jobs. In backend mode, instance-wide AI reading results can be reused, with access to private job status and personal edits authorized per user. Preview results are isolated by user ID or a server-generated anonymous session ID and can only be read in preview mode. Preview records are retained for 24 hours by default. Deployments can configure the retention period. Cleanup also removes associated intermediate artifacts.

The TF-IDF build reads the corpus and its generation from a single SQLite read snapshot and produces an immutable sparse matrix file tagged with that generation. SQLite stores the format version, corpus generation, and checksum. When the build finishes, rename the verified temporary file to the final path on the same volume, then switch the active pointer in a transaction that confirms the generation is still current. If the corpus advances during the build, existing requests can finish reading their old artifacts while a scheduled task builds the new generation. New recommendation requests use only artifacts matching the request generation. If a build is missing or verification fails, the interface displays the preparation status. Lists and FTS search remain available.

## arXiv Ingestion and Updates

- Use the HTTPS Atom API. Ingest the six upstream categories `cs.CV`, `cs.LG`, `cs.CL`, `cs.AI`, `cs.NE`, and `cs.RO` by default, with deployment configuration available. Both fetch modes share the `Fetch` task lock and request throttling. Use a single connection and space requests by at least the greater of `ARXIV_MIN_INTERVAL_MS` and 3000 milliseconds. Follow `Retry-After` for 429 responses and use bounded backoff for transient network errors. [arXiv API Terms of Use](https://info.arxiv.org/help/api/tou.html) · [ADR-0003](adr/0003-arxiv-ingest-constraints.md)
- Parse the canonical arXiv ID and version suffix from the full path after `/abs/`, including four-digit and five-digit sequence numbers and legacy IDs with slashes. Parse Atom dates as UTC. Write idempotently by versionless ID. Apply higher versions, or apply the same version only when its update time is later. Preserve tag and user associations by `paper_id`.

### Incremental Windows and Historical Backfill

- Split `ARXIV_CATEGORIES` on commas, trim whitespace, drop empty entries, preserve case, deduplicate, and sort in ascending ASCII order. Each entry must match the single-category pattern `^[a-z][a-z0-9-]*(\.[A-Za-z0-9-]+)?$`. Exit `2` if the set is empty or a code is invalid. Use `arxiv:cat:` followed by the comma-separated codes as `ingest_state.source`, for example `arxiv:cat:cs.AI,cs.LG`. The same set shares one row, and adding or removing a category creates a separate watermark. Both fetch modes build the `cat` query from these codes and report the same `source` format.
- At the start of `arxide fetch`, round the current UTC time down to the minute as the upper bound for the run. The first fetch covers the preceding 7 days. Later runs catch up from `completed_window_end` to the fixed upper bound. Adjacent windows reread the preceding minute. If a pending window exists, reread it using its saved actual bounds from `start=0` before processing later windows. If the completed watermark already equals or exceeds the run's upper bound and there is no pending window, the counters are zero. Return `clock_before_pending_window` only when the saved `pending_window_end` is strictly later than the run's upper bound, ending the run before the first network request. Resume from the saved bounds once the clock reaches the pending upper bound.
- `arxide fetch --from 2026-11-01T00:00:00Z --to 2026-11-08T00:00:00Z` backfills papers with `lastUpdatedDate` in `[from, to)`. Both arguments are required together and use UTC RFC3339 at whole-minute precision. Require `from < to` and a `to` at or before the current whole minute. Backfill runs separately and reads and writes papers and the index. Only argument-free fetch updates incremental `ingest_state`. Rerun the same command idempotently after an interruption.
- After acquiring the `Fetch` lock, incremental ingestion sets `state` to `running`. Before the first request for each window, write `pending_window_start` (the actual lower bound including the overlap) and `pending_window_end` (the exclusive upper bound). If a pending window exists, use `completed_window_end` as the logical lower bound, or `pending_window_start` if the first incremental run has yet to establish a watermark. If a process is forcibly stopped in `running`, the next lock holder also resumes from the persisted bounds.
- Once every page in a window has been committed, write the logical window's `completed_window_start` and `completed_window_end`, clear the pending bounds, and update `last_success_at` in the same short transaction. This also commits completion of an empty window verified by pagination checks. Set `idle` on successful runs, including no-op runs, `failed` on failure, and `cancelled` on signal cancellation. If a SQLite error prevents the final state update, resume using the last committed watermark and pending bounds. Update `updated_at` on every state-row write. SQLite time fields store UTC Unix seconds.

### Window Splitting and Pagination Validation

- Both modes process logical windows `[L, U)` of at most 7 days, oldest first. The actual lower bound `A` is `L` minus one minute, bounded by the original start for the first incremental run and for backfill. The arXiv query uses inclusive whole-minute bounds `A` and `U`. Locally, retain Atom `updated` values in `[A, U)`. Request `max_results=1000` per page in descending `lastUpdatedDate` order. `start` begins at `0` and is capped at `9000`.
- For an HTTP 200 response, parse the complete Atom feed, then validate the individual papers and pagination. Each of the three OpenSearch fields `totalResults`, `startIndex`, and `itemsPerPage` must occur once and parse as a nonnegative integer. Let `T = totalResults`, `S` be the requested `start`, and `N` the number of Atom `entry` elements before filtering and deduplication. Require `startIndex == S`, `itemsPerPage == 1000`, and either `S < T` or `S == T == 0`. Then verify `N == min(1000, T - S)` and require later pages in the query window to have the same `T` as the first page. Failure to meet any condition is a pagination inconsistency. Filter and commit the page after passing all entry and capacity checks. `S + N == T` completes the window, including empty first pages and short or full final pages. When `S + N < T`, request the next page at offset `S + N`.
- Before filtering by range, check canonical versionless arXiv IDs against those seen in the current scan of the window. Duplicate IDs on the same page or across pages are pagination inconsistencies because changes in upstream results can cause duplicate entries to displace other entries. Clear the set of seen IDs when restarting from the first page or switching subwindows. Apply the version and update-time comparison for overlap between adjacent windows and papers already in the target database.
- Only a valid first page can trigger a split. If that page has `T > 10000`, discard the probe page and its counters. For a logical span of `d` whole minutes where `d >= 2`, set `M = L + floor(d / 2)` minutes and process `[L, M)` before `[M, U)`. The earlier subwindow keeps `A`. In incremental mode, update the pending bounds to `[A, M)` before requesting it. Every subwindow begins at `start=0` and validates its total independently. Compute the later subwindow's lower bound using the original overlap rule. If the logical span is already one minute and its first page still exceeds the limit, end the run with `window_too_large`. Generate the remaining range from the completed watermark.
- Incremental ingestion runs the window completion transaction after each subwindow that completes pagination. If `[L, M)` finishes directly, immediately commit `completed_window_start=L` and `completed_window_end=M`, clear that pending window, and update `last_success_at` before saving and requesting the later subwindow. If the earlier subwindow is split again, each completed subwindow commits its watermark. Reach `M` before processing the later subwindow. Keep `running` between window operations. If the process stops before it saves the later subwindow, resume from watermark `M` with a one-minute overlap. If it already saved the later subwindow, resume from its first page. Cancellation follows the commit boundary of the transaction that advances the watermark.
- Handle each validated page and its FTS documents in one corpus transaction. Every raw entry on a processed page counts once as an insertion, update, or skip. Out-of-range entries and entries ignored by the version and update-time comparison count as skipped. Accumulate counters after committing the page transaction. Update the feature generation when the corpus changes. Reread partially committed windows from the first page and skip applied versions using the same comparison rules.

### Atom Entry Validation

For valid XML with an Atom `feed` root, validate each direct Atom `entry` child. If an entry violates any rule below, report `invalid_atom_entry` and fail the entire page before writes. Validate out-of-range entries as well.

- `id`, `title`, `summary`, `published`, and `updated` each occur exactly once. The title and abstract must be nonempty after collapsing whitespace.
- `id` is an HTTP(S) URL for `arxiv.org` or `export.arxiv.org` on the default port. The path is `/abs/<paper ID>` with an optional version suffix. Userinfo, query parameters, and fragment must all be empty. Use the Stage 2 canonical ID rules and preserve archive names and slashes in legacy IDs. An explicit version suffix consists of `v` and decimal digits representing a positive integer that SQLite can store. The default version is `1`. Generate HTTPS abstract and PDF links from the parsed ID. An `/api/errors` ID returned by arXiv in an Atom entry fails validation.
- `published` and `updated` must be valid RFC3339 timestamps with time zones, accepting `Z` and numeric offsets. `updated` must be at or after `published`. Store converted UTC Unix seconds in SQLite.
- Author and category lists may be empty. Each `author` present must have one `name` that remains nonempty after collapsing whitespace. Preserve author order. The `term` of `category` and `arxiv:primary_category` must match the category code syntax. Merge duplicate codes. An explicit primary category may appear at most once and must be in the entry's category list. If it is absent, take the first category in ascending ASCII order. An empty list has no primary category.

Use `invalid_atom_xml` for truncated XML, structural parse failures, and an invalid root element. Use `invalid_pagination` for incorrect OpenSearch values or counts and duplicate canonical paper IDs in the same scan. Apply the window and version rules to determine which validated entries count as `skipped`.

### Fetch CLI Report and Exit Codes

Fetching begins after validating arguments and configuration, checking migrations, acquiring the `Fetch` lock, and opening the database. At the end of the fetch, stdout receives one UTF-8 JSON object followed by a newline. Logs and diagnostics go to stderr. Startup check failures emit diagnostics only on stderr. Exit `2` for argument or configuration errors, `4` for lock conflicts, `5` for migration errors, and `1` for other startup I/O or database failures.

| Field | Value |
| --- | --- |
| `report_version` | Integer `1` |
| `mode` | `incremental` or `backfill` |
| `source` | Canonical category-set key |
| `status` | `completed`, `failed`, or `cancelled` |
| `requested_range` | The planned logical range for the run, expressed as an object with `from` and `to` representing a half-open interval. Both timestamps are UTC RFC3339 (`Z`) at whole-minute precision. Incremental mode uses the logical start and fixed upper bound. Backfill uses the CLI arguments. Use `null` for a no-op run with no pending range or for failure before determining a valid range |
| `completed_window_end` | Persisted incremental watermark at the end of the run, as one UTC RFC3339 string (`Z`) at whole-minute precision. Use `null` if there is no watermark or for backfill |
| `pending_window` | Persisted actual pending range at the end of the run, in the same format as `requested_range`. Use `null` if there is no pending window or for backfill |
| `inserted`, `updated`, `skipped` | Nonnegative integer totals for pages committed in the current run. All are `0` for a no-op run |
| `error` | For `failed`, an object with `code`, `window`, `page_start`, and `retry_after_seconds`. `window` is the actual range where the error occurred, in the same format as `requested_range`. `page_start` is the integer query offset starting at `0`. `retry_after_seconds` is the integer delay calculated under ADR-0003 when the run ends on a 429, including when the default applies. Use `null` for each of these last three fields when inapplicable. For `completed` and `cancelled`, the entire `error` field is `null` |

| Outcome | Exit code | `error.code` |
| --- | --- | --- |
| Completed successfully, including no-op runs | `0` | — |
| Query still exceeds capacity at a one-minute logical span | `1` | `window_too_large` |
| XML parsing failed or the root element is invalid for an Atom feed | `1` | `invalid_atom_xml` |
| Invalid Atom entry | `1` | `invalid_atom_entry` |
| Pagination inconsistency | `1` | `invalid_pagination` |
| 429 requires a wait longer than 300 seconds | `1` | `retry_after_too_long` |
| Nonretryable HTTP error or exhausted retries for HTTP or transport errors | `1` | `arxiv_request_failed` |
| Pending upper bound is later than the current run's upper bound | `1` | `clock_before_pending_window` |
| Other runtime error | `1` | Existing CLI runtime error code |
| Signal cancellation | `130` | — |

Fetch error reports include statistics committed before the error. Incremental failures retain the completed watermark and the current pending window. Restart from that window's first page. Rerun backfill with the original CLI time range. Follow ADR-0003 for 429 waits and retries. [ADR-0003](adr/0003-arxiv-ingest-constraints.md)

A `clock_before_pending_window` report uses `mode=incremental`, `status=failed`, the canonical `source`, and `report_version=1`. `requested_range` is `null`. Set `completed_window_end` to the original watermark or `null`. Set both `pending_window` and `error.window` to the saved actual bounds. `inserted`, `updated`, and `skipped` are all `0`, and `error.page_start` and `error.retry_after_seconds` are both `null`. Exit `1` and log the run and pending upper bounds to stderr. Set the incremental state to `failed` and retain both pairs of window bounds and `last_success_at`.

### Fetch Cancellation and Recovery

- Use Tokio signal handling. Ctrl+C and Unix `SIGTERM` trigger the same cancellation token. Use `select!` to respond to cancellation while waiting for throttling, retry backoff, requests, or response reads. Check the token before starting a page write or watermark advance transaction. After cancellation, allow a short transaction already in progress to commit or roll back according to its normal result, then write the cancelled final state and emit the report.
- On cancellation, report `cancelled` and committed statistics and exit `130`. Count the final page if its transaction committed. If the watermark transaction has yet to start, retain the pending bounds and original watermark and resume from the first page. If it committed, retain the new watermark and resume from it. After forced termination, the next invocation also resumes from the committed bounds.

## Search and Ranking Design

`paper_fts` is an FTS5 virtual table with `paper_id` as its `rowid`. It contains the title, authors concatenated in order, abstract, and categories. Use `unicode61` to remove common accent variants and configure indexes for short prefixes. Ordinary multiword queries use AND matching. Double quotes mark phrases and trailing `*` marks a prefix. Limit the raw input length, compile its syntax, and pass it to `MATCH` as a bound parameter. The initial BM25 weights in column order are `8.0`, `4.0`, `1.0`, and `2.0`. SQL combines FTS matches with time filters and `skip_have`, then paginates by ascending BM25 score, descending update time, and descending `paper_id`.

Rewrite the corresponding FTS document when a paper, author, or category changes. `MATCH` drives ordinary keyword queries. SQL selects the papers for the requested page and then batch-loads the related display data.

The home page retains `rank=time|random|search|tags|pid`, `q`, `tags`, `pid`, `time_filter`, `skip_have`, `page_number`, and `svm_c`. A nonempty `q` selects keyword search first. The default page size is 25 papers. `time_filter` filters by update time in days. `tags=all` means the union of all tags for the current user. Random lists use a pagination seed to preserve order across pages for the same corpus and filters. `/inspect?pid=...` opens the weight inspection section of the paper detail page. The term, phrase, and BM25 rules above replace upstream substring matching and ranking. [Upstream list and ranking parameters](https://github.com/karpathy/arxiv-sanity-lite/blob/d7a303b410b0246fbd19087e37f1885f7ca8a9dc/serve.py)

### Index Audit and Rebuild

| Command | Standard output | Exit code |
| --- | --- | --- |
| `arxide index audit` | One JSON object. `status` is `clean` or `inconsistent`, with `papers`, `fts_rows`, `missing_in_fts`, `extra_in_fts`, `content_mismatch`, `integrity_check` (`ok` or `failed`), and `samples`. The `samples` keys match the three discrepancy counter fields, and each array contains up to 20 `rowid` values in ascending order | `0` for a clean audit, `7` for discrepancies or a corrupt FTS5 virtual table |
| `arxide index rebuild` | One JSON object on success. `status` is `rebuilt` and `scope` is `all`. Includes `rebuilt_rows` and `elapsed_ms` | `0` if the transaction commits |
| `arxide index rebuild --paper <arXiv ID>` | Same fields as full rebuild, with `scope` set to `paper` and an additional `arxiv_id` | `0` if the transaction commits, `2` for an invalid ID format, `3` if the canonical ID is absent |

Operational errors such as SQLite or I/O failures exit `1`. Configuration, lock, and schema errors use the existing CLI exit codes `2`, `4`, and `5`. Successful reports and audit reports that find discrepancies go to stdout. Logs and execution errors go to stderr. If the FTS5 `integrity-check` returns `SQLITE_CORRUPT_VTAB`, count it as an audit discrepancy. Other execution failures use the operational error convention.

The audit compares source tables with FTS documents and runs `INSERT INTO paper_fts(paper_fts) VALUES('integrity-check')` in a single SQLite `BEGIN IMMEDIATE` transaction. The check uses a SQL write operation, so roll back the transaction at the end of the audit. A full rebuild rewrites the index from the relational tables and verifies it in the same transaction before committing. A single-paper rebuild takes a versionless ID, rewrites and verifies the target document, and commits. Roll back on execution failure. Run both commands on a migrated database during a maintenance window. Rebuild writes only to the index and uses an ordinary SQLite write transaction. The paper content write transaction manages the corpus generation. [ADR-0002](adr/0002-sqlite-fts5.md)

## Pages and Mobile Support

The home page keeps the search box, recent papers, and sorting controls on the first screen. On narrow screens, show papers in one column and put filters in a labelled collapsible section. Time and recommendation filters carry through pagination. Back navigation restores settings from the URL. Cards let users open the original paper, find similar papers, edit tags, and start AI reading. Long titles, categories, and formulas can wrap. Thumbnails have a maximum width.

Paper details show the original arXiv abstract first, followed by term weights and AI reading status. Missing keys, queued and running jobs, errors, and success each have a status. Announce submission feedback in an accessible live region. Core search, pagination, and tag forms work through ordinary links and server-rendered forms. Preview polling uses vanilla JavaScript. Test a 360 px narrow screen, tablet and desktop layouts, keyboard operation, and browser zoom.

`/profile` handles login, logout, and email settings. `/stats` uses time indexes for statistics. `/about` explains search, recommendations, and AI reading sources. Anonymous visitors can browse public papers and use preview AI reading. Submitting an AI reading job in backend mode with instance-funded credentials requires login and quota enforcement. Form changes use POST and CSRF validation.

The first production release uses trusted proxy authentication. The proxy clears client-supplied identity headers and sets them based on its authentication result. Only trusted proxies can connect directly to the application port. The application checks the actual TCP peer address against the configured proxy ranges. Login identifies the account by `(issuer, subject)` and issues a session. Deployment configuration maps administrator roles. Logout revokes the Arxide session and clears the cookie. Users can establish a new session through the login entry point. Stage 1 delivers `IdentityAdapter` and the session scaffolding. Stage 4 integrates the proxy and verifies login, logout, CSRF, and cross-user isolation. A built-in OIDC adapter can later use the same interface. [ADR-0009](adr/0009-identity.md)

## TF-IDF and SVM Compatibility

The first release concatenates titles, abstracts, and authors as the corpus. Reproduce upstream lowercasing, Unicode accent stripping, English stop words, and the `(?u)\b[a-zA-Z_][a-zA-Z0-9_]+\b` term boundaries. Use unigrams and bigrams, at most 20,000 features, `min_df=5`, and `max_df=0.1`. Compute weights using `1 + ln(tf)` and `1 + ln((1 + N)/(1 + df))`, then apply L2 normalization and store sparse vectors. Return an explicit status if the corpus is too small for the frequency thresholds to overlap or the effective vocabulary is empty. Fixtures may configure the thresholds. Version production defaults with the artifacts.

Linear SVM uses the union of papers with the selected tags or one specified paper as positives and the remaining papers in the current feature generation as negatives. Retain `class_weight=balanced`, L2 regularization, squared hinge loss, an intercept, a default `C=0.01`, convergence tolerance `1e-6`, and at most 10,000 iterations. Sort by decreasing decision score and break ties by `paper_id`. Multiply displayed scores by 100 to match upstream. The explanation panel shows up to 40 high-weight and 20 low-weight terms. Apply candidate time and tagged-paper filters after selecting training samples.

Stage 0 pins the legacy Python and scikit-learn versions, corpus, tags, and reference outputs. Stage 5 verifies compatibility against them. Compare vocabularies, IDF, nonzero vector values, decision scores, and Top 20 overlap. Model and score cache keys include the feature generation, user or single-paper scope, positive sample set, tag revision, and `C`. Apply time, tagged-paper, and pagination filters on every query. Tag changes invalidate affected cache entries, and corpus changes schedule a build for the new generation.

## AI Reading and Classification Design

Users explicitly start AI reading from a paper card or detail page. A job binds to the paper version at submission. Generate the arXiv PDF URL from the canonical paper ID and version. Both modes share text preparation, and a single model call generates the summary and classification. The interface shows the paper version and actual input source. Older results retain their source-version labels.

| Source | Input selection |
| --- | --- |
| Full text | The PDF meets download and extraction limits and all usable body text fits the model input budget |
| Full text excerpt | The body text is usable and exceeds the budget in full. Keep the title and original abstract for that version and the opening body text. Recognize method and results headings with flexible matching and prioritize nearby paragraphs. If either heading is missing, select additional text from the middle or later part of the body. Deduplicate selected paragraphs, join them in source order, and stay within the input budget |
| Original abstract | Download failed, download size or page count exceeded the limit, extraction failed, usable body text is absent, or the budget fits only the title and abstract for that version |

Select excerpts locally. Reserve space for the prompt, request envelope, and model output when computing the paper input budget. Report an input budget error when the title and abstract alone exceed the available allowance. In preview mode, PDF preparation and the model call share the advance request deadline. Use the original abstract if PDF preparation exceeds its share of the budget. ADR-0005 defines paragraph selection and download limits. [ADR-0005](adr/0005-pdf-extraction.md)

Use JSON Schema v1 and topic taxonomy v1 from ADR-0006. Stage 6 integrates the existing fixtures. The taxonomy has 24 topics and reserved `unclassified`. The prompt, Schema `labels` enum, and server-side validation use the same IDs. Results store the taxonomy version. AI reading fields are `tl_dr`, `research_question`, `method`, `key_findings`, `limitations`, `keywords`, and `labels`. Prompt v2 uses English. Use the standalone value `Not stated in the source` when the source lacks evidence for a field and `unclassified` when no topic matches. The default adapter uses OpenAI-compatible Chat Completions. Models with structured output support receive Schema constraints. Other models use a JSON prompt and undergo the same validation. Store only content that passes structure, length, and taxonomy validation. Pass paper text to the model as data and disable tools for model calls. Store manual edits separately. Search and recommendations use original paper text and personal tags. [ADR-0006](adr/0006-llm-provider-schema.md)

### API Contract

| Endpoint | Behavior |
| --- | --- |
| `POST /api/ai/jobs` | Submit a paper ID and AI reading options in backend mode and enqueue the job. Normally returns HTTP 202 and a job ID. A missing key returns HTTP 200 with `llm_skipped_no_key` and skips job creation. Preview mode returns 404 |
| `POST /api/ai/preview/advance` | Accept `base_url`, `api_key`, and `model` in the request body in preview mode. The first request creates and advances the job by `paper_id`. Later requests advance by `job_id` and `expected_attempt`. Backend mode returns 404 before parsing the body |
| `GET /api/ai/jobs?paper_id=…` | List the current session's or user's jobs in the current mode to recover after page refresh or a disconnected request |
| `GET /api/ai/jobs/{id}` | Validate the session, owner, and job mode, then read status and visible results. This endpoint is read-only |
| `POST /api/ai/jobs/{id}/cancel` | Allow the owner to stop future scheduling for a job. Dispatched provider requests may already have incurred charges |

The browser generates a random `Idempotency-Key` for the first request of an operation. Enforce uniqueness on mode, owner, and key. Retries of the same operation read the original job's status. Reusing the key for a different paper or public options returns 409. Later advance requests claim the current attempt with a conditional SQLite update. Duplicate or stale requests return the latest status, with HTTP 202 while processing. Status endpoints only read data and return 404 for cross-owner or cross-mode access. Responses include `status`, optional `job_id`, and a controlled `error.code`. Advance and status responses for eligible preview jobs include `next_attempt`, which the browser sends as `expected_attempt`. Include `Retry-After` for retry waits or rate limiting.

### `EnablePreviewMode=false` Backend Configuration Mode

- An instance administrator submits the Base URL, API key, and model at `/settings/llm`. The server validates the inputs and atomically writes the full configuration to SQLite as a new version. The page displays only the model, configuration version, update time, and credential status. A missing encryption master key prevents saving. This settings endpoint is disabled in preview mode.
- Users submit a paper and job options from the Web page. The ordinary submit endpoint ignores any supplied provider configuration, and the preview advance endpoint is disabled. The worker polls the SQLite queue, reads and decrypts the current settings after claiming a job, and calls the provider. Status GET only reads results. After a successful submission, the page polls until the job reaches a terminal state, including success, skip, failure, cancellation, or `result_unknown`.
- Each job takes its configuration version on the first claim. Unclaimed jobs use the current configuration. Dispatched calls may finish. A job that needs a retry after a configuration change is marked `config_changed`, and users can start a new job. After preparing the text, deduplicate generation and reuse successful results by paper version, actual input hash, source, configuration version, model, prompt, Schema, and taxonomy version.
- When backend mode lacks a configured key, the submission endpoint returns HTTP 200 with `llm_skipped_no_key` and skips LLM job creation. The page directs the user to the administrator and keeps TF-IDF + SVM recommendations available. A damaged or undecryptable configuration reports `llm_config_error` and skips job creation. The core service continues to start and serve requests.
- On provider 401/403, the worker marks the job `failed_invalid_credentials` and terminates it. Later status GET requests return the status and `invalid_api_key`. The administrator settings page shows authentication failure for that configuration version. Users can create a new job after the settings are updated.

### `EnablePreviewMode=true` Browser-Driven Preview Mode

- Signed-in users and visitors with anonymous sessions can use the preview form. The Base URL and API key are kept only in page memory and need to be entered again after refresh or closure. The browser sends credentials in the body of a same-origin HTTPS POST. Arxide keeps them only in memory for that request and sends that call using the supplied Base URL and key. The worker does not claim preview AI reading jobs. Administrator provider settings in SQLite are disabled in this mode.
- If the key is missing, `null`, empty, or all whitespace, the UI prompts the user to enter an API key to use AI reading. A direct call to the advance API returns HTTP 200 with `llm_skipped_no_key` after authorization, CSRF, and request size checks. The request skips job creation, state changes, PDF retrieval, and model calls. An existing job can resume an eligible attempt once credentials are entered again. Paper browsing, tags, FTS search, and TF-IDF + SVM recommendations remain available.
- An invalid Base URL or model returns HTTP 400 and the appropriate input error. Validate API key field length and allowed authentication header characters. An invalid value returns HTTP 400 with `invalid_api_key`. A provider 401 or 403 returns HTTP 502 with `invalid_api_key` immediately from the same advance request and sets `failed_invalid_credentials`. The response indicates invalid credentials or insufficient permissions and includes only a fixed error code and optional upstream status code. The browser stops polling. The user can start again after correcting the credentials. Authentication errors have `retryable=false`, and other recommendation features remain available.
- A valid advance request creates or claims the job in a short transaction, prepares text and makes at most one provider call outside the transaction, then commits against the same attempt number. Each POST waits for that processing to finish. The default total timeout is at most 60 seconds, and the provider call is capped at 45 seconds and by the remaining request budget. The browser keeps a single advance request in flight and waits for `Retry-After` before advancing a retryable job. Read-only status GET requests can run independently while it waits.
- A Base URL may use only HTTPS with a host that exactly matches `PREVIEW_ALLOWED_HOSTS` and the default port. Provider API paths are allowed. Reject userinfo, query, fragment, and IP literals. All resolved addresses must be public. Bind the connection to a validated address and verify the TLS certificate against the original host. Disable HTTP redirects and automatic request retries. An empty allowlist disables only the preview model endpoint.
- SQLite stores job progress, expiry times, and validated structured results. The provider adapter ID is a predefined server constant identifying only the interface protocol. Generate each new preview operation independently. Idempotency applies only to the same operation and its later advance requests. Preview jobs and results exclude Base URLs, hosts, API keys, credential fingerprints, and raw request or response bodies. Before returning or persisting model names and structured output, check for echoes of the current key, Base URL, host, and normalized URL forms. Reject matches. Errors use only fixed codes and safe messages.
- Disable credential endpoint body capture in reverse proxies, the application, and APM. The preview interface uses no third-party scripts, and responses use `Cache-Control: no-store`. Exclude credentials from page storage, analytics events, URLs, and browser request headers. Send the key to the provider over TLS in the required authentication header. Logs and metrics omit that header and the outbound URL. Enforce per-session and per-instance limits on calls, concurrency, and input size.

### Retries, Recovery, and Degradation

- Explicit rate-limit rejections and transient failures confirmed to occur before sending enter `retry_wait`. Each job gets up to three call attempts by default, following `Retry-After` or backoff. The worker schedules backend retries. Preview retries run when the browser holding the credentials sends an advance request. End the job and show the reason when attempts are exhausted.
- The lease covers the time budget for one execution. Only an attempt that is running and still holds a valid lease can write its dispatch marker once through a conditional update. Call the provider only after committing that update. Verify the attempt number, state, and lease again when committing a result. Both modes handle expired leases on startup and in periodic maintenance. An undispatched job with attempts left enters `retry_wait`. A dispatched attempt without a definite outcome enters `result_unknown`. Maintenance only updates SQLite state. After a disconnection, the browser reads job status first.
- Provider 5xx and post-dispatch timeouts enter `result_unknown`. The preview advance request returns HTTP 502 with `provider_error` or HTTP 504 with `provider_timeout`, respectively. Backend mode reports the corresponding error code through status GET. Both outcomes stop automatic advances. The page warns that resubmission can incur another charge, and the user can explicitly start a new job. Invalid keys, invalid output, and permanent configuration errors end the current job immediately. A cancelled attempt cannot publish a result.
- Both modes handle only public paper text and prompt configuration. `LLM_ENABLED=false` disables AI endpoints. During global AI shutdown, missing credentials, or provider failure, paper ingestion, browsing, tags, FTS search, and SVM recommendations remain available. The AI output area shows the appropriate status.

## Development Roadmap

Stages proceed in dependency order. Advance to the next stage after meeting the current stage's exit criteria.

### Stage 0 — Scope and Technical Validation

- Pin the upstream feature list, URL query parameters, legacy SQLite table formats, and data samples.
- Set up the crate workspace, `Cargo.lock`, sample configuration, ADR template, formatting checks, and a minimal CI pipeline.
- Prototype the SQLite FTS5 build, main query plans, PDF extraction, SVM candidates, LLM JSON Schema, and preview credential redaction. Use an in-process mock to validate JSON Schema requests and local validation. Run a live smoke test when test credentials are available. Complete live verification before enabling the target model in Stage 6. [ADR-0006](adr/0006-llm-provider-schema.md)
- Define how to construct the 30,000-paper benchmark corpus and the 100,000-paper scale dataset, and provide repeatable benchmark commands.
- Pin the deployment identity integration, first topic taxonomy, reference LLM, and optional email provider. Record the inputs, hardware, and thresholds for each benchmark.

The stage exits when all highest-risk technical areas have runnable prototypes and decision records, and the project boundaries and performance baselines are agreed upon.

### Stage 1 — Rust Scaffolding and SQLite Foundations

- Set up module directories, shared configuration, structured logs, error types, and CLI subcommand scaffolding.
- Set up schema migrations, a connection pool or dedicated SQLite thread pool, WAL, foreign keys, and a busy timeout.
- Create normalized data tables, `paper_fts`, and the necessary relational indexes. Provide an atomic write interface that includes the corpus generation. Run health checks on startup.
- Set up `IdentityAdapter`, signed sessions, and scaffolding for revocable session storage.
- Set up temporary database test helpers, migration upgrade tests, and an HTTP smoke test.

The stage exits when the CLI can initialize an empty database, the identity and session scaffolding is ready for integration, and service startup, health checks, shutdown, and concurrent read-only tests pass.

### Stage 2 — Data Import and Compatibility Migration

#### Legacy Fixtures and Export

- Use locally generated synthetic legacy databases to verify fresh deployments. Stage 2 delivers an offline generator using CPython 3.9.13 and `sqlitedict==1.7.0` to generate `papers.db` and `dict.db` according to `aslite/db.py` at the pinned upstream commit. `papers` and `tags` use zlib-compressed pickle. `metas`, `email`, and `last_active` use plain pickle. Write generated databases to a temporary directory. [Legacy upstream database layout](reference/UPSTREAM_BASELINE.md#6-legacy-sqlite-and-artifact-layout)
- Cover modern IDs, legacy IDs with slashes, paper versions, author order, time-zone conversion, mapped and unmapped accounts, empty tags, orphaned bookmarks, and damaged records. Use fictitious accounts and email addresses. Keep at least one baseline scenario that imports normally and one with anomalous records.
- The Python exporter opens local fixtures or administrator-verified legacy snapshots in SQLite read-only mode and emits JSONL and a checksum manifest. Legacy usernames are the union of the keys from `tags`, `email`, and `last_active`. Verify the mapping from legacy keys to canonical arXiv IDs against the source records' `/abs/` links. Include differences in time and ID, orphaned associations, and bad records in reconciliation. Exclude the old `features.p` from export. Rebuild TF-IDF features from the new database.
- The export package contains `papers.jsonl`, `users.jsonl`, `export_issues.jsonl`, and `manifest.json`. Each paper record contains authors and categories. Each legacy user record contains email, last activity, tags, and bookmarks. The exporter writes unusable source records to `export_issues.jsonl`, which may be empty. `manifest.json` has `format_version` set to `1`. Each entry of `files` records one JSONL file's `name`, `records`, and `sha256`. Compute SHA-256 over the file's raw bytes. Export UTF-8 with LF line endings and one object per JSONL line.
- Commit the synthetic generator, pinned input, export package, test mapping, and expected reconciliation results. Put the export package under `tests/fixtures/legacy/` and configure line endings there to preserve LF and the original checksums. Rust importer integration tests read these fixtures directly and run against temporary SQLite databases. `cargo test --workspace --locked` runs without Python. Keep real export packages, real mappings, and database snapshots in controlled directories. When updating synthetic data or the exporter, regenerate the fixtures with Python and verify export and reconciliation results.

#### Legacy Account Ownership

- The deployment administrator provides UTF-8 JSONL through `--identity-map <file>`. Each line contains `legacy_username`, `issuer`, and `subject`. Match the legacy username exactly to the source database key. The administrator checks that `issuer` matches the deployment identity configuration and `subject` matches the trusted proxy's stable subject identifier. Store the mapping file separately. Verify account ownership using actual logins in Stage 4.
- Both dry-run and import precheck empty fields, duplicate legacy usernames, duplicate target `(issuer, subject)` pairs, missing legacy accounts, and conflicts with existing claims. On any such error, return a nonzero exit status without changing target data. Commit a successful mapping and the user's personal data together in SQLite. On first import, reuse the `user_id` of an existing target `(issuer, subject)` where applicable, preserve existing account details, and merge tags and bookmarks by unique keys. A rerun with the same binding reuses the claim and skips previously migrated personal data. The identity adapter and deployment configuration still determine login and roles.
- Record unmapped legacy users as `skipped_unmapped`. Their tags, bookmarks, email, and activity remain in the controlled source snapshot and export package. The target stores only public papers and data for explicitly mapped users. The private reconciliation report records unmapped accounts and counts their skipped data. Administrators can append mappings and use the original export package to migrate those accounts later. Omitting the mapping file is equivalent to an empty mapping.

#### Import Batches, Error Semantics, and Recovery

- Dry-run and import share preflight checks for the complete package version, required files, raw-byte SHA-256, record counts, JSONL structure and field values, and identity mappings. Dry-run accesses the target database in read-only mode and emits reconciliation. Return `validation_error` and exit code 2 with zero batches committed if the package format, checksums, records, or mappings are invalid. Target database migration and lock errors follow the existing CLI conventions.
- First process `papers.jsonl` in line order in batches of 500 paper records. The last batch can contain fewer than 500. If the target already has the same or a newer `(version, updated_at)`, skip its write and still count it at its original position in the batch. Use the corpus transaction shared with future fetches for each batch that requires writes. Atomically update papers, associations, FTS, and the corpus generation as needed. Skip the write transaction if the entire batch has no changes. Once all paper batches pass, process users in `users.jsonl` line order. Use one transaction per user to write the claim and all personal data.
- Count each source issue in `export_issues.jsonl`, unmapped account, and orphaned bookmark whose paper is absent from both the target and the import in the reconciliation report, then continue and exit 0 on completion. On runtime SQLite or file I/O failures, exit immediately with code 1. Roll back the current uncommitted transaction and retain earlier committed batches. Report the failing file, batch number, and line range starting at 1, along with the number of committed batches. Rerun the same package after fixing the problem, skipping applied papers and already claimed users.
- Create a consistent snapshot of the initialized target database before importing. The Rust test uses the actual default CLI batch size to make two valid batches and a regular SQLite trigger in the test database to make the second write in the second batch fail. Confirm the first batch is retained and the second batch rolls back in full. Remove the trigger and rerun idempotently. In Stage 2 also follow the workflow to restore the pre-import snapshot to a new directory, check the schema, foreign keys, application data, FTS, and corpus generation, then reimport and reconcile. [Failure reproduction and snapshot steps](WORKFLOW.md#7-sqlite-migrations-and-data-import)

The stage exits when synthetic legacy data has been generated, exported read-only, dry-run, imported, and reconciled, account mapping and follow-up imports pass, and the target database can be restored from a pre-import snapshot and reimported. Use this acceptance process for fresh deployments. For an existing deployment, repeat verification on a copy of the target instance's data.

### Stage 3 — arXiv Ingestion and FTS5 Indexing

- Deliver argument-free incremental fetch, `--from` and `--to` backfill, persistent windows, and Tokio signal cancellation. Cover pagination, version parsing, retries, JSON reports, and exit codes. [Fetch CLI contract](#fetch-cli-report-and-exit-codes)
- Add the reqwest 0.13 async HTTP client and quick-xml 0.42 Atom parser to the root package. Declare `1.89` as the `rust-version` for the root package and workspace defaults according to the locked dependencies. [ADR-0001](adr/0001-runtime-web-stack.md) · [ADR-0003](adr/0003-arxiv-ingest-constraints.md)
- Write new papers and version updates in transactions and preserve associated tags when updating papers.
- Deliver consistency auditing, single-paper rebuilds, and full rebuilds. Emit JSON and exit codes per the index CLI contract.
- Deliver `benches/fts.rs` and benchmark reports for 30,000 and 100,000 papers. The benchmark calls the production search data access layer and records import and rebuild times, index size, and first-page query latency. [ADR-0010](adr/0010-benchmarks.md)

The stage exits when incremental ingestion can be safely repeated, the index audit finds no missing documents, query plans use the inverted index, and the FTS benchmarks pass for both 30,000 and 100,000 papers.

### Stage 4 — Core Web and Mobile Support

- Port the home, detail, profile, stats, and about pages and the existing search, sort, and filter URL parameters.
- Add search, adding and removing tags, tag deletion, paper details and inspection, and controlled error feedback.
- Implement SSR paper cards, accessible forms, a filter drawer on narrow screens, touch controls, and responsive pagination.
- Run Playwright page tests and review screenshots for desktop, tablet, and narrow phone viewports.
- Integrate trusted proxy authentication and signed sessions. Verify login, logout, the proxy trust boundary, and cross-user isolation.
- Use POST for state-changing routes and add CSRF checks, input validation, and HTML escaping.

The stage exits when list, search, profile, and tag flows pass on desktop and mobile viewports and trusted proxy authentication passes applicable AC-007 checks. Later stages integrate SVM, AI reading, and optional email.

### Stage 5 — TF-IDF and SVM Recommendations

- Implement the deterministic tokenizer, vocabulary, document frequencies, IDF, sparse matrix, and feature artifact format.
- Implement linear SVM training for tags and single papers, score ranking, term weight explanations, and `svm_c`.
- Publish feature artifacts by corpus generation. Add model caching, invalidation on tag revisions, and comparison tests against legacy Python output.
- Add cases for popular tags, a single positive sample, empty tags, corpus updates, and concurrent requests.

The stage exits when functionality meets the acceptance thresholds against the legacy references and the 30,000-paper feature and recommendation benchmarks pass.

### Stage 6 — Persistent Job Queue and AI Reading

- Implement in-process job claims, lease recovery, backoff, idempotency keys, and worker metrics.
- Implement `EnablePreviewMode` isolation, browser-driven advances, per-request credentials, read-only status endpoints, and owner isolation.
- Implement exact host allowlists for Base URLs, HTTPS validation, redirect restrictions, request rate limits, and sensitive-field log filtering.
- Implement the administrator settings page, AES-256-GCM storage for backend credentials per ADR-0008, and display of configuration versions and key status.
- Implement the PDF download allowlist, byte and page limits, text extraction, paragraph excerpts, and original abstract fallback per ADR-0005.
- Integrate Schema v1 and taxonomy v1 per ADR-0006. Complete provider adapters, prompts, output validation, result caching, an AI reading detail component, and classification management. Verify live strict `json_schema` requests and local validation with public paper abstracts before enabling the reference model.
- Add rate limits, concurrency caps, usage counts, model version tracking, a disable switch, and a mock provider.
- Test failures, timeouts, invalid JSON, oversized papers, repeated clicks, and different prompt versions.

The stage exits when summaries and classifications are traceable in both modes, the interface identifies the actual text source, and missing keys, authentication failures, rate limits, and unknown results follow the API contract.

### Stage 7 — Operations and Observability

- Implement optional email recommendations using tag SVM and the time-window logic, with dry-run and email template previews.
- Port the statistics page and user email settings, and deliver optional thumbnail jobs.
- Provide log fields, ingestion, index, model, and LLM metrics, queue backlog, and health endpoints.
- Document configuration, data directories, backup, restore, API quotas, and troubleshooting.

The stage exits when the core service starts without errors when email or thumbnail providers are unconfigured, dry-run can generate a local email preview without configuration, and visible diagnostics omit settings, credentials, email addresses, and user data. Queue and ingestion status must support troubleshooting.

### Stage 8 — Release Hardening and Cutover

- Complete security, load, and upgrade tests, accessibility checks, and the full acceptance checklist.
- Verify dry-run and import with legacy fixtures. When taking over an existing deployment, compare key workflows in the old and candidate instances before importing and cutting over using the final snapshot.
- Verify backup and restore drills, index rebuilds, TF-IDF rebuilds, and core operations with the LLM disabled.
- Tag the first usable release and maintain release, migration, and rollback records.

The stage exits when all P0 and P1 checks, all enabled P2 checks, and applicable reconciliation and rollback drills pass. [Acceptance criteria](ACCEPTANCE_CRITERIA.md) · [Development and release workflow](WORKFLOW.md)

## Release Dependencies and Risk Mitigation

| Risk | Mitigation |
| --- | --- |
| Legacy SqliteDict values use Python pickle | Export offline with legacy dependencies on a trusted copy. The Rust side reads only validated JSONL |
| Rust SVM ranking diverges from sklearn | Pin tests for tokens, features, and reference scores. Prototype a crate or a custom implementation in Stage 0 |
| Deployment environments lack the FTS5 build option | Use a pinned SQLite build, verify FTS5 in the startup health check, and include integration tests in release packages |
| Intermittent arXiv API failures or rate limits | Apply backoff, request spacing, and persistent windows. Resume from the pending window's first page on cancellation or failure |
| Concurrent SQLite writes contend for locks | Use short transactions, WAL, a busy timeout, bounded retries, and limited background task concurrency |
| PDF layout or formulas produce poor extraction | Preserve extraction status and source labels. Explicitly fall back to the abstract when quality is poor |
| LLM cost, rate, and output drift | Use on-demand generation, hash-based caching, instance quotas, Schema validation, and prompt versioning |
| Preview credentials leak or SSRF occurs | Use an exact host allowlist for Base URLs, HTTPS, request-body redaction, URLs free of credentials, private network address blocking, and secret scan tests |
| Username-based legacy identities can be impersonated | Claim legacy accounts with `(issuer, subject)`, authenticate production deployments through a trusted proxy, and use strong random session secrets |

## Definition of Done

Before completing a feature, pass fmt, clippy, unit tests, and integration tests. Provide upgrade tests for database changes, verify the UI at target viewports, make logs and errors diagnosable, and update documentation and configuration examples. Operations that affect user data need tests for repeated execution, rollback on failure, and backup and restore. The acceptance criteria contain the full release gates, and the workflow contains the operating steps.

## Upstream Baseline

The baseline document lists features and data layout at the pinned version and compares migration behavior. [Upstream baseline](reference/UPSTREAM_BASELINE.md)

- The upstream README describes features, the Todo list, and deployment. https://github.com/karpathy/arxiv-sanity-lite/blob/d7a303b410b0246fbd19087e37f1885f7ca8a9dc/README.md
- The current Web routes, tags, search, and SVM behavior come from serve.py. https://github.com/karpathy/arxiv-sanity-lite/blob/d7a303b410b0246fbd19087e37f1885f7ca8a9dc/serve.py
- The SqliteDict layout and pickle feature artifacts come from aslite/db.py. https://github.com/karpathy/arxiv-sanity-lite/blob/d7a303b410b0246fbd19087e37f1885f7ca8a9dc/aslite/db.py
- The original TF-IDF parameters come from compute.py. https://github.com/karpathy/arxiv-sanity-lite/blob/d7a303b410b0246fbd19087e37f1885f7ca8a9dc/compute.py
- The arXiv update behavior comes from arxiv_daemon.py. https://github.com/karpathy/arxiv-sanity-lite/blob/d7a303b410b0246fbd19087e37f1885f7ca8a9dc/arxiv_daemon.py
