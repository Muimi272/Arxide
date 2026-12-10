"""Read-only exporter of a legacy arXiv Sanity Lite snapshot.

Reads ``papers.db`` and ``dict.db`` in SQLite read-only mode and writes the
export package the Arxide importer consumes:

* ``papers.jsonl``      one canonical paper record per line
* ``users.jsonl``       one legacy account record per line
* ``export_issues.jsonl`` every unusable or suspicious source row
* ``manifest.json``     record counts and SHA-256 of the raw JSONL bytes

Usage::

    python export_legacy.py --papers-db <path> --dict-db <path> --output <dir>

The source databases are never written to.  Decoding follows upstream
``aslite/db.py``: ``zlib.decompress`` then ``pickle.loads`` for ``papers`` and
``tags``, plain ``pickle.loads`` for ``metas``, ``email`` and ``last_active``.
"""

import argparse
import calendar
import datetime
import hashlib
import json
import os
import pickle
import re
import sqlite3
import zlib
from urllib.parse import urlsplit

PAPERS_FILE = "papers.jsonl"
USERS_FILE = "users.jsonl"
ISSUES_FILE = "export_issues.jsonl"
MANIFEST_FILE = "manifest.json"
FORMAT_VERSION = 1

ABS_URL = "https://arxiv.org/abs/%sv%d"
PDF_URL = "https://arxiv.org/pdf/%sv%d"

MODERN_ID = re.compile(r"\d{4}\.\d{4,5}")
LEGACY_ID = re.compile(r"[A-Za-z][A-Za-z0-9\-]*(\.[A-Za-z][A-Za-z0-9\-]*)?/\d{7}")
VERSION_SUFFIX = re.compile(r"v(\d+)\Z")
TIMESTAMP = re.compile(
    r"(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.\d+)?(?:Z|\+00:00)\Z"
)

# Fixed issue descriptions.  Never exception text, never a path.
DETAIL = {
    "decode": "row value could not be decoded",
    "row_key": "row key is not a non-empty string without surrounding whitespace",
    "papers_not_mapping": "paper entry is not a mapping",
    "papers_link": "paper entry has no usable abs link",
    "papers_id": "abs link does not hold a canonical arxiv id",
    "papers_version": "paper version is not a positive integer",
    "papers_key_mismatch": "legacy key or entry _id differs from the canonical arxiv id",
    "papers_version_mismatch": "abs link version differs from entry _version",
    "papers_updated": "paper entry has no usable updated timestamp",
    "papers_published": "paper entry has no usable published timestamp",
    "papers_epoch": "paper timestamp is before the unix epoch",
    "papers_order": "updated timestamp is earlier than published timestamp",
    "papers_title": "paper title is not a non-empty string",
    "papers_summary": "paper summary is not a non-empty string",
    "papers_authors": "paper authors is not a list",
    "papers_author_name": "paper author entry has no usable name",
    "papers_tags": "paper tags is not a list",
    "papers_tag_term": "paper tag entry has no usable term",
    "papers_duplicate_category": "paper repeats a category term",
    "papers_time_type": "paper entry _time is not an integer",
    "papers_time_mismatch": "entry _time differs from the updated timestamp",
    "papers_duplicate_id": "another legacy key exports the same canonical arxiv id",
    "metas_not_mapping": "metas value is not a mapping",
    "metas_time_type": "metas _time is not an integer",
    "metas_orphan": "metas row has no papers row",
    "metas_missing": "paper has no metas row",
    "metas_time_mismatch": "metas _time differs from the updated timestamp",
    "tags_not_mapping": "tags value is not a mapping",
    "tags_name": "tag name is not a non-empty string without surrounding whitespace",
    "tags_value": "tag value is not a set or list",
    "tags_paper": "tag paper id is not a non-empty string without surrounding whitespace",
    "tags_orphan_favorite": "favorite paper id is not part of the export",
    "email_type": "email value is not a string",
    "last_active_type": "last_active value is not a non-negative integer",
}


def connect_read_only(path):
    """Open ``path`` so that SQLite refuses every write."""
    return sqlite3.connect("file:%s?mode=ro" % _uri_path(path), uri=True)


def _uri_path(path):
    absolute = os.path.abspath(path)
    if os.name == "nt":
        # SQLite needs the authority-less three slash form for drive letters.
        return "/" + absolute.replace("\\", "/").replace("?", "%3f").replace("#", "%23")
    return absolute.replace("?", "%3f").replace("#", "%23")


def read_rows(connection, table):
    """``(key, value)`` pairs of ``table`` in rowid order, empty when absent."""
    names = {
        row[0]
        for row in connection.execute("SELECT name FROM sqlite_master WHERE type = 'table'")
    }
    if table not in names:
        return []
    return connection.execute('SELECT key, value FROM "%s" ORDER BY rowid' % table).fetchall()


