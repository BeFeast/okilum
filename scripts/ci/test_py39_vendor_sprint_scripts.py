"""Python 3.9 compatibility for vendor-setup and macOS Sprint Python entrypoints."""
import ast
import importlib.util
import io
import json
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# Invoked by scripts/vendor-setup.sh and scripts/dev/okilum-sprint.sh on macOS Sprint.
VENDOR_SCRIPTS = (
    "scripts/markdown-parsers-setup.py",
    "scripts/velopack-setup.py",
    "scripts/gpui-0.3.0-setup.py",
)
SPRINT_SCRIPTS = (
    "scripts/dev/mac-heavy-build.py",
    "scripts/m4-smoke/lib.py",
    "scripts/m4-smoke/sprint_start.py",
    "scripts/m4-smoke/sprint_visual.py",
    "scripts/updater/sparkle.py",
    "scripts/syncthing/bundle.py",
    "scripts/third-party-notices.py",
    "scripts/pdfium-setup.py",
    "scripts/macos-icon.py",
)
AUDITED_RELATIVE = VENDOR_SCRIPTS + SPRINT_SCRIPTS


def _embedded_sprint_reporter_source() -> str:
    script = (ROOT / "scripts/dev/okilum-sprint.sh").read_text()
    return script.split("<<'SPRINT_REPORTER'\n", 1)[1].split("\nSPRINT_REPORTER\n", 1)[0]


def _has_future_annotations(tree: ast.AST) -> bool:
    for node in tree.body:
        if not isinstance(node, ast.ImportFrom) or node.module != "__future__":
            continue
        if any(alias.name == "annotations" for alias in node.names):
            return True
    return False


def _annotation_uses_pep604_union(node: ast.expr | None) -> bool:
    if node is None:
        return False
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.BitOr):
        return True
    for child in ast.iter_child_nodes(node):
        if isinstance(child, ast.BinOp) and isinstance(child.op, ast.BitOr):
            return True
    return False


def _collect_py39_violations(path_label: str, source: str) -> list[str]:
    issues: list[str] = []
    try:
        tree = ast.parse(source, filename=path_label)
    except SyntaxError as error:
        return [f"{path_label}: syntax error: {error}"]
    future = _has_future_annotations(tree)

    for node in ast.walk(tree):
        if isinstance(node, ast.Match):
            issues.append(f"{path_label}:{node.lineno}: match/case needs Python 3.10+")
        if isinstance(node, ast.Import):
            for alias in node.names:
                if alias.name == "tomllib":
                    issues.append(f"{path_label}:{node.lineno}: tomllib needs Python 3.11+")
        if isinstance(node, ast.ImportFrom) and node.module == "tomllib":
            issues.append(f"{path_label}:{node.lineno}: tomllib needs Python 3.11+")

        annotation = getattr(node, "annotation", None)
        if annotation and not future and _annotation_uses_pep604_union(annotation):
            issues.append(
                f"{path_label}:{node.lineno}: PEP 604 union annotation without "
                "from __future__ import annotations"
            )

        if (
            isinstance(node, ast.Call)
            and isinstance(node.func, ast.Name)
            and node.func.id == "isinstance"
            and len(node.args) >= 2
            and isinstance(node.args[1], ast.BinOp)
            and isinstance(node.args[1].op, ast.BitOr)
        ):
            issues.append(
                f"{path_label}:{node.lineno}: isinstance(..., A | B) needs Python 3.10+"
            )

    return issues


def audited_script_paths() -> list[Path]:
    paths = [ROOT / rel for rel in AUDITED_RELATIVE]
    return [path for path in paths if path.is_file()]


def audit_all_scripts() -> list[str]:
    issues: list[str] = []
    for path in audited_script_paths():
        issues.extend(_collect_py39_violations(path.relative_to(ROOT).as_posix(), path.read_text()))
    reporter = _embedded_sprint_reporter_source()
    issues.extend(_collect_py39_violations("scripts/dev/okilum-sprint.sh (embedded reporter)", reporter))
    return issues


def python39_executable() -> str | None:
    for candidate in ("python3.9",):
        found = shutil.which(candidate)
        if found:
            return found
    return None


