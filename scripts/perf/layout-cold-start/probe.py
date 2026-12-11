#!/usr/bin/env python3
"""#3667 layout-vault cold start: parent vs head on one runner.

Each launch gets a fresh home, state, index and copy of the pinned 5,000-note
layout vault (``vault.py``), opened without ``--note`` so the vault starts on
the Now feed in the pane. The endpoint is the product's ``now_feed_frame``
diagnostic (``OKILUM_NOW_FEED_DIAGNOSTICS=1``): the callback after the first
frame that drew the feed, stamped with Linux ``CLOCK_MONOTONIC``, which
Python's ``monotonic_ns`` shares. The sample is that stamp minus the launch.
The OS file cache is warm (the vault was just copied); the profile is fresh.

Six interleaved rounds; each round launches both binaries, alternating which
goes first. Round 0 is a warmup; the median of the other five is judged:
``head - parent <= max(10 ms, 3% of parent)`` (a faster head passes) and the head median under the
1100 ms hosted ceiling. Controls: outcome ``painted``, at least one feed row,
one visible window, the sidebar mode recorded. A failed control is
NO_EVIDENCE (exit 2), never a pass.

The Areas sidebar named in the plan was removed by #3723; layout vaults now
start on the Now feed beside the file tree, which is what this measures.
"""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import sys
import time

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import vault  # noqa: E402

ROUNDS = 6  # round 0 is the warmup
OPEN_LIMIT_SECONDS = 30
DEADLINE_SECONDS = 900
CEILING_MS = 1100.0
ABS_MS = 10.0
REL = 0.03
DIAGNOSTIC = "OKILUM_NOW_FEED_DIAGNOSTICS"


class NoEvidence(RuntimeError):
    pass


def events(path):
    rows = []
    if path.exists():
        for line in path.read_text(errors="replace").splitlines():
            try:
                rows.append(json.loads(line))
            except ValueError:
                pass  # the writer may be appending the last line
    return rows


def wait_for(predicate, proc, deadline, what, limit):
    end = min(deadline, time.monotonic() + limit)
    while time.monotonic() < end:
        if proc.poll() is not None:
            raise NoEvidence(f"app exited {proc.returncode} while waiting for {what}")
        value = predicate()
        if value:
            return value
        time.sleep(.005)
    raise NoEvidence(f"deadline waiting for {what}")


def feed_frame(log):
    return next((row["details"] for row in events(log)
                 if row.get("phase") == "now_feed_frame"), None)


def run_once(binary, base, template, deadline):
    home = base / "home"
    state = home / "okilum"
    state.mkdir(parents=True)
    notes = base / "notes"
    shutil.copytree(template, notes)
    log = state / "reader-diagnostic.log"
    env = dict(os.environ, WAYLAND_DISPLAY="", HOME=str(home),
               XDG_CONFIG_HOME=str(home / "config"), XDG_CACHE_HOME=str(home / "cache"),
               XDG_DATA_HOME=str(home / "data"), XDG_STATE_HOME=str(home / "state"),
               OKILUM_STATE_DIR=str(state), **{DIAGNOSTIC: "1"})
    env.pop("OKILUM_FRAME_TRACE", None)
    app_log = (base / "app.log").open("wb")
    launch_ns = time.monotonic_ns()
    proc = subprocess.Popen([str(binary), "--vault", str(notes), "--index-dir", str(base / "index")],
                            env=env, stdout=app_log, stderr=subprocess.STDOUT)
    try:
        frame = wait_for(lambda: feed_frame(log), proc, deadline, "first Now feed frame",
                         OPEN_LIMIT_SECONDS)
        if frame.get("outcome") != "painted":
            raise NoEvidence(f"first Now feed frame was {frame.get('outcome')!r}")
        if not frame.get("rows"):
            raise NoEvidence("the Now feed frame had no rows")

        def one_window():
            found = subprocess.run(["xdotool", "search", "--onlyvisible", "--pid", str(proc.pid)],
                                   env=env, capture_output=True, timeout=2).stdout.split()
            return found[-1].decode() if len(found) == 1 else None

        window = wait_for(one_window, proc, deadline, "one visible app window", 5)
        sample = (frame["monotonic_ns"] - launch_ns) / 1e6
        proof = {"launch_ns": launch_ns, "frame": frame, "window": window, "ms": sample}
        (base / "sample.json").write_text(json.dumps(proof, indent=2))
        return sample, proof
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=3)
        app_log.close()
        shutil.rmtree(notes, ignore_errors=True)
        shutil.rmtree(base / "index", ignore_errors=True)


