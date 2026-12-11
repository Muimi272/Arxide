# Upstream Baseline (arxiv-sanity-lite)

[简体中文](../zh-CN/reference/UPSTREAM_BASELINE.md)

This document fixes the phase 0 upstream feature baseline for migration, comparison tests, and acceptance. The baseline comes from a pinned commit of `karpathy/arxiv-sanity-lite` and remains fixed as upstream evolves.

## 1. Baseline Identification

| Item | Value |
| --- | --- |
| Repository | `https://github.com/karpathy/arxiv-sanity-lite` |
| Commit | `d7a303b410b0246fbd19087e37f1885f7ca8a9dc` (upstream HEAD at the time of cloning) |
| License | MIT (`LICENSE`, 1084 bytes) |
| How it was obtained | Run `git clone`, then `git checkout d7a303b4`. Use the checkout read-only and keep it outside this repository. |

File fingerprints give the first 16 hexadecimal digits of SHA-256 and the size in bytes.

| File | SHA-256 prefix | Bytes |
| --- | --- | --- |
| `serve.py` | `a3622b1c6e0fb8f5` | 17243 |
| `aslite/db.py` | `5ae69c786ecdeaa5` | 5031 |
| `aslite/arxiv.py` | `b2b862a2f24a4408` | 2723 |
| `compute.py` | `caf01c8fc5e73c7a` | 2511 |
| `arxiv_daemon.py` | `6359dc717fd77593` | 4232 |
| `send_emails.py` | `77380676ac5ba778` | 10191 |
| `thumb_daemon.py` | `03ed0ec69736f654` | 3960 |
| `templates/index.html` | `c703eac90dff5735` | 4594 |
| `templates/profile.html` | `30b370b32a54dc4d` | 2340 |
| `templates/stats.html` | `8d128f0fd5edab97` | 996 |
| `templates/about.html` | `efbacc76fd5dfd8b` | 1175 |
| `templates/inspect.html` | `b218196233ee99c3` | 524 |
| `templates/base.html` | `046a9abd908833f4` | 1288 |
| `static/paper_list.js` | `97724d4c36d46fa6` | 3649 |
| `static/paper_detail.js` | `dd1c94abbd00be8c` | 506 |
| `static/word_list.js` | `649aec7dfc55a8a6` | 850 |
| `static/style.css` | `c95080666e359993` | 5606 |
| `requirements.txt` | `d3c0c1f0addcd388` | 88 |
| `README.md` | `02b1086e1222a84d` | 2337 |
| `Makefile` | `565e0669cdb49b94` | 222 |

## 2. Upstream Feature Inventory

The upstream README lists scheduled arXiv API polling, paper tagging, tag-based SVM recommendations using TF-IDF abstract features, a web interface for search, sorting, and filtering, and daily recommendation emails. It records a production deployment of about 30,000 papers on a Linode instance with 1 GB of memory.

Arxide includes all three items from the upstream README's to-do list.

1. Make the site responsive on mobile devices using media queries.
2. Move `metas` from SqliteDict to a native SQLite table.
3. Build an inverted index for search.

## 3. HTTP Routes and Query Parameters

`serve.py` defines the following routes.

| Route | Method | Behavior |
| --- | --- | --- |
| `/` | GET | List papers with sorting, filtering, and pagination |
| `/inspect` | GET | Show paper details and TF-IDF term weights for the `pid` parameter |
| `/profile` | GET | Show login status and email settings |
| `/stats` | GET | Show total papers, earliest and latest timestamps, and counts for 1, 6, 12, 24, 48, 72, and 96 hours |
| `/about` | GET | Describe the project |
| `/add/<pid>/<tag>` | GET | Add a paper to a tag. `all` and `null` are protected tag names. |
| `/sub/<pid>/<tag>` | GET | Remove a paper from a tag and delete the tag if it becomes empty |
| `/del/<tag>` | GET | Delete the entire tag |
| `/login` | POST | Log in without a password using the `username` form field |
| `/logout` | GET | Clear the session |
| `/register_email` | POST | Set the `email` form field. An empty value means no subscription. |

Arxide must preserve the URL semantics of these home page query parameters.

