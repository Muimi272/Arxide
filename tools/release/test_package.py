"""Regression checks for the release archive and its dependency scope."""

from pathlib import Path
import tempfile
import unittest
from zipfile import ZipFile

from package import (
    PackageError,
    archive_package,
    production_graph,
    release_executable,
    sha256,
    verify_build_artifact,
)


class ReleasePackageTests(unittest.TestCase):
    def test_dependency_graph_uses_production_edges_between_built_crates(self):
        packages = {
            "application": {"name": "arxide", "version": "0.1.0-rc.1"},
            "template-library": {"name": "template", "version": "1.0.0"},
            "serde-library": {"name": "serde", "version": "1.0.1"},
            "build-tool": {"name": "tool", "version": "2.0.0"},
        }
        tree = "\n".join((
            "0 arxide v0.1.0-rc.1 (source path with spaces)",
            "1 template v1.0.0",
            "1 serde v1.0.1",
            "1 tool v2.0.0",
            "2 serde v1.0.1",
        ))
        self.assertEqual(production_graph(tree, packages, set(packages), "application"), {
            "application": {"template-library", "serde-library", "build-tool"},
            "template-library": set(),
            "serde-library": set(),
            "build-tool": {"serde-library"},
        })

    def test_dependency_graph_rejects_inconsistent_build_artifacts(self):
        packages = {
            "arxide": {"name": "arxide", "version": "0.1.0-rc.1"},
            "serde": {"name": "serde", "version": "1.0.1"},
        }
        root = "0 arxide v0.1.0-rc.1"
        with self.assertRaisesRegex(PackageError, "missing packages from the binary build: serde"):
            production_graph(root, packages, set(packages), "arxide")
        with self.assertRaisesRegex(PackageError, "absent from the binary build: serde 1.0.1"):
            production_graph(root + "\n1 serde v1.0.1", packages, {"arxide"}, "arxide")

    def test_dependency_graph_rejects_same_name_and_version_from_distinct_sources(self):
        packages = {
            "arxide": {"name": "arxide", "version": "0.1.0-rc.1"},
            "registry+origin#serde@1.0.1": {"name": "serde", "version": "1.0.1"},
            "git+origin#serde@1.0.1": {"name": "serde", "version": "1.0.1"},
        }
        with self.assertRaisesRegex(PackageError, "multiple Cargo sources for serde 1.0.1"):
            production_graph("0 arxide v0.1.0-rc.1", packages, set(packages), "arxide")

    def test_zip_contains_a_runnable_binary_and_matching_checksums(self):
        with tempfile.TemporaryDirectory() as temporary:
            work = Path(temporary)
            binary = work / "arxide"
            binary.write_bytes(b"arxide candidate")
            name = "arxide-0.1.0-rc.1-x86_64-unknown-linux-gnu-0123456789ab"
            archive = archive_package(work, name, binary.name, {binary.name: binary})
            sidecar = archive.with_suffix(".zip.sha256")
            self.assertEqual(sidecar.read_text(), f"{sha256(archive)}  {archive.name}\n")
            with ZipFile(archive) as bundle:
                entry = bundle.getinfo(f"{name}/{binary.name}")
                self.assertEqual(entry.create_system, 3)
                self.assertEqual((entry.external_attr >> 16) & 0o777, 0o755)
                self.assertEqual(bundle.read(entry), binary.read_bytes())
                self.assertEqual(bundle.read(f"{name}/SHA256SUMS").decode(), f"{sha256(binary)}  {binary.name}\n")

    def test_cargo_no_op_cannot_reuse_a_stale_release_binary(self):
        target = "x86_64-unknown-linux-gnu"
        with tempfile.TemporaryDirectory() as temporary:
            target_dir = Path(temporary)
            stale = release_executable(target_dir, target)
            stale.parent.mkdir(parents=True)
            stale.write_bytes(b"previous release binary")

            with self.assertRaisesRegex(PackageError, "did not report an arxide executable"):
                verify_build_artifact(None, set(), "arxide", target_dir, target)

    def test_reported_release_binary_must_be_in_selected_target_directory(self):
        target = "x86_64-unknown-linux-gnu"
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            expected = release_executable(root / "target-a", target)
            other = release_executable(root / "target-b", target)
            expected.parent.mkdir(parents=True)
            other.parent.mkdir(parents=True)
            expected.write_bytes(b"expected")
            other.write_bytes(b"unexpected")

            with self.assertRaisesRegex(PackageError, "outside the selected target directory"):
                verify_build_artifact(str(other), {"arxide"}, "arxide", root / "target-a", target)
