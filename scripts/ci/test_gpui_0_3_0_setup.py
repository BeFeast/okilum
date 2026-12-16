#!/usr/bin/env python3
"""Unit tests for scripts/gpui-0.3.0-setup.py (checksum-pinned GPUI 0.3.0 crates)."""
import importlib.util
import io
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("gpui_setup", ROOT / "scripts/gpui-0.3.0-setup.py")
setup = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(setup)


class Gpui030SetupTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        (self.root / "scripts/gpui-0.3.0").mkdir(parents=True)
        (self.root / "scripts/patches/gpui").mkdir(parents=True)
        shutil.copy2(ROOT / "scripts/gpui-0.3.0-setup.py", self.root / "scripts/gpui-0.3.0-setup.py")
        self.archives = self.root / "archives"
        self.archives.mkdir()

        self.vcs_sha = "531fd5df2f7fb9c6f8406f885c5254dfa5755ba9"
        archive_path = self.archives / "gpui-0.3.0.crate"
        with tarfile.open(archive_path, "w:gz") as tar:
            for name, content in {
                "src/lib.rs": b"pub fn hello() -> u32 { 1 }\n",
                ".cargo_vcs_info.json": f'{{"git": {{"sha1": "{self.vcs_sha}"}}}}\n'.encode(),
            }.items():
                info = tarfile.TarInfo("gpui-0.3.0/" + name)
                info.size = len(content)
                tar.addfile(info, io.BytesIO(content))

        self.patch = self.root / "scripts/patches/gpui/0001-test.diff"
        self.patch.write_text(
            "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n"
            "-pub fn hello() -> u32 { 1 }\n+pub fn hello() -> u32 { 2 }\n"
        )
        expected = self.root / "expected"
        (expected / "src").mkdir(parents=True)
        (expected / "src/lib.rs").write_bytes(b"pub fn hello() -> u32 { 2 }\n")
        (expected / ".cargo_vcs_info.json").write_text(
            f'{{"git": {{"sha1": "{self.vcs_sha}"}}}}\n'
        )
        self.manifest = {
            "version": "0.3.0",
            "source_vcs_sha": self.vcs_sha,
            "crates": [
                {
                    "package": "gpui",
                    "version": "0.3.0",
                    "archive_url": "must-never-access-network",
                    "archive_sha256": setup.digest(archive_path.read_bytes()),
                    "patches": [
                        {
                            "path": "../patches/gpui/0001-test.diff",
                            "sha256": setup.digest(self.patch.read_bytes()),
                        }
                    ],
                    "changed_files": ["src/lib.rs"],
                    "generated_path": "vendor/gpui-0.3.0",
                    "tree_sha256": setup.tree_digest(expected),
                }
            ],
        }
        self.write_manifest()

    def tearDown(self):
        self.tmp.cleanup()

    def write_manifest(self):
        (self.root / "scripts/gpui-0.3.0/manifest.json").write_text(json.dumps(self.manifest))

    def run_setup(self, *args, success=True):
        result = subprocess.run(
            [
                sys.executable,
                str(self.root / "scripts/gpui-0.3.0-setup.py"),
                "--archive-dir",
                str(self.archives),
                *args,
            ],
            text=True,
            capture_output=True,
        )
        if success:
            self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        else:
            self.assertNotEqual(result.returncode, 0, result.stdout)
        return result.stdout + result.stderr

    def test_extract_verify_and_reject_tampering(self):
        self.assertIn("generated gpui missing", self.run_setup("--verify", success=False))
        self.assertIn("gpui ready: 0.3.0", self.run_setup())
        self.assertIn("gpui ready: 0.3.0", self.run_setup("--verify"))

        lib_rs = self.root / "vendor/gpui-0.3.0/src/lib.rs"
        self.assertEqual(lib_rs.read_bytes(), b"pub fn hello() -> u32 { 2 }\n")

        # Tampering with generated tree fails --verify, and setup replaces stale tree cleanly.
        lib_rs.write_bytes(b"tampered\n")
        self.assertIn("generated gpui differs", self.run_setup("--verify", success=False))
        self.assertIn("replacing stale generated", self.run_setup())
        self.assertIn("gpui ready: 0.3.0", self.run_setup("--verify"))

        # Patch checksum mismatch is rejected.
        self.patch.write_text(self.patch.read_text() + "\n")
        self.assertIn("patch/manifest mismatch", self.run_setup("--verify", success=False))


if __name__ == "__main__":
    unittest.main()
