#!/usr/bin/env python3
"""Host-side runner for the daily macOS Okilum smoke test via T3 Code.

No SSH is ever used. All environment-specific values (T3 endpoint, environment ID,
thread ID, Mac repo path, vault path, shared output directories) are passed via
CLI arguments or environment variables.

Modes:
  --print-prompt     Print the self-contained prompt to send to the Mac T3 thread.
  --read-result PATH Parse an existing result.json, optionally update --daily-log,
                     and exit 0 (GREEN), 1 (RED), or 2 (BLOCKED).
  (default)          Send the prompt via T3 HTTP API, wait for result.json, update
                     --daily-log if given, and exit 0 / 1 / 2.
"""
from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import shlex
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any, Dict, List, Optional

SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))

import lib  # noqa: E402


def build_mac_command(
    *,
    mac_repo: str,
    ref: str,
    vault: str,
    note: str,
    mac_output_dir: str,
    note_marker: Optional[str] = None,
    search_query: Optional[str] = None,
    search_marker: Optional[str] = None,
    app_path: Optional[str] = None,
    min_idle_s: float = 0.0,
    max_first_frame_ms: Optional[float] = None,
    max_note_visible_ms: Optional[float] = None,
    use_machine_lease: bool = True,
    lease_machine: str = "m4",
    lease_minutes: int = 8,
    dry_run: bool = False,
) -> str:
    """Build a self-contained shell command to run macos_smoke.py on the Mac."""
    smoke_args: List[str] = [
        "--vault",
        vault,
        "--note",
        note,
        "--output-dir",
        mac_output_dir,
    ]
    if note_marker:
        smoke_args.extend(["--note-marker", note_marker])
    if search_query:
        smoke_args.extend(["--search-query", search_query])
    if search_marker:
        smoke_args.extend(["--search-marker", search_marker])
    if app_path:
        smoke_args.extend(["--app", app_path])
    if min_idle_s > 0:
        smoke_args.extend(["--min-idle-s", str(min_idle_s)])
    if max_first_frame_ms is not None:
        smoke_args.extend(["--max-first-frame-ms", str(max_first_frame_ms)])
    if max_note_visible_ms is not None:
        smoke_args.extend(["--max-note-visible-ms", str(max_note_visible_ms)])
    if dry_run:
        smoke_args.append("--dry-run")

    quoted_args = " ".join(shlex.quote(a) for a in smoke_args)
    run_inner = (
        f"tmp=$(mktemp -d) && trap 'rm -rf \"$tmp\"' EXIT && "
        f"git -C {shlex.quote(mac_repo)} fetch origin {shlex.quote(ref)} && "
        f"git -C {shlex.quote(mac_repo)} archive {shlex.quote('origin/' + ref)} scripts/m4-smoke | tar -x -C \"$tmp\" && "
        f"python3 \"$tmp/scripts/m4-smoke/macos_smoke.py\" {quoted_args}"
    )
    if use_machine_lease and not dry_run:
        return (
            f"machine-lease run --machine {shlex.quote(lease_machine)} "
            f"--project okilum --what {shlex.quote('daily Okilum macOS smoke')} "
            f"--minutes {int(lease_minutes)} --need focus -- "
            f"bash -c {shlex.quote(run_inner)}"
        )
    return f"bash -c {shlex.quote(run_inner)}"


def build_t3_prompt(
    *,
    date_str: str,
    mac_command: str,
    mac_output_dir: str,
    require_idle: bool = True,
) -> str:
    """Build the self-contained prompt sent to the Mac T3 agent thread."""
    idle_rule = (
        "Run GUI actions only under machine-lease (1-minute warning if the owner is present, "
        "or immediately if the Mac is idle/away). If machine-lease exits 3 (postponed), 4 (busy), "
        "or 5 (notice unavailable), do not bypass it — report the exact exit code and stop.\n"
        if require_idle
        else ""
    )
    return (
        f"Okilum daily macOS smoke ({date_str}). Rules: no sudo, no network changes, "
        f"no builds or updates, never touch corporate data, no SSH. Runs on a separate "
        f"isolated Okilum profile (`OKILUM_STATE_DIR`) pointing read-only at the real vault — "
        f"never touches the live Okilum profile or live Okilum process, and quits its isolated "
        f"window on exit.\n"
        f"{idle_rule}\n"
        f"Run this exact command in your local shell and wait for completion:\n\n"
        f"```bash\n{mac_command}\n```\n\n"
        f"Then report:\n"
        f"1. Exit code of the command.\n"
        f"2. Verbatim summary line printed by macos_smoke.py.\n"
        f"3. Confirmation that `{mac_output_dir}/result.json` and step PNGs were written.\n"
        f"4. Any missing macOS permission (Accessibility / Screen Recording) reported in `result.json`."
    )


