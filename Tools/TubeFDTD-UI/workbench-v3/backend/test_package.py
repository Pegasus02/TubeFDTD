"""Build v1 service packages offline. Run after prepare.py --stage."""
import ast
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile

from release_files import BACKEND, COMMON, STAGE, execution_files


class NodeCompatibility(unittest.TestCase):
    def test_shared_execution_contract_matches_legacy_entry(self):
        # Distinct launchers are packaged independently. Compare the shared
        # routines without importing either node or running any scheduler.
        def definitions(path):
            tree = ast.parse(path.read_bytes())
            return {f.name: ast.dump(f) for f in tree.body if isinstance(f, ast.FunctionDef)}

        current = definitions(BACKEND / "node.py")
        legacy = definitions(BACKEND.parent / "remote" / "node.py")
        for name in ("decode", "check_files", "output", "available_memory",
                     "idle_card", "environment", "run"):
            with self.subTest(name=name):
                self.assertEqual(current[name], legacy[name])


@unittest.skipUnless(STAGE.is_dir(), "Run prepare.py --stage before testing packages")
class PackageTests(unittest.TestCase):
    def build(self, entry, dest):
        subprocess.run([sys.executable, "-I", "-B", str(BACKEND / entry), str(dest)],
                       check=True, stdout=subprocess.PIPE, timeout=30)

    def test_slurm_offline_and_shared_payload(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            first, second = root / "first", root / "second"
            for dest in (first, second):
                self.build("package.py", dest)
            path, = first.glob("TubeFDTD-backend-*.tar.gz")
            self.assertEqual(path.read_bytes(), (second / path.name).read_bytes())
            self.build("windows/package.py", first)
            windows, = first.glob("home03-*.zip")
            folder = path.name.removesuffix(".tar.gz")
            expected = execution_files(STAGE)
            with tarfile.open(path, "r:gz") as tar, zipfile.ZipFile(windows) as archive:
                manifest = json.load(tar.extractfile(folder + "/manifest.json"))
                self.assertEqual(manifest["protocol"], 1)
                self.assertEqual(folder, "TubeFDTD-backend-" + manifest["release"])
                self.assertEqual(set(manifest["files"]), set(expected) | set(COMMON) |
                                 {"node.py", "scheduler.py", "install.py", "posix_storage.py"})
                for name, digest in manifest["files"].items():
                    data = tar.extractfile(folder + "/" + name).read()
                    self.assertEqual(hashlib.sha256(data).hexdigest(), digest)
                    if name in expected or name in COMMON:
                        self.assertEqual(data, archive.read(windows.stem + "/" + name))
                if os.name == "posix":
                    # Use only the generated release. --help imports the POSIX
                    # implementation and never opens an instance or runs Slurm.
                    for name in manifest["files"]:
                        if "/" not in name:
                            (root / name).write_bytes(tar.extractfile(folder + "/" + name).read())
                    help_text = subprocess.check_output(
                        [sys.executable, "-I", "-B", str(root / "tubectl.py"), "--help"],
                        cwd=root, timeout=10)
                    self.assertIn(b"Slurm", help_text)


if __name__ == "__main__":
    unittest.main()
