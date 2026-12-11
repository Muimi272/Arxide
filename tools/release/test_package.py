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
    def test_dependency_graph_matches_the_binary_build(self):
        def dependency(package, kind=None):
            return {"pkg": package, "dep_kinds": [{"kind": kind}]}

        metadata = {"resolve": {"root": "arxide", "nodes": [
            {"id": "arxide", "deps": [
                dependency("normal"), dependency("tools", "build"), dependency("test", "dev"),
            ]},
            {"id": "normal", "deps": [dependency("optional")]},
            {"id": "tools", "deps": [dependency("normal")]},
            {"id": "optional", "deps": []},
            {"id": "test", "deps": []},
            {"id": "arxide-spikes", "deps": [dependency("optional")]},
        ]}}
        built = {"arxide", "normal", "tools"}
        self.assertEqual(production_graph(metadata, built), {
            "arxide": {"normal", "tools"}, "normal": set(), "tools": {"normal"},
        })
        with self.assertRaises(PackageError):
            production_graph(metadata, built | {"unexpected"})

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
