#!/usr/bin/env python3
"""#3564 phase breakdown of the #2094 typing metric (key -> presented_ns), Linux/Xvfb.

Runs the speed collector's tiny-note typing sample (``probe.run_once``, unchanged
controls) ROUNDS times and splits each sample with the app's own CLOCK_MONOTONIC
stamps from the ``editor_latency_frame`` event:

  inject     xdotool spawn + X server + event loop until GPUI key dispatch
  apply      key dispatch -> source mutation (key bindings, edit, observers)
  tick       mutation -> start of the frame that carries the edit (timer wait)
  frame      that frame's callbacks + draw + present, until the event loop runs
             the next foreground task (``presented_ns``)
  pacing     post-present -> the nested next-frame callback (the following
             frame tick, ``monotonic_ns``)
  typing_ms  ``sent_ns`` -> ``presented_ns`` (``inject + apply + tick + frame``),
             the #2094 typing endpoint; falls back to ``monotonic_ns`` when
             ``presented_ns == 0`` (next tick ran before the foreground task)
  total      ``sent_ns`` -> ``monotonic_ns`` (``typing_ms + pacing``)

With a frame-trace build (scripts/perf/build-linux-trace.sh) and ``--trace``,
the frame is split further into request_layout/layout/prepaint/paint/present
from the [frame] line that ends inside it. Report-only unless a bound is passed.

usage: typing_phases.py BINARY OUTDIR [--rounds N] [--trace] [--max-median-tick-ms MS]
"""
import argparse
import json
import os
from pathlib import Path
import re
import statistics
import sys
import time

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "editor"))

import notes  # noqa: E402
import probe  # noqa: E402

PHASES = ("inject", "apply", "tick", "frame", "pacing", "typing_ms", "total")


def _stamp(mapping, name, *, allow_zero=False):
    if not isinstance(mapping, dict) or name not in mapping:
        raise probe.NoEvidence(f"edit frame lacks {name}")
    value = mapping[name]
    if type(value) is not int or value < 0 or (not allow_zero and value == 0):
        raise probe.NoEvidence(f"invalid {name}: {value!r}")
    return value


def phases(edited, sent_ns):
    if type(sent_ns) is not int or sent_ns <= 0:
        raise probe.NoEvidence(f"invalid sent_ns: {sent_ns!r}")
    key = _stamp(edited, "key_received_ns")
    mutation = _stamp(edited, "mutation_ns")
    start = _stamp(edited, "frame_start_ns")
    presented = _stamp(edited, "presented_ns", allow_zero=True)
    end = _stamp(edited, "monotonic_ns")
    # 0: the following frame tick ran before the queued foreground task, so the
    # frame and pacing cannot be separated; count the whole span as the frame.
    endpoint = presented or end
    if not (sent_ns <= key <= mutation <= start <= endpoint <= end):
        raise probe.NoEvidence(f"stamps out of order: {sent_ns} {key} {mutation} {start} {endpoint} {end}")
    ms = lambda a, b: (b - a) / 1e6  # noqa: E731
    return {"inject": ms(sent_ns, key), "apply": ms(key, mutation), "tick": ms(mutation, start),
            "frame": ms(start, endpoint), "pacing": ms(endpoint, end),
            "typing_ms": ms(sent_ns, endpoint), "total": ms(sent_ns, end)}


def typing_ms(edited, sent_ns):
    """#2094 typing metric (key -> presented_ns), with conservative monotonic_ns fallback when 0."""
    return phases(edited, sent_ns)["typing_ms"]


def trace_frames(path, wall_minus_mono_us, start_ns, end_ns):
    """[frame] lines whose end (t, wall clock) falls inside [start_ns, end_ns] monotonic."""
    rows = []
    if not path.exists():
        return rows
    for line in path.read_text(errors="replace").splitlines():
        if line.startswith("[frame]"):
            fields = {k: int(v) for k, v in re.findall(r"(\w+)=(-?\d+)", line)}
            mono_ns = (fields["t"] - wall_minus_mono_us) * 1000
            if start_ns <= mono_ns <= end_ns:
                rows.append({k: fields[k] / 1000 for k in
                             ("gap", "draw", "req", "layout", "prepaint", "paint", "post", "present")})
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("binary", type=Path)
    parser.add_argument("outdir", type=Path)
    parser.add_argument("--rounds", type=int, default=11)
    parser.add_argument("--trace", action="store_true", help="the binary is a frame-trace build")
    parser.add_argument("--max-median-tick-ms", type=float,
                        help="regression check: bound mutation-to-frame-start on an idle X11 display")
    args = parser.parse_args()
    if args.rounds < 2:
        parser.error("--rounds must include a warmup and at least one measured round")
    out = args.outdir.resolve()
    out.mkdir(parents=True)
    files = notes.checked()
    deadline = time.monotonic() + 600
    rows = []
    for rnd in range(args.rounds):
        base = out / f"round{rnd}"
        trace = base / "trace.log"
        wall_minus_mono_us = (time.time_ns() - time.monotonic_ns()) // 1000
        try:
            sample, proof = run(args.binary, base, files, rnd, deadline,
                                trace if args.trace else None)
        except probe.NoEvidence as error:
            if rnd:
                raise
            # A cold first launch (binary/fonts not yet in the page cache) may
            # miss the probe's 12 s open limit; the warmup is not measured.
            print(f"warmup retry: {error}", flush=True)
            base = out / "round0-retry"
            trace = base / "trace.log"
            sample, proof = run(args.binary, base, files, rnd, deadline,
                                trace if args.trace else None)
        edited = proof["edited"]
        split = phases(edited, proof["sent_ns"])
        row = {"round": rnd, "load1": os.getloadavg()[0], "metric_ms": split["typing_ms"],
               "post_frame_ms": sample["input_frame_ms"], **split}
        if args.trace:
            row["trace"] = trace_frames(trace, wall_minus_mono_us, edited["frame_start_ns"],
                                        edited["monotonic_ns"])
        rows.append(row)
        print(json.dumps(row), flush=True)
    measured = rows[1:]  # round 0 is a warmup, as in the collector
    summary = {name: statistics.median(r[name] for r in measured) for name in PHASES}
    if args.trace:
        draws = [r["trace"][0] for r in measured if r["trace"]]
        summary["trace_first_frame"] = {k: statistics.median(d[k] for d in draws)
                                        for k in draws[0]} if draws else None
    (out / "phases.json").write_text(json.dumps({"rows": rows, "median": summary}, indent=2))
    print(json.dumps({"median": summary}, indent=2))
    if args.max_median_tick_ms is not None and summary["tick"] > args.max_median_tick_ms:
        sys.exit(f"median tick {summary['tick']:.3f} ms exceeds {args.max_median_tick_ms:g} ms")


def run(binary, base, files, rnd, deadline, trace):
    """``probe.run_once`` (input-only, tiny note) with the frame trace kept on."""
    if trace is None:
        return probe.run_once(binary, base, notes.SMALL, False, rnd, deadline, input_only=True,
                              keep_open=True, source=files[notes.SMALL])
    popen = probe.subprocess.Popen

    def traced(cmd, env=None, **kw):
        env = dict(env or os.environ, OKILUM_FRAME_TRACE=str(trace))
        return popen(cmd, env=env, **kw)

    probe.subprocess.Popen = traced
    try:
        return probe.run_once(binary, base, notes.SMALL, False, rnd, deadline, input_only=True,
                              keep_open=True, source=files[notes.SMALL])
    finally:
        probe.subprocess.Popen = popen


if __name__ == "__main__":
    main()
