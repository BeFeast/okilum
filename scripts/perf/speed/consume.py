#!/usr/bin/env python3
"""Consume exact-source #2094 speed-budget reports for Stable promotion (#3561).

Evaluates one or more collector summaries (``summary.json``) or judge reports
(``report.json``) against a single Stable candidate SHA:

- Exact-source SHA matching: every report must carry a valid 40-char hex
  ``source_commit`` equal to ``--candidate-sha``; any other SHA is rejected as
  ``STALE``, and missing/invalid provenance is ``UNAVAILABLE``.
- Missing or incomplete evidence (no reports, absent file, corrupt JSON, or any
  metric lacking valid finite ``measured`` samples) is reported explicitly as
  ``UNAVAILABLE`` and is never treated as a pass.
- Reference-machine reports (profile ``reference``) are judged against the
  strict product budgets in ``budgets.json`` (``< 300 / < 16 / < 1000 /
  < 100 ms``). Any breach flags ``P1_REGRESSION``.
- Reference-machine evidence is required: a Stable candidate is never
  ``PASS`` without an exact-source ``reference`` report. Each label named by
  ``--require-reference`` (default: the measured reference machines in
  ``REFERENCE_MACHINES``) must be supplied with the ``reference`` profile;
  an absent one is listed as ``UNAVAILABLE``.
- Software-rendered runner reports (profiles ``hosted`` and ``xvfb-ct``) are
  judged only against their runner-specific regression ceiling; strict product
  budgets are recorded as informational only. A ceiling breach flags
  ``CEILING_FAIL``.

Report-only is the default: exit code is always ``0`` so Stable promotion is
never blocked until Oleg authorizes enforcement in ``docs/releases.md``. With
``--enforce``, exit codes are ``0`` (``PASS``), ``1`` (``P1_REGRESSION`` or
``CEILING_FAIL``), or ``2`` (``STALE`` or ``UNAVAILABLE``).
"""

import argparse
import json
import math
from pathlib import Path
import re
import sys

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import judge  # noqa: E402

SHA40_RE = re.compile(r"^[0-9a-f]{40}$")
PROFILES = ("reference", *judge.CEILING_KEYS)
# Reference machines with a recorded baseline (#3557/#3562/#3564 Linux real
# GPU, #3558 Mac M4). Stable needs an exact-source report from each of them.
REFERENCE_MACHINES = ("linux-gpu", "m4")
PROFILE_LABELS = {
    "reference": "strict product budget",
    "hosted": judge.CEILING_KEYS["hosted"][1],
    "xvfb-ct": judge.CEILING_KEYS["xvfb-ct"][1],
}


def normalize_sha(value):
    """Return lowercase 40-char hex SHA, or None when absent/invalid."""
    if not isinstance(value, str):
        return None
    sha = value.strip().lower()
    return sha if SHA40_RE.match(sha) else None


def parse_report_spec(spec):
    """Parse ``label:profile=path`` or ``profile=path`` into ``(label, profile, Path)``."""
    if "=" not in spec:
        raise ValueError(f"report spec must be [label:]profile=path, got {spec!r}")
    lhs, raw_path = spec.split("=", 1)
    if not raw_path:
        raise ValueError(f"report spec missing path: {spec!r}")
    if ":" in lhs:
        label, profile = lhs.rsplit(":", 1)
    else:
        label, profile = lhs, lhs
    label, profile = label.strip(), profile.strip()
    if not label:
        raise ValueError(f"report spec missing label: {spec!r}")
    if profile not in PROFILES:
        raise ValueError(f"unknown profile {profile!r}; expected one of {', '.join(PROFILES)}")
    return label, profile, Path(raw_path)


def _extract_metrics(payload):
    """Extract metric dict from either collect.py summary.json or judge.py report.json."""
    if not isinstance(payload, dict):
        return None
    if isinstance(payload.get("metrics"), dict):
        return payload["metrics"]
    if isinstance(payload.get("rows"), list):
        extracted = {}
        for row in payload["rows"]:
            if isinstance(row, dict) and isinstance(row.get("metric"), str):
                extracted[row["metric"]] = row
        return extracted
    return None


def _is_finite_non_negative(value):
    return type(value) in (int, float) and math.isfinite(value) and value >= 0