def decode_value(raw, compressed):
    payload = bytes(raw)
    if compressed:
        payload = zlib.decompress(payload)
    return pickle.loads(payload)


def is_int(value):
    return isinstance(value, int) and not isinstance(value, bool)


def usable_text(value):
    return isinstance(value, str) and value != "" and value.strip() == value


def is_canonical_id(value):
    return bool(MODERN_ID.fullmatch(value) or LEGACY_ID.fullmatch(value))


def parse_abs_link(link):
    """Canonical id and version of a ``/abs/`` link, ``None`` when unusable."""
    if not isinstance(link, str):
        return None
    path = urlsplit(link).path
    marker = "/abs/"
    index = path.find(marker)
    if index < 0:
        return None
    segments = [segment for segment in path[index + len(marker):].split("/") if segment]
    if not segments:
        return None
    joined = "/".join(segments)
    match = VERSION_SUFFIX.search(joined)
    if match:
        return joined[: match.start()], int(match.group(1))
    return joined, None


def parse_timestamp(value):
    """UTC epoch seconds of an ISO-8601 UTC timestamp, ``None`` when unusable."""
    if not isinstance(value, str):
        return None
    match = TIMESTAMP.fullmatch(value)
    if not match:
        return None
    year, month, day, hour, minute, second = (int(part) for part in match.groups())
    try:
        moment = datetime.datetime(
            year, month, day, hour, minute, second, tzinfo=datetime.timezone.utc
        )
    except ValueError:
        return None
    return calendar.timegm(moment.utctimetuple())


class Issues:
    def __init__(self):
        self.records = []

    def add(self, kind, source, key, detail):
        self.records.append({"kind": kind, "source": source, "key": key, "detail": DETAIL[detail]})

    def sorted_records(self):
        return sorted(
            self.records,
            key=lambda record: (
                record["source"].encode("utf-8"),
                record["key"].encode("utf-8"),
                record["kind"].encode("utf-8"),
                record["detail"].encode("utf-8"),
            ),
        )


def decode_table(rows, source, compressed, issues):
    """Decode a table into ``key -> ("ok", value) | ("unusable", None)``."""
    decoded = {}
    for key, raw in rows:
        if not usable_text(key):
            issues.add("invalid_record", source, str(key), "row_key")
            continue
        try:
            value = decode_value(raw, compressed)
        except Exception:
            issues.add("corrupt_record", source, key, "decode")
            decoded[key] = ("unusable", None)
            continue
        decoded[key] = ("ok", value)
    return decoded


def read_metas(rows, issues):
    """``key -> ("ok", _time) | ("unusable", None)`` of the ``metas`` table."""
    metas = {}
    for key, raw in rows:
        if not usable_text(key):
            issues.add("invalid_record", "metas", str(key), "row_key")
            continue
        try:
            value = decode_value(raw, False)
        except Exception:
            issues.add("corrupt_record", "metas", key, "decode")
            metas[key] = ("unusable", None)
            continue
        if not isinstance(value, dict):
            issues.add("invalid_record", "metas", key, "metas_not_mapping")
            metas[key] = ("unusable", None)
            continue
        moment = value.get("_time")
        if not is_int(moment):
            issues.add("invalid_record", "metas", key, "metas_time_type")
            metas[key] = ("unusable", None)
            continue
        metas[key] = ("ok", moment)
    return metas


