#!/usr/bin/env python3
"""Recreate or verify the checksum-pinned Markdown parsers and their patches."""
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


def digest(data):
    return hashlib.sha256(data).hexdigest()


def tree_digest(root):
    result = hashlib.sha256()
    for path in sorted(root.rglob("*"), key=lambda path: path.relative_to(root).as_posix()):
        if path.is_symlink():
            raise ValueError("symlink in generated parser source")
        if path.is_file():
            result.update(path.relative_to(root).as_posix().encode() + b"\0")
            result.update(hashlib.sha256(path.read_bytes()).digest())
    return result.hexdigest()


def prepare(repo, package, archive_override, verify):
    spec = repo / "scripts" / package
    manifest = json.loads((spec / "manifest.json").read_text())
    crate = f"{package}-{manifest['version']}"
    patch = spec / manifest["patch"]
    if digest(patch.read_bytes()) != manifest["patch_sha256"]:
        raise ValueError(f"{package} patch/manifest mismatch")
    dest = repo / manifest["generated_path"]
    current = dest.exists() and tree_digest(dest) == manifest["tree_sha256"]
    if dest.exists() and not current and verify:
        raise ValueError(f"generated {package} differs from pinned source+patch; inspect mismatch")
    elif not dest.exists() and verify:
        raise ValueError(f"generated {package} missing; run scripts/markdown-parsers-setup.py")
    elif not current:
        # A stale generated tree (gitignored vendor/) is rebuilt; it is removed
        # only after the new tree verified.
        # Registry cache is a read-only archive source, never an extraction target.
        cached = sorted((Path.home() / ".cargo/registry/cache").glob(f"*/{crate}.crate"))
        archive = archive_override or (cached[0] if cached else None)
        if archive:
            data = archive.read_bytes()
        else:
            with urllib.request.urlopen(manifest["archive_url"], timeout=60) as response:
                data = response.read()
        if digest(data) != manifest["archive_sha256"]:
            raise ValueError(f"{package} archive checksum mismatch")
        dest.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix=f".{package}-", dir=dest.parent) as temporary:
            staged = Path(temporary)
            with tarfile.open(fileobj=io.BytesIO(data)) as source:
                for member in source.getmembers():
                    parts = Path(member.name).parts
                    if not parts or parts[0] != crate or ".." in parts:
                        raise ValueError(f"unexpected {package} archive path")
                    target = staged.joinpath(*parts[1:])
                    if member.isdir():
                        target.mkdir(parents=True, exist_ok=True)
                    elif member.isfile():
                        target.parent.mkdir(parents=True, exist_ok=True)
                        target.write_bytes(source.extractfile(member).read())
                        target.chmod(member.mode & 0o777)
                    else:
                        raise ValueError(f"unsupported {package} archive member")
            # Zero-context patch is safe only against the exact verified archive.
            subprocess.run(["git", "apply", "--unidiff-zero", "--unsafe-paths", "--directory=" + str(staged), str(patch)], check=True)
            if tree_digest(staged) != manifest["tree_sha256"]:
                raise ValueError(f"{package} generated source/manifest mismatch")
            if dest.exists():
                print(f"{package}: replacing stale generated {dest}")
                shutil.rmtree(dest)
            shutil.move(str(staged), str(dest))
    print(f"{package} ready: {manifest['version']} checksum-pinned source + patch verified")


def main():
    packages = ("comrak", "markdown")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify", action="store_true")
    parser.add_argument("--crate", choices=packages, help="only prepare/verify this crate")
    parser.add_argument("--archive", type=Path, help="use this exact archive with --crate")
    args = parser.parse_args()
    if args.archive and not args.crate:
        parser.error("--archive requires --crate")
    repo = Path(__file__).resolve().parent.parent
    for package in (args.crate,) if args.crate else packages:
        prepare(repo, package, args.archive, args.verify)


if __name__ == "__main__":
    main()
