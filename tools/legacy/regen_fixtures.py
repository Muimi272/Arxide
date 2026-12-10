"""Regenerate or verify the committed legacy export fixtures.

For every scenario the synthetic legacy databases are generated in a temporary
directory, exported into a temporary directory and the expected reconciliation
is computed from that temporary package.  The legacy ``papers.db`` and
``dict.db`` never leave the temporary directory and are never committed.

Usage::

    python regen_fixtures.py --check   # verify, non-zero exit on any difference
    python regen_fixtures.py --write   # overwrite the committed fixtures

``--check`` is the default.  The identity map is authored, not generated: it is
validated, re-serialised in its canonical form and compared byte for byte.
"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile

TOOLS_DIR = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(os.path.dirname(TOOLS_DIR))
FIXTURE_ROOT = os.path.join(REPO_ROOT, "tests", "fixtures", "legacy")
SCENARIOS = ("baseline", "anomalies")

PACKAGE_FILES = ("papers.jsonl", "users.jsonl", "export_issues.jsonl", "manifest.json")
DB_SUFFIXES = (".db", ".db-wal", ".db-shm", ".sqlite", ".sqlite-wal", ".sqlite-shm")
SKIPPED_DIRS = {".git", "target"}


def fail(message):
    raise SystemExit("regen_fixtures: %s" % message)


def run_tool(script, *args):
    result = subprocess.run(
        [sys.executable, os.path.join(TOOLS_DIR, script)] + list(args),
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        fail(
            "%s failed with exit code %d\n%s%s"
            % (script, result.returncode, result.stdout, result.stderr)
        )


def canonical_identity_map(source, destination):
    """Validate the authored identity map and write its canonical form."""
    with open(source, "rb") as handle:
        data = handle.read()
    if data.startswith(b"\xef\xbb\xbf"):
        fail("the identity map must not start with a byte order mark")
    text = data.decode("utf-8")
    body = text[:-1] if text.endswith("\n") else text

    lines = []
    usernames = set()
    identities = set()
    if body:
        for number, line in enumerate(body.split("\n"), start=1):
            if not line:
                fail("identity map line %d is empty" % number)
            record = json.loads(line)
            mapping = {}
            for field in ("legacy_username", "issuer", "subject"):
                value = record.get(field)
                if not isinstance(value, str) or not value or value.strip() != value:
                    fail("identity map line %d has an unusable %s" % (number, field))
                mapping[field] = value
            if mapping["legacy_username"] in usernames:
                fail("identity map line %d repeats a legacy account" % number)
            identity = (mapping["issuer"], mapping["subject"])
            if identity in identities:
                fail("identity map line %d repeats a target identity" % number)
            usernames.add(mapping["legacy_username"])
            identities.add(identity)
            lines.append(json.dumps(mapping, ensure_ascii=False, separators=(",", ":")))

    payload = "".join(line + "\n" for line in lines).encode("utf-8")
    with open(destination, "wb") as handle:
        handle.write(payload)


def check_mapped_accounts(map_path, export_dir):
    with open(map_path, "r", encoding="utf-8") as handle:
        mapped = [json.loads(line)["legacy_username"] for line in handle if line.strip()]
    with open(os.path.join(export_dir, "users.jsonl"), "r", encoding="utf-8") as handle:
        accounts = {json.loads(line)["legacy_username"] for line in handle if line.strip()}
    for username in mapped:
        if username not in accounts:
            fail("identity map account %r is not part of users.jsonl" % username)


def regenerate(scenario, workdir):
    input_path = os.path.join(FIXTURE_ROOT, "input", "%s.json" % scenario)
    if not os.path.isfile(input_path):
        fail("missing synthetic input %s" % input_path)
    map_source = os.path.join(FIXTURE_ROOT, scenario, "identity-map.jsonl")
    if not os.path.isfile(map_source):
        fail("missing identity map %s" % map_source)

    db_dir = os.path.join(workdir, "db")
    export_dir = os.path.join(workdir, "export")
    map_path = os.path.join(workdir, "identity-map.jsonl")
    expected_path = os.path.join(workdir, "expected-report.json")

    canonical_identity_map(map_source, map_path)
    run_tool("make_legacy_db.py", "--input", input_path, "--output-dir", db_dir)
    run_tool(
        "export_legacy.py",
        "--papers-db",
        os.path.join(db_dir, "papers.db"),
        "--dict-db",
        os.path.join(db_dir, "dict.db"),
        "--output",
        export_dir,
    )
    check_mapped_accounts(map_path, export_dir)
    run_tool(
        "expected_report.py",
        "--package",
        export_dir,
        "--identity-map",
        map_path,
        "--output",
        expected_path,
        "--scenario",
        scenario,
    )

    candidates = [("identity-map.jsonl", map_path), ("expected-report.json", expected_path)]
    for name in PACKAGE_FILES:
        candidates.append((os.path.join("export", name), os.path.join(export_dir, name)))
    return candidates


def compare(committed, candidate):
    if not os.path.isfile(committed):
        return "missing"
    with open(committed, "rb") as left, open(candidate, "rb") as right:
        return "identical" if left.read() == right.read() else "different"


def stray_databases():
    found = []
    for directory, subdirs, files in os.walk(REPO_ROOT):
        subdirs[:] = [name for name in subdirs if name not in SKIPPED_DIRS]
        for name in files:
            if name.endswith(DB_SUFFIXES):
                found.append(os.path.join(directory, name))
    return found


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="verify the committed fixtures")
    mode.add_argument("--write", action="store_true", help="overwrite the committed fixtures")
    args = parser.parse_args(argv)
    write = bool(args.write)

    differences = 0
    for scenario in SCENARIOS:
        workdir = tempfile.mkdtemp(prefix="arxide-legacy-%s-" % scenario)
        try:
            for relative, candidate in regenerate(scenario, workdir):
                committed = os.path.join(FIXTURE_ROOT, scenario, relative)
                label = "%s/%s" % (scenario, relative.replace(os.sep, "/"))
                if write:
                    os.makedirs(os.path.dirname(committed), exist_ok=True)
                    shutil.copyfile(candidate, committed)
                    print("written    %s" % label)
                else:
                    verdict = compare(committed, candidate)
                    print("%-10s %s" % (verdict, label))
                    if verdict != "identical":
                        differences += 1
        finally:
            shutil.rmtree(workdir, ignore_errors=True)

    stray = stray_databases()
    for path in stray:
        print("stray database file %s" % path)
    if stray:
        fail("a database file must never be written into the repository")

    if not write and differences:
        fail("%d committed fixture file(s) differ" % differences)
    print("all committed fixtures are up to date" if not write else "fixtures written")


if __name__ == "__main__":
    main()
