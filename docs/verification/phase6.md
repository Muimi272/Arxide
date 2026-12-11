# Phase 6 independent verification

[简体中文](../zh-CN/verification/phase6.md)

On 2026-12-11 UTC, the candidate was commit `c36503b66c3f15574aadd8394c13aaec44e613cb` with schema v6. Subagents implemented the changes. The lead agent froze, reviewed, and verified the candidate. AI reading used prompt v1, Schema v1, topic table v1, and adapter ID `openai_chat_completions`. [Machine-readable report](phase6.json)

| Acceptance item | Observed results |
| --- | --- |
| Windows x64 and reference Linux x64 | Clean source passed formatting, locked builds, Clippy, workspace tests, migration, and FTS audit on both platforms. Windows passed 134 tests and Linux passed 135. Linux also covered cancellation in a real process. |
| Upgrade from v5 to v6 | The Phase 5 binary initialized a database with 10 synthetic legacy papers and seeded placeholder AI rows. The upgrade preserved earlier migration checksums, papers, FTS rows, tags, encrypted settings, jobs, and topic corrections. Foreign-key and integrity checks passed. |
| Queue and public HTTP endpoints | In-process provider, PDF, and DNS test doubles covered missing keys, invalid authentication, 429 and 5xx responses, timeouts, invalid output, quotas, duplicate operations, explicit cancellation, and cross-user isolation. Dispatch and result persistence checks blocked stale attempts after their leases expired. |
| Both modes and credentials | Chromium and WebKit ran at four viewports each. Coverage included admin and regular user permissions, CSRF, advancing a job in the UI, empty keys, credential clearing on reload, live input validation, authentication failures that stop retries and rate-limit waits using browser response fixtures, and restarts from backend to preview and back on the same database. Fields used independent nonces, and ciphertext persisted across modes. Canary scans covered responses, HTML, browser storage, application logs, and SQLite. |
| Dependencies and sensitive values | Gitleaks reported zero findings and RustSec reported zero known vulnerabilities. `RUSTSEC-2026-0192` lists `ttf-parser` 0.25.1 in the production PDF dependency chain as unmaintained. |

The archive at `%LOCALAPPDATA%/Arxide/verification/phase6-c36503b/` contains the full commands, platform logs, 20 screenshots, and checksums. Browser tests used response fixtures for rate limiting and successful result rendering. Server request, recovery, and status behavior were tested through real HTTP routes with in-process test doubles.

The Phase 6 implementation passed independent acceptance for merge. At the end of the phase, strict Schema verification with the live reference model and the human quality review required at that time were both pending. [Follow-up verification](ac005-live-prompt-v2.md) · [Current AC-005](../ACCEPTANCE_CRITERIA.md#ac-005-llm-ai-reading-and-classification)
