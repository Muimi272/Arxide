# ADR-0010 — Benchmark Data, Commands, and Performance Thresholds

[简体中文](../zh-CN/adr/0010-benchmarks.md)

- Status — Accepted (phase 0)
- Date — 2026-12-10

## Context

The development plan calls for a way to build a 30,000-paper benchmark corpus, a 100,000-paper corpus for scaling tests, and reproducible benchmark commands. Record the inputs, hardware, and thresholds for each benchmark. The acceptance criteria list performance thresholds and require phase 0 to calibrate them against prototypes and the target deployment, recording changes in this ADR. The deployment owner confirmed a reference environment with 2 vCPU, 4 GiB of RAM, and an SSD. Native results on the development machine serve as a comparison only.

## Decision

- **Thresholds.** Phase 0 keeps the existing acceptance thresholds.
- **Dataset construction.** Fetch real arXiv papers in time windows. Keep the dataset and manifest outside the repository, and track the construction commands, parameters, and SHA-256 checksums here. [ADR-0003](0003-arxiv-ingest-constraints.md)
  - 30,000 papers use `corpus-30k.jsonl` with SHA-256 `dbce16a3581adcfbbeae70db28453467dbae513b175446db1840748815ac5ced`, built from 9 windows and 18 requests.
  - 100,000 papers use `corpus-100k.jsonl` with SHA-256 `0134544164eca499bd934167bdfffb3a1ab4d2eb64861265c2d1cd229166bb1b`, built from 31 windows and 65 requests.
- **Correctness fixture.** Track `tests/fixtures/tfidf/` with 300 papers, 13 query sets, and reference output. Use it to verify vocabulary and numerical agreement. Performance measurements use the benchmark corpora.
- **Benchmark commands** use release builds, warm caches, and in-process SQLite access without HTTP.
  - Build the corpus with `cargo run --release -p arxide-spikes --bin dataset_build -- --out <path> --count 30000 --page-size 2000 --window-days 7`.
  - Measure FTS with `cargo run --release -p arxide-spikes --bin fts5_spike -- --input <corpus> --db <db> --report <json>`.
  - Measure TF-IDF and SVM with `cargo run --release -p arxide-spikes --bin tfidf_svm_spike -- --input <corpus> --tags <tags> --params <params> --stop-words <words> --reference <ref> --report <json>`.
  - Measure PDF extraction with `cargo run --release -p arxide-spikes --bin pdf_spike --features pdf`.
- **Hardware.** The development machine uses an Intel i9-14900HX with 24 cores and 32 threads, 31.7 GiB of RAM, an NVMe SSD, Windows 11, and rustc 1.99.1. The reference machine runs Linux with 2 vCPU, 4 GiB of RAM, and an SSD.
- **Calibration plan.** Retest on a Linux virtual machine with 2 vCPU and 4 GiB of RAM, putting the database and artifacts on the SSD. Retest FTS in phase 3 and TF-IDF build and SVM training in phase 5. Retest the full matrix in phase 8 and for release candidates. If measurements warrant a threshold change, record the previous value, the new value, and the reason in this ADR.

## Alternatives

- **Synthetic corpora** are quick to build, but their term distributions differ enough from real abstracts to undermine the FTS and TF-IDF measurements.
- **Downloading and committing a dataset once** would add a large amount of external content to the repository. Track instructions and checksums instead.

## Consequences

- The benchmark corpora stay outside the repository. Third parties need to fetch the data again to reproduce the benchmarks. Search results change over time, so identify each dataset version by SHA-256.
- The development machine differs substantially from the target specification. Its results serve as an upper-bound comparison. Release decisions use measurements from the target specification.

## Verification

The development machine used a release build, warm caches, and in-process queries. Each query ran 20 times and the report gives p95.

| Metric | Corpus size | Measured | Threshold |
| --- | --- | --- | --- |
| First-page keyword query (10 queries) | 30,000 | 0.24–11.0 ms | ≤ 300 ms |
| First-page keyword query (10 queries) | 100,000 | 1.59–94.0 ms | ≤ 300 ms |
| Time sorting and pagination | 100,000 | 0.01 ms | ≤ 150 ms |
| Paper detail loading | 100,000 | 0.02 ms | ≤ 100 ms |
| Full TF-IDF build | 30,000 | 3.07–3.50 s, peak 451.5 MiB | ≤ 60 s, ≤ 1.5 GiB |
| Single-tag SVM training | 30,000 | 0.21–0.31 s | ≤ 10 s, ≤ 1.5 GiB |

Importing papers, authors, categories, and FTS documents for 30,000 papers took 5.46 seconds, with a database of about 222 MB. Importing 100,000 papers took 40.25 seconds, with a database of about 857 MB. The full FTS rebuild in Rust took 61.78 seconds for 100,000 papers. The execution plan for both sizes was `SCAN paper_fts VIRTUAL TABLE INDEX 0:M4`.

