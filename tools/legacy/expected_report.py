"""Independent reconciliation expectation of one export package import.

Reads the export package and an identity map and writes the reports plus the
target state the Arxide importer must produce for

* ``dry_run``  prediction against an empty, freshly migrated database,
* ``import``   the first applied run against that empty database,
* ``reimport`` the same package and map applied again to the resulting database.

Nothing here runs the importer or reuses its logic: every number is derived
from the package, the identity map and the documented import rules.

Usage::

    python expected_report.py --package <dir> --identity-map <jsonl> \
        --output <json> --scenario <name>
"""

import argparse
import hashlib
import json
import os

BATCH_SIZE = 500
REPORT_FORMAT_VERSION = 1

PAPERS_FILE = "papers.jsonl"
USERS_FILE = "users.jsonl"
ISSUES_FILE = "export_issues.jsonl"
MANIFEST_FILE = "manifest.json"
PACKAGE_FILES = (PAPERS_FILE, USERS_FILE, ISSUES_FILE)

PAPER_FIELDS = (
    "arxiv_id",
    "legacy_key",
    "version",
    "title",
    "abstract",
    "submitted_at",
    "updated_at",
    "abs_url",
    "pdf_url",
    "authors",
    "categories",
)
USER_FIELDS = ("legacy_username", "email", "last_active_at", "tags")
ISSUE_FIELDS = ("kind", "source", "key", "detail")


def fail(message):
    raise SystemExit("expected_report: %s" % message)


def read_jsonl(directory, name, entry):
    path = os.path.join(directory, name)
    with open(path, "rb") as handle:
        data = handle.read()
    if hashlib.sha256(data).hexdigest() != entry["sha256"]:
        fail("%s does not match the sha256 of %s" % (name, MANIFEST_FILE))
    if data.startswith(b"\xef\xbb\xbf"):
        fail("%s must not start with a byte order mark" % name)
    if b"\r" in data:
        fail("%s must use LF line endings" % name)
    text = data.decode("utf-8")
    records = []
    if text:
        if not text.endswith("\n"):
            fail("%s must end with a newline" % name)
        for number, line in enumerate(text[:-1].split("\n"), start=1):
            if not line:
                fail("%s line %d is empty" % (name, number))
            records.append(json.loads(line))
    if len(records) != entry["records"]:
        fail("%s holds %d records, %s records %d" % (name, len(records), MANIFEST_FILE, entry["records"]))
    return records


def expect_fields(record, fields, what):
    if set(record) != set(fields):
        fail("%s has fields %s, expected %s" % (what, sorted(record), sorted(fields)))


def read_package(directory):
    with open(os.path.join(directory, MANIFEST_FILE), "rb") as handle:
        manifest = json.loads(handle.read().decode("utf-8"))
    expect_fields(manifest, ("format_version", "files"), MANIFEST_FILE)
    if manifest["format_version"] != 1:
        fail("%s has format_version %r" % (MANIFEST_FILE, manifest["format_version"]))

    entries = {}
    for entry in manifest["files"]:
        expect_fields(entry, ("name", "records", "sha256"), "a %s file entry" % MANIFEST_FILE)
        if entry["name"] in entries:
            fail("%s lists %s more than once" % (MANIFEST_FILE, entry["name"]))
        entries[entry["name"]] = entry
    if sorted(entries) != sorted(PACKAGE_FILES):
        fail("%s must list exactly %s" % (MANIFEST_FILE, ", ".join(PACKAGE_FILES)))

    papers = read_jsonl(directory, PAPERS_FILE, entries[PAPERS_FILE])
    for record in papers:
        expect_fields(record, PAPER_FIELDS, "a %s record" % PAPERS_FILE)
        for category in record["categories"]:
            expect_fields(category, ("code", "is_primary"), "a %s category" % PAPERS_FILE)
    users = read_jsonl(directory, USERS_FILE, entries[USERS_FILE])
    for record in users:
        expect_fields(record, USER_FIELDS, "a %s record" % USERS_FILE)
        for tag in record["tags"]:
            expect_fields(tag, ("name", "papers"), "a %s tag" % USERS_FILE)
    issues = read_jsonl(directory, ISSUES_FILE, entries[ISSUES_FILE])
    for record in issues:
        expect_fields(record, ISSUE_FIELDS, "a %s record" % ISSUES_FILE)

    return {"format_version": manifest["format_version"], "papers": papers, "users": users, "issues": issues}


def read_identity_map(path):
    with open(path, "rb") as handle:
        data = handle.read()
    if data.startswith(b"\xef\xbb\xbf"):
        fail("the identity map must not start with a byte order mark")
    text = data.decode("utf-8")
    body = text[:-1] if text.endswith("\n") else text

    mappings = {}
    identities = set()
    if not body:
        return mappings
    for number, line in enumerate(body.split("\n"), start=1):
        record = json.loads(line)
        for field in ("legacy_username", "issuer", "subject"):
            value = record.get(field)
            if not isinstance(value, str) or not value or value.strip() != value:
                fail("identity map line %d has an unusable %s" % (number, field))
        if record["legacy_username"] in mappings:
            fail("identity map line %d repeats a legacy account" % number)
        identity = (record["issuer"], record["subject"])
        if identity in identities:
            fail("identity map line %d repeats a target identity" % number)
        identities.add(identity)
        mappings[record["legacy_username"]] = {
            "issuer": record["issuer"],
            "subject": record["subject"],
        }
    return mappings


