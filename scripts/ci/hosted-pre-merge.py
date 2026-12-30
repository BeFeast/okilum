#!/usr/bin/env python3
"""Run the existing fast phases on hosted runners, retaining strict receipts.

Without an argument: run one part (OKILUM_PRE_MERGE_PART, default `all`) and
publish its receipt as a job output named after the part. With --collect: merge
the receipts of every part (NEEDS_JSON, the `needs` context) for the named
reporter steps of the required `pre-merge` job. With --require-pass: exit 0 only
when PART_RECEIPT is a full passing receipt of this part and commit.
"""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
COMPLETE = "Pool shard complete"
PARTS_JOB = "pre-merge-part"
COMMON = ("Verify pinned Rust toolchain", "Prepare and verify pinned vendor and comrak",
          "Fetch locked public dependencies")
COMBOS = "Check okilum-shell harness feature combinations"
# Every phase a part must record. A part without one of them gives no verdict,
# so a phase that a script change drops cannot leave a green gate.
PARTS = {
    "checks": (*COMMON, "Check formatting", "Prepare isolated Python test dependencies",
               "Verify agent helper controls", "Run CI, releases and updater Python suites",
               "Verify bundled Sync Help and brand"),
    "lint": (*COMMON, "Lint every workspace target offline", COMBOS),
    "release": (*COMMON, "Check release binaries without test features", COMBOS),
}


def complete(phases, returncode):
    return (isinstance(phases, list) and bool(phases)
            and all(isinstance(p, dict) for p in phases)
            and phases[-1].get("name") == COMPLETE
            and type(phases[-1].get("code")) is int
            and (phases[-1]["code"] == 0) == (returncode == 0))


def publish(directory, phases, shards):
    """Hand the receipts to pool-phase.sh in the later steps of this job."""
    receipt, states = directory / "phases.json", directory / "execution.json"
    receipt.write_text(json.dumps(phases))
    states.write_text(json.dumps(shards))
    with open(os.environ["GITHUB_ENV"], "a") as output:
        output.write(f"OKILUM_POOL_RECEIPT={receipt}\nOKILUM_POOL_SHARDS={states}\n")
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        output.write("kind=verdict\n")


def main(root=ROOT):
    part = os.environ.get("OKILUM_PRE_MERGE_PART") or "all"
    if (sys.platform != "linux" or os.environ.get("GITHUB_ACTIONS") != "true"
            or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted"
            or part not in ("all", *PARTS)
            or not re.fullmatch(r"[0-9a-f]{40}", os.environ.get("OKILUM_SOURCE_COMMIT", ""))):
        print("Hosted fast gate requires GitHub-hosted execution, a known part and a full source SHA",
              file=sys.stderr)
        return 75
    directory = Path(tempfile.mkdtemp(prefix="hosted-pre-merge-", dir=os.environ["RUNNER_TEMP"]))
    receipt = directory / "phases.json"
    env = dict(os.environ, OKILUM_POOL_RECEIPT=str(receipt), OKILUM_PRE_MERGE_PART=part)
    result = subprocess.run([sys.executable, str(HERE / "test-group.py"),
                             "hosted-pre-merge", "1800", "bash",
                             str(root / "scripts/ci/pool-pre-merge.sh")], cwd=root, env=env, check=False)
    try:
        phases = json.loads(receipt.read_text())
    except (OSError, ValueError):
        phases = None
    if result.returncode not in (0, 1) or not complete(phases, result.returncode):
        print("Hosted fast gate produced no complete phase verdict", file=sys.stderr)
        return 75
    # This is an honest hosted execution receipt, not a synthetic build-slot
    # receipt. The unchanged reporters check EVERY phase plus this completion.
    state = "pass" if result.returncode == 0 else "fail"
    execution = {"shard": "github-hosted" if part == "all" else part, "state": state,
                 "rc": result.returncode, "source": env["OKILUM_SOURCE_COMMIT"]}
    publish(directory, phases, [execution])
    if part != "all":
        # One line: a matrix leg sets only its own output, so legs never overwrite each other.
        with open(os.environ["GITHUB_OUTPUT"], "a") as output:
            output.write(f"{part}={json.dumps({'execution': execution, 'phases': phases})}\n")
    print(f"Hosted fast execution source={env['OKILUM_SOURCE_COMMIT']} part={part} state={state}", flush=True)
    return 0  # Code failures remain failures in their named reporter steps.


def part_receipt(name, text, source):
    """(state, phases) of one part; anything short of a full receipt is infra."""
    try:
        data = json.loads(text)
        execution, phases = data["execution"], data["phases"]
        if (execution["shard"] != name or execution["source"] != source
                or type(execution["rc"]) is not int or execution["rc"] not in (0, 1)
                or execution["state"] != ("pass" if execution["rc"] == 0 else "fail")
                or not complete(phases, execution["rc"])
                or not set(PARTS[name]) <= {phase.get("name") for phase in phases}):
            return "infra", []
    except (KeyError, TypeError, ValueError):  # also an unknown part
        return "infra", []
    return execution["state"], phases


def collect():
    """As pool-aggregate.py: a verdict needs a failed part or every part passed.

    Passing receipts count only with the job result `success`: a part can still
    fail, or the run be cancelled, after its receipt was published.
    """
    try:
        needed = json.loads(os.environ["NEEDS_JSON"])[PARTS_JOB]
        result, outputs = needed.get("result") or "missing", needed.get("outputs") or {}
    except (AttributeError, KeyError, TypeError, ValueError):
        result, outputs = "missing", {}
    source = os.environ.get("OKILUM_SOURCE_COMMIT", "")
    merged, shards = [], []
    for name in PARTS:
        state, phases = part_receipt(name, outputs.get(name), source)
        print(f"PRE-MERGE PART {name} state={state}", flush=True)
        shards.append({"shard": name, "state": state, "source": source,
                       "rc": {"pass": 0, "fail": 1}.get(state)})
        merged += [{**phase, "shard": name} for phase in phases if phase.get("name") != COMPLETE]
    states = {shard["state"] for shard in shards}
    print(f"PRE-MERGE JOBS result={result}", flush=True)
    if "fail" not in states and (states != {"pass"} or result != "success"):
        print(f"No verdict: parts {sorted(states)}, job result {result}", file=sys.stderr)
        return 75
    publish(Path(tempfile.mkdtemp(prefix="pre-merge-parts-", dir=os.environ["RUNNER_TEMP"])), merged, shards)
    return 0


def require_pass():
    part = os.environ.get("OKILUM_PRE_MERGE_PART", "")
    state = part_receipt(part, os.environ.get("PART_RECEIPT"), os.environ.get("OKILUM_SOURCE_COMMIT", ""))[0]
    print(f"PRE-MERGE PART {part} state={state}", flush=True)
    return 0 if state == "pass" else 1


if __name__ == "__main__":
    MODES = {(): main, ("--collect",): collect, ("--require-pass",): require_pass}
    raise SystemExit(MODES[tuple(sys.argv[1:])]())
