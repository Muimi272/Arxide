# ADR-0012 — Legacy Export Package and Import Contract

[简体中文](../zh-CN/adr/0012-legacy-export-import.md)

- Status — Accepted (phase 2)
- Date — 2026-12-10

## Context

Phase 2 migrates papers, tags, email addresses, and last-active times from the upstream `papers.db` and `dict.db` into Arxide's relational tables under AC-102. The deployment is new and has no real legacy instance copy, so the legacy databases are generated locally from synthetic data. `cargo test --workspace --locked` must run without Python. [AC-102](../ACCEPTANCE_CRITERIA.md)

Define the byte-level export format, which the importer verifies using SHA-256 over the raw bytes, and the input format for legacy account claims. Define batch boundaries and error behavior so a failure after a committed batch can be reproduced deterministically.

## Decision

### Tools and Directories

- `tools/legacy/make_legacy_db.py` is an offline generator. It uses CPython 3.9.13 and `sqlitedict==1.7.0` to write `papers.db` (`papers`, `metas`) and `dict.db` (`tags`, `email`, `last_active`) in the format of the pinned upstream commit. `papers` and `tags` values use zlib-compressed pickle. Other values use plain pickle. Write both databases only to temporary test directories and keep them out of the repository.
- `tools/legacy/export_legacy.py` is a read-only exporter. It opens legacy databases with the standard library's `sqlite3` in `mode=ro` and writes the export package.
- `tools/legacy/expected_report.py` calculates expected reconciliation results independently from the export package and mapping file, without reusing the Rust implementation.
- `tools/legacy/regen_fixtures.py` regenerates the legacy databases and export packages in a temporary directory. It supports `--check` by default or `--write`, and compares regenerated files byte for byte with the repository fixtures.
- Track `tests/fixtures/legacy/{input,baseline,anomalies}/`, with synthetic inputs, export packages, test identity mappings, and expected reconciliation results. Keep real exports, account mappings, and snapshots in controlled directories.

### Export Package Format

The directory contains `papers.jsonl`, `users.jsonl`, `export_issues.jsonl`, and `manifest.json`. JSONL is UTF-8 without a BOM, with LF line endings, one compact JSON object per line, and a final newline. Empty files have 0 bytes. `manifest.json` has `format_version` 1, and `files` lists exactly the three JSONL files above. Each entry records `name`, `records` (line count), and `sha256` of the raw file bytes.

`papers.jsonl` contains `arxiv_id` (canonical ID without the version), `legacy_key`, `version`, `title`, `abstract`, `submitted_at`, `updated_at`, `abs_url`, `pdf_url`, `authors` (in their original order), and `categories` (with `code` and `is_primary`). Records are unique and sorted by `arxiv_id`.

`users.jsonl` contains `legacy_username`, nullable `email`, nullable `last_active_at`, and `tags`, each with a `name` and `papers`. Legacy account names are the union of keys from `tags`, `email`, and `last_active`. The `papers` list contains canonical IDs and keeps the original key when parsing fails.

`export_issues.jsonl` contains `kind`, `source`, `key`, and `detail`. The exporter uses fixed, deterministic `detail` text that excludes raw exception messages and paths. In v1, allowed `kind` values are `corrupt_record`, `invalid_record`, `key_mismatch`, `version_mismatch`, `time_mismatch`, `missing_meta`, `orphan_meta`, `orphan_favorite`, `duplicate_canonical_id`, and `duplicate_category`. Allowed `source` values are `papers`, `metas`, `tags`, `email`, and `last_active`.

Derive the canonical ID from the part of the record's `/abs/` link after `/abs/`, stripping its `v<数字>` suffix, where `数字` is the version number. Parse `updated` and `published` into UTC `updated_at` and `submitted_at`. When the legacy key or `_id` disagrees with the link, use the link and record `key_mismatch`. When the legacy timestamp disagrees with `updated`, record `time_mismatch`. When two legacy keys map to the same canonical ID, keep the largest `(version, updated_at)` pair, breaking ties by the lexicographically smallest legacy key, and record `duplicate_canonical_id`. Construct `abs_url` and `pdf_url` as `https://arxiv.org/{abs,pdf}/{arxiv_id}v{version}`. Exclude the legacy `features.p` from exports.

### Identity Mapping

`--identity-map <文件>` takes a UTF-8 JSONL file. Each line contains nonempty strings `legacy_username`, `issuer`, and `subject` corresponding to the identity used by proxy authentication. Omitting the option uses an empty mapping and imports only papers and public metadata.

The same preflight runs for dry runs and actual imports. It rejects empty fields, duplicate `legacy_username` values, duplicate target `(issuer, subject)` pairs, references to nonexistent legacy accounts, attempts to rebind claimed accounts to a different identity, and attempts to use an identity already claimed by another legacy account. Any of these conditions fails before writes begin.

### Target Database Changes

Migration `0003_legacy_account_claims.sql` adds `legacy_account_claims` with a unique `legacy_username`, a unique `user_id` referencing `users`, and `claimed_at`. It records the binding from legacy username to target `user_id`. On reruns, reuse the binding and skip personal data already migrated. Preflight rejects rebinding.