def evaluate_report(candidate_sha, label, profile, path, budgets):
    """Evaluate one report file against ``candidate_sha`` and ``profile``."""
    if profile not in PROFILES:
        raise ValueError(f"unknown profile {profile!r}")
    base = {
        "label": label,
        "profile": profile,
        "threshold_label": PROFILE_LABELS[profile],
        "path": str(path),
        "source_commit": None,
        "source_match": False,
        "status": "UNAVAILABLE",
        "reason": None,
        "rows": [],
        "p1_metrics": [],
        "over_ceiling": [],
        "over_product": [],
        "no_evidence": [],
    }
    try:
        payload = json.loads(Path(path).read_text())
    except (OSError, ValueError) as error:
        base["reason"] = f"report unavailable: {error}"
        return base

    if not isinstance(payload, dict):
        base["reason"] = "report payload must be a JSON object"
        return base

    raw_commit = payload.get("source_commit")
    report_sha = normalize_sha(raw_commit)
    if report_sha is None:
        base["source_commit"] = raw_commit
        base["reason"] = "missing or invalid 40-char source_commit"
        return base

    base["source_commit"] = report_sha
    if report_sha != candidate_sha:
        base["status"] = "STALE"
        base["reason"] = f"source_commit mismatch: expected {candidate_sha}, got {report_sha}"
        return base

    base["source_match"] = True
    metrics = _extract_metrics(payload)
    if metrics is None:
        base["reason"] = "report lacks metrics"
        return base

    rows, missing, p1_metrics, over_ceiling, over_product = [], [], [], [], []
    for name in judge.METRICS:
        metric = metrics.get(name)
        if not isinstance(metric, dict):
            missing.append(name)
            rows.append({"metric": name, "status": "no_evidence", "reason": "metric absent"})
            continue
        value = metric.get("median_ms")
        p90 = metric.get("p90_ms")
        if metric.get("status") != "measured" or not _is_finite_non_negative(value):
            missing.append(name)
            rows.append({
                "metric": name,
                "status": "no_evidence",
                "reason": metric.get("reason", "invalid or unmeasured metric"),
            })
            continue
        if p90 is not None and not _is_finite_non_negative(p90):
            missing.append(name)
            rows.append({
                "metric": name,
                "status": "no_evidence",
                "reason": "invalid p90_ms",
            })
            continue

        budget = budgets["metrics"][name]
        product_limit = budget["product_budget_ms"]
        product_state = "pass" if value < product_limit else "over"
        if product_state == "over":
            over_product.append(name)

        row = {
            "metric": name,
            "status": "measured",
            "median_ms": value,
            "p90_ms": p90,
            "product_budget_ms": product_limit,
            "product": product_state,
        }
        if profile == "reference":
            row["threshold_ms"] = product_limit
            row["verdict"] = product_state
            if product_state == "over":
                p1_metrics.append(name)
        else:
            limit_key = judge.CEILING_KEYS[profile][0]
            ceiling_limit = budget.get(limit_key, budget["hosted_limit_ms"])
            ceiling_state = "pass" if value <= ceiling_limit else "over"
            row["threshold_ms"] = ceiling_limit
            row["verdict"] = ceiling_state
            if ceiling_state == "over":
                over_ceiling.append(name)
        rows.append(row)

    base["rows"] = rows
    base["no_evidence"] = missing
    base["over_product"] = over_product
    base["p1_metrics"] = p1_metrics
    base["over_ceiling"] = over_ceiling
    base["host"] = payload.get("host")
    base["binary"] = payload.get("binary")

    if missing:
        base["status"] = "UNAVAILABLE"
        base["reason"] = f"missing evidence for: {', '.join(missing)}"
    elif p1_metrics:
        base["status"] = "P1_REGRESSION"
        base["reason"] = f"strict product budget exceeded: {', '.join(p1_metrics)}"
    elif over_ceiling:
        base["status"] = "CEILING_FAIL"
        base["reason"] = f"{PROFILE_LABELS[profile]} exceeded: {', '.join(over_ceiling)}"
    else:
        base["status"] = "PASS"
        base["reason"] = None
    return base


