# ADR-0003 — arXiv API Ingestion Constraints

[简体中文](../zh-CN/adr/0003-arxiv-ingest-constraints.md)

- Status — Accepted (phase 0)
- Date — 2026-12-10

## Context

The development plan requires the HTTPS Atom API, descending `lastUpdatedDate` order, a single connection, at least 3 seconds between requests, `Retry-After` handling, idempotent upserts for deduplication, and an explicit time range for historical backfills. Phase 0 needs live requests to verify pagination and window behavior.

## Decision

- Use a single connection to `https://export.arxiv.org/api/query` only. The minimum request interval is the greater of `ARXIV_MIN_INTERVAL_MS` and 3000 milliseconds. The default is 3000 milliseconds.
- The `Fetch` lock covers each entire incremental or backfill run. When a run needs outbound requests, it waits one full minimum interval after acquiring the lock before sending the first request. Later requests are throttled using their actual send times. This cancellable wait also covers handoff from a process that has just released the lock. A run with no pending time range completes immediately.
- Configure the production client with `redirect::Policy::none()` and `reqwest::retry::never()` so the ingestion layer controls throttling and retries. Keep the prototype's 120-second timeout per attempt, from connecting through reading the full response body. Timeouts use the transport-error backoff, and 3xx responses end the run with `arxiv_request_failed`.
- **Disallow deep pagination.** In phase 0, `start >= 10000` consistently returned HTTP 500. Both incremental runs and historical backfills must use explicit time windows, with a maximum `start` of 9000 within a window.
- Window queries use `(cat:... OR cat:...) AND lastUpdatedDate:[YYYYMMDDHHMM TO YYYYMMDDHHMM]` with URL-encoded parameters and `sortBy=lastUpdatedDate&sortOrder=descending`. Production requests 1,000 entries per page. The dataset-building prototype keeps a configurable page size with a limit of 2,000 entries.
- `arxide fetch` keys incremental watermarks by `arxiv:cat:` followed by the comma-separated canonical category set. Incremental states are `running`, `idle`, `failed`, and `cancelled`. The initial range covers the last 7 days up to the current whole UTC minute. Subsequent runs catch up to a fixed upper bound for that run. Save the actual bounds of an unfinished window and restart at its first page on the next run. Providing both `--from` and `--to` performs a backfill for a half-open range at whole-minute UTC precision, independently of the incremental watermark. [Window and state contract](../DEVELOPMENT_PLAN.md#incremental-windows-and-historical-backfill)
- Adjacent windows re-read the preceding minute, clamped to `from` for backfills. Filter locally by Atom `updated` and advance pagination by the original upstream entry count. `itemsPerPage` corresponds to the requested `max_results`. Duplicate canonical arXiv IDs within a window are a pagination inconsistency. If a valid first page reports more than 10,000 entries, bisect the logical window on a whole-minute boundary and start at the first page of the earlier subwindow. Incremental runs commit each completed, actually paginated subwindow's watermark before continuing to the later subwindow. Re-reading or rerunning a window compares `(version, updated)` for each arXiv ID. [Window subdivision and pagination checks](../DEVELOPMENT_PLAN.md#window-splitting-and-pagination-validation)
- Retry a page at most three times after the first request. For HTTP 429, calculate the wait from `Retry-After` seconds or an HTTP date. Round future waits up to whole seconds and treat past dates as zero seconds. A missing or unparseable value uses 30 seconds. A wait above 300 seconds ends the run with exit code `1` and reports `retry_after_too_long` and the wait in seconds. Use 5-, 15-, and 45-second backoffs for 5xx and transport errors. Rate-limit waits, backoff, and network I/O respond to Ctrl+C or Unix `SIGTERM`. Once any short SQLite transaction already in progress finishes, exit `130`. [Cancellation contract](../DEVELOPMENT_PLAN.md#fetch-cancellation-and-recovery)
- Emit one versioned JSON report at the end of a run. Runtime failures such as oversized windows, XML or entry errors, and pagination inconsistencies report `failed` and exit `1`. If the clock is behind the saved pending upper bound, end the run with `clock_before_pending_window` and preserve the window boundaries. [Ingestion CLI reports and exit codes](../DEVELOPMENT_PLAN.md#fetch-cli-report-and-exit-codes)
- Parse Atom dates as RFC3339 and convert them to UTC. Parse IDs from the complete path after `/abs/` and strip the version suffix. Support four- and five-digit IDs and legacy IDs that contain a slash. Abstract and PDF links both use canonical HTTPS URLs with the `v<version>` suffix, matching the phase 2 importer. Validate each paper entry before filtering or writing its page. [Atom entry validation](../DEVELOPMENT_PLAN.md#atom-entry-validation)
- Phase 3 adds the prototype-tested quick-xml 0.42 to the root package for event-based Atom parsing. Decode entity references (`Event::GeneralRef`) using the five predefined entities and numeric character references. HTTPS requests use the asynchronous reqwest 0.13 client selected in ADR-0001. [Runtime and HTTP dependencies](0001-runtime-web-stack.md)

## Alternatives

- **Unbounded `start` pagination** failed in live tests.
- **`submittedDate` windows** work, while `lastUpdatedDate` windows better match incremental ingestion semantics. Use `lastUpdatedDate`.
- **DOM parsing with roxmltree** is viable at a higher memory cost.

## Consequences

- The number of windows limits backfill throughput. The six categories together yield approximately 3,000–5,000 papers per week.
- If a one-minute logical window still exceeds the limit, report the actual failing query range and preserve the completed incremental watermark and pending boundaries.

## Verification

The prototype ran through `spikes/src/bin/dataset_build.rs`.

- `start=10000&max_results=2000`, `start=10000&max_results=100`, and `start=20000&max_results=100` all returned HTTP 500. Both `lastUpdatedDate` and `submittedDate` range queries returned 200.
- The 30,000-paper corpus took 9 windows and 18 requests, with SHA-256 `dbce16a3581adcfbbeae70db28453467dbae513b175446db1840748815ac5ced`.
- The 100,000-paper corpus took 31 windows and 65 requests, with SHA-256 `0134544164eca499bd934167bdfffb3a1ab4d2eb64861265c2d1cd229166bb1b`.
- Corpus records contain canonical IDs, versions, titles, abstracts, author order, categories, primary categories, UTC times, and canonical `abs` and `pdf` links. Whitespace is collapsed in titles and abstracts.

Phase 3 used a mock transport and test clock to verify pagination, 429 handling, `Retry-After`, cancellation, and pending-window recovery. Live connectivity checks follow arXiv's request intervals.

Supplemental probes all used `max_results=1000`. A query for two known papers at `start=1` returned `totalResults=2`, `startIndex=1`, `itemsPerPage=1000`, and one `entry`. A historical minute window with no matches at `start=0` returned `totalResults=0`, `startIndex=0`, `itemsPerPage=1000`, and zero `entry` elements. [arXiv API manual](https://info.arxiv.org/help/api/user-manual.html)