def validate_paper(key, entry, metas, issues):
    """Exportable record of one ``papers`` row, ``None`` when it is dropped."""
    parsed = parse_abs_link(entry.get("id"))
    if parsed is None:
        issues.add("invalid_record", "papers", key, "papers_link")
        return None
    arxiv_id, link_version = parsed
    if not is_canonical_id(arxiv_id):
        issues.add("invalid_record", "papers", key, "papers_id")
        return None

    entry_version = entry.get("_version")
    if link_version is not None:
        version = link_version
        if entry_version is not None and entry_version != link_version:
            issues.add("version_mismatch", "papers", key, "papers_version_mismatch")
    elif entry_version is None:
        version = 1
    elif is_int(entry_version) and entry_version >= 1:
        version = entry_version
    else:
        issues.add("invalid_record", "papers", key, "papers_version")
        return None

    if key != arxiv_id or ("_id" in entry and entry["_id"] != arxiv_id):
        issues.add("key_mismatch", "papers", key, "papers_key_mismatch")

    updated_at = parse_timestamp(entry.get("updated"))
    if updated_at is None:
        issues.add("invalid_record", "papers", key, "papers_updated")
        return None
    submitted_at = parse_timestamp(entry.get("published"))
    if submitted_at is None:
        issues.add("invalid_record", "papers", key, "papers_published")
        return None
    if updated_at < 0 or submitted_at < 0:
        issues.add("invalid_record", "papers", key, "papers_epoch")
        return None
    if updated_at < submitted_at:
        issues.add("invalid_record", "papers", key, "papers_order")
        return None

    title = entry.get("title")
    if not isinstance(title, str) or not title.strip():
        issues.add("invalid_record", "papers", key, "papers_title")
        return None
    summary = entry.get("summary")
    if not isinstance(summary, str) or not summary.strip():
        issues.add("invalid_record", "papers", key, "papers_summary")
        return None

    raw_authors = entry.get("authors")
    if not isinstance(raw_authors, list):
        issues.add("invalid_record", "papers", key, "papers_authors")
        return None
    authors = []
    for author in raw_authors:
        name = author.get("name") if isinstance(author, dict) else None
        if not isinstance(name, str) or not name.strip():
            issues.add("invalid_record", "papers", key, "papers_author_name")
            return None
        authors.append(name.strip())

    raw_tags = entry.get("tags")
    if not isinstance(raw_tags, list):
        issues.add("invalid_record", "papers", key, "papers_tags")
        return None
    categories = []
    seen = set()
    for tag in raw_tags:
        term = tag.get("term") if isinstance(tag, dict) else None
        if not isinstance(term, str) or not term.strip():
            issues.add("invalid_record", "papers", key, "papers_tag_term")
            return None
        code = term.strip()
        if code in seen:
            issues.add("duplicate_category", "papers", key, "papers_duplicate_category")
            continue
        seen.add(code)
        categories.append({"code": code, "is_primary": not categories})

    meta = metas.get(key)
    if meta is None:
        issues.add("missing_meta", "metas", key, "metas_missing")
    elif meta[0] == "ok" and meta[1] != updated_at:
        issues.add("time_mismatch", "metas", key, "metas_time_mismatch")

    entry_time = entry.get("_time")
    if entry_time is not None:
        if not is_int(entry_time):
            issues.add("invalid_record", "papers", key, "papers_time_type")
        elif entry_time != updated_at:
            issues.add("time_mismatch", "papers", key, "papers_time_mismatch")

    return {
        "arxiv_id": arxiv_id,
        "legacy_key": key,
        "version": version,
        "title": title.strip(),
        "abstract": summary.strip(),
        "submitted_at": submitted_at,
        "updated_at": updated_at,
        "authors": authors,
        "categories": categories,
    }


def collect_papers(rows, metas, issues):
    """Validated paper records plus the set of keys the ``papers`` table holds."""
    paper_keys = set()
    candidates = []

    for key, raw in rows:
        if not usable_text(key):
            issues.add("invalid_record", "papers", str(key), "row_key")
            continue
        paper_keys.add(key)

        try:
            entry = decode_value(raw, True)
        except Exception:
            issues.add("corrupt_record", "papers", key, "decode")
            continue
        if not isinstance(entry, dict):
            issues.add("invalid_record", "papers", key, "papers_not_mapping")
            continue

        record = validate_paper(key, entry, metas, issues)
        if record is not None:
            candidates.append(record)

    return candidates, paper_keys


def resolve_duplicates(candidates, issues):
    """Keep one record per canonical id, newest ``(version, updated_at)`` first."""
    grouped = {}
    for record in candidates:
        grouped.setdefault(record["arxiv_id"], []).append(record)

    exported = []
    for group in grouped.values():
        if len(group) == 1:
            exported.append(group[0])
            continue
        best = min(
            group,
            key=lambda record: (
                -record["version"],
                -record["updated_at"],
                record["legacy_key"].encode("utf-8"),
            ),
        )
        exported.append(best)
        for record in group:
            if record is not best:
                issues.add(
                    "duplicate_canonical_id", "papers", record["legacy_key"], "papers_duplicate_id"
                )
    return exported


def report_orphan_metas(metas, paper_keys, issues):
    for key in metas:
        if key not in paper_keys:
            issues.add("orphan_meta", "metas", key, "metas_orphan")


