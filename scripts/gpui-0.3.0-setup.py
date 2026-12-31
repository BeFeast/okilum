#!/usr/bin/env python3
"""Recreate/verify the checksum-pinned GPUI 0.3.0 crates with their 18 approved patches (#3938, #3957, #4407, #4442, #3564).

Each crate is extracted from its exact crates.io archive (verified by sha256 and
.cargo_vcs_info.json sha1), the patches in scripts/gpui-0.3.0/manifest.json are
applied in order, the changed file set is checked, and the resulting tree must
match the pinned tree_sha256 before replacing vendor/<crate>-0.3.0 atomically.
"""
from __future__ import annotations

import argparse
import hashlib
import io
import json
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import urllib.request


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def tree_digest(root: Path) -> str:
    result = hashlib.sha256()
    for path in sorted(root.rglob("*"), key=lambda p: p.relative_to(root).as_posix()):
        if path.is_symlink():
            raise ValueError(f"symlink in generated GPUI source: {path}")
        if path.is_file():
            result.update(path.relative_to(root).as_posix().encode() + b"\0")
            result.update(hashlib.sha256(path.read_bytes()).digest())
    return result.hexdigest()


def files(root: Path) -> dict[str, str]:
    return {
        p.relative_to(root).as_posix(): digest(p.read_bytes())
        for p in root.rglob("*")
        if p.is_file()
    }


def load_manifest(repo: Path) -> dict:
    return json.loads((repo / "scripts/gpui-0.3.0/manifest.json").read_text())


def prepare_crate(
    repo: Path,
    entry: dict,
    source_vcs_sha: str,
    archive_override: Path | None,
    verify: bool,
) -> dict:
    package = entry["package"]
    version = entry["version"]
    spec_dir = repo / "scripts/gpui-0.3.0"
    patches = []
    for patch_entry in entry["patches"]:
        patch_path = spec_dir / patch_entry["path"]
        if digest(patch_path.read_bytes()) != patch_entry["sha256"]:
            raise ValueError(f"{package} patch/manifest mismatch: {patch_entry['path']}")
        patches.append(patch_path)

    dest = repo / entry["generated_path"]
    if dest.exists():
        if tree_digest(dest) == entry["tree_sha256"]:
            return entry
        if verify:
            raise ValueError(
                f"generated {package} differs from pinned source+patches; inspect mismatch"
            )
    elif verify:
        raise ValueError(
            f"generated {package} missing; run scripts/gpui-0.3.0-setup.py"
        )

    crate = f"{package}-{version}"
    cached = sorted((Path.home() / ".cargo/registry/cache").glob(f"*/{crate}.crate"))
    archive = archive_override or (cached[0] if cached else None)
    if archive:
        data = archive.read_bytes()
    else:
        req = urllib.request.Request(
            entry["archive_url"], headers={"User-Agent": "okilum-vendor-setup"}
        )
        with urllib.request.urlopen(req, timeout=60) as response:
            data = response.read()

    if digest(data) != entry["archive_sha256"]:
        raise ValueError(f"{package} archive checksum mismatch")

    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f".{package}-", dir=dest.parent) as temporary:
        staged = Path(temporary)
        with tarfile.open(fileobj=io.BytesIO(data)) as source:
            for member in source.getmembers():
                parts = Path(member.name).parts
                if not parts or parts[0] != crate or ".." in parts:
                    raise ValueError(f"unexpected {package} archive path: {member.name}")
                target = staged.joinpath(*parts[1:])
                if member.isdir():
                    target.mkdir(parents=True, exist_ok=True)
                elif member.isfile():
                    target.parent.mkdir(parents=True, exist_ok=True)
                    extracted = source.extractfile(member)
                    if extracted is None:
                        raise ValueError(f"unreadable archive member: {member.name}")
                    target.write_bytes(extracted.read())
                    target.chmod(member.mode & 0o777)
                else:
                    raise ValueError(f"unsupported {package} archive member: {member.name}")

        vcs_info = staged / ".cargo_vcs_info.json"
        if not vcs_info.exists() or f'"sha1": "{source_vcs_sha}"' not in vcs_info.read_text():
            raise ValueError(f"{package} {version} was not built from {source_vcs_sha}")

        before = files(staged)
        for patch_path in patches:
            subprocess.run(
                [
                    "git",
                    "apply",
                    "--unsafe-paths",
                    "--directory=" + str(staged),
                    str(patch_path),
                ],
                check=True,
            )
        after = files(staged)
        changed = sorted(
            name for name in before.keys() | after.keys() if before.get(name) != after.get(name)
        )
        if changed != entry["changed_files"]:
            raise ValueError(
                f"{package} patches change {changed}, not the approved {entry['changed_files']}"
            )
        if tree_digest(staged) != entry["tree_sha256"]:
            raise ValueError(f"{package} generated source/manifest mismatch")

        if dest.exists():
            print(f"{package}: replacing stale generated {dest}")
            shutil.rmtree(dest)
        shutil.move(str(staged), str(dest))
    return entry


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify", action="store_true")
    parser.add_argument(
        "--archive-dir",
        type=Path,
        help="use exact .crate archives from this directory; never access network",
    )
    parser.add_argument(
        "--crate",
        action="append",
        dest="crates",
        help="only prepare/verify the named crate(s)",
    )
    args = parser.parse_args()
    repo = Path(__file__).resolve().parent.parent
    manifest = load_manifest(repo)
    source_vcs_sha = manifest["source_vcs_sha"]
    selected = set(args.crates) if args.crates else None
    for entry in manifest["crates"]:
        name = entry["package"]
        if selected is not None and name not in selected:
            continue
        archive = None
        if args.archive_dir:
            archive = args.archive_dir / f"{name}-{entry['version']}.crate"
        prepare_crate(repo, entry, source_vcs_sha, archive, args.verify)
        print(
            f"{name} ready: {entry['version']} checksum-pinned source + "
            f"{len(entry['patches'])} approved patch(es) verified"
        )


if __name__ == "__main__":
    main()
