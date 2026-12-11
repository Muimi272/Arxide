# Phase verification

[简体中文](../zh-CN/verification/README.md)

Each phase report identifies the candidate, test coverage, and results. The acceptance criteria define the release candidate's full set of feature requirements. The release record documents the release decision. [Acceptance criteria](../ACCEPTANCE_CRITERIA.md) · [Release record](../RELEASE_RECORD.md)

| Phase | Verification coverage | Report |
| --- | --- | --- |
| 4 | Paper browsing, search, pagination, personal tags, identity, and responsive layout | [Browser results](phase4-browser.json) · [Verification notes](../adr/0009-identity.md#phase-4-acceptance-results) |
| 5 | Tag-based and single-paper recommendations, term weights, and recommendation artifact recovery | [Browser results](phase5-browser.json) · [Verification notes](../adr/0004-tfidf-svm.md#phase-5-acceptance-results) |
| 6 | Persistent jobs, AI reading and topic classification, PDF fallback, both AI modes, and credential isolation | [Verification notes](phase6.md) · [JSON](phase6.json) |
| 7 | Email, PDF thumbnails, admin diagnostics, and the v6 to v7 upgrade | [Verification notes](phase7.md) · [JSON](phase7.json) |
| 8 | Native release packages, SBOM, browser regression, performance and capacity, migration, and rollback | [Verification notes](phase8.md) · [JSON](phase8.json) |
| 8 follow-up | AC-005 strict Schema verification with the specified model, English prompt v2, and an 18-paper quality spot check | [Verification results](ac005-live-prompt-v2.md) · [JSON](ac005-live-prompt-v2.json) |

Use the candidate commits, versions, commands, and checksums in the reports to verify the results. The verification notes for phases 6 through 8 also list the locations of the original logs, screenshots, and archives. The benchmark index contains production performance results for phases 3 and 5. [Benchmarks](../benchmarks/README.md)