def order(rnd):
    """Parent first in even rounds, head first in odd ones."""
    return ("parent", "head") if rnd % 2 == 0 else ("head", "parent")


def stats(samples):
    ordered = sorted(samples)
    return {"median_ms": statistics.median(ordered),
            "p90_ms": ordered[math.ceil(.9 * len(ordered)) - 1], "samples_ms": samples}


def verdict(parent, head):
    """PASS/FAIL from two measured medians."""
    diff = head - parent
    allowed = max(ABS_MS, REL * parent)
    checks = {"difference": diff <= allowed, "ceiling": head < CEILING_MS}
    return {"status": "PASS" if all(checks.values()) else "FAIL", "difference_ms": diff,
            "allowed_ms": allowed, "ceiling_ms": CEILING_MS, "checks": checks}


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def markdown(summary):
    lines = ["## Layout-vault cold start (#3667)", "",
             f"5,000-note layout vault, launch → first painted Now feed frame "
             f"(sidebar: {summary.get('sidebar') or '?'}), {ROUNDS} interleaved rounds, round 0 warmup.", ""]
    if summary["status"] == "NO_EVIDENCE":
        lines.append(f"**NO EVIDENCE**: {summary.get('reason')}")
        return "\n".join(lines) + "\n"
    v = summary["verdict"]
    lines += ["| binary | source | median | p90 |", "|---|---|---:|---:|"]
    for side in ("parent", "head"):
        m = summary["metrics"][side]
        lines.append(f"| {side} | `{summary['binaries'][side].get('source', '?')[:9]}` | "
                     f"{m['median_ms']:.1f} ms | {m['p90_ms']:.1f} ms |")
    lines += ["", f"Difference {v['difference_ms']:+.1f} ms (allowed +{v['allowed_ms']:.1f} ms), "
              f"head under {v['ceiling_ms']:.0f} ms ceiling: {v['checks']['ceiling']}. "
              f"**{v['status']}**"]
    return "\n".join(lines) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("parent", type=Path)
    parser.add_argument("head", type=Path)
    parser.add_argument("outdir", type=Path)
    parser.add_argument("--parent-source", default="")
    parser.add_argument("--head-source", default="")
    parser.add_argument("--note", default="", help="free text recorded in the summary")
    parser.add_argument("--markdown", type=Path)
    args = parser.parse_args(argv)
    out = args.outdir.resolve()
    if out.exists():
        raise SystemExit(f"output already exists: {out}")
    out.mkdir(parents=True)
    binaries = {side: getattr(args, side).resolve(strict=True) for side in ("parent", "head")}
    summary = {"schema": 1, "status": "NO_EVIDENCE", "note": args.note,
               "boundary": "Xvfb software post-frame of the first Now feed frame (no GPU completion or scanout)",
               "rounds": {"warmup": 1, "measured": ROUNDS - 1},
               "binaries": {side: {"path": str(path), "sha256": sha256(path),
                                   "source": getattr(args, f"{side}_source")}
                            for side, path in binaries.items()},
               "samples": {"parent": [], "head": []}, "evidence": []}
    started = time.monotonic()
    try:
        generated = vault.checked()
        summary["vault"] = vault.manifest(generated)
        template = out / "vault-template"
        vault.write(template, generated)
        deadline = started + DEADLINE_SECONDS
        for rnd in range(ROUNDS):
            row = {}
            for side in order(rnd):
                ms, proof = run_once(binaries[side], out / side / f"round{rnd}", template, deadline)
                row[side] = ms
                summary["evidence"].append(dict(proof, side=side, round=rnd))
                summary["sidebar"] = proof["frame"].get("sidebar")
                if rnd:
                    summary["samples"][side].append(ms)
            print(f"round {rnd}{' warmup' if rnd == 0 else ''}: "
                  + " ".join(f"{s}={row[s]:.1f}ms" for s in order(rnd)), flush=True)
        summary["metrics"] = {side: stats(summary["samples"][side]) for side in ("parent", "head")}
        summary["verdict"] = verdict(summary["metrics"]["parent"]["median_ms"],
                                     summary["metrics"]["head"]["median_ms"])
        summary["status"] = summary["verdict"]["status"]
    except (NoEvidence, OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        summary["reason"] = str(error)
    finally:
        summary["duration_seconds"] = time.monotonic() - started
        shutil.rmtree(out / "vault-template", ignore_errors=True)
        (out / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
        text = markdown(summary)
        print(text)
        if args.markdown:
            with args.markdown.open("a") as handle:
                handle.write(text)
    return {"PASS": 0, "FAIL": 1}.get(summary["status"], 2)


if __name__ == "__main__":
    sys.exit(main())