def load_token(token_file: Optional[str]) -> Optional[str]:
    env_tok = os.environ.get("T3_API_TOKEN")
    if env_tok:
        return env_tok.strip()
    if not token_file:
        return None
    p = Path(token_file).expanduser()
    if not p.is_file():
        return None
    for raw in p.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if "=" in line:
            k, v = line.split("=", 1)
            if "TOKEN" in k.upper():
                return v.strip().strip('"').strip("'")
        else:
            return line
    return None


def send_t3_message(
    *,
    t3_url: str,
    thread_id: str,
    message: str,
    environment_id: Optional[str] = None,
    token: Optional[str] = None,
) -> Dict[str, Any]:
    url = t3_url.rstrip("/") + f"/api/threads/{thread_id}/messages"
    payload: Dict[str, Any] = {"message": message, "mode": "queue"}
    if environment_id:
        payload["environmentId"] = environment_id
    data = json.dumps(payload).encode("utf-8")
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, data=data, headers=headers, method="POST")
    with urllib.request.urlopen(req, timeout=30) as resp:
        body = resp.read().decode("utf-8", errors="replace")
        try:
            return json.loads(body)
        except ValueError:
            return {"raw": body}


def process_result_file(
    result_path: Path,
    *,
    daily_log: Optional[Path] = None,
    date_str: Optional[str] = None,
) -> int:
    if not result_path.is_file():
        print(f"M4 smoke: BLOCKED — result file not found: {result_path}", file=sys.stderr)
        return 2
    try:
        data = json.loads(result_path.read_text(encoding="utf-8"))
    except ValueError as exc:
        print(f"M4 smoke: BLOCKED — invalid JSON in {result_path}: {exc}", file=sys.stderr)
        return 2

    status = lib.overall_status(data)
    summary_line = lib.summarize_result(data)
    print(summary_line)

    if daily_log is not None:
        lib.update_daily_log(
            daily_log,
            summary_line,
            date_str or dt.date.today().isoformat(),
        )

    if status == "GREEN":
        return 0
    if status == "BLOCKED":
        return 2
    return 1


def parse_args(argv: Optional[List[str]] = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="Orchestrate the daily macOS Okilum smoke via T3.")
    ap.add_argument("--date", default=dt.date.today().isoformat(), help="Run date YYYY-MM-DD")
    ap.add_argument("--mac-repo", default=os.environ.get("OKILUM_MAC_REPO", ""), help="Okilum checkout path on the Mac")
    ap.add_argument("--ref", default=os.environ.get("OKILUM_SMOKE_REF", "main"), help="Git branch/ref on origin")
    ap.add_argument("--vault", default=os.environ.get("OKILUM_MAC_VAULT", ""), help="Target vault path on the Mac")
    ap.add_argument("--note", default=os.environ.get("OKILUM_SMOKE_NOTE", ""), help="Vault-relative note path")
    ap.add_argument("--note-marker", default=os.environ.get("OKILUM_SMOKE_NOTE_MARKER"))
    ap.add_argument("--search-query", default=os.environ.get("OKILUM_SMOKE_SEARCH_QUERY"))
    ap.add_argument("--search-marker", default=os.environ.get("OKILUM_SMOKE_SEARCH_MARKER"))
    ap.add_argument("--app-path", default=os.environ.get("OKILUM_MAC_APP"))
    ap.add_argument("--mac-output-dir", default=os.environ.get("OKILUM_MAC_OUTPUT_DIR", ""), help="Mac-side output directory")
    ap.add_argument("--local-output-dir", default=os.environ.get("OKILUM_LOCAL_OUTPUT_DIR", ""), help="Host-side mirrored output directory")
    ap.add_argument("--min-idle-s", type=float, default=0.0)
    ap.add_argument("--max-first-frame-ms", type=float, default=None)
    ap.add_argument("--max-note-visible-ms", type=float, default=None)
    ap.add_argument("--no-machine-lease", action="store_true", help="Do not wrap Mac command in machine-lease")
    ap.add_argument("--lease-machine", default="m4")
    ap.add_argument("--lease-minutes", type=int, default=8)
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--print-prompt", action="store_true", help="Print the Mac T3 prompt and exit")
    ap.add_argument("--read-result", help="Read an existing result.json and exit with gate code")
    ap.add_argument("--daily-log", help="Optional path to daily Markdown log file to update")
    ap.add_argument("--t3-url", default=os.environ.get("T3_API_URL", ""))
    ap.add_argument("--t3-token-file", default=os.environ.get("T3_TOKEN_FILE"))
    ap.add_argument("--env-id", default=os.environ.get("T3_MAC_ENV_ID"))
    ap.add_argument("--thread-id", default=os.environ.get("T3_MAC_THREAD_ID"))
    ap.add_argument("--wait-timeout-s", type=int, default=600)
    return ap.parse_args(argv)


