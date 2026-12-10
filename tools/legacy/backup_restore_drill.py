#!/usr/bin/env python3
"""Phase 2 backup and restore drill (docs/WORKFLOW.md section 7).

The drill runs on a temporary target database that already holds pre-import
records:

1. migrate the target database and import a small seed package so that
   committed records exist before the drill;
2. create a consistent snapshot with ``sqlite3.Connection.backup()`` and record
   its SHA-256 and schema version;
3. install a ``BEFORE INSERT ON papers`` trigger that fails the 502nd paper of
   the main package, run ``arxide db import`` and check that the first batch
   survived, the second batch rolled back and the account phase never started;
4. re-verify the snapshot checksum, copy it into a new data directory, run
   ``arxide db migrate --check`` there and compare schema, foreign keys,
   papers, users, tags, FTS documents and the corpus generation with the
   pre-import state;
5. re-import the main package into the restored database and check the result.

Usage::

    python tools/legacy/backup_restore_drill.py --binary target/debug/arxide.exe

Exits non-zero on the first failed check and prints a JSON summary otherwise.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from pathlib import Path

PAPER_COUNT = 502
SEED_PAPERS = 3
TRIGGER_NAME = "inject_import_failure"


def sha256_of(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def paper_record(index: int, prefix: str) -> dict:
    arxiv_id = f"{prefix}.{index:05d}"
    timestamp = 1_704_000_000 + index
    return {
        "arxiv_id": arxiv_id,
        "legacy_key": arxiv_id,
        "version": 1,
        "title": f"Drill paper {arxiv_id}",
        "abstract": f"Abstract of drill paper {arxiv_id} about diffusion models.",
        "submitted_at": timestamp,
        "updated_at": timestamp,
        "abs_url": f"https://arxiv.org/abs/{arxiv_id}v1",
        "pdf_url": f"https://arxiv.org/pdf/{arxiv_id}v1",
        "authors": [f"Drill Author {index}"],
        "categories": [{"code": "cs.CV", "is_primary": True}],
    }


def write_package(directory: Path, prefix: str, count: int, user: dict) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    papers = "".join(
        json.dumps(paper_record(index, prefix), ensure_ascii=False, separators=(",", ":"))
        + "\n"
        for index in range(1, count + 1)
    )
    users = json.dumps(user, ensure_ascii=False, separators=(",", ":")) + "\n"
    issues = ""

    (directory / "papers.jsonl").write_bytes(papers.encode("utf-8"))
    (directory / "users.jsonl").write_bytes(users.encode("utf-8"))
    (directory / "export_issues.jsonl").write_bytes(issues.encode("utf-8"))

    manifest = {
        "format_version": 1,
        "files": [
            {
                "name": "papers.jsonl",
                "records": count,
                "sha256": hashlib.sha256(papers.encode("utf-8")).hexdigest(),
            },
            {
                "name": "users.jsonl",
                "records": 1,
                "sha256": hashlib.sha256(users.encode("utf-8")).hexdigest(),
            },
            {
                "name": "export_issues.jsonl",
                "records": 0,
                "sha256": hashlib.sha256(issues.encode("utf-8")).hexdigest(),
            },
        ],
    }
    with (directory / "manifest.json").open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(json.dumps(manifest, indent=2) + "\n")


def write_identity_map(path: Path, legacy_username: str, subject: str) -> None:
    line = json.dumps(
        {
            "legacy_username": legacy_username,
            "issuer": "arxide-test-proxy",
            "subject": subject,
        },
        ensure_ascii=False,
        separators=(",", ":"),
    )
    with path.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(line + "\n")


def run_cli(binary: Path, data_dir: Path, args: list[str]) -> subprocess.CompletedProcess:
    env = dict(os.environ)
    env.pop("ARXIDE_CONFIG_FILE", None)
    env.pop("RUST_LOG", None)
    env["DATA_DIR"] = str(data_dir)
    env["DATABASE_PATH"] = str(data_dir / "arxide.db")
    return subprocess.run(
        [str(binary), *args],
        cwd=str(data_dir),
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )


def query(database: Path, sql: str) -> int:
    connection = sqlite3.connect(f"file:{database}?mode=ro", uri=True)
    try:
        return int(connection.execute(sql).fetchone()[0])
    finally:
        connection.close()


def state(database: Path) -> dict:
    connection = sqlite3.connect(f"file:{database}?mode=ro", uri=True)
    try:
        counts = {
            table: int(connection.execute(f"SELECT count(*) FROM {table}").fetchone()[0])
            for table in (
                "papers",
                "paper_authors",
                "paper_categories",
                "authors",
                "categories",
                "paper_fts",
                "users",
                "legacy_account_claims",
                "tags",
                "tagged_papers",
            )
        }
        generation = int(
            connection.execute(
                "SELECT corpus_generation FROM instance_settings WHERE singleton = 1"
            ).fetchone()[0]
        )
        schema_version = int(
            connection.execute(
                "SELECT schema_version FROM instance_settings WHERE singleton = 1"
            ).fetchone()[0]
        )
        foreign_key_violations = len(connection.execute("PRAGMA foreign_key_check").fetchall())
        return {
            **counts,
            "corpus_generation": generation,
            "schema_version": schema_version,
            "foreign_key_violations": foreign_key_violations,
        }
    finally:
        connection.close()


def check(condition: bool, message: str) -> None:
    if not condition:
        raise SystemExit(f"drill check failed: {message}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, help="path to the arxide binary")
    parser.add_argument("--keep", action="store_true", help="keep the temporary directory")
    arguments = parser.parse_args()
    binary = Path(arguments.binary).resolve()
    check(binary.is_file(), f"binary not found: {binary}")

    workdir = Path(tempfile.mkdtemp(prefix="arxide-backup-drill-"))
    summary: dict = {"workdir": str(workdir)}
    try:
        original = workdir / "original"
        original.mkdir()
        seed_package = workdir / "seed-package"
        main_package = workdir / "main-package"
        seed_map = workdir / "seed-map.jsonl"
        main_map = workdir / "main-map.jsonl"

        write_package(
            seed_package,
            "2400",
            SEED_PAPERS,
            {
                "legacy_username": "legacy-seed",
                "email": "seed@example.org",
                "last_active_at": 1_700_000_000,
                "tags": [{"name": "seed", "papers": ["2400.00001", "2400.00002"]}],
            },
        )
        write_identity_map(seed_map, "legacy-seed", "seed-stable-id")
        write_package(
            main_package,
            "2401",
            PAPER_COUNT,
            {
                "legacy_username": "legacy-cli",
                "email": "cli@example.org",
                "last_active_at": 1_700_000_100,
                "tags": [{"name": "todo", "papers": ["2401.00001", "2401.00502"]}],
            },
        )
        write_identity_map(main_map, "legacy-cli", "cli-stable-id")

        migrate = run_cli(binary, original, ["db", "migrate"])
        check(migrate.returncode == 0, f"db migrate failed: {migrate.stderr}")

        seed = run_cli(
            binary,
            original,
            [
                "db",
                "import",
                "--input",
                str(seed_package),
                "--identity-map",
                str(seed_map),
            ],
        )
        check(seed.returncode == 0, f"seed import failed: {seed.stderr}")

        # Keep a connection open so the WAL file survives and the snapshot has
        # to read committed records that still live in the WAL.
        holder = sqlite3.connect(str(original / "arxide.db"))
        holder.execute("SELECT count(*) FROM papers").fetchone()
        wal_path = original / "arxide.db-wal"
        check(wal_path.is_file(), "expected a WAL file next to the target database")

        pre_import = state(original / "arxide.db")
        summary["pre_import"] = pre_import

        snapshot = workdir / "arxide-snapshot.db"
        source = sqlite3.connect(str(original / "arxide.db"))
        target = sqlite3.connect(str(snapshot))
        try:
            source.backup(target)
        finally:
            target.close()
            source.close()
        snapshot_sha256 = sha256_of(snapshot)
        summary["snapshot"] = {
            "path": str(snapshot),
            "sha256": snapshot_sha256,
            "schema_version": pre_import["schema_version"],
            "wal_present": True,
        }
        check(
            state(snapshot) == pre_import,
            "the snapshot must hold the pre-import state",
        )

        trigger = sqlite3.connect(str(original / "arxide.db"))
        try:
            trigger.execute(
                f"CREATE TRIGGER {TRIGGER_NAME} BEFORE INSERT ON papers "
                "WHEN NEW.arxiv_id = '2401.00502' "
                "BEGIN SELECT RAISE(ABORT, 'injected import failure'); END"
            )
            trigger.commit()
        finally:
            trigger.close()

        failed = run_cli(
            binary,
            original,
            [
                "db",
                "import",
                "--input",
                str(main_package),
                "--identity-map",
                str(main_map),
            ],
        )
        check(failed.returncode == 1, f"expected exit code 1, got {failed.returncode}")
        report = json.loads(failed.stdout)
        summary["failed_run"] = {
            "exit_code": failed.returncode,
            "failure": report["failure"],
            "committed_batches": report["papers"]["committed_batches"],
            "corpus_generation": report["corpus_generation"],
        }
        check(report["failure"]["file"] == "papers.jsonl", "failure file")
        check(report["failure"]["batch"] == 2, "failure batch")
        check(report["failure"]["line_start"] == 501, "failure line start")
        check(report["failure"]["line_end"] == 502, "failure line end")
        check(report["failure"]["committed_batches"] == 1, "committed batches")
        check(report["users"]["transactions_committed"] == 0, "account phase must not start")

        failed_state = state(original / "arxide.db")
        summary["failed_state"] = failed_state
        check(
            failed_state["papers"] == pre_import["papers"] + 500,
            "the first batch must be committed",
        )
        check(
            failed_state["paper_fts"] == pre_import["paper_fts"] + 500,
            "the first batch must be indexed",
        )
        check(
            failed_state["corpus_generation"] == pre_import["corpus_generation"] + 1,
            "only the first batch may publish a generation",
        )
        check(
            query(
                original / "arxide.db",
                "SELECT count(*) FROM papers WHERE arxiv_id IN ('2401.00501', '2401.00502')",
            )
            == 0,
            "the failed batch must not leave papers behind",
        )
        check(failed_state["users"] == pre_import["users"], "no new accounts")
        check(failed_state["tags"] == pre_import["tags"], "no new tags")

        check(sha256_of(snapshot) == snapshot_sha256, "the snapshot must not change")

        restored = workdir / "restored"
        restored.mkdir()
        shutil.copyfile(snapshot, restored / "arxide.db")
        check(
            run_cli(binary, restored, ["db", "migrate", "--check"]).returncode == 0,
            "the restored database must pass `db migrate --check`",
        )
        restored_state = state(restored / "arxide.db")
        summary["restored_state"] = restored_state
        check(restored_state == pre_import, "the restored database must equal the pre-import state")
        check(restored_state["foreign_key_violations"] == 0, "no foreign key violations")

        resumed = run_cli(
            binary,
            restored,
            [
                "db",
                "import",
                "--input",
                str(main_package),
                "--identity-map",
                str(main_map),
            ],
        )
        check(resumed.returncode == 0, f"re-import failed: {resumed.stderr}")
        resumed_report = json.loads(resumed.stdout)
        summary["resumed_run"] = {
            "exit_code": resumed.returncode,
            "papers": resumed_report["papers"],
            "users": resumed_report["users"],
            "corpus_generation": resumed_report["corpus_generation"],
        }
        check(resumed_report["papers"]["inserted"] == PAPER_COUNT, "all papers inserted")
        check(resumed_report["papers"]["committed_batches"] == 2, "both batches committed")
        check(resumed_report["users"]["transactions_committed"] == 1, "one account transaction")

        final_state = state(restored / "arxide.db")
        summary["final_state"] = final_state
        check(
            final_state["papers"] == pre_import["papers"] + PAPER_COUNT,
            "final paper count",
        )
        check(
            final_state["paper_fts"] == final_state["papers"],
            "one FTS document per paper",
        )
        check(final_state["users"] == pre_import["users"] + 1, "one new account")
        check(final_state["legacy_account_claims"] == 2, "two claims")
        check(final_state["tags"] == pre_import["tags"] + 1, "one new tag")
        check(final_state["tagged_papers"] == pre_import["tagged_papers"] + 2, "two new favorites")
        check(
            final_state["corpus_generation"] == pre_import["corpus_generation"] + 2,
            "two committed corpus transactions",
        )
        check(final_state["foreign_key_violations"] == 0, "no foreign key violations")

        holder.close()
        summary["result"] = "ok"
        print(json.dumps(summary, indent=2, sort_keys=True))
        return 0
    finally:
        if not arguments.keep:
            shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