Phase 0 prototype records contain measurements from the development machine only. The following phase 3 results use the target specification. Phase 8 and the release candidate verify concurrency reliability with 20 readers and 2 writers and the full HTTP performance matrix.

## Phase 3 FTS Benchmark Deliverable

1. Track `benches/fts.rs`. Declare the `fts` benchmark target in Cargo with `harness = false`. Run `cargo bench --locked --bench fts -- --input <corpus.jsonl> --db <new-test-database.db> --report <report.json>` once for 30,000 papers and once for 100,000 papers, supplying the corpus JSONL, a new test database, and the report path. Prefer the datasets above. If rebuilding a corpus, record its actual manifest and SHA-256.
2. Initialize the test database with production migrations, load it through the shared paper-write API, and run the production index audit and rebuild. Queries use the production data-access entry point in `src/search/`. Timing includes input compilation, constrained `MATCH`, BM25, filters, pagination, and loading associations for returned rows. Query the first page with 25 entries per page. [Development plan](../DEVELOPMENT_PLAN.md#search-and-ranking-design)
3. Reuse the 10 fixed phase 0 queries and filter scenarios, with the cutoff set to the corpus's maximum `updated_at` minus 7 days and with fixed demo users and tags. Warm up each query and measure it at least 20 times. Report p50, p95, returned row count, error count, and `EXPLAIN QUERY PLAN` for the same production query. Each query passes if p95 is ≤ 300 ms, it returns at most 25 rows without errors, and the plan uses an FTS5 `MATCH` index path.
4. Track commands, query definitions, and verifiable reports. Record the target environment of Linux with 2 vCPU, 4 GiB of RAM, and an SSD, along with the commit, SQLite version, corpus SHA-256, load and rebuild times, and main database and WAL sizes. Use bundled SQLite's `dbstat` to sum the size of `paper_fts` and its shadow tables. Keep raw corpora and databases outside the repository. Development-machine measurements serve as a comparison, and target-specification reports determine phase acceptance. [Acceptance criteria](../ACCEPTANCE_CRITERIA.md#performance-capacity-and-stability-gates)

### Phase 3 Acceptance Results

The run used a clean checkout of `f43d2d5b102633b50dcf2c3c9e516cf3e27e15cb` on 2026-12-10 UTC. The acceptance machine ran Ubuntu 24.04.5 under WSL2 with 2 vCPU and 4 GiB of RAM. The database resided on an ext4 virtual disk on an NVMe SSD. The run used Rust 1.100.1 and bundled SQLite 3.54.1. Both corpus SHA-256 checksums match this ADR.

| Papers | Highest p95 across 10 queries | Import | Full rebuild | FTS index size (bytes) | Main database size (bytes) | WAL size (bytes) | Raw results |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 30,000 | 6.29 ms | 6.997 s | 6.712 s | 131,592,192 | 212,250,624 | 134,443,872 | [JSON](../benchmarks/phase3-fts-30k.json) |
| 100,000 | 19.01 ms | 25.961 s | 24.322 s | 427,298,816 | 794,009,600 | 507,909,512 | [JSON](../benchmarks/phase3-fts-100k.json) |

Each query had one warmup and 20 measurements. All queries met the 300 ms threshold, returned at most 25 rows with zero errors, and used FTS5 `MATCH` in their plans. Audits for both sizes reported `clean` after import and rebuild, with matching source-table and FTS row counts.

Phase 3 passed formatting, Clippy, build, and workspace tests on Windows and Linux, with 96 and 97 passing tests, respectively. Linux also passed a live process cancellation test using `SIGTERM`. Acceptance on the target specification ran `db migrate`, `db migrate --check`, and `index audit` to verify a fresh database after migration to schema v4. An older build initialized a database with CRLF checksums and imported synthetic data. The newer build upgraded it with LF migrations, and the FTS audit passed for all 10 papers. Windows passed the import failure injection with 502 papers and a consistent snapshot recovery drill. A live HTTPS backfill of a one-minute `cs.AI` window inserted 1 paper on the first run and skipped 1 on the second. The index audit reported `clean`. [Ingestion and migration contract](../DEVELOPMENT_PLAN.md#arxiv-ingestion-and-updates)

## Phase 5 Production Recommendation Benchmark

Reuse both real corpora with the SHA-256 checksums above on Linux with 2 vCPU, 4 GiB of RAM, and an SSD. Create databases using the production FTS benchmark or use consistent SQLite snapshots with the corpora already imported. Make a copy and upgrade it with `DATABASE_PATH=<database-copy.db> cargo run --locked -- db migrate`, where `database-copy.db` is the copy. In both databases, give a synthetic account the same `tag_llm` and fixed positive sample set. Measure each publication from an independent test database or a copy with no valid feature file attached, and start with an empty artifact directory.

```sh
cargo bench --locked --bench recommend -- --operation build --db <database-copy.db> --data-dir <artifact-directory> --report <build-report.json> --corpus-sha256 <SHA-256> --environment 'Linux 2 vCPU / 4 GiB / SSD'
cargo bench --locked --bench recommend -- --operation train --db <database-copy.db> --data-dir <artifact-directory> --user-id <synthetic-user-id> --tag tag_llm --report <training-report.json> --corpus-sha256 <SHA-256> --environment 'Linux 2 vCPU / 4 GiB / SSD'
```

- Run the build and train commands in separate new release benchmark processes. Supply the database copy, artifact directory, report paths, corpus checksum, and synthetic user ID. `peak_rss_kib` comes from `VmHWM` in each process's Linux `/proc/self/status` and includes memory used by loaded SQLite data and artifacts. The build report must show `built`. Its `operation_seconds` includes reading the production SQLite snapshot, feature construction, writing, validation, publication, and cleanup.
- Begin training with an empty model cache. `load_seconds` measures artifact reading and validation. `fit_seconds` starts after resolving SQLite tags and positive samples and includes SVM fitting, scoring the full corpus, sorting, and extracting weights. `operation_seconds` includes these stages and SQLite tag resolution, plus organizing results when scores are explicitly requested. Reports record convergence status, iteration count, corpus generation, and positive sample count.
- Acceptance requires a 30,000-paper build in ≤ 60 seconds, single-tag training in ≤ 10 seconds, and peak RSS ≤ 1.5 GiB for each process. Record 100,000-paper measurements for scaling. To compare scores, add `--scores <file.json>` to write raw `[arxiv_id, decision_score]` pairs ordered by arXiv ID to a JSON file. For a single-paper comparison, use a tag containing only that paper through the same training entry point.
- Run `cargo test --locked --lib production_features_and_svm_match_pinned_python -- --nocapture` with the fixed 300-paper fixture. Check the entire vocabulary, IDF, nonzero components, and row norms, and report Spearman correlation and top-20 Jaccard similarity for all 13 query sets. [AC-004](../ACCEPTANCE_CRITERIA.md#ac-004-tf-idf-and-svm-recommendations)

### Phase 5 Acceptance Results

The retest used a clean checkout of `a3a5118815a99ed1cb91723aa4ebd5e2339063d0` on 2026-12-10 UTC. The acceptance machine ran Ubuntu 24.04.5 under WSL2 with 2 vCPU, 4 GiB of RAM, and an ext4 virtual disk on an NVMe SSD. It used Rust 1.100.1, bundled SQLite 3.54.1, schema v5, and TF-IDF artifact format v1. Both corpus SHA-256 checksums match this ADR. Both databases passed the v4-to-v5 upgrade and FTS index audits.

| Papers | Corpus generation | Full build and publication | Peak build RSS | Single-tag training | Peak training RSS | Artifact load through ranking | Raw reports |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 30,000 | 60 | 3.092 s | 332.8 MiB | 0.113 s, converged in 15 iterations | 32.2 MiB | 0.157 s | [Build](../benchmarks/phase5-30k-build.json) · [Training](../benchmarks/phase5-30k-train.json) |
| 100,000 | 200 | 11.897 s | 779.2 MiB | 0.646 s, converged in 20 iterations | 89.1 MiB | 0.783 s | [Build](../benchmarks/phase5-100k-build.json) · [Training](../benchmarks/phase5-100k-train.json) |

Both single-tag runs used `C=0.01` and the same 1,500 positive samples. To reproduce, generate the positive sample set in the pinned Python environment with `tools/reference/make_fixture.py --corpus corpus-30k.jsonl --out-dir <temporary-directory> --extra-corpus corpus-30k.jsonl --extra-tags tags-30k.json`, supplying a temporary output directory. Use the arXiv IDs in `positives` to create `tag_llm` for a synthetic account in both test databases. The SHA-256 of `tags-30k.json` is `21eca1aea0bf85076598c438bb749641e070fef7dafe232e13926ee66d78df74`.

Generate the Python reference with `tools/reference/gen_reference.py` using the same 30,000 papers, tags, and fixed parameters. Align production decision scores by arXiv ID, calculate Spearman correlation with average ranks for ties, and calculate Jaccard similarity for the first 20 papers in each query. Across 13 query sets, the lowest Spearman was `0.999265` and mean top-20 Jaccard was `0.964036`. The single-paper benchmark used a synthetic test tag containing only that paper. HTTP and browser checks also verified the single-paper web route. [30,000-paper ranking comparison](../benchmarks/phase5-reference-30k.json)
