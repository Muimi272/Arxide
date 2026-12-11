# ADR-0002 — SQLite Build and FTS5 Search

[简体中文](../zh-CN/adr/0002-sqlite-fts5.md)

- Status — Accepted (phase 0)
- Date — 2026-12-10

## Context

AC-003 requires an FTS5 inverted index covering titles, authors, abstracts, and categories, with support for multiple terms, phrases, prefixes, and BM25 ranking. Queries must bind parameters and use the FTS5 index in the execution plan. The index must support auditing and rebuilding. The risk register identifies missing FTS5 build options in deployment environments as a concern.

## Decision

- Use the `bundled` feature of rusqlite 0.43. libsqlite3-sys compiles the pinned SQLite version supplied with the crate.
- Use a standalone FTS5 virtual table, `paper_fts`, with internally stored content. Set `rowid` to `papers.paper_id`. Its columns are `title`, `authors`, `abstract`, and `categories`. The abstract column matches `papers.abstract`. Concatenate authors in `paper_authors.position` order and categories in code order.
- Use the tokenizer `unicode61 remove_diacritics 2` and the prefix index setting `prefix = '2 3'`.
- Use BM25 weights `8.0`, `4.0`, `1.0`, and `2.0` in column order. Paginate by ascending `bm25()`, descending `updated_at`, then descending `paper_id`.
- Limit user input to 256 characters and return HTTP 400 for longer queries. The application compiler wraps each term or phrase in double quotes, doubles embedded quotes, converts a trailing `*` into a prefix query, joins terms with `AND`, and supplies the resulting expression as a bound parameter. This treats FTS operators such as `OR`, `NEAR`, `^`, and `title:` as literals and prevents injection.
- When a paper, author, or category changes, `DELETE` and then `INSERT` the corresponding FTS document in the same transaction. Assemble document text in Rust to avoid relying on the implicit ordering of `group_concat`.
- Audit row counts, missing and extra rows, and per-row content against the source tables inside a write transaction that rolls back. The audit also runs `INSERT INTO paper_fts(paper_fts) VALUES('integrity-check')`. Full and single-paper rebuilds rewrite and verify the corresponding data within one transaction each. The index CLI contract specifies JSON reports and exit codes. [Index audit and rebuild](../DEVELOPMENT_PLAN.md#index-audit-and-rebuild)
- Phase 3 adds a non-unique index for author lookups by `(display_name, search_name)` in a new migration. Author reuse still selects the earliest matching `author_id`. Large imports can use the index to find candidate rows.
- Git enforces LF for SQL migration files. For upgrades from databases initialized from older Windows CRLF checkouts, versions 1 through 3 accept the known LF and CRLF checksums of the published files. SQLite retains existing checksum records verbatim. Version 4 onward verifies the raw file bytes.

## Alternatives

- **Contentless FTS5** prevents reading back document content directly for audits.
- **External-content FTS5** requires complex maintenance triggers because content spans multiple tables.
- **System SQLite** leaves FTS5 build options outside the project's control.

## Consequences

- Storage is about 222 MB for 30,000 papers, including relational tables, and about 857 MB for 100,000 papers. Account for disk capacity and WAL checkpoint policy.
- A full rebuild in Rust takes about 8.4 seconds for 30,000 papers and 62 seconds for 100,000 papers. These results are acceptable, and phase 3 should switch to batched writes.
- Sorting requires a temporary B-tree (`USE TEMP B-TREE FOR ORDER BY`) because the query combines BM25 with additional sort keys.

## Verification

The prototype `spikes/src/bin/fts5_spike.rs` used the 30,000-paper `corpus-30k.jsonl` dataset.

- `PRAGMA compile_options` included `ENABLE_FTS5`, `ENABLE_FTS3`, and `ENABLE_FTS3_PARENTHESIS`.
- Importing papers, authors, categories, and FTS documents took 5.46 seconds.
- The prototype ran 10 in-process queries with warm caches and 20 repetitions per query. The highest p95 was 11.0 ms for `diffusion model*`. The remaining p95 values were 0.24–10.8 ms, with a threshold of 300 ms.
- Time-sorted pagination had a p95 of 0.015 ms, and the three detail queries had a p95 of 0.009 ms.
- `EXPLAIN QUERY PLAN` reported `SCAN paper_fts VIRTUAL TABLE INDEX 0:M4` for search, `SCAN papers USING INDEX papers_updated_idx` for the time query, and `SEARCH papers USING INDEX sqlite_autoindex_papers_1 (arxiv_id=?)` for paper details.
- Empty input, whitespace, unclosed quotes, `" OR 1=1 --`, `title:foo OR bar`, `NEAR(a b)`, `^start`, `***`, and overlong queries were all compiled to literals or rejected. The checks found zero errors and zero injections.
- After deliberately deleting a row, the audit reported `missing_in_fts = 1`, which returned to zero after rebuild. `integrity-check` passed. Deleting a paper removed its rows in `paper_authors` through cascading deletion, leaving 0 rows.
- The 100,000-paper corpus took 40.25 seconds to import and about 857 MB of database space. The 10 queries had p95 values of 1.59–94.0 ms. Time-sorted pagination had a p95 of 0.01 ms, and details had a p95 of 0.02 ms. After audit and rebuild, `missing_in_fts = 0` and `content_mismatch = 0`.

Phase 3 formal benchmarks cover the remaining checks for latency at 2 vCPU and 4 GiB, WAL checkpoint policy, and index size after sustained writes.
