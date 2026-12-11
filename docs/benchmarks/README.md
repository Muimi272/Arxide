# Performance Benchmarks

[简体中文](../zh-CN/benchmarks/README.md)

The benchmark contract documents the 30,000- and 100,000-paper corpora, checksums, commands, reference environment, and measurement methods. Acceptance tests run on Linux with 2 vCPU, 4 GiB of RAM, and an SSD. [ADR-0010](../adr/0010-benchmarks.md) · [Performance, capacity, and reliability thresholds](../ACCEPTANCE_CRITERIA.md#performance-capacity-and-stability-gates)

| Measurement | 30,000 papers | 100,000 papers | Reproduction |
| --- | --- | --- | --- |
| Phase 3 FTS search, import, index audit, and rebuild | [Report](phase3-fts-30k.json) | [Report](phase3-fts-100k.json) | [FTS benchmark](../adr/0010-benchmarks.md#phase-3-fts-benchmark-deliverable) |
| Phase 5 TF-IDF artifact build | [Report](phase5-30k-build.json) | [Report](phase5-100k-build.json) | [Production recommendation benchmark](../adr/0010-benchmarks.md#phase-5-production-recommendation-benchmark) |
| Phase 5 single-tag SVM fitting and ranking | [Report](phase5-30k-train.json) | [Report](phase5-100k-train.json) | [Production recommendation benchmark](../adr/0010-benchmarks.md#phase-5-production-recommendation-benchmark) |

Phase 5 also generated reference rankings for the 30,000-paper corpus in the pinned Python environment and compared Spearman correlation and top-20 Jaccard similarity across 13 recommendation queries. [Ranking comparison](phase5-reference-30k.json) · [TF-IDF and SVM implementation](../adr/0004-tfidf-svm.md)

Phase 8 used the same corpora to retest HTTP search, pagination, paper details, AI requests, and database concurrency, and to verify production TF-IDF and SVM performance. [Candidate performance and capacity](../verification/phase8.md#performance-and-capacity) · [Detailed results](../verification/phase8.json)
