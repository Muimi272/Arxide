#!/usr/bin/env python3
"""Build a native Arxide release candidate from a clean Git commit."""

from __future__ import annotations

import argparse
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shutil
import sqlite3
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo


SUPPORTED_HOSTS = {
    "x86_64-pc-windows-msvc": "Windows",
    "x86_64-unknown-linux-gnu": "Linux",
}
FONT_LICENSES = {
    "instrument-sans": "instrument-sans-OFL.txt",
    "instrument-serif": "instrument-serif-OFL.txt",
}
DOCUMENTS = ("ACCEPTANCE_CRITERIA", "DEVELOPMENT_PLAN", "OPERATIONS", "README", "RELEASE_RECORD", "WORKFLOW")


class PackageError(Exception):
    pass


def text(command: list[str], cwd: Path, **options) -> str:
    return subprocess.check_output(command, cwd=cwd, encoding="utf-8", **options).strip()


def sha256(path: Path) -> str:
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def write_json(path: Path, payload: dict) -> Path:
    path.write_text(json.dumps(payload, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n")
    return path


def freeze(root: Path, commit: str, work: Path) -> Path:
    if not re.fullmatch(r"[0-9a-f]{40}", commit) or text(["git", "rev-parse", "HEAD"], root) != commit:
        raise PackageError("--commit must be the full SHA of the checked-out candidate")
    if text(["git", "status", "--porcelain=v1", "--untracked-files=all"], root):
        raise PackageError("the candidate checkout must be clean")
    source = work / "source"
    source.mkdir()
    tar_path = work / "source.tar"
    subprocess.run(
        ["git", "archive", "--format=tar", "--output", str(tar_path), commit],
        cwd=root,
        check=True,
    )
    with tarfile.open(tar_path) as archive:
        archive.extractall(source, filter="data")
    return source


def release_executable(target_dir: Path, target: str) -> Path:
    executable_name = "arxide.exe" if SUPPORTED_HOSTS[target] == "Windows" else "arxide"
    return target_dir / target / "release" / executable_name


def verify_build_artifact(
    executable: str | None,
    built: set[str],
    root_id: str,
    target_dir: Path,
    target: str,
) -> Path:
    if executable is None or root_id not in built:
        raise PackageError("the locked build did not report an arxide executable")

    expected = release_executable(target_dir, target)
    if not expected.is_file():
        raise PackageError(f"the locked build did not produce the expected artifact: {expected}")
    reported = Path(executable).resolve(strict=True)
    expected = expected.resolve(strict=True)
    if reported != expected:
        raise PackageError(f"Cargo reported an executable outside the selected target directory: {reported}")
    return expected


def build(source: Path, target_dir: Path, root_id: str, target: str) -> tuple[Path, set[str]]:
    command = [
        "cargo", "build", "--locked", "--release", "--package", "arxide", "--bin", "arxide",
        "--target", target, "--target-dir", str(target_dir),
        "--message-format=json-render-diagnostics",
    ]
    executable = None
    built = set()
    with subprocess.Popen(command, cwd=source, stdout=subprocess.PIPE) as cargo:
        assert cargo.stdout is not None
        for line in cargo.stdout:
            sys.stdout.buffer.write(line)
            sys.stdout.buffer.flush()
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                continue
            if not isinstance(message, dict) or message.get("reason") != "compiler-artifact":
                continue
            package_id = message["package_id"]
            built.add(package_id)
            artifact = message["target"]
            if package_id == root_id and artifact["name"] == "arxide" and artifact["kind"] == ["bin"]:
                executable = message["executable"]
        if code := cargo.wait():
            raise subprocess.CalledProcessError(code, command)
    return verify_build_artifact(executable, built, root_id, target_dir, target), built


def production_graph(
    tree: str, packages: dict[str, dict], built: set[str], root_id: str,
) -> dict[str, set[str]]:
    # The selected build can enable fewer features than workspace metadata.
    # Resolve the package-scoped tree back to the IDs Cargo actually built.
    package_ids = {}
    for package_id in sorted(built):
        package = packages.get(package_id)
        if package is None:
            raise PackageError(f"Cargo metadata is missing a built package: {package_id}")
        name, version = package["name"], package["version"]
        key = (name, version)
        if key in package_ids:
            raise PackageError(f"multiple Cargo sources for {name} {version} in the binary build")
        package_ids[key] = package_id

    graph: dict[str, set[str]] = {}
    parents: list[str] = []
    for line in tree.splitlines():
        match = re.fullmatch(r"([0-9]+) (\S+) v(\S+)(?: .*)?", line)
        if match is None:
            raise PackageError(f"unexpected Cargo dependency tree row: {line}")
        level, name, version = match.groups()
        depth = int(level)
        package_id = package_ids.get((name, version))
        if package_id is None:
            raise PackageError(f"Cargo tree includes a package absent from the binary build: {name} {version}")
        if depth > len(parents) or (depth == 0 and (graph or package_id != root_id)):
            raise PackageError("invalid root or depth in the Cargo dependency tree")
        del parents[depth:]
        graph.setdefault(package_id, set())
        if parents:
            graph[parents[-1]].add(package_id)
        parents.append(package_id)
    if graph.keys() != built:
        missing = ", ".join(sorted(built - graph.keys()))
        raise PackageError(f"Cargo tree is missing packages from the binary build: {missing}")
    return graph


def component(package: dict, checksum: str | None, kind: str) -> dict:
    name, version = package["name"], package["version"]
    purl = f"pkg:cargo/{name}@{version}"
    result = {"type": kind, "name": name, "version": version, "bom-ref": purl, "purl": purl}
    if license_expression := package["license"]:
        result["licenses"] = [{"expression": license_expression.replace("/", " OR ")}]
    if checksum is not None:
        result["hashes"] = [{"alg": "SHA-256", "content": checksum}]
    return result


def license_files(package: dict) -> dict[str, Path]:
    crate = Path(package["manifest_path"]).parent
    names = re.compile(r"^(LICENSE|LICENCE|COPYING|COPYRIGHT|NOTICE|UNLICENSE)(?:[.-_].*)?$", re.I)
    files = {path for path in crate.iterdir() if path.is_file() and names.fullmatch(path.name)}
    if declared := package["license_file"]:
        files.add(crate / declared)
    # Native AWS-LC carries its own notices in the shipped crate.
    if package["name"] == "aws-lc-sys":
        files.update((crate / "aws-lc").rglob("LICENSE"))
    prefix = f"licenses/{package['name']}-{package['version']}"
    return {f"{prefix}/{path.relative_to(crate).as_posix()}": path for path in files}


def sbom(
    source: Path, metadata: dict, built: set[str], tree: str, binary_sha: str, files: dict[str, Path],
) -> dict:
    root_id = metadata["resolve"]["root"]
    packages = {package["id"]: package for package in metadata["packages"]}
    graph = production_graph(tree, packages, built, root_id)
    with (source / "Cargo.lock").open("rb") as handle:
        lock = tomllib.load(handle)
    checksums = {
        (entry["name"], entry["version"], entry.get("source")): entry.get("checksum")
        for entry in lock["package"]
    }
    components = {}
    for package_id in graph:
        package = packages[package_id]
        key = (package["name"], package["version"], package["source"])
        if package_id == root_id:
            if key not in checksums:
                raise PackageError("the root package version is missing from Cargo.lock")
            components[package_id] = component(package, binary_sha, "application")
        else:
            checksum = checksums.get(key)
            if (package["source"] or "").startswith("registry+") and not checksum:
                raise PackageError(f"missing Cargo.lock checksum for {package['name']}")
            components[package_id] = component(package, checksum, "library")
            files.update(license_files(package))

    root_component = components.pop(root_id)
    references = {package_id: item["bom-ref"] for package_id, item in components.items()}
    references[root_id] = root_component["bom-ref"]
    dependencies = {
        references[package_id]: {references[dependency] for dependency in children}
        for package_id, children in graph.items()
    }
    items = list(components.values())
    for family, license_name in FONT_LICENSES.items():
        directory = source / "static" / "fonts"
        license_path = f"static/fonts/{license_name}"
        files[license_path] = source / license_path
        for font in sorted(directory.glob(f"{family}-*.woff2")):
            ref = font.relative_to(source).as_posix()
            items.append({
                "type": "data",
                "name": font.name,
                "bom-ref": ref,
                "licenses": [{"license": {"id": "OFL-1.1"}}],
                "hashes": [{"alg": "SHA-256", "content": sha256(font)}],
                "properties": [{"name": "arxide:license-file", "value": license_path}],
            })
            dependencies[ref] = set()
            dependencies[references[root_id]].add(ref)
    return {
        "$schema": "https://cyclonedx.org/schema/bom-1.6.schema.json",
        "bomFormat": "CycloneDX",
        "specVersion": "1.6",
        "version": 1,
        "metadata": {"component": root_component},
        "components": sorted(items, key=lambda item: item["bom-ref"]),
        "dependencies": [
            {"ref": reference, "dependsOn": sorted(children)}
            for reference, children in sorted(dependencies.items())
        ],
    }


def verify_binary(binary: Path, version: str, source: Path, work: Path) -> dict:
    scratch = work / "verify"
    scratch.mkdir()
    database = scratch / "arxide.db"
    env = {"DATA_DIR": str(scratch), "DATABASE_PATH": str(database), "LLM_ENABLED": "false"}
    if os.name == "nt":
        env["SystemRoot"] = os.environ["SystemRoot"]
    if text([str(binary), "--version"], scratch, env=env) != f"arxide {version}":
        raise PackageError("arxide --version does not match the locked package version")
    migrations = []
    for path in sorted((source / "migrations").glob("*.sql")):
        stem = re.fullmatch(r"([0-9]{4})_.+\.sql", path.name)
        if stem is None:
            raise PackageError(f"unexpected migration filename: {path.name}")
        migrations.append({
            "version": int(stem[1]), "path": path.relative_to(source).as_posix(), "sha256": sha256(path),
        })
    if not migrations:
        raise PackageError("no SQL migrations in the candidate")
    # The empty working directory makes this invocation use the embedded SQL.
    subprocess.run([str(binary), "db", "migrate"], cwd=scratch, env=env, check=True)
    subprocess.run([str(binary), "db", "migrate", "--check"], cwd=scratch, env=env, check=True)
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        applied = db.execute("SELECT version, checksum FROM schema_migrations ORDER BY version").fetchall()
    if applied != [(migration["version"], migration["sha256"]) for migration in migrations]:
        raise PackageError("packaged migrations differ from the executable's embedded migrations")
    return {"format_version": 1, "schema_version": migrations[-1]["version"], "migrations": migrations}


def archive_package(out: Path, name: str, binary_name: str, files: dict[str, Path]) -> Path:
    out.mkdir(parents=True, exist_ok=True)
    final_zip = out / f"{name}.zip"
    final_checksum = out / f"{name}.zip.sha256"
    with tempfile.TemporaryDirectory(prefix=".arxide-package-", dir=out) as temporary:
        staging = Path(temporary)
        archive = staging / final_zip.name
        sums = staging / "SHA256SUMS"
        sums.write_text(
            "".join(f"{sha256(path)}  {relative}\n" for relative, path in sorted(files.items())),
            encoding="utf-8", newline="\n",
        )
        with ZipFile(archive, "w") as bundle:
            for relative, path in sorted({**files, "SHA256SUMS": sums}.items()):
                entry = ZipInfo(f"{name}/{relative}")
                entry.create_system = 3
                mode = 0o755 if relative == binary_name else 0o644
                entry.external_attr = (stat.S_IFREG | mode) << 16
                entry.compress_type = ZIP_DEFLATED
                with path.open("rb") as handle, bundle.open(entry, "w") as destination:
                    shutil.copyfileobj(handle, destination)
        checksum = staging / final_checksum.name
        checksum.write_text(f"{sha256(archive)}  {archive.name}\n", encoding="utf-8", newline="\n")
        archive.replace(final_zip)
        checksum.replace(final_checksum)
    return final_zip


def package(root: Path, commit: str, out: Path, target_dir: Path, work: Path) -> Path:
    source = freeze(root, commit, work)
    rustc = text(["rustc", "-vV"], source)
    target = next(line.removeprefix("host: ") for line in rustc.splitlines() if line.startswith("host: "))
    if SUPPORTED_HOSTS.get(target) != platform.system():
        raise PackageError(f"unsupported native target: {target}")
    metadata = json.loads(text(["cargo", "metadata", "--locked", "--format-version=1", "--filter-platform", target], source))
    root_id = metadata["resolve"]["root"]
    project = next(package for package in metadata["packages"] if package["id"] == root_id)
    version = project["version"]
    if project["name"] != "arxide" or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+-rc\.[0-9]+", version):
        raise PackageError("expected an Arxide release candidate version")
    tree = text([
        "cargo", "tree", "--locked", "--package", "arxide", "--target", target,
        "--edges", "normal,build", "--prefix", "depth", "--format", " {p}", "--no-dedupe", "--color", "never",
    ], source)
    binary, built = build(source, target_dir, root_id, target)
    binary = Path(shutil.copy2(binary, work / binary.name))
    migrations = verify_binary(binary, version, source, work)
    files = {relative: source / relative for relative in (".env.example", "Cargo.lock", "LICENSE", "README.md")}
    files.update({f"docs/{name}.md": source / "docs" / f"{name}.md" for name in DOCUMENTS})
    for directory in ("adr", "benchmarks", "reference", "verification"):
        for path in sorted((source / "docs" / directory).iterdir()):
            if path.suffix in (".md", ".json"):
                files[path.relative_to(source).as_posix()] = path
    for migration in migrations["migrations"]:
        files[migration["path"]] = source / migration["path"]
    binary_sha = sha256(binary)
    files[binary.name] = binary
    files["MIGRATIONS.json"] = write_json(work / "MIGRATIONS.json", migrations)
    files["SBOM.cdx.json"] = write_json(work / "SBOM.cdx.json", sbom(source, metadata, built, tree, binary_sha, files))
    files["VERSION.json"] = write_json(work / "VERSION.json", {
        "format_version": 1,
        "name": "arxide",
        "version": version,
        "commit": commit,
        "target": target,
        "schema_version": migrations["schema_version"],
        "binary": binary.name,
        "binary_sha256": binary_sha,
        "cargo_lock_sha256": sha256(source / "Cargo.lock"),
        "cargo_version": text(["cargo", "--version"], source),
        "rustc_version": rustc.splitlines()[0],
    })
    name = f"arxide-{version}-{target}-{commit[:12]}"
    return archive_package(out, name, binary.name, files)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--commit", required=True, help="full SHA of the clean candidate HEAD")
    parser.add_argument("--out", required=True, type=Path, help="directory for the ZIP and its SHA-256 sidecar")
    parser.add_argument("--target-dir", type=Path, help="Cargo build cache (default: CARGO_TARGET_DIR or target)")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[2]
    target_dir = args.target_dir or Path(os.environ.get("CARGO_TARGET_DIR", root / "target"))
    try:
        with tempfile.TemporaryDirectory(prefix="arxide-release-") as temporary:
            archive = package(root, args.commit, args.out.resolve(), target_dir.resolve(), Path(temporary))
    except (OSError, PackageError, subprocess.CalledProcessError) as error:
        print(f"package failed: {error}", file=sys.stderr)
        return 1
    print(f"Release candidate: {archive}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
