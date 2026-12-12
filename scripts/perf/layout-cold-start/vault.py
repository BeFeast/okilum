#!/usr/bin/env python3
"""#3667 layout vault: 5,000 Markdown notes in the second-brain layout.

Deterministic (no clock, no randomness): 9 domains with area home notes, 200
contexts with context home notes (``state/<domain>/<context>/@index.md``,
``kind: context``, a status), state and log notes per context, knowledge,
sources and inbox notes, ``.okilum/vault.json`` with the ``layout`` block, and a
``@views/out/now.json`` feed whose items point at real state notes.
``manifest.json`` next to this file pins the counts and one digest of every
generated path and byte; the probe refuses drift.
"""

import hashlib
import json
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent

DOMAINS = ("health", "dev", "home", "money", "family", "learning", "travel", "work", "garden")
CONTEXTS = 200
STATE_PER_CONTEXT = 8
LOG_PER_CONTEXT = 10
KNOWLEDGE = 700
SOURCES = 400
NOTES = 5_000
# Area homes + context homes + state + log + knowledge + sources; inbox fills the rest.
INBOX = NOTES - (len(DOMAINS) + CONTEXTS * (1 + STATE_PER_CONTEXT + LOG_PER_CONTEXT)
                 + KNOWLEDGE + SOURCES)
FEED_ITEMS = 48
STATUSES = ("active", "active", "active", "parked", "done")
LOG_KINDS = ("decisions", "reports", "handovers")
WORDS = ("orchard", "lantern", "harbour", "meadow", "copper", "willow", "granite", "ember",
         "tidal", "quarry", "saffron", "beacon", "thistle", "cobalt", "juniper", "ferrous")


def _words(seed: int, count: int) -> str:
    return " ".join(WORDS[(seed * 7 + i * 3) % len(WORDS)] for i in range(count))


def _body(title: str, seed: int, paragraphs: int = 3) -> str:
    text = [f"# {title}", ""]
    for p in range(paragraphs):
        text += [f"{_words(seed + p, 18).capitalize()}.", ""]
    return "\n".join(text)


def contexts() -> list[tuple[str, str]]:
    """(domain, context) pairs, spread round-robin over the nine domains."""
    return [(DOMAINS[i % len(DOMAINS)], f"ctx-{i:03d}-{WORDS[i % len(WORDS)]}")
            for i in range(CONTEXTS)]