The first import can reuse the `user_id` of an existing target `(issuer, subject)`. Keep existing `username` and nonempty `email` values, filling only empty values. Use the greater `last_active_at` value and merge tags and favorites by their unique keys.

### Batches and Error Handling

- Dry runs and actual imports both preflight the full package. Verify the version, required files, SHA-256 of raw bytes, record counts, JSONL structure and field values, and identity mapping. Invalid format, hashes, record counts, or mapping return `validation_error` (exit code 2) with zero committed batches. Migration and locking errors in the target database retain the existing CLI exit codes (5 and 4, respectively).
- Import papers in `papers.jsonl` line order, with one transaction per batch of 500 records. The final batch may contain fewer than 500. If the target already has an equal or newer `(version, updated_at)`, skip writing the record while retaining its original batch position. Skip the write transaction when the whole batch has no changes.
- Each batch that needs writes uses the shared corpus transaction also used by subsequent ingestion. The transaction updates papers, relationships, FTS, and corpus generation atomically. `Db::write_if_changed` leaves the generation unchanged if rechecking inside the transaction confirms the batch has no changes.
- After all paper batches complete, process accounts in `users.jsonl` line order. Write each pending account claim and all its personal data in one transaction.
- Reconcile source data issues from `export_issues.jsonl`, unmapped accounts (`skipped_unmapped`), and orphaned favorites individually, then continue. A completed import exits with 0. An orphaned favorite refers to a paper absent from both the target database and the current import's `papers.jsonl`. Dry runs and actual imports use the same definition.
- SQLite or file I/O failures during import exit with 1. The current transaction rolls back and committed batches are retained. The report identifies the failing file, batch number, line range (starting at 1), and committed batch count. After repair, rerun the same package. Papers already applied and users already claimed are skipped.

### Dry Run

A dry run opens the target through `Db::open_read_only`, with write entry points returning errors, and emits the same reconciliation report structure as an actual import. Predicted inserts, updates, skips, difference counts, tag and favorite counts, and account claim actions match the actual import. Differences are limited to commit-dependent fields `papers.batches[].committed`, `papers.committed_batches`, `users.transactions_committed`, `corpus_generation.after`, and `corpus_generation.batches_committed`. For users without a row yet, `claims[].user_id` is `null` during a dry run.

### Reconciliation Report

`db import` emits only the report on stdout and sends structured logs to stderr. The report contains `package` and `papers`, with counts of legacy papers, inserts, updates, identical skips, and skips for newer target records. The `papers` object also includes differences in IDs, versions, times, authors, and categories, the batch list, and the count of committed batches. `users` has mapped and unmapped counts, claim details, and the `skipped_unmapped` list and counts. The other fields are `tags`, `favorites` (including orphan details), `emails`, `source_issues` (counts by `kind`), `corpus_generation`, and `failure`. Omit environment-dependent fields such as paths and timestamps to allow field-by-field comparison with expected results.

### Fixtures and Reproducibility

`.gitattributes` pins `text eol=lf` for `tests/fixtures/legacy/**`, ensuring that the checked-out bytes match the SHA-256 in the manifest. The baseline scenario has an empty `export_issues.jsonl`. The anomalies scenario covers every issue type. `cargo test --workspace --locked` reads the fixtures directly and tests the importer using temporary SQLite databases without Python.

### Backup and Restore

Use the SQLite operations workflow in section 7 of WORKFLOW. Snapshot with `sqlite3.Connection.backup()`, record SHA-256, restore to a new directory, run `arxide db migrate --check`, and verify the pre-import data, foreign keys, FTS, and corpus generation before importing again. The existing commands cover this process. [WORKFLOW](../WORKFLOW.md)

## Alternatives

- **Read the legacy pickle databases in Rust.** This would require rewriting pickle and zlib parsing and handling arbitrary legacy objects, with more risk than the read-only Python exporter in the reference environment.
- **Write to the target database directly from the exporter.** This would prevent zero-write dry runs, make the required batch boundaries unavailable, and prevent validating the whole package before import.
- **Import the whole package in one transaction.** Every failure would roll back the entire import, making a failure after an already committed batch impossible to reproduce in a backup and recovery drill.
- **Commit legacy databases as pickle-derived fixtures.** Pickle can execute code, and the baseline excludes these databases. Track the export packages and generator.

## Consequences

- The export package and mapping file are long-term contracts. Any field change must increment `format_version` and update the Rust importer, Python exporter, and fixtures together.
- The importer strictly verifies canonical IDs, URLs, uniqueness, and types. Format drift surfaces during preflight with exit code 2, before any partial writes occur.
- The batch size is fixed at 500. Fixtures and failure drills both depend on that default.

## Verification

- `cargo test --workspace --locked` runs `legacy_import` to cover zero-write dry runs, reports and database state for baseline and anomaly scenarios, idempotent reruns, omitted mappings, follow-up imports, merges into existing identities, preflight checks for mapping conflicts and tampering, and runtime rollback. `legacy_import_cli` uses 502 valid new papers and a `BEFORE INSERT ON papers` trigger to reproduce a second-batch failure, recovery, and an idempotent rerun.
- `tools/legacy/regen_fixtures.py --check` regenerates the legacy databases and export packages and compares them byte for byte.
- Phase 2 also follows section 7 of WORKFLOW for a snapshot recovery drill and records the results.