| Parameter | Default | Semantics |
| --- | --- | --- |
| `rank` | `time` | Accepts `search`, `tags`, `pid`, `time`, and `random`. Other values raise an error upstream. |
| `q` | Empty | A nonempty value forces `rank=search`. |
| `tags` | Empty | Comma-separated tags. `all` selects every tag of the current user. |
| `pid` | Empty | Selects the sole positive sample when `rank=pid`. |
| `time_filter` | Empty | Number of days. Filter by `metas._time` using `(now - _time) < days*86400`. |
| `skip_have` | `no` | `yes` excludes papers already saved under any of the user's tags. |
| `svm_c` | Empty | Falls back to `0.01` if parsing fails. |
| `page_number` | `1` | Falls back to `1` if parsing fails or the value is below 1. |

Each page contains 25 papers (`RET_NUM`). Upstream changes tags with GET requests without CSRF protection. Arxide uses POST with CSRF protection under AC-007.

## 4. Sorting, Filtering, and Recommendations

- **Time sorting** orders by descending `metas._time`, with elapsed days as the score.
- **Random sorting** uses `random.shuffle` on every paper ID without a fixed seed, so the order varies between page requests.
- **Substring search** splits the query on spaces and lowercases it. For each term, an author match adds 10, a title match adds 20, and abstract matches count up to 3 occurrences. Return papers with positive scores in descending order. Arxide uses FTS5 in place of substring search.
- **SVM recommendations** use `LinearSVC(class_weight='balanced', verbose=False, max_iter=10000, tol=1e-6, C=C)`. Positive samples are the union of papers in the selected tags or the specified single paper. All other papers are negative samples. Sort by descending `decision_function` and multiply scores by 100 for display. The explanation panel shows the 40 terms with the highest weights and the 20 with the lowest weights. An empty positive set returns no results.
- **Filter order** is sorting, `time_filter`, `skip_have`, then pagination.
- **Tag lists** show a paper count for each tag and append the virtual `all` tag when the list is nonempty.

## 5. Pages and Frontend

- `templates/base.html` sets the `viewport` meta tag and provides navigation to `/`, `/profile` (shown as `profile` when signed in and `login` otherwise), `/stats`, and `/about`. An inline `var user = ...` script exposes page state.
- Pages depend on third-party CDN scripts `react@16`, `react-dom@16`, and `babel-standalone@6`, all from unpkg. Arxide's preview mode prohibits third-party scripts under AC-008.
- A paper card contains its score, title linked to `arxiv.org/abs/<pid>`, authors, date, original categories, user tags, thumbnail, abstract, and the `similar` (`/?rank=pid&pid=`) and `inspect` (`/inspect?pid=`) links.
- `word_list.js` renders term weights. `inspect.html` shows nonzero TF-IDF components and IDF for an individual paper.
- `static/style.css` has one media query, which adjusts margins at `max-width: 720px`. It has no mobile layout and uses fixed-width fields (`#tags_field` 100px, `#pid_field` 60px, `#time_filter_field` 20px, `#svm_c_field` 30px).

## 6. Legacy SQLite and Artifact Layout

`aslite/db.py` uses SqliteDict and keeps the databases in `data/`.

| File | Table | Key | Value encoding |
| --- | --- | --- | --- |
| `data/papers.db` | `papers` | Unversioned arXiv ID | `zlib.compress(pickle.dumps(entry))` |
| `data/papers.db` | `metas` | Unversioned arXiv ID | `pickle.dumps({'_time': int})` |
| `data/dict.db` | `tags` | Username | `zlib.compress(pickle.dumps({tag: set(pid, ...)}))` |
| `data/dict.db` | `last_active` | Username | `pickle.dumps(int(unix_seconds))` |
| `data/dict.db` | `email` | Username | `pickle.dumps(str)` |
| `data/features.p` | — | — | `pickle.dump({'pids', 'x', 'vocab', 'idf'})` |

The `last_active` value stores integer Unix seconds. The `papers` entries come from feedparser. Arxide migration needs `_id` (unversioned ID), `_idv` (versioned ID), `_version`, `_time` (`time.mktime(updated_parsed)` in the local timezone), `_time_str`, `title`, `summary`, `authors[].name`, `tags[].term`, `id` (the `/abs/` link), `link` (the PDF link), `updated`, and `published`.

Exports exclude `features.p`. Rebuild TF-IDF features from the new database.

## 7. arXiv Ingestion Behavior

