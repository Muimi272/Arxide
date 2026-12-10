"""Generate a synthetic legacy arXiv Sanity Lite database pair.

The layout mirrors upstream ``aslite/db.py``:

* ``papers.db`` holds ``papers`` (zlib compressed pickle) and ``metas``
  (plain pickle).
* ``dict.db`` holds ``tags`` (zlib compressed pickle), ``email`` and
  ``last_active`` (plain pickle).

Rows are written with ``sqlitedict==1.7.0`` exactly like upstream
(``autocommit=True``).  Deliberately unusable values are written as raw bytes
so the exporter has something to report.

Usage::

    python make_legacy_db.py --input <json> --output-dir <dir>

The databases are inputs of the read-only exporter and must only ever live in
a temporary directory.
"""

import argparse
import json
import os
import pickle
import sqlite3
import zlib

from sqlitedict import SqliteDict

PAPERS_DB = "papers.db"
DICT_DB = "dict.db"

# Fixed payload of the `truncated` corrupt kind.
SMALL_DICT = {"_time": 1700000000}


class CompressedSqliteDict(SqliteDict):
    """Same encode/decode pair as upstream ``aslite/db.py``."""

    def __init__(self, *args, **kwargs):
        def encode(obj):
            return sqlite3.Binary(zlib.compress(pickle.dumps(obj, pickle.HIGHEST_PROTOCOL)))

        def decode(obj):
            return pickle.loads(zlib.decompress(bytes(obj)))

        super().__init__(*args, **kwargs, encode=encode, decode=decode)


def corrupt_bytes(kind, compressed):
    """Deterministic raw value of one corrupt kind.

    ``compressed`` selects the storage flavour of the target table: the
    ``papers`` and ``tags`` tables hold zlib compressed pickles, the
    ``metas``, ``email`` and ``last_active`` tables hold plain pickles.
    """
    if kind == "zlib":
        return b"not-a-zlib-stream"
    if kind == "pickle":
        payload = b"\x80\x04not-a-pickle"
        return zlib.compress(payload) if compressed else payload
    if kind == "truncated":
        payload = pickle.dumps(SMALL_DICT, pickle.HIGHEST_PROTOCOL)
        if compressed:
            payload = zlib.compress(payload)
        return payload[:10]
    if kind == "not_a_mapping":
        payload = pickle.dumps([1, 2, 3], pickle.HIGHEST_PROTOCOL)
        return zlib.compress(payload) if compressed else payload
    raise SystemExit("unknown corrupt kind %r" % (kind,))


def is_corrupt_marker(value):
    return isinstance(value, dict) and set(value) == {"__corrupt__"}


def write_raw(table, key, raw):
    """Store ``raw`` bytes verbatim, bypassing the table's encoder."""
    table.conn.execute(
        'REPLACE INTO "%s" (key, value) VALUES (?,?)' % table.tablename,
        (key, raw),
    )
    table.commit()


def write_value(table, key, value, compressed):
    if is_corrupt_marker(value):
        write_raw(table, key, corrupt_bytes(value["__corrupt__"], compressed))
    else:
        table[key] = value


def write_metas(table, key, item):
    if "metas_corrupt" in item:
        write_raw(table, key, corrupt_bytes(item["metas_corrupt"], False))
    elif "metas_time" in item:
        table[key] = {"_time": item["metas_time"]}


def build(input_path, output_dir):
    with open(input_path, "r", encoding="utf-8") as handle:
        spec = json.load(handle)

    os.makedirs(output_dir, exist_ok=True)
    papers_path = os.path.join(output_dir, PAPERS_DB)
    dict_path = os.path.join(output_dir, DICT_DB)
    for path in (papers_path, dict_path):
        if os.path.exists(path):
            os.remove(path)

    papers = CompressedSqliteDict(papers_path, tablename="papers", flag="c", autocommit=True)
    try:
        for item in spec.get("papers", []):
            key = item["key"]
            if "corrupt" in item:
                write_raw(papers, key, corrupt_bytes(item["corrupt"], True))
            else:
                papers[key] = item["entry"]
    finally:
        papers.close()

    metas = SqliteDict(papers_path, tablename="metas", flag="c", autocommit=True)
    try:
        for item in spec.get("papers", []):
            write_metas(metas, item["key"], item)
        for item in spec.get("metas_only", []):
            metas[item["key"]] = {"_time": item["time"]}
    finally:
        metas.close()

    tags = CompressedSqliteDict(dict_path, tablename="tags", flag="c", autocommit=True)
    try:
        for username, value in spec.get("tags", {}).items():
            if is_corrupt_marker(value):
                write_raw(tags, username, corrupt_bytes(value["__corrupt__"], True))
                continue
            table = {}
            for name, favorites in value.items():
                # Upstream stores a set of paper ids per tag.
                table[name] = set(favorites) if isinstance(favorites, list) else favorites
            tags[username] = table
    finally:
        tags.close()

    email = SqliteDict(dict_path, tablename="email", flag="c", autocommit=True)
    try:
        for username, value in spec.get("email", {}).items():
            write_value(email, username, value, False)
    finally:
        email.close()

    last_active = SqliteDict(dict_path, tablename="last_active", flag="c", autocommit=True)
    try:
        for username, value in spec.get("last_active", {}).items():
            write_value(last_active, username, value, False)
    finally:
        last_active.close()

    return papers_path, dict_path


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--input", required=True, help="synthetic legacy input JSON")
    parser.add_argument("--output-dir", required=True, help="directory for papers.db and dict.db")
    args = parser.parse_args(argv)

    build(args.input, args.output_dir)


if __name__ == "__main__":
    main()