def main(argv: Optional[List[str]] = None) -> int:
    args = parse_args(argv)
    daily_log = Path(args.daily_log).expanduser() if args.daily_log else None

    if args.read_result:
        return process_result_file(
            Path(args.read_result).expanduser(),
            daily_log=daily_log,
            date_str=args.date,
        )

    missing = [
        name
        for name, val in (
            ("--mac-repo", args.mac_repo),
            ("--vault", args.vault),
            ("--note", args.note),
            ("--mac-output-dir", args.mac_output_dir),
        )
        if not val
    ]
    if missing:
        print(f"Missing required arguments: {', '.join(missing)}", file=sys.stderr)
        return 2

    mac_cmd = build_mac_command(
        mac_repo=args.mac_repo,
        ref=args.ref,
        vault=args.vault,
        note=args.note,
        mac_output_dir=args.mac_output_dir,
        note_marker=args.note_marker,
        search_query=args.search_query,
        search_marker=args.search_marker,
        app_path=args.app_path,
        min_idle_s=args.min_idle_s,
        max_first_frame_ms=args.max_first_frame_ms,
        max_note_visible_ms=args.max_note_visible_ms,
        use_machine_lease=not args.no_machine_lease,
        lease_machine=args.lease_machine,
        lease_minutes=args.lease_minutes,
        dry_run=args.dry_run,
    )
    prompt = build_t3_prompt(
        date_str=args.date,
        mac_command=mac_cmd,
        mac_output_dir=args.mac_output_dir,
        require_idle=not args.no_machine_lease,
    )

    if args.print_prompt:
        print(prompt)
        return 0

    if not args.t3_url or not args.thread_id or not args.local_output_dir:
        print(
            "Full run mode requires --t3-url, --thread-id, and --local-output-dir "
            "(or use --print-prompt / --read-result).",
            file=sys.stderr,
        )
        return 2

    result_path = Path(args.local_output_dir).expanduser() / "result.json"
    prev_mtime = result_path.stat().st_mtime if result_path.is_file() else 0.0
    token = load_token(args.t3_token_file)
    try:
        send_t3_message(
            t3_url=args.t3_url,
            thread_id=args.thread_id,
            message=prompt,
            environment_id=args.env_id,
            token=token,
        )
    except urllib.error.URLError as exc:
        print(f"Failed to send T3 message: {exc}", file=sys.stderr)
        return 2

    deadline = time.monotonic() + args.wait_timeout_s
    while time.monotonic() < deadline:
        if result_path.is_file() and result_path.stat().st_mtime > prev_mtime:
            time.sleep(1.0)
            return process_result_file(result_path, daily_log=daily_log, date_str=args.date)
        time.sleep(3.0)

    print(
        f"M4 smoke: BLOCKED — timed out after {args.wait_timeout_s}s waiting for {result_path}",
        file=sys.stderr,
    )
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