- **Query string.** `cat:cs.CV+OR+cat:cs.LG+OR+cat:cs.CL+OR+cat:cs.AI+OR+cat:cs.NE+OR+cat:cs.RO`.
- **Request.** Upstream uses `http://export.arxiv.org/api/query?search_query=...&sortBy=lastUpdatedDate&start=<k>&max_results=100` over HTTP. Arxide uses HTTPS.
- **Batches.** Each batch must contain exactly 100 entries or the request is retried. Wait `1 + uniform(0,3)` seconds between batches and `0.5` seconds within a batch.
- **Retries.** After an exception, wait `2 + uniform(0,4)` seconds and retry up to 1000 times.
- **Database writes.** Insert new papers. Overwrite an existing paper only when the new `_time` is greater. Write `_time` to `metas` at the same time.
- **Early exit.** Stop after `break_after` consecutive batches with no new papers (default 3), or after the first batch if it contains no new papers.
- **Exit codes.** Return 0 after an insert or update and 1 otherwise. `Makefile` uses the code to decide whether to recompute features.

## 8. TF-IDF Parameters (`compute.py`)

`TfidfVectorizer(input='content', encoding='utf-8', decode_error='replace', strip_accents='unicode', lowercase=True, analyzer='word', stop_words='english', token_pattern=r'(?u)\b[a-zA-Z_][a-zA-Z0-9_]+\b', ngram_range=(1, 2), max_features=20000, norm='l2', use_idf=True, smooth_idf=True, sublinear_tf=True, max_df=0.1, min_df=5)`.

The corpus text is `title + ' ' + summary + ' ' + ' '.join(author names)`. Convert the feature matrix to `float32` before saving it.

## 9. Email and Thumbnails

`send_emails.py` handles recommendation emails.

- Accepts `-n/--num-recommendations` (default 20), `-t/--time-delta` (default 3 days), `-d/--dry-run` (skip sending at `1`), `-u/--user`, and `-m/--min-papers` (default 1).
- Reads users from the keys in `tags`. Skips users without an email address and those below the minimum tagged-paper count.
- Trains one `LinearSVC(C=0.01, class_weight='balanced', max_iter=10000, tol=1e-6)` per tag. Excludes papers already in any of the user's tags and filters by `time_delta`.
- Merges results across tags by taking the maximum score per paper and returns the top `num_recommendations` in descending order.
- Sends through SendGrid, reading `sendgrid_api_key.txt` in the current directory. The sender is `admin@arxiv-sanity-lite.com`, and the subject is `<Mon DD> Arxiv Sanity Lite recommendations`. The body uses a fixed HTML template and truncates abstracts to 500 characters.
- A dry run skips the send call. When `recco/` exists, the script writes the HTML to `recco/<user>.html`.

`thumb_daemon.py` processes the 5000 most recent papers. It downloads `link.replace('abs','pdf')` into `tmp/paper.pdf`, uses ImageMagick `convert` to thumbnail the first 8 pages, and stacks them vertically with `montage` into `static/thumb/<pid>.jpg`. Skip the paper if the download fails or rendering takes more than 20 seconds.

## 10. Dependency Pins

`requirements.txt` pins `feedparser==6.0.8`, `Flask==2.0.2`, `numpy==1.21.4`, `scikit-learn==1.0.1`, and `sqlitedict==1.7.0`. It omits `sendgrid` and `requests`.

The phase 0 reference environment is pinned to Windows x64 CPython 3.9.13 with `numpy==1.21.4`, `scikit-learn==1.0.1`, `scipy==1.7.3`, `joblib==1.1.0`, and `threadpoolctl==3.0.0`. [ADR-0004](../adr/0004-tfidf-svm.md)

## 11. Data Samples

- Paper and tag fixtures are `tests/fixtures/tfidf/corpus.jsonl` (300 papers, every 100th paper in the 30,000-paper benchmark corpus), `tests/fixtures/tfidf/tags.json` (13 query sets), and `tests/fixtures/tfidf/reference.json` (reference output).
- Phase 2 uses locally synthesized data to generate legacy-format `papers.db` and `dict.db` in a temporary directory, then uses the read-only exporter to produce JSONL. The repository tracks synthetic inputs, the generator, synthetic export packages, and expected reconciliation results. The Rust integration tests consume the exports and their checksum manifests directly. [Phase 2 development plan](../DEVELOPMENT_PLAN.md#stage-2--data-import-and-compatibility-migration)
