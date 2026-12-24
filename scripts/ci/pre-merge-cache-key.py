#!/usr/bin/env python3
"""Digest of everything that selects the compiled dependencies of a pre-merge part.

Files count byte for byte, except crate manifests: only their dependency and
feature tables select a dependency build. 16 of the 21 merges that touched one
in the 100 before 24.12 changed only other lines, such as test targets.
"""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[2]
# Toolchain, lock, profiles, vendored sources and patches, then the scripts
# that set the flags, commands and feature combinations. Each must match a file.
INPUTS = ("rust-toolchain.toml", "Cargo.lock", "Cargo.toml",
          "scripts/vendor-setup.sh", "scripts/*-setup.py", "scripts/patches/*.diff",
          "scripts/comrak/*", "scripts/velopack/*", "scripts/gpui-0.3.0/*",
          "scripts/ci/pool-pre-merge.sh", "scripts/ci/shell-feature-combos.sh",
          "scripts/ci/prune-workspace-artifacts.py", "scripts/ci/pre-merge-cache-key.py")
TABLES = ("dependencies", "dev-dependencies", "build-dependencies", "features")


def selected(manifest):
    tables = lambda level: {name: level[name] for name in TABLES if name in level}
    return {**tables(manifest), "name": manifest["package"]["name"],
            "target": {cfg: tables(level) for cfg, level in manifest.get("target", {}).items()}}


def digest(root):
    listed = subprocess.check_output(["git", "ls-files", "-z"], cwd=root, text=True).split("\0")
    tracked = [Path(name) for name in listed if name]
    result = hashlib.sha256()
    for pattern in INPUTS:
        depth = pattern.count("/")
        found = sorted(path for path in tracked if path.match(pattern) and len(path.parts) == depth + 1)
        if not found:
            raise SystemExit(f"pre-merge cache key: no tracked file matches {pattern}")
        for path in found:
            result.update(f"{path}\0{hashlib.sha256((root / path).read_bytes()).hexdigest()}\0".encode())
    manifests = sorted(path for path in tracked if path.parts[0] == "crates" and path.name == "Cargo.toml")
    if not manifests:
        raise SystemExit("pre-merge cache key: no crate manifest")
    for path in manifests:
        tables = selected(tomllib.loads((root / path).read_text()))
        result.update(f"{path}\0{json.dumps(tables, sort_keys=True)}\0".encode())
    return result.hexdigest()


if __name__ == "__main__":
    print(digest(ROOT))
    sys.exit(0)