def build_papers(papers, applied, reimport):
    inserted = 0
    skipped_same = 0
    batches = []
    committed_batches = 0

    for index, start in enumerate(range(0, len(papers), BATCH_SIZE), start=1):
        chunk = papers[start : start + BATCH_SIZE]
        if reimport:
            written = 0
            skipped_same += len(chunk)
        else:
            written = len(chunk)
            inserted += len(chunk)
        committed = applied and written > 0
        if committed:
            committed_batches += 1
        batches.append(
            {
                "index": index,
                "line_start": start + 1,
                "line_end": start + len(chunk),
                "written": written,
                "committed": committed,
            }
        )

    return {
        "legacy_records": len(papers),
        "inserted": inserted,
        "updated": 0,
        "skipped_same": skipped_same,
        "skipped_newer": 0,
        "id_differences": sum(1 for paper in papers if paper["legacy_key"] != paper["arxiv_id"]),
        "version_differences": 0,
        "time_differences": 0,
        "author_differences": 0,
        "category_differences": 0,
        "committed_batches": committed_batches,
        "batches": batches,
    }


def build_users(users, identity_map, package_ids, applied, reimport):
    mapped = 0
    unmapped = 0
    transactions = 0
    claims = []
    skipped = []
    orphan_entries = []
    tags_created = 0
    tags_existing = 0
    favorites_created = 0
    favorites_existing = 0
    emails_applied = 0
    emails_preserved = 0
    legacy_with_email = 0
    rank = 0

    for record in users:
        username = record["legacy_username"]
        if record["email"] is not None:
            legacy_with_email += 1

        mapping = identity_map.get(username)
        if mapping is None:
            unmapped += 1
            skipped.append(
                {
                    "legacy_username": username,
                    "status": "skipped_unmapped",
                    "tags": len(record["tags"]),
                    "favorites": sum(len(tag["papers"]) for tag in record["tags"]),
                    "has_email": record["email"] is not None,
                    "has_last_active": record["last_active_at"] is not None,
                }
            )
            continue

        mapped += 1
        rank += 1
        resolvable = 0
        for tag in record["tags"]:
            for paper in tag["papers"]:
                if paper in package_ids:
                    resolvable += 1
                else:
                    orphan_entries.append(
                        {"legacy_username": username, "tag": tag["name"], "paper": paper}
                    )

        if reimport:
            action = "reused"
            email_applied = False
            last_active_applied = False
            claim_tags = 0
            claim_favorites = 0
            tags_existing += len(record["tags"])
            favorites_existing += resolvable
            if record["email"] is not None:
                emails_preserved += 1
        else:
            action = "created"
            email_applied = record["email"] is not None
            last_active_applied = record["last_active_at"] is not None
            claim_tags = len(record["tags"])
            claim_favorites = resolvable
            tags_created += claim_tags
            favorites_created += claim_favorites
            if email_applied:
                emails_applied += 1
            if applied:
                transactions += 1

        claims.append(
            {
                "legacy_username": username,
                "issuer": mapping["issuer"],
                "subject": mapping["subject"],
                # A prediction cannot know the surrogate key of a user row that
                # does not exist yet.
                "user_id": None if not applied and not reimport else rank,
                "action": action,
                "email_applied": email_applied,
                "last_active_applied": last_active_applied,
                "tags_created": claim_tags,
                "favorites_created": claim_favorites,
            }
        )

    users_section = {
        "legacy_records": len(users),
        "mapped": mapped,
        "unmapped": unmapped,
        "claimed_new_users": sum(1 for claim in claims if claim["action"] == "created"),
        "claimed_existing_users": sum(1 for claim in claims if claim["action"] == "merged"),
        "already_claimed": sum(1 for claim in claims if claim["action"] == "reused"),
        "transactions_committed": transactions,
        "claims": claims,
        "skipped_unmapped": skipped,
    }
    tags_section = {"created": tags_created, "existing": tags_existing}
    favorites_section = {
        "created": favorites_created,
        "existing": favorites_existing,
        "orphan": len(orphan_entries),
        "orphan_entries": orphan_entries,
    }
    emails_section = {
        "legacy_with_email": legacy_with_email,
        "applied": emails_applied,
        "preserved": emails_preserved,
    }
    return users_section, tags_section, favorites_section, emails_section


