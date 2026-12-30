#!/usr/bin/env python3
"""Serialize cooperating heavy builds on one Mac account."""
import argparse
import datetime
import fcntl
import json
import os
from pathlib import Path
import subprocess


def activity_dir():
    return Path.home() / "Library/Application Support/oklabs"


def event(project, label, state):
    row = {
        "ts": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "project": project,
        "kind": "build",
        "state": state,
        "label": label,
    }
    with (activity_dir() / "machine-activity.jsonl").open("ab", buffering=0) as log:
        log.write((json.dumps(row) + "\n").encode())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", required=True)
    parser.add_argument("--label", required=True)
    action = parser.add_subparsers(dest="action", required=True)
    action.add_parser("acquire").add_argument("fd", type=int)
    action.add_parser("end")
    action.add_parser("run").add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if args.action == "end":
        event(args.project, args.label, "end")
        return 0
    if args.action == "acquire":
        # The shell keeps its copy of this open file description until the
        # build and gate finish. Closing it also releases the lock on a crash.
        fcntl.flock(args.fd, fcntl.LOCK_EX)
        event(args.project, args.label, "start")
        return 0

    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command:
        parser.error("run requires a build command")
    directory = activity_dir()
    directory.mkdir(parents=True, exist_ok=True)
    # Never unlink the lock: waiters must continue to lock the same inode.
    with (directory / "mac-heavy-build.lock").open("ab") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        event(args.project, args.label, "start")
        try:
            rc = subprocess.call(command, pass_fds=(lock.fileno(),))
            return rc if rc >= 0 else 128 - rc
        finally:
            event(args.project, args.label, "end")


if __name__ == "__main__":
    raise SystemExit(main())
