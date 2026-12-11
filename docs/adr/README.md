# Architecture Decision Records

[简体中文](../zh-CN/adr/README.md)

This index lists technical decisions and verification results by phase. Use the template to number new decisions and add them to the index. [ADR template](0000-template.md) · [Documentation index](../README.md)

| Record | Topic | Status |
| --- | --- | --- |
| [ADR-0000](0000-template.md) | Template | Template |
| [ADR-0001](0001-runtime-web-stack.md) | Runtime and web stack | Accepted |
| [ADR-0002](0002-sqlite-fts5.md) | SQLite build and FTS5 search | Accepted |
| [ADR-0003](0003-arxiv-ingest-constraints.md) | arXiv API ingestion constraints | Accepted |
| [ADR-0004](0004-tfidf-svm.md) | TF-IDF and linear SVM implementation | Accepted |
| [ADR-0005](0005-pdf-extraction.md) | PDF text extraction | Accepted |
| [ADR-0006](0006-llm-provider-schema.md) | LLM provider and structured output | Accepted |
| [ADR-0007](0007-preview-credentials.md) | Preview-mode credential handling | Accepted |
| [ADR-0008](0008-aead-credential-storage.md) | Encrypted storage for backend provider credentials | Accepted |
| [ADR-0009](0009-identity.md) | Identity and sessions | Accepted |
| [ADR-0010](0010-benchmarks.md) | Benchmark data, commands, and performance thresholds | Accepted |
| [ADR-0011](0011-mail-provider.md) | Optional mail provider | Accepted |
| [ADR-0012](0012-legacy-export-import.md) | Legacy export format and import contract | Accepted |

Use the upstream baseline to compare legacy features and data layouts during migration. The benchmark and phase acceptance records have their own indexes. [Upstream baseline](../reference/UPSTREAM_BASELINE.md) · [Performance benchmarks](../benchmarks/README.md) · [Phase acceptance records](../verification/README.md)
