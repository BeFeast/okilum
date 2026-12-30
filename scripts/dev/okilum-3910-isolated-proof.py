#!/usr/bin/env python3
"""Isolated profile proof for #3910 on idunn (after two AppImage artifacts exist)."""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

IMAGE = "Okilum-x86_64.AppImage"


def run(*args: str, env: dict | None = None, timeout: int = 180) -> subprocess.CompletedProcess[str]:
    merged = dict(os.environ)
    if env:
        merged.update(env)
    result = subprocess.run(args, capture_output=True, text=True, timeout=timeout, env=merged)
    if result.returncode != 0:
        print(result.stdout, result.stderr, sep="\n", file=sys.stderr)
    return result


def sha256(path: Path) -> str:
    import hashlib

    return hashlib.file_digest(path.open("rb"), "sha256").hexdigest()


def assert_unpacked_managed(data_okilum: Path, build: str) -> Path:
    active = data_okilum / ".unpacked-active"
    assert active.is_file(), f"missing {active}"
    recorded = active.read_text().strip()
    assert recorded == build, f"active build {recorded!r} expected {build}"
    runtime = data_okilum / "unpacked" / build / "usr" / "bin" / "okilum"
    assert runtime.is_file() and os.access(runtime, os.X_OK), runtime
    return runtime


def check_desktop_integration(home: Path) -> None:
    share = home / ".local" / "share"
    desktop = share / "applications" / "okilum-appimage.desktop"
    assert desktop.is_file(), desktop
    body = desktop.read_text()
    assert "okilum://file" in body or "okilum://" in body, "desktop URL handler"
    assert "Ctrl+Alt+N" in body or "Primary" in body, "shortcut missing in desktop"
    command = home / ".local" / "bin" / "okilum"
    assert command.is_symlink() or command.is_file(), command
    launcher = share / "okilum" / "okilum-desktop-launch"
    assert launcher.is_file() and os.access(launcher, os.X_OK), launcher


def verify_launch_help(launcher: Path, env: dict) -> None:
    result = run(str(launcher), "--help", env=env, timeout=90)
    assert result.returncode == 0, result.stderr


def main() -> None:
    repo = Path(sys.argv[1])
    old_art = Path(sys.argv[2])
    new_art = Path(sys.argv[3])
    evidence = Path(sys.argv[4])
    evidence.mkdir(parents=True, exist_ok=True)
    update_dir = evidence / "update-acceptance"
    subprocess.run(
        [
            sys.executable,
            str(repo / "scripts/appimage/update-acceptance.py"),
            "--old",
            old_art,
            "--new",
            new_art,
            "--evidence",
            update_dir,
        ],
        check=True,
        timeout=600,
    )
    # Successful transaction work tree:
    work = update_dir / "work" / "actual-n-to-n-plus-1"
    assert work.is_dir(), work
    home = work / ".." / ".."  # use signer parent? isolated case is inside work
    env = dict(os.environ)
    for key in ["APPIMAGE", "APPDIR", "LD_LIBRARY_PATH", "APPIMAGE_EXTRACT_AND_RUN"]:
        env.pop(key, None)
    # Rebuild isolated managed tree for desktop / unpack checks on the new build bytes.
    iso = evidence / "managed-isolated"
    if iso.exists():
        shutil.rmtree(iso)
    iso_home = iso / "home"
    for sub in ["home", "config", "cache", "state", "runtime"]:
        (iso / sub).mkdir(parents=True, exist_ok=True)
    env_iso = {
        "HOME": str(iso_home),
        "XDG_CONFIG_HOME": str(iso / "config"),
        "XDG_CACHE_HOME": str(iso / "cache"),
        "XDG_STATE_HOME": str(iso / "state"),
        "XDG_DATA_HOME": str(iso_home / ".local" / "share"),
        "OKILUM_STATE_DIR": str(iso / "state"),
        "XDG_RUNTIME_DIR": str(iso / "runtime"),
    }
    data_okilum = Path(env_iso["XDG_DATA_HOME"]) / "okilum"
    data_okilum.mkdir(parents=True)
    target = data_okilum / "Okilum.AppImage"
    shutil.copyfile(new_art / IMAGE, target)
    os.chmod(target, 0o755)
    install = run(
        str(new_art / IMAGE),
        "--appimage-extract-and-run",
        "--install-only",
        env=env_iso,
        timeout=120,
    )
    if install.returncode != 0:
        # Fall back: launch once through extract-and-run so enter_managed publishes install + desktop.
        run(
            str(target),
            "--appimage-extract-and-run",
            "--version",
            env=env_iso,
            timeout=120,
        )
    branch_build = json.loads((new_art / "provenance.json").read_text())["build_version"]
    assert_unpacked_managed(data_okilum, branch_build)
    check_desktop_integration(iso_home)
    launcher = data_okilum / "okilum-desktop-launch"
    if not launcher.is_file():
        launcher = Path(env_iso["HOME"]) / ".local" / "bin" / "okilum"
    verify_launch_help(launcher if launcher.is_file() else target, env_iso)
    old_bytes = sha256(old_art / IMAGE)
    new_bytes = sha256(new_art / IMAGE)
    report = {
        "update_acceptance": str(update_dir / "receipt.json"),
        "managed_unpacked_build": branch_build,
        "old_sha256": old_bytes,
        "new_sha256": new_bytes,
        "desktop": "ok",
        "unpacked_runtime": str(data_okilum / "unpacked" / branch_build / "usr" / "bin" / "okilum"),
        "result": "OKILUM_3910_ISOLATED_PASS",
    }
    (evidence / "isolated-proof.json").write_text(json.dumps(report, indent=2) + "\n")
    print(report["result"])


if __name__ == "__main__":
    main()