def collect_users(tags_rows, email_rows, last_active_rows, exported, issues):
    tags_table = decode_table(tags_rows, "tags", True, issues)
    email_table = decode_table(email_rows, "email", False, issues)
    last_active_table = decode_table(last_active_rows, "last_active", False, issues)

    # A favorite resolves through the legacy key of an exported paper; the
    # canonical id itself is accepted as well so that a package never lists a
    # paper id as an orphan while `papers.jsonl` holds it.
    legacy_to_canonical = {record["legacy_key"]: record["arxiv_id"] for record in exported}
    canonical_ids = {record["arxiv_id"] for record in exported}

    accounts = sorted(
        set(tags_table) | set(email_table) | set(last_active_table),
        key=lambda name: name.encode("utf-8"),
    )

    users = []
    for username in accounts:
        email = None
        if username in email_table:
            status, value = email_table[username]
            if status == "ok":
                if isinstance(value, str):
                    email = value.strip() or None
                else:
                    issues.add("invalid_record", "email", username, "email_type")

        last_active_at = None
        if username in last_active_table:
            status, value = last_active_table[username]
            if status == "ok":
                if is_int(value) and value >= 0:
                    last_active_at = value
                else:
                    issues.add("invalid_record", "last_active", username, "last_active_type")

        tags = []
        if username in tags_table:
            status, value = tags_table[username]
            if status == "ok":
                if isinstance(value, dict):
                    tags = collect_tags(username, value, legacy_to_canonical, canonical_ids, issues)
                else:
                    issues.add("invalid_record", "tags", username, "tags_not_mapping")

        users.append(
            {
                "legacy_username": username,
                "email": email,
                "last_active_at": last_active_at,
                "tags": tags,
            }
        )
    return users


def collect_tags(username, value, legacy_to_canonical, canonical_ids, issues):
    tags = []
    for name in sorted(value, key=lambda item: str(item).encode("utf-8")):
        if not usable_text(name):
            issues.add("invalid_record", "tags", username, "tags_name")
            continue
        favorites = value[name]
        if not isinstance(favorites, (set, list)):
            issues.add("invalid_record", "tags", username, "tags_value")
            continue

        papers = set()
        for favorite in favorites:
            if not isinstance(favorite, str) or not favorite.strip():
                issues.add("invalid_record", "tags", username, "tags_paper")
                continue
            raw = favorite.strip()
            canonical = legacy_to_canonical.get(raw)
            if canonical is None and raw in canonical_ids:
                canonical = raw
            if canonical is None:
                issues.add("orphan_favorite", "tags", username, "tags_orphan_favorite")
                papers.add(raw)
            else:
                papers.add(canonical)

        tags.append({"name": name, "papers": sorted(papers, key=lambda item: item.encode("utf-8"))})
    return tags


def paper_record(record):
    return {
        "arxiv_id": record["arxiv_id"],
        "legacy_key": record["legacy_key"],
        "version": record["version"],
        "title": record["title"],
        "abstract": record["abstract"],
        "submitted_at": record["submitted_at"],
        "updated_at": record["updated_at"],
        "abs_url": ABS_URL % (record["arxiv_id"], record["version"]),
        "pdf_url": PDF_URL % (record["arxiv_id"], record["version"]),
        "authors": record["authors"],
        "categories": record["categories"],
    }


def write_jsonl(path, records):
    payload = "".join(
        json.dumps(record, ensure_ascii=False, separators=(",", ":")) + "\n"
        for record in records
    ).encode("utf-8")
    with open(path, "wb") as handle:
        handle.write(payload)
    return len(records), hashlib.sha256(payload).hexdigest()


def export(papers_db, dict_db, output_dir):
    issues = Issues()
    papers_conn = connect_read_only(papers_db)
    dict_conn = connect_read_only(dict_db)
    try:
        paper_rows = read_rows(papers_conn, "papers")
        meta_rows = read_rows(papers_conn, "metas")
        tag_rows = read_rows(dict_conn, "tags")
        email_rows = read_rows(dict_conn, "email")
        last_active_rows = read_rows(dict_conn, "last_active")
    finally:
        papers_conn.close()
        dict_conn.close()

    metas = read_metas(meta_rows, issues)
    candidates, paper_keys = collect_papers(paper_rows, metas, issues)
    exported = resolve_duplicates(candidates, issues)
    report_orphan_metas(metas, paper_keys, issues)
    users = collect_users(tag_rows, email_rows, last_active_rows, exported, issues)

    papers = [
        paper_record(record)
        for record in sorted(exported, key=lambda record: record["arxiv_id"].encode("utf-8"))
    ]

    os.makedirs(output_dir, exist_ok=True)
    files = []
    for name, records in (
        (PAPERS_FILE, papers),
        (USERS_FILE, users),
        (ISSUES_FILE, issues.sorted_records()),
    ):
        count, digest = write_jsonl(os.path.join(output_dir, name), records)
        files.append({"name": name, "records": count, "sha256": digest})

    manifest = {"format_version": FORMAT_VERSION, "files": files}
    payload = (json.dumps(manifest, indent=2, ensure_ascii=False) + "\n").encode("utf-8")
    with open(os.path.join(output_dir, MANIFEST_FILE), "wb") as handle:
        handle.write(payload)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--papers-db", required=True, help="legacy papers.db")
    parser.add_argument("--dict-db", required=True, help="legacy dict.db")
    parser.add_argument("--output", required=True, help="directory of the export package")
    args = parser.parse_args(argv)

    export(args.papers_db, args.dict_db, args.output)


if __name__ == "__main__":
    main()