def files() -> dict[str, bytes]:
    out: dict[str, str] = {}
    layout = {
        "schema_version": 1, "managed_by": "gardener", "contract": "@Schema/layout.yaml",
        "generated_at": "2026-12-06T00:00:00Z",
        "roots": {"inbox": "inbox", "sources": "sources", "knowledge": "knowledge",
                  "state": "state", "log": "log", "views": "@views"},
        "domains": [{"id": d, "name": d.capitalize(), "path": f"state/{d}"} for d in DOMAINS],
    }
    out[".okilum/vault.json"] = json.dumps(
        {"version": 1, "name": "Layout cold start", "layout": layout}, indent=2) + "\n"
    for i, domain in enumerate(DOMAINS):
        out[f"state/{domain}/@index.md"] = (
            f"---\nkind: area\nstatus: active\n---\n" + _body(f"{domain.capitalize()} overview", i))
    feed_targets = []
    for i, (domain, ctx) in enumerate(contexts()):
        base = f"state/{domain}/{ctx}"
        out[f"{base}/@index.md"] = (
            f"---\nkind: context\nstatus: {STATUSES[i % len(STATUSES)]}\narea: {domain}\n---\n"
            + _body(f"{ctx} home", i) + "\n## Ключевые знания\n\n"
            + f"- [[knowledge/k-{i % KNOWLEDGE:04d}]]\n")
        for n in range(STATE_PER_CONTEXT):
            path = f"{base}/state-{n:02d}.md"
            out[path] = f"---\nkind: state\narea: {domain}\n---\n" + _body(f"{ctx} state {n}", i + n)
            if n == 0:
                feed_targets.append((domain, ctx, path))
        for n in range(LOG_PER_CONTEXT):
            day = 1 + (i + n) % 28
            path = f"log/{domain}/{ctx}/{LOG_KINDS[n % 3]}/2026-11-{day:02d}-entry-{n:02d}.md"
            out[path] = (f"---\nkind: {LOG_KINDS[n % 3][:-1]}\narea: {domain}\ndate: 2026-11-{day:02d}\n---\n"
                         + _body(f"{ctx} log {n}", i * 3 + n, 2))
    for k in range(KNOWLEDGE):
        domain = DOMAINS[k % len(DOMAINS)]
        out[f"knowledge/k-{k:04d}.md"] = (f"---\nkind: knowledge\narea: {domain}\n---\n"
                                          + _body(f"Knowledge {k}", k, 4))
    for s in range(SOURCES):
        domain = DOMAINS[s % len(DOMAINS)]
        out[f"sources/web/2026/11/{1 + s % 28:02d}/source-{s:04d}.md"] = (
            f"---\nkind: source\narea: {domain}\n---\n" + _body(f"Source {s}", s, 2))
    for n in range(INBOX):
        out[f"inbox/capture-{n:03d}.md"] = _body(f"Capture {n}", n, 1)
    groups = {"urgent": [], "answer": [], "hands": [], "available": [], "waiting": []}
    order = list(groups)
    for n in range(FEED_ITEMS):
        domain, ctx, path = feed_targets[n * (len(feed_targets) // FEED_ITEMS)]
        group = order[n % len(order)]
        groups[group].append({
            "id": f"item-{n:02d}", "group": group,
            "kind": "question" if group == "answer" else "task",
            "title": f"{ctx} item {n}", "area": domain, "project": ctx, "source_path": path,
            "due": None, "next_check": None, "overdue": group == "urgent",
            "waiting_on": {"who": "external", "what": "reply"} if group == "waiting" else None,
            "decider": "owner", "response": "answer" if group == "answer" else "act",
        })
    feed = {"version": 2, "generated_at": "2026-12-06T00:00:00Z", "warnings": [],
            "groups": [dict({"id": g, "items": items},
                            **({"hidden_count": 0, "hidden_items": []} if g == "waiting" else {}))
                       for g, items in groups.items()]}
    out["@views/out/now.json"] = json.dumps(feed, indent=2) + "\n"
    out["@Schema/people.yaml"] = "roles:\n  external: {}\n"
    return {path: text.encode() for path, text in sorted(out.items())}


def manifest(generated: dict[str, bytes]) -> dict:
    digest = hashlib.sha256()
    for path, data in generated.items():
        digest.update(path.encode() + b"\0" + hashlib.sha256(data).digest())
    notes = [p for p in generated if p.endswith(".md")]
    feed = json.loads(generated["@views/out/now.json"])
    return {
        "notes": len(notes),
        "domains": len(json.loads(generated[".okilum/vault.json"])["layout"]["domains"]),
        "contexts": len({p.rsplit("/", 1)[0] for p in notes
                         if p.startswith("state/") and p.count("/") == 3}),
        "home_notes": sum(p.endswith("/@index.md") for p in notes),
        "feed_items": sum(len(g["items"]) for g in feed["groups"]),
        "files": len(generated),
        "bytes": sum(map(len, generated.values())),
        "sha256": digest.hexdigest(),
    }


def checked() -> dict[str, bytes]:
    """The vault files, or ValueError when they differ from the pinned manifest."""
    generated = files()
    pinned = json.loads((HERE / "manifest.json").read_text(encoding="utf-8"))
    if manifest(generated) != pinned:
        raise ValueError("layout vault differs from scripts/perf/layout-cold-start/manifest.json")
    return generated


def write(root: Path, generated: dict[str, bytes]) -> None:
    for path, data in generated.items():
        target = root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)


if __name__ == "__main__":
    print(json.dumps(manifest(files()), indent=2, sort_keys=True))
