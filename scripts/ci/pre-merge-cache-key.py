#!/usr/bin/env python3
"""Digest of everything that selects the compiled dependencies of a pre-merge part.

Files count byte for byte, except crate manifests: only their dependency and
feature tables select a dependency build. 16 of the 21 merges that touched one
in the 100 before 24.12 changed only other lines, such as test targets.

The native environment counts too: Cargo does not notice another C compiler or
library behind the same path. Run this after the packages are installed.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[2]
# Toolchain, lock, profiles, vendored sources and patches, then the scripts
# that set the flags, commands and feature combinations. Each must match a file.
INPUTS = ("rust-toolchain.toml", "Cargo.lock", "Cargo.toml",
          "scripts/vendor-setup.sh", "scripts/*-setup.py", "scripts/patches/*.diff",
          "scripts/comrak/*", "scripts/markdown/*", "scripts/velopack/*", "scripts/gpui-0.3.0/*",
          "scripts/ci/pool-pre-merge.sh", "scripts/ci/shell-feature-combos.sh",
          "scripts/ci/pre-merge-native-packages.txt",
          "scripts/ci/prune-workspace-artifacts.py", "scripts/ci/pre-merge-cache-key.py")
# Matches a pattern above, but PDFium is loaded at run time, never compiled in.
EXCLUDED = {Path("scripts/pdfium-setup.py")}
PACKAGES = Path("scripts/ci/pre-merge-native-packages.txt")
# Ambient settings that reach a build, by class; pool-pre-merge.sh sets its own
# on top, and its bytes are in INPUTS. A name counts when one pattern matches it whole.
BUILD_ENV = re.compile("|".join((
    r"CARGO_(?!HOME$).*|RUST.*",  # Cargo configuration and profiles, rustc, rustup
    # C toolchain programs, plain or per host/target as the cc crate reads them, and LD_*
    r"((HOST|TARGET)_)?(CC|CXX|CPP|AR|AS|LD|NM|RANLIB|CROSS_COMPILE)([_-].*)?",
    r"(.*_)?[A-Z]*FLAGS([_-].*)?",  # CFLAGS, CXXFLAGS, LDFLAGS, ARFLAGS and their target forms
    # header, library and program search paths of the compiler
    r"CPATH|(.*_)?(INCLUDE|LIBRARY)_PATH|COMPILER_PATH|GCC_.*|SYSROOT|SDKROOT",
    r"(.*_)?(PKG_CONFIG|CMAKE)(_.*)?",  # library discovery and CMake builds
    r".*_(NO_VENDOR|STATIC|(LIB|INCLUDE)_DIR)|.*_SYS_.*",  # switches of -sys crates
)))
TABLES = ("dependencies", "dev-dependencies", "build-dependencies", "features")


def selected(manifest):
    tables = lambda level: {name: level[name] for name in TABLES if name in level}
    return {**tables(manifest), "name": manifest["package"]["name"],
            "target": {cfg: tables(level) for cfg, level in manifest.get("target", {}).items()}}


def native(root, environ):
    """Runner image, build settings, C compiler and installed package versions."""
    hosted = environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
    names = (root / PACKAGES).read_text().split()
    try:
        query = subprocess.run(["dpkg-query", "-W", "-f=${Package} ${Architecture} ${Version} ${db:Status-Status}\n",
                                *names], capture_output=True, text=True, env=environ, check=False).stdout
        compiler = subprocess.run(["cc", "--version"], capture_output=True, text=True, env=environ,
                                  check=False).stdout
    except FileNotFoundError:
        query, compiler = "", ""
    installed = sorted(line for line in query.splitlines() if line.endswith(" installed"))
    missing = set(names) - {line.split()[0] for line in installed}
    if hosted and (missing or not compiler or not environ.get("ImageOS") or not environ.get("ImageVersion")):
        raise SystemExit(f"pre-merge cache key: incomplete native environment, missing {sorted(missing)}")
    return {"image": [environ.get("ImageOS", ""), environ.get("ImageVersion", "")],
            "environment": {name: value for name, value in environ.items() if BUILD_ENV.fullmatch(name)},
            "compiler": compiler, "packages": installed}


def digest(root, environ=os.environ):
    listed = subprocess.check_output(["git", "ls-files", "-z"], cwd=root, text=True).split("\0")
    tracked = [Path(name) for name in listed if name]
    result, files = hashlib.sha256(), []
    for pattern in INPUTS:
        depth = pattern.count("/")
        found = sorted(path for path in tracked if path.match(pattern)
                       and len(path.parts) == depth + 1 and path not in EXCLUDED)
        if not found:
            raise SystemExit(f"pre-merge cache key: no tracked file matches {pattern}")
        files += found
    files += sorted(path for path in tracked if path.parent.name == ".cargo" and path.name.startswith("config"))
    for path in files:
        result.update(f"{path}\0{hashlib.sha256((root / path).read_bytes()).hexdigest()}\0".encode())
    manifests = sorted(path for path in tracked if path.parts[0] == "crates" and path.name == "Cargo.toml")
    if not manifests:
        raise SystemExit("pre-merge cache key: no crate manifest")
    for path in manifests:
        tables = selected(tomllib.loads((root / path).read_text()))
        result.update(f"{path}\0{json.dumps(tables, sort_keys=True)}\0".encode())
    result.update(json.dumps(native(root, environ), sort_keys=True).encode())
    return result.hexdigest()


if __name__ == "__main__":
    print(digest(ROOT))
    sys.exit(0)
