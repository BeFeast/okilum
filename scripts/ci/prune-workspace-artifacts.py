#!/usr/bin/env python3
"""Remove this workspace's own crates from a Cargo target before it is cached.

What stays is what every PR shares: registry crates and the generated vendor/
crates. A PR always compiles all workspace crates itself, so its result never
rests on a cached one, and the archive stays small. Finding no workspace
artifact means Cargo's layout changed: fail instead of saving an unknown tree.
"""
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys


def member_names(metadata):
    names = set()
    for package in metadata["packages"]:
        names.add(package["name"])
        names.update(target["name"] for target in package["targets"])
    names.discard("build-script-build")
    return {form for name in names for form in (name, name.replace("-", "_"))}


def owned(entry, names):
    """`name`, `name-<hash>`, `libname-<hash>.rmeta`, `name.d` of a member."""
    stem = re.sub(r"-[0-9a-f]{16}$", "", entry.split(".")[0])
    return stem in names or (stem.startswith("lib") and stem[3:] in names)


def prune(target, names):
    removed = 0
    for profile in sorted(path for path in target.iterdir() if path.is_dir()):
        shutil.rmtree(profile / "incremental", ignore_errors=True)
        for directory in (profile, *(profile / kind for kind in (".fingerprint", "build", "deps", "examples"))):
            for entry in sorted(directory.iterdir()) if directory.is_dir() else ():
                if not owned(entry.name, names):
                    continue
                removed += 1
                if entry.is_dir() and not entry.is_symlink():
                    shutil.rmtree(entry)
                else:
                    entry.unlink()
    return removed


def leftovers(target, metadata):
    """Independent of the directories prune() knows: every path below target.

    Test, bench and example targets have plain names (`text`, `cli`) that also
    occur in other crates' build output, so those count only as Cargo writes
    them: with its hash, or in an `examples` directory.
    """
    plain = {package["name"] for package in metadata["packages"]}
    hashed = set()
    for package in metadata["packages"]:
        for item in package["targets"]:
            kinds = set(item["kind"])
            if kinds & {"test", "bench", "example"}:
                hashed.add(item["name"])
            elif "custom-build" not in kinds:
                plain.add(item["name"])
    plain, hashed = ({form for name in names for form in (name, name.replace("-", "_"))}
                     for names in (plain, hashed))

    def left(path):
        cargo_name = re.search(r"-[0-9a-f]{16}(\.|$)", path.name) or path.parent.name == "examples"
        return owned(path.name, plain) or bool(cargo_name and owned(path.name, hashed))

    return sorted(str(path.relative_to(target)) for path in target.rglob("*") if left(path))


def main():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--locked", "--offline", "--format-version", "1"]))
    target = Path(metadata["target_directory"])
    removed = prune(target, member_names(metadata))
    print(f"removed {removed} workspace artifacts from {target}")
    left = leftovers(target, metadata)
    if left:
        print("workspace artifacts left in the cache:", *left[:20], sep="\n  ", file=sys.stderr)
        return 1
    return 0 if removed else 1


if __name__ == "__main__":
    sys.exit(main())