def build_report(mode, package, identity_map, applied, reimport, generation_before):
    papers = package["papers"]
    users = package["users"]
    package_ids = {paper["arxiv_id"] for paper in papers}

    papers_section = build_papers(papers, applied, reimport)
    users_section, tags_section, favorites_section, emails_section = build_users(
        users, identity_map, package_ids, applied, reimport
    )

    by_kind = {}
    for issue in package["issues"]:
        by_kind[issue["kind"]] = by_kind.get(issue["kind"], 0) + 1

    batches_committed = papers_section["committed_batches"]
    return {
        "format_version": REPORT_FORMAT_VERSION,
        "mode": mode,
        "package": {
            "format_version": package["format_version"],
            "papers": len(papers),
            "users": len(users),
            "export_issues": len(package["issues"]),
        },
        "papers": papers_section,
        "users": users_section,
        "tags": tags_section,
        "favorites": favorites_section,
        "emails": emails_section,
        "source_issues": {
            "total": len(package["issues"]),
            "by_kind": {
                kind: by_kind[kind] for kind in sorted(by_kind, key=lambda item: item.encode("utf-8"))
            },
        },
        "corpus_generation": {
            "before": generation_before,
            "after": generation_before + batches_committed,
            "batches_committed": batches_committed,
        },
        "failure": None,
    }


def build_state(package, identity_map, committed_batches):
    papers = package["papers"]
    package_ids = {paper["arxiv_id"] for paper in papers}
    mapped = [
        record for record in package["users"] if record["legacy_username"] in identity_map
    ]
    return {
        "papers": len(papers),
        "paper_authors": sum(len(paper["authors"]) for paper in papers),
        "paper_categories": sum(len(paper["categories"]) for paper in papers),
        "authors": len({name for paper in papers for name in paper["authors"]}),
        "categories": len({category["code"] for paper in papers for category in paper["categories"]}),
        "paper_fts": len(papers),
        "users": len(mapped),
        "legacy_account_claims": len(mapped),
        "tags": sum(len(record["tags"]) for record in mapped),
        "tagged_papers": sum(
            1
            for record in mapped
            for tag in record["tags"]
            for paper in tag["papers"]
            if paper in package_ids
        ),
        "corpus_generation": committed_batches,
    }


def build_papers_state(papers):
    return [
        {
            "arxiv_id": paper["arxiv_id"],
            "version": paper["version"],
            "title": paper["title"],
            "submitted_at": paper["submitted_at"],
            "updated_at": paper["updated_at"],
            "authors": list(paper["authors"]),
            "categories": [
                {"code": category["code"], "is_primary": category["is_primary"]}
                for category in sorted(
                    paper["categories"], key=lambda item: item["code"].encode("utf-8")
                )
            ],
        }
        for paper in sorted(papers, key=lambda item: item["arxiv_id"].encode("utf-8"))
    ]


def build_user_data(users, identity_map, package_ids):
    rows = []
    rank = 0
    for record in users:
        mapping = identity_map.get(record["legacy_username"])
        if mapping is None:
            continue
        rank += 1
        rows.append(
            {
                "user_id": rank,
                "issuer": mapping["issuer"],
                "subject": mapping["subject"],
                "username": record["legacy_username"],
                "email": record["email"],
                "last_active_at": record["last_active_at"],
                "tags": [
                    {
                        "name": tag["name"],
                        "papers": sorted(
                            (paper for paper in tag["papers"] if paper in package_ids),
                            key=lambda item: item.encode("utf-8"),
                        ),
                    }
                    for tag in sorted(record["tags"], key=lambda item: item["name"].encode("utf-8"))
                ],
            }
        )
    return rows


def build(package_dir, identity_map_path):
    package = read_package(package_dir)
    identity_map = read_identity_map(identity_map_path)

    dry_run = build_report("dry_run", package, identity_map, False, False, 0)
    first_import = build_report("import", package, identity_map, True, False, 0)
    generation_after_import = first_import["corpus_generation"]["after"]
    reimport = build_report(
        "import", package, identity_map, True, True, generation_after_import
    )

    package_ids = {paper["arxiv_id"] for paper in package["papers"]}

    return {
        "dry_run": dry_run,
        "import": first_import,
        "reimport": reimport,
        "state_after_import": build_state(
            package, identity_map, first_import["papers"]["committed_batches"]
        ),
        "papers_after_import": build_papers_state(package["papers"]),
        "user_data_after_import": build_user_data(
            package["users"], identity_map, package_ids
        ),
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package", required=True, help="export package directory")
    parser.add_argument("--identity-map", required=True, help="identity map JSONL")
    parser.add_argument("--output", required=True, help="expected report JSON")
    parser.add_argument("--scenario", required=True, help="scenario name")
    args = parser.parse_args(argv)

    if not args.scenario.strip():
        fail("--scenario must not be empty")

    expected = build(args.package, args.identity_map)
    payload = (json.dumps(expected, indent=2, ensure_ascii=False) + "\n").encode("utf-8")
    with open(args.output, "wb") as handle:
        handle.write(payload)


if __name__ == "__main__":
    main()