def missing_reference_entry(label, supplied_profile):
    """An explicit UNAVAILABLE row for a required reference machine."""
    if supplied_profile is None:
        reason = "required reference-machine report not supplied"
    else:
        reason = f"required reference-machine report supplied as {supplied_profile!r}, not 'reference'"
    return {
        "label": label,
        "profile": "reference",
        "threshold_label": PROFILE_LABELS["reference"],
        "path": None,
        "source_commit": None,
        "source_match": False,
        "status": "UNAVAILABLE",
        "reason": reason,
        "rows": [],
        "p1_metrics": [],
        "over_ceiling": [],
        "over_product": [],
        "no_evidence": [],
        "required_reference": True,
    }


def consume_reports(candidate_sha, report_specs, budgets, required_reference=()):
    """Consume all report specs for one Stable candidate SHA.

    ``required_reference`` names reference machines whose exact-source report
    must be among ``report_specs`` with the ``reference`` profile.
    """
    normalized_candidate = normalize_sha(candidate_sha)
    if normalized_candidate is None:
        raise ValueError(f"candidate_sha must be a 40-char hex SHA, got {candidate_sha!r}")
    labels = [label for label, _, _ in report_specs]
    duplicates = sorted({label for label in labels if labels.count(label) > 1})
    if duplicates:
        raise ValueError(f"duplicate report label(s): {', '.join(duplicates)}")

    entries = [
        evaluate_report(normalized_candidate, label, profile, path, budgets)
        for label, profile, path in report_specs
    ]
    supplied = {label: profile for label, profile, _ in report_specs}
    missing_required = []
    for label in dict.fromkeys(required_reference):
        if supplied.get(label) != "reference":
            missing_required.append(label)
            if label in supplied:
                # Keep the supplied entry under its own profile; add the gap separately.
                entries.append(missing_reference_entry(f"{label} (reference)", supplied[label]))
            else:
                entries.append(missing_reference_entry(label, None))
    p1_regressions = [e["label"] for e in entries if e["status"] == "P1_REGRESSION"]
    ceiling_failures = [e["label"] for e in entries if e["status"] == "CEILING_FAIL"]
    stale_reports = [e["label"] for e in entries if e["status"] == "STALE"]
    unavailable_reports = [e["label"] for e in entries if e["status"] == "UNAVAILABLE"]
    reference_reports = [
        e["label"] for e in entries if e["profile"] == "reference" and not e.get("required_reference")
    ]
    reference_passes = [
        e["label"] for e in entries if e["profile"] == "reference" and e["status"] == "PASS"
    ]

    if not entries:
        overall = "UNAVAILABLE"
        reason = "no speed-budget reports supplied for candidate"
    elif p1_regressions:
        overall = "P1_REGRESSION"
        reason = f"strict reference-machine P1 regression on: {', '.join(p1_regressions)}"
    elif ceiling_failures:
        overall = "CEILING_FAIL"
        reason = f"runner ceiling exceeded on: {', '.join(ceiling_failures)}"
    elif stale_reports:
        overall = "STALE"
        reason = f"exact-source SHA mismatch on: {', '.join(stale_reports)}"
    elif unavailable_reports:
        overall = "UNAVAILABLE"
        reason = f"evidence unavailable on: {', '.join(unavailable_reports)}"
    elif not reference_passes:
        overall = "UNAVAILABLE"
        reason = "no exact-source reference-machine report: strict product budgets were not judged"
    else:
        overall = "PASS"
        reason = None

    return {
        "schema": 1,
        "candidate_sha": normalized_candidate,
        "result": overall,
        "reason": reason,
        "has_reference": bool(reference_reports),
        "reference_reports": reference_reports,
        "required_reference": list(dict.fromkeys(required_reference)),
        "missing_reference": missing_required,
        "p1_regressions": p1_regressions,
        "ceiling_failures": ceiling_failures,
        "stale_reports": stale_reports,
        "unavailable_reports": unavailable_reports,
        "reports": entries,
    }


