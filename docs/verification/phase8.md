# Phase 8 independent verification and release record

[简体中文](../zh-CN/verification/phase8.md)

On 2026-12-11 UTC, release candidate `0.1.0-rc.1` was frozen at `6dfb09595bed570ae392c195c680557c71cecc39` with SQLite schema v7. Subagents implemented fixes and repeated the browser and performance checks. The lead agent resolved findings, froze the source, verified the native packages, and ran the migration and recovery drills. The candidate passed engineering acceptance for this round. The results below reflect the state at the time of the freeze. [Machine-readable evidence](phase8.json) · [Release record and follow-up verification](../RELEASE_RECORD.md)

## Build and packaging

| Platform | Toolchain | Workspace tests | ZIP SHA-256 |
| --- | --- | ---: | --- |
| Windows x64 MSVC | Rust 1.99.1 | 143 | `d90c56bf13323a97a94704bb555477831531c817deaf8b914a92576a3402c0e8` |
| Linux x64 GNU | Rust 1.100.1 | 145 | `417fed29b80086dcd14f024f8541508215d8707c3232ac7e22eedcec7cf8250e` |

Both platforms passed `cargo fmt --all -- --check`, `cargo build --workspace --locked`, `cargo clippy --workspace --locked --all-targets -- -D warnings`, `cargo test --workspace --locked`, and six Python packaging unit tests from the frozen source. Independent package verification checked the ZIP and per-file checksums, version, seven migrations, embedded fonts, and CycloneDX 1.6 SBOM. Every dependency edge matched `cargo tree` for the native target. Windows had 236 dependencies and 545 Cargo edges. Linux had 237 dependencies and 550 Cargo edges. The archive verifier normalized Windows text to LF when comparing it with source and used the original bytes to verify ZIPs, file manifests, and migrations. [Operations and packaging commands](../OPERATIONS.md#build-and-verify-a-release) · [Machine-readable evidence](phase8.json)

Earlier candidates needed fixes for Cargo native target selection, skip-link keyboard navigation in WebKit, and extra SBOM edges from workspace features. The earlier SBOM reported 12 extra dependency edges on Windows and 14 on Linux. Before the WebKit fix, the first Tab skipped the skip link at all four default viewports. In the final Windows package, `Tab → Enter → Tab` moved focus to the link, the main content, and the search field in all eight Chromium and WebKit viewport combinations. [Machine-readable evidence](phase8.json)

## Acceptance criteria

| Item | Status | Evidence |
| --- | --- | --- |
| AC-001 | Passed | Clean-source checks passed on both platforms. The final native packages migrated empty databases and passed `--check` and FTS audits. Readiness and core pages worked with SMTP and the renderer unconfigured. |
| AC-002, AC-102 | Passed | Both platforms tested migration to v7 from an empty database and from v1 through v7, preserving earlier checksums and fixture data. Dry runs, imports, and idempotent reruns reconciled for both valid and anomalous legacy database fixtures. Fault injection, FTS and feature rebuilds, and snapshot recovery are documented below. |
| AC-003, AC-004 | Passed | FTS queries, query plans, audit, rebuild, and rollback tests passed. Across 13 recommendation sets from a fixed 300-paper reference corpus, minimum Spearman correlation was 1.000000 and mean Top 20 Jaccard was 1.000000. |
| AC-005 jobs and output | Passed | Provider mocks in both modes covered success, missing keys, 401/403, 429, 5xx, timeouts, invalid JSON, duplicate requests, cancellation, leases, and PDF fallback. Benchmarks and browser tests repeated the core workflows with LLM disabled. |
| AC-005 strict Schema with a live model | Pending | Reference model test credentials were unavailable in this environment during the run. |
| AC-005 human quality review (criterion at freeze) | Pending | `arxide-rc-eval-v1` fixed 210 classification samples and 108 faithfulness samples. The human annotation and blinded review sheets were empty at the freeze. [Current AC-005](../ACCEPTANCE_CRITERIA.md#ac-005-llm-ai-reading-and-classification) |
| AC-006 | Passed | Chromium 159 and WebKit 27.2 ran at four viewport sizes and covered search, filtering, pagination, tags, paper details, and AI reading status. At 200% native Chromium zoom, the effective width was 640 CSS px and the tested pages had no horizontal overflow. SHA-256 checks passed for 61 screenshots and 8 were inspected visually. |
| AC-007, AC-008 | Passed | HTTPS sessions through a synthetic proxy, identity isolation, CSRF, restarts across both modes, credentials, and status regression checks passed. RustSec reported zero known vulnerabilities and lists `ttf-parser` 0.25.1 as unmaintained under `RUSTSEC-2026-0192`. Gitleaks reported zero Phase 8 findings. Two findings in the full history referred to the same verified invalid-key unit test fixture. |
| AC-101, AC-103, AC-104 | Passed | Fetching, incremental checkpoints, backfills, cancellation, sorting, filtering, profile, and statistics regression checks passed. The full Linux suite covered cancellation in a real process. |
| AC-201, AC-202 | Passed | The final package generated two local email previews of 20 papers each and no duplicate queue entries. Synthetic SMTP responses and a test renderer covered failures, retries, and leases. Browser tests verified cached thumbnails again. Phase 7 retains evidence from actual Poppler rendering. |

Preview defaults to a 45-second outbound timeout and a 60-second total request timeout. An HTTP mock with shorter timeouts verified that the same preview advance request returned 504 and `result_unknown`. The candidate on GitHub defaults to email and thumbnails disabled. The release record is where live model results and production deployment settings are documented. [Acceptance criteria](../ACCEPTANCE_CRITERIA.md) · [Phase 6](phase6.md) · [Phase 7](phase7.md)

## Performance and capacity

The tests ran under Ubuntu 24.04.5 on WSL2 with NVMe SSD storage and cgroup v2 limits of 2 CPUs and 4 GiB of memory. Both corpus checksums matched ADR-0010. Each fixed HTTP request had 3 warmups and 20 timed runs. `cmp` and SHA-256 verified that the tested `6402b77` Linux binary was byte-for-byte identical to the binary in the final Linux package. The SQLite 3.54.1 build linked into the release was used to verify the query plans for all keyword, pagination, paper detail, and AI status queries. [Benchmark contract](../adr/0010-benchmarks.md) · [Measurements and query plans](phase8.json)

| Metric | 30,000 papers | 100,000 papers | Threshold |
| --- | ---: | ---: | --- |
| Highest HTTP p95 among 10 fixed keyword queries | 8.411 ms | 21.221 ms | ≤ 300 ms |
| Highest HTTP p95 on pages 1, 2, and 100 sorted by time | — | 1.752 ms | ≤ 150 ms |
| Paper detail HTTP p95 | — | 0.390 ms | ≤ 100 ms |
| TF-IDF build time and peak RSS | 3.041 s / 340,708 KiB | 11.303 s / 797,660 KiB | 30k ≤ 60 s / 1.5 GiB |
| Single-tag SVM time from artifact loading through ranking and peak RSS | 0.134 s / 33,236 KiB | 0.708 s / 91,392 KiB | 30k ≤ 10 s / 1.5 GiB |
| HTTP p95 for backend submission, backend status GET, and preview status GET | 0.479 / 0.277 / 0.300 ms | — | ≤ 500 ms |

The 100k concurrency drill completed 100 reads and 40 tag writes with 20 reader tasks and 2 writer tasks. Every tag association matched, HTTP 5xx responses totaled zero, and SQLite integrity and foreign-key checks passed. AI latency tests used synthetic settings. All 23 backend jobs were persisted and processed asynchronously by the worker. The worker rejected the test address before making an outbound request. Database snapshots taken before and after querying the two status endpoints matched. Verify live model response times in the deployment environment. [Machine-readable evidence](phase8.json)

## Migration and rollback drills

- The valid and anomalous legacy database fixtures each imported 10 papers and reported 0 and 19 source issues, respectively. Both dry runs made zero writes, actual imports reconciled, and reruns were idempotent. FTS and TF-IDF were rebuilt from the imported databases. The 30k and 100k benchmark databases also passed audit and a feature build using the production path. [Machine-readable evidence](phase8.json)
- Windows and Linux each injected a transaction failure at record 502. The first committed batch was preserved and the second batch rolled back in full. SQLite Backup API snapshots included committed WAL changes. After restoring to separate directories and rerunning the import, both platforms had 505 papers with corresponding FTS rows and passed integrity and foreign-key checks. Both snapshots and their checksums were archived. [Machine-readable evidence](phase8.json)
- The Linux upgrade started with the Phase 5 binary and checked application data, corpus generation, and earlier migration checksums from v5 to v7. The older build rejected the upgraded database. After restoring the v5 snapshot, its `--check`, FTS audit, and feature rebuild passed. The snapshot SHA-256 is `8a47c5544b13cb0329e1fdfcb0a42604d46e2187f1807ebdc2f2fdc76bbf49dc`. [Machine-readable evidence](phase8.json)

The drills used isolated directories with synthetic data and the candidate packages. For an existing instance, record the final source database snapshot, reconciliation of writes after cutover, deployment key references, and the on-call owner during the actual deployment. [Release, migration, and rollback template](../RELEASE_RECORD.md)

## Evidence locations

The archive at `%LOCALAPPDATA%/Arxide/verification/phase8-6dfb095/` contains both platforms' ZIPs and sidecars, frozen source and Git bundle, command scripts, build and scan logs, migration snapshots, browser reports, and screenshots. Original performance reports are in the sibling directory `phase8-6402b77/performance/`. Samples and earlier review sheets are in `quality-arxide-rc-eval-v1/`. `phase8-6dfb095/evidence.sha256` lists relative paths and SHA-256 hashes for the original verification files. [Public machine-readable evidence](phase8.json)
