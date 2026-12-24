---
name: okilum
description: Work with an Okilum Markdown vault from the shell (search, lossless read, proposals, and allowed-folder writes). Use when the user works with Okilum notes without MCP.
---

# Okilum vault CLI

Thin agent access through `okilum-cored` (no GUI). Full reference: `docs/agents.md` in the Okilum repository.

## Vault

- Pass `--vault <path>` or set `OKILUM_VAULT`.
- When omitted, the CLI uses the **default/active vault** from Okilum Reader state (`update-session.json`).

## Revision-checked reads

1. `okilum-cored read <path>` — lossless bytes, `revision` (`sha256:…`), optional `text`.
2. Keep `revision` for any edit.

## Addressing fragments

- Outline: `okilum-cored outline <path>` → headings and `^id` blocks with stable `address` values (`Note#Heading`, `Note#^id`).
- Read: `okilum-cored fragment '<address>'` optionally `--from <linking-note>` for relative targets.

## Writes

| Intent | Command | Notes |
|--------|---------|--------|
| Reviewable change anywhere | `propose` | Does not modify the note; user accepts in Okilum. |
| Direct write | `write` | Only under folders the user added in **Settings → Agents and T3**. Otherwise exit **11** `forbidden` — use `propose`. |

Always pass `--expected-revision` from `read`. Stale revision → exit **12** `conflict` (never overwrites).

List pending proposals: `okilum-cored proposals [--path …]`.

## Exit codes

| Code | Meaning |
|------|---------|
| 0 | Success (JSON on stdout) |
| 2 | Usage |
| 10 | `not_found` |
| 11 | `forbidden` (folder not allowed for direct write) |
| 12 | `conflict` (stale revision) |
| 1 | Other errors |

## Install this skill

```bash
okilum-cored skill install
# or: okilum-cored skill install --dest ~/.cursor/skills
```