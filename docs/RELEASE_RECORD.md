# Arxide release, migration, and rollback record

[简体中文](zh-CN/RELEASE_RECORD.md)

Arxide 0.1.0 packages, checksums, and verification results are available on the release page. The records below document the earlier engineering candidate and the template for deployment and rollback. [Arxide 0.1.0 release](https://github.com/Muimi272/Arxide/releases/tag/v0.1.0)

## Release candidate 0.1.0-rc.1

On 2026-12-11 UTC, the release candidate was frozen at commit `6dfb09595bed570ae392c195c680557c71cecc39` and passed Phase 8 engineering acceptance. It uses SQLite schema v7. Strict Schema verification with a live provider and the quality review were both pending at the freeze. [Candidate tag](https://github.com/Muimi272/Arxide/tree/v0.1.0-rc.1) · [Phase 8 verification](verification/phase8.md) · [Machine-readable evidence](verification/phase8.json)

### Candidate packages and checksums

| Platform | Toolchain | Workspace tests | ZIP SHA-256 | Binary SHA-256 |
| --- | --- | ---: | --- | --- |
| Windows x64 MSVC | Rust 1.99.1 | 143 passed | `d90c56bf13323a97a94704bb555477831531c817deaf8b914a92576a3402c0e8` | `dab0efd6eeb8e80b94fdfa6e3614672238f096ab50114527c5bf28cbcc87e2ca` |
| Linux x64 GNU | Rust 1.100.1 | 145 passed | `417fed29b80086dcd14f024f8541508215d8707c3232ac7e22eedcec7cf8250e` | `a2bcb67322385cf8f2ada27810ce8f22712ee1937469bd78939ef2777fdf0575` |

These checksums identify the native packages built from frozen source in Phase 8. Both packages passed per-file verification and checks of all seven migrations and the CycloneDX SBOM. The migration drills covered legacy imports, rollback after a batch failure, recovery from a consistent SQLite snapshot, an upgrade from v5 to v7, and restoration to v5. [Build and verify a release candidate](OPERATIONS.md#build-and-verify-a-release) · [Original evidence](verification/phase8.md#evidence-locations) · [Migration and rollback drills](verification/phase8.md#migration-and-rollback-drills)

### Follow-up verification of English prompt v2

Live model verification used source from the later commit `e42d4b05addab2b76bcb591b0f37f66f7cfdf1f5`. These results apply to the English prompt v2 at that commit and the recorded model pairing. [Verification report](verification/ac005-live-prompt-v2.md)

| Acceptance item | Status | Evidence |
| --- | --- | --- |
| AC-005 strict JSON Schema smoke test with a live provider | Passed (prompt v2) | All 18 AI reading results from `gpt-6.2-sol` passed local validation. Two additional requests verified enforcement of Schema enum constraints |
| AC-005 independent agent quality spot check of fixed samples | Passed (prompt v2) | All 18 samples from `arxide-rc-eval-v1` scored 4 or 5. The paper-by-paper records document two outputs with stray trailing characters and 12 topic label disagreements |

Base the production cutover on the complete acceptance record for the candidate being deployed. [AC-005](ACCEPTANCE_CRITERIA.md#ac-005-llm-ai-reading-and-classification) · [Release candidate acceptance](WORKFLOW.md#release-candidate-acceptance)

## Release, migration, and rollback template

Copy this template for each candidate or deployment and record execution times, owners, and evidence locations. Store records involving accounts, files, or keys in a controlled directory. Use redacted summaries and snapshot checksums in public reports. In the key fields, record the references and versions from the deployment secret management system. [Documentation index](README.md)

### Candidate and deployment

| Item | Record |
| --- | --- |
| Version, Git commit, and freeze time (UTC) | _____ |
| Windows x64 package location and SHA-256 | _____ |
| Linux x64 package location and SHA-256 | _____ |
| Binary version, toolchain, SBOM verification, and report location | _____ |
| SQLite build, schema version, and migration manifest | _____ |
| `EnablePreviewMode`, `LLM_ENABLED`, and enabled P2 features | _____ |
| `PREVIEW_ALLOWED_HOSTS` and live HTTPS checks | _____ |
| Trusted proxy, identity header stripping, and anonymous and signed-in checks | _____ |
| `SESSION_SECRET` recovery reference and signing key ID | _____ |
| `LLM_MASTER_KEY` recovery reference, current and historical versions, and decryption verification | _____ |
| SMTP credential recovery reference (when email is enabled) | _____ |
| Test data SHA-256, corpus and feature generations, and benchmark environment | _____ |
| Release owner, migration owner, and on-call and rollback contacts | _____ |
| Open issues, owners, and retest deadlines | _____ |
| Candidate acceptance status, release decision, and time (UTC) | _____ |

### Acceptance evidence

Use `Passed`, `Pending`, `Failed`, or `Not applicable` as the status. Verify every subcriterion for each enabled feature. Production cutover requires a pass on all P0 and P1 criteria and on the criteria for enabled P2 features. [Acceptance criteria](ACCEPTANCE_CRITERIA.md) · [Release candidate acceptance procedure](WORKFLOW.md#release-candidate-acceptance)

| Item | Status | Commands run, environment, results, and evidence |
| --- | --- | --- |
| AC-001 Locked builds, checks, startup on both platforms, and behavior with optional settings omitted | Pending | _____ |
| AC-002 Constraints, atomicity, upgrade, rollback, and artifact recovery | Pending | _____ |
| AC-003 FTS search, query plans, audit, and rebuild | Pending | _____ |
| AC-004 Reference comparison on a fixed corpus, recommendations, and artifact rebuild | Pending | _____ |
| AC-005 Jobs, PDF limits, provider mocks, and core workflows with LLM disabled | Pending | _____ |
| AC-005 Strict Schema smoke test with a live provider | Pending | _____ |
| AC-005 Independent agent quality spot check of fixed samples | Pending | _____ |
| AC-006 Chromium and WebKit, narrow screens, keyboard focus, and 200% zoom | Pending | _____ |
| AC-007 Sessions, permissions, CSRF, secret scanning, and dependency audit | Pending | _____ |
| AC-008 Both modes, credential isolation, rate limiting, and lease recovery | Pending | _____ |
| AC-101 Fetch checkpoints, backfill, retry, cancellation, and reporting | Pending | _____ |
| AC-102 Synthetic legacy database dry run, import, reconciliation, and snapshot recovery | Pending | _____ |
| AC-103 Browsing, sorting, filtering, tags, and recommendations | Pending | _____ |
| AC-104 Paper detail, statistics, profile, and About pages | Pending | _____ |
| AC-201 Email preview, queue, confirmed failures, and unknown outcomes | Pending | _____ |
| AC-202 Thumbnail rendering, caching, and job recovery | Pending | _____ |
| Full 30k/100k performance matrix and reliability with 20 readers and 2 writers | Pending | _____ |

For the strict Schema smoke test, record the public papers, provider adapter ID, model, prompt, Schema and topic table versions, and local validation results. For the independent agent spot check, record the sample version and coverage, proportion of scores of 4 or 5, language and missing-value marker checks, classification metrics and disagreements, and the evidence location and checksum for each paper. Record provider mock results in the job behavior row. [Quality spot-check procedure](WORKFLOW.md#llm-quality-sampling)

### Migration and cutover

| Item | Actions taken and evidence |
| --- | --- |
| Previous and candidate builds, their schemas, and configuration references | _____ |
| Write freeze time (UTC) and shutdown status of fetching, email, and AI jobs | _____ |
| SQLite Backup API snapshot time, location, SHA-256, and integrity and foreign-key check results | _____ |
| Both source database snapshots, checksums, export manifest, and mapping file reference for a legacy takeover | _____ |
| Existing target database snapshot, migration report, and before-and-after schema and foreign-key comparison | _____ |
| Import dry run, actual import, discrepancies, and owner | _____ |
| Reconciled papers, versions, timestamps, authors, categories, user mappings, and personal data counts | _____ |
| FTS rebuild and audit, TF-IDF rebuild, and corpus and artifact generations | _____ |
| `/health/live`, `/health/ready`, admin `/health/diagnostics`, and core workflows | _____ |
| Read-only verification and times when traffic switched, writes reopened, and background jobs resumed | _____ |

Take a consistent snapshot for the backup and retain the source database. Before switching traffic, verify the snapshot, migrations, indexes, and core workflows. Record discrepancies that need review and their owners in the table. [Snapshots and imports](WORKFLOW.md#7-sqlite-migrations-and-data-import) · [Deployment and mode changes](WORKFLOW.md#9-deployment-and-mode-switching)

### Rollback drill or execution

| Item | Actions taken and evidence |
| --- | --- |
| Trigger, decision time (UTC), and on-call owner | _____ |
| Time when new writes and background jobs stopped (UTC) | _____ |
| Consistent snapshot location, SHA-256, schema, and key recovery references for the current database | _____ |
| Read and write compatibility check for the older build, or restored pre-release snapshot and SHA-256 | _____ |
| Restore directory, instance lock check, session and LLM key versions, and verification results | _____ |
| Reconciliation and transfer of tags, email addresses, and settings added, changed, or deleted after cutover | _____ |
| Foreign-key checks, FTS checks, feature rebuild, health checks, and core read and write checks | _____ |
| Outstanding discrepancies, owners, and times when traffic and background jobs resumed (UTC) | _____ |

Restore to a separate directory and retain the original database and the snapshots needed for review. Before allowing writes, verify that the restored instance uses a schema the older build supports and reconcile user writes since cutover. [Rollback, monitoring, and incident response](WORKFLOW.md#10-rollback-monitoring-and-incident-handling)