def markdown(summary, enforce):
    mode = "enforced" if enforce else "report-only"
    lines = [
        f"### Stable speed budget (#2094 / #3561): **{summary['result']}** ({mode})",
        "",
        f"Candidate SHA: `{summary['candidate_sha']}`",
    ]
    if summary.get("reason"):
        lines.append(f"Status detail: {summary['reason']}")
    if not summary["has_reference"]:
        lines.append(
            "Reference-machine evidence: absent (strict product budgets are only judged on reference machines)."
        )
    lines += [
        "",
        "| report | profile | exact source | verdict | detail |",
        "|---|---|---|---|---|",
    ]
    if not summary["reports"]:
        lines.append("| (none) | — | — | **UNAVAILABLE** | no speed-budget reports supplied |")
    for entry in summary["reports"]:
        if entry["source_match"]:
            src_col = "✓ match"
        elif entry.get("required_reference"):
            src_col = "✗ no report"
        else:
            src_col = f"✗ `{entry['source_commit'] or 'missing'}`"
        detail = entry.get("reason") or "all metrics within threshold"
        lines.append(
            f"| {entry['label']} | {entry['profile']} ({entry['threshold_label']}) | {src_col} | **{entry['status']}** | {detail} |"
        )

    for entry in summary["reports"]:
        if not entry["rows"]:
            continue
        lines += [
            "",
            f"#### {entry['label']} (`{entry['profile']}` — {entry['status']})",
            "",
            f"| metric | median | p90 | product budget | {entry['threshold_label']} |",
            "|---|---:|---:|---:|---:|",
        ]
        mark = {"pass": "✓", "over": "✗"}
        for row in entry["rows"]:
            if row["status"] != "measured":
                lines.append(f"| {judge.LABELS[row['metric']]} | NO EVIDENCE: {row['reason']} | | | |")
                continue
            p90_str = f"{row['p90_ms']:.1f} ms" if row.get("p90_ms") is not None else "—"
            lines.append(
                f"| {judge.LABELS[row['metric']]} | {row['median_ms']:.1f} ms | {p90_str}"
                f" | {row['product_budget_ms']} ms {mark[row['product']]}"
                f" | {row['threshold_ms']} ms {mark[row['verdict']]} |"
            )

    lines += [
        "",
        "Report-only until Oleg authorizes enforcement in `docs/releases.md`: strict product"
        " budgets apply on reference machines (flagging P1 regressions), while hosted and"
        " `xvfb-ct` ceilings remain runner-specific.",
    ]
    return "\n".join(lines) + "\n"


def exit_code_for(result, enforce):
    if not enforce:
        return 0
    if result == "PASS":
        return 0
    if result in ("P1_REGRESSION", "CEILING_FAIL"):
        return 1
    return 2


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument(
        "--candidate-sha",
        required=True,
        help="Full 40-char lowercase/uppercase git SHA of the Stable candidate",
    )
    parser.add_argument(
        "--report",
        action="append",
        default=[],
        metavar="[LABEL:]PROFILE=PATH",
        help="Speed report to consume (repeatable; profile is reference, hosted, or xvfb-ct)",
    )
    parser.add_argument(
        "--require-reference",
        action="append",
        metavar="LABEL",
        help=(
            "Reference machine whose exact-source report Stable needs (repeatable;"
            f" default: {', '.join(REFERENCE_MACHINES)})"
        ),
    )
    parser.add_argument("--budgets", type=Path, default=HERE / "budgets.json")
    parser.add_argument("--output-json", type=Path)
    parser.add_argument("--markdown", type=Path)
    parser.add_argument(
        "--enforce",
        action="store_true",
        help="Exit non-zero on regression/stale/unavailable (off by default: report-only)",
    )
    args = parser.parse_args(argv)
    try:
        budgets = judge.load_budgets(args.budgets)
        specs = [parse_report_spec(item) for item in args.report]
        required = REFERENCE_MACHINES if args.require_reference is None else args.require_reference
        summary = consume_reports(args.candidate_sha, specs, budgets, required)
    except (OSError, ValueError) as error:
        print(f"ERROR: {error}", file=sys.stderr)
        return 2

    summary["enforced"] = args.enforce
    text = markdown(summary, args.enforce)
    print(text, end="")
    if args.output_json:
        args.output_json.write_text(json.dumps(summary, indent=2) + "\n")
    if args.markdown:
        with args.markdown.open("a") as handle:
            handle.write(text)
    return exit_code_for(summary["result"], args.enforce)


if __name__ == "__main__":
    sys.exit(main())
