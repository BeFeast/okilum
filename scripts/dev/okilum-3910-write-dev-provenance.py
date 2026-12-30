#!/usr/bin/env python3
"""Write provenance.json for OKILUM_LOCAL_DEV AppImage dirs (idunn #3910 proof)."""
import hashlib
import json
import subprocess
import sys
from pathlib import Path


def main() -> None:
    directory = Path(sys.argv[1])
    build = sys.argv[2]
    repo = Path(__file__).resolve().parents[2]
    source = subprocess.check_output(["git", "-C", repo, "rev-parse", "HEAD"], text=True).strip()
    image = directory / "Okilum-x86_64.AppImage"
    digest = hashlib.file_digest(image.open("rb"), "sha256").hexdigest()
    record = {
        "source_sha": source,
        "build_version": build,
        "release_version": f"0.1.{build}",
        "workflow_run": "local-dev",
        "workflow_attempt": "1",
        "build_base": "local",
        "rustc": subprocess.check_output(["rustc", "-Vv"], text=True),
        "artifact": image.name,
        "sha256": digest,
        "tool_sha256": {},
        "bundled_libraries": [],
        "signed": False,
        "acceptance_harness": True,
    }
    (directory / "provenance.json").write_text(json.dumps(record, indent=2) + "\n")
    print(f"provenance build={build} sha={digest[:12]} harness=yes")


if __name__ == "__main__":
    main()