class Py39VendorSprintScriptsTests(unittest.TestCase):
    def test_audited_scripts_are_py39_compatible(self):
        issues = audit_all_scripts()
        self.assertEqual(issues, [], "\n".join(issues))

    def test_gpui_setup_runs_under_python39(self):
        py39 = python39_executable()
        if py39 is None:
            self.skipTest("python3.9 not installed")
        script = ROOT / "scripts/gpui-0.3.0-setup.py"
        help_result = subprocess.run(
            [py39, str(script), "--help"],
            text=True,
            capture_output=True,
        )
        self.assertEqual(help_result.returncode, 0, help_result.stderr + help_result.stdout)
        self.assertIn("--verify", help_result.stdout)

        spec = importlib.util.spec_from_file_location("gpui_setup_py39", script)
        setup = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(setup)

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root / "scripts/gpui-0.3.0").mkdir(parents=True)
            (root / "scripts/patches/gpui").mkdir(parents=True)
            shutil.copy2(script, root / "scripts/gpui-0.3.0-setup.py")
            archives = root / "archives"
            archives.mkdir()
            vcs_sha = "531fd5df2f7fb9c6f8406f885c5254dfa5755ba9"
            archive_path = archives / "gpui-0.3.0.crate"
            with tarfile.open(archive_path, "w:gz") as tar:
                for name, content in {
                    "src/lib.rs": b"pub fn hello() -> u32 { 1 }\n",
                    ".cargo_vcs_info.json": f'{{"git": {{"sha1": "{vcs_sha}"}}}}\n'.encode(),
                }.items():
                    info = tarfile.TarInfo("gpui-0.3.0/" + name)
                    info.size = len(content)
                    tar.addfile(info, io.BytesIO(content))
            patch = root / "scripts/patches/gpui/0001-test.diff"
            patch.write_text(
                "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n"
                "-pub fn hello() -> u32 { 1 }\n+pub fn hello() -> u32 { 2 }\n"
            )
            expected = root / "expected"
            (expected / "src").mkdir(parents=True)
            (expected / "src/lib.rs").write_bytes(b"pub fn hello() -> u32 { 2 }\n")
            (expected / ".cargo_vcs_info.json").write_text(
                f'{{"git": {{"sha1": "{vcs_sha}"}}}}\n'
            )
            manifest = {
                "version": "0.3.0",
                "source_vcs_sha": vcs_sha,
                "crates": [
                    {
                        "package": "gpui",
                        "version": "0.3.0",
                        "archive_url": "must-never-access-network",
                        "archive_sha256": setup.digest(archive_path.read_bytes()),
                        "patches": [
                            {
                                "path": "../patches/gpui/0001-test.diff",
                                "sha256": setup.digest(patch.read_bytes()),
                            }
                        ],
                        "changed_files": ["src/lib.rs"],
                        "generated_path": "vendor/gpui-0.3.0",
                        "tree_sha256": setup.tree_digest(expected),
                    }
                ],
            }
            (root / "scripts/gpui-0.3.0/manifest.json").write_text(json.dumps(manifest))

            verify_missing = subprocess.run(
                [
                    py39,
                    str(root / "scripts/gpui-0.3.0-setup.py"),
                    "--archive-dir",
                    str(archives),
                    "--verify",
                ],
                text=True,
                capture_output=True,
            )
            self.assertNotEqual(verify_missing.returncode, 0)
            self.assertIn("generated gpui missing", verify_missing.stderr + verify_missing.stdout)

            build = subprocess.run(
                [
                    py39,
                    str(root / "scripts/gpui-0.3.0-setup.py"),
                    "--archive-dir",
                    str(archives),
                ],
                text=True,
                capture_output=True,
            )
            self.assertEqual(build.returncode, 0, build.stderr + build.stdout)
            self.assertIn("gpui ready", build.stdout)

            verify_ok = subprocess.run(
                [
                    py39,
                    str(root / "scripts/gpui-0.3.0-setup.py"),
                    "--archive-dir",
                    str(archives),
                    "--verify",
                ],
                text=True,
                capture_output=True,
            )
            self.assertEqual(verify_ok.returncode, 0, verify_ok.stderr + verify_ok.stdout)


if __name__ == "__main__":
    unittest.main()