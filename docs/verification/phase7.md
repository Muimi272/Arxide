# Phase 7 independent verification

[简体中文](../zh-CN/verification/phase7.md)

On 2026-12-11 UTC, the candidate was commit `031f2f0d52638cdaaab1aa7f72513bd808bc9750` with schema v7. Subagents implemented the changes. The lead agent resolved SMTP retry behavior and PDF limits and repeated verification from the frozen source archive. [Machine-readable report](phase7.json)

| Acceptance item | Observed results |
| --- | --- |
| Windows x64 and reference Linux x64 | Formatting, locked builds, Clippy, workspace tests, empty-database migration, and FTS audit passed. Windows passed 143 tests and Linux passed 145. Linux also verified executable permissions for the renderer and cancellation of the fetch process. |
| Upgrade from v6 to v7 | The Phase 6 binary wrote 72 papers and two mapped users. The candidate upgraded the database, preserving earlier migration checksums and fixture data. SQLite integrity and foreign-key checks passed. |
| AC-201 email | With SMTP unconfigured, a dry run generated two local previews of 20 papers each, using the last three full UTC days by default. It excluded tagged papers and ineligible recipients and left the database unchanged. Queueing created two jobs and repeating it created zero. Tests passed for retrying specific jobs, protecting sent jobs, converting earlier `smtp_rejected` outcomes to `unknown`, lease recovery with a fake sender, and confirmation on the final `250` reply. |
| AC-202 thumbnails | Poppler 24.02.0 rendered `1706.03762v1` to a 248×320 PNG of 30,162 bytes. A corrupt cache entry returned 404 while the paper text remained readable. Clearing the entry allowed a new job to be queued. A test double launched as a real subprocess verified fixed arguments and a sanitized inherited environment. Retests covered 0, 1, 40, and 41 pages, invalid documents, render failures and timeouts, lease recovery, and public image reads across LLM modes. |
| Observability and optional settings | Readiness and four core pages worked with incomplete SMTP and renderer settings. Admin diagnostics included FTS, recommendation, AI, email, and thumbnail status. Anonymous users and regular accounts received the same 404. Diagnostic responses omitted the synthetic SMTP credentials, email addresses, and paths, and the application logs contained no synthetic credentials. |
| AC-006 browser checks | Chromium and WebKit were verified at 360, 390, 768, and 1280 px. Coverage included the email field, focus, thumbnail status, and CSRF. At 200% zoom in native Chromium, the effective width changed from 1280 to 640, and the detail, profile, and statistics pages had no horizontal overflow. |
| AC-007 scans | Gitleaks scanned the three Phase 7 commits and reported zero findings. RustSec reported zero known vulnerabilities. Advisory `RUSTSEC-2026-0192` marks `ttf-parser` 0.25.1 in the PDF dependency chain as unmaintained. |

Phase 7 passed acceptance for merge. SMTP verification used local previews, synthetic responses, and a fake sender. The archive at `%LOCALAPPDATA%/Arxide/verification/phase7-031f2f0/` contains the frozen source, verification scripts, logs, reports, 9 screenshots, and `evidence.sha256`.
