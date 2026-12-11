# Arxide

[简体中文](README.zh-CN.md)

![Arxide logo](static/arxide.png)

Arxide is a self-hosted service for discovering arXiv papers and getting recommendations. Use it to follow research areas, search for papers, manage personal tags, and find work similar to papers you have read. Arxide is written in Rust and uses SQLite with built-in FTS5. Its web interface works on desktop and mobile.

- **Ingestion and search** support incremental updates by arXiv category, backfills of older papers, and full-text search across titles, authors, and abstracts.
- **Tags and recommendations** let you browse papers by time or at random, get recommendations from personal tags or a single paper using TF-IDF and a linear SVM, and inspect the term weights that drive the ranking.
- **AI reading** generates structured summaries and topic labels on demand, shows the paper version and input source, and lets you save your own topic corrections.
- **Deployment and operations** include health probes and admin diagnostics, with optional recommendation emails and first-page PDF thumbnails.

## Quick start

For a prebuilt Windows or Linux x64 executable, download a release archive and follow the package setup steps. [GitHub Releases](https://github.com/Muimi272/Arxide/releases) · [Start from a release package](docs/OPERATIONS.md#start-from-a-release-package)

### 1. Get the source and configure Arxide

Install Git, use Rustup to install stable Rust, and install a native C build toolchain. On Windows, use Visual Studio Build Tools with the Desktop development with C++ workload. On Linux, use the standard build tools for your distribution, such as `build-essential` on Debian or Ubuntu.

```sh
git clone https://github.com/Muimi272/Arxide.git
cd Arxide
```

Copy the configuration and create the data directory from the repository root.

Windows PowerShell

```powershell
Copy-Item .env.example .env
New-Item -ItemType Directory -Path data -Force | Out-Null
```

Linux shell

```sh
cp .env.example .env
mkdir -p data
```

### 2. Initialize the database and start the service

```sh
cargo run --locked -- db migrate
cargo run --locked -- fetch
cargo run --locked -- features build
cargo run --locked -- serve
```

Open [http://127.0.0.1:8080](http://127.0.0.1:8080) to browse papers. Use `/health/ready` to check that the database and index are ready. The first `fetch` retrieves seven days of updates for the selected categories from the arXiv API. Later runs resume from the saved checkpoint. Use your system scheduler for regular updates. Run `features build` to prepare recommendation artifacts in advance. If you skip it, the service builds them on demand, and browsing and search remain available during the build.

Once Cargo has downloaded the dependencies, you can import the repository's 10 synthetic papers with `cargo run --locked -- db import --input tests/fixtures/legacy/baseline/export` to try browsing and search offline. To try recommendations, run `fetch` to grow the corpus enough to meet the recommender's term-frequency thresholds.

## Use the web interface

| Page | What you can do |
| --- | --- |
| `/` | Browse and search papers, filter by update time, change the sort order, or view recommendations |
| `/inspect?pid=…` | View paper details, links to the original paper and PDF, recommendation terms, and AI reading and thumbnail controls when enabled |
| `/profile` | Sign in and manage your email address and personal tags |
| `/stats` | View statistics for the paper collection |
| `/about` | Learn how to use search, recommendations, and AI reading |

To try tagging locally, set `ENABLE_DEV_LOGIN=true` in `.env`, restart the service, and sign in with a development username at `/profile`. After tagging papers, select **Saved tags** under **Filters and sorting** on the home page. Enter one tag, several comma-separated tags, or `all`. Select **Similar papers** on any paper to get recommendations based on that paper. **SVM term weights** shows the recommendation model's term weights.

## Common settings

| Setting | Purpose |
| --- | --- |
| `BIND_ADDR` | HTTP listen address. Defaults to `127.0.0.1:8080` |
| `DATA_DIR`, `DATABASE_PATH` | Data directory and SQLite file. The example uses `./data` and `./data/arxide.db` |
| `ARXIV_CATEGORIES` | Comma-separated arXiv categories. The example uses `cs.CV,cs.LG,cs.CL,cs.AI,cs.NE,cs.RO` |
| `ARXIDE_ENV`, `SESSION_SECRET` | Use `development` locally. Set `production` and configure a session signing key for production |
| `TRUSTED_PROXY_CIDRS`, `TRUSTED_PROXY_ISSUER` | Configure the authentication proxy for production sign-in |
| `LLM_ENABLED`, `ENABLE_PREVIEW_MODE` | Control AI features and the credential mode. Set `LLM_ENABLED=false` to disable AI while keeping browsing, tagging, search, and recommendations available |
| `MAIL_ENABLED`, `MAIL_SMTP_*`, `MAIL_FROM` | Enable optional recommendation emails over SMTP with STARTTLS |
| `THUMBS_ENABLED`, `THUMBS_PDFTOPPM` | Enable on-demand thumbnails and set the absolute path to the local Poppler `pdftoppm` binary |

In descending order of precedence, Arxide uses command-line arguments, environment variables, the configuration file, and built-in defaults. See the example configuration and operations guide for the full list of variables, proxy sign-in requirements, and details on `/health/live`, `/health/ready`, and `/health/diagnostics`. [Example configuration](.env.example) · [Deployment configuration](docs/OPERATIONS.md#deployment-configuration) · [Diagnostics](docs/OPERATIONS.md#diagnostics-logs-and-troubleshooting)

### Enable AI reading

Both modes use an OpenAI-compatible Chat Completions API. Strict JSON Schema is the default, with **JSON prompt** available as an alternative. The prompt requests an English summary and uses the exact value `Not stated in the source` for fields the source does not support. The **AI reading** section of the paper detail page shows whether the input was the full text, an excerpt, or the original abstract.

- **Backend mode** uses the default `ENABLE_PREVIEW_MODE=false`. The operator sets `LLM_MASTER_KEY` and `LLM_ALLOWED_HOSTS`. An administrator signs in and saves the base URL, API key, and model in `/settings/llm`. Signed-in users can then request summaries from the paper detail page. [Credential storage and rotation](docs/adr/0008-aead-credential-storage.md)
- **Preview mode** uses `ENABLE_PREVIEW_MODE=true` and `PREVIEW_ALLOWED_HOSTS`. Guests and signed-in users can enter an allowed HTTPS base URL, API key, and model on the paper detail page. After a reload, users can view previous jobs and re-enter credentials to advance a job. [Preview mode](docs/adr/0007-preview-credentials.md)

## Common commands

The table lists `arxide` subcommands. When running from source, prefix each subcommand with `cargo run --locked --`.

| Subcommand | Purpose |
| --- | --- |
| `serve` | Start the web service and its in-process workers |
| `db migrate` / `db migrate --check` | Apply migrations or verify the schema version and checksums |
| `db import --input <directory> --dry-run` | Preview a legacy JSONL export import and review reconciliation results |
| `fetch` / `fetch --from <UTC> --to <UTC>` | Fetch incremental updates or backfill a specified UTC interval aligned to whole minutes |
| `index audit` / `index rebuild` | Audit or rebuild the FTS index. Use `index rebuild --paper <versionless arXiv ID>` to repair a single paper |
| `features build` | Build TF-IDF recommendation artifacts from the current corpus |
| `mail digest --dry-run` | Generate a local email digest preview without SMTP |
| `thumbs build --paper <ID>` / `thumbs rebuild --paper <ID>` / `thumbs clean --paper <ID>` | Queue thumbnail generation or regeneration, or remove thumbnails for a versionless arXiv ID |

Before upgrading or importing, take a consistent snapshot with the SQLite Backup API. After restoring, check the schema, foreign keys, and FTS index, and rebuild the index and recommendation artifacts as needed. [Data, migration, and recovery](docs/OPERATIONS.md#data-migration-and-recovery) · [Import and snapshot procedure](docs/WORKFLOW.md#7-sqlite-migrations-and-data-import)

## Development and documentation

```sh
cargo build --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
```

- Find local development instructions, interface contracts, and architecture decisions in the documentation index. [Documentation index](docs/README.md)
- Release candidate `0.1.0-rc.1` passed engineering acceptance. The subsequent English prompt v2 passed strict Schema verification with the specified model and an independent agent quality spot check. [Release record](docs/RELEASE_RECORD.md) · [Phase verification](docs/verification/README.md) · [Benchmarks](docs/benchmarks/README.md)

## License

Arxide is licensed under the MIT License. [LICENSE](LICENSE)
