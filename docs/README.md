# Arxide documentation

[简体中文](zh-CN/README.md)

## Usage and operations

| Task | Documentation |
| --- | --- |
| Start from source, fetch papers, and use the web interface | [Quick start](../README.md#quick-start) · [Use the web interface](../README.md#use-the-web-interface) |
| Set the listen address, data directory, and production sign-in | [Deployment configuration](OPERATIONS.md#deployment-configuration) · [Full example configuration](../.env.example) |
| Enable AI reading, recommendation emails, and PDF thumbnails | [AI modes](OPERATIONS.md#ai-modes) · [Email and thumbnails](OPERATIONS.md#optional-service-configuration) |
| Import legacy data, back up SQLite, and restore it | [Data, migration, and recovery](OPERATIONS.md#data-migration-and-recovery) · [Import and snapshot procedure](WORKFLOW.md#7-sqlite-migrations-and-data-import) |
| Build, verify, and start a release package | [Build and verify a release candidate](OPERATIONS.md#build-and-verify-a-release) · [Start from a release package](OPERATIONS.md#start-from-a-release-package) |
| Troubleshoot a service issue, change configuration, or roll back | [Diagnostics and troubleshooting](OPERATIONS.md#diagnostics-logs-and-troubleshooting) · [Deployment and mode changes](WORKFLOW.md#9-deployment-and-mode-switching) · [Rollback](WORKFLOW.md#10-rollback-monitoring-and-incident-handling) |

## Development and acceptance

| Task | Documentation |
| --- | --- |
| Verify, commit, and review changes locally | [Development and release workflow](WORKFLOW.md) |
| Look up module responsibilities, CLI commands, and API contracts | [Development plan](DEVELOPMENT_PLAN.md) |
| Look up architecture decisions, the legacy data layout, and the migration rationale | [Architecture decision records](adr/README.md) · [Upstream baseline](reference/UPSTREAM_BASELINE.md) |
| Look up corpus versions, benchmark commands, and raw results | [Benchmarks](benchmarks/README.md) |
| Review feature acceptance criteria, browser regressions, and independent verification evidence | [Acceptance criteria](ACCEPTANCE_CRITERIA.md) · [Phase verification](verification/README.md) |
| Review the current candidate or record an upcoming release, migration, and rollback | [Release record and template](RELEASE_RECORD.md) |
