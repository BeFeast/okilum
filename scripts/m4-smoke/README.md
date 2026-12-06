# Daily macOS Smoke Test (`scripts/m4-smoke/`)

End-to-end daily smoke of the installed macOS `Okilum.app` bundle along the
real user workflow, designed to run locally on macOS or remotely via a T3 Code
agent thread (never SSH, never `sudo`).

## What it checks

1. **`01-cold-start`**: Quit Okilum, wait, launch the installed `.app` bundle,
   and measure time to first frame (`ui_scale` `first_frame` / `reader_first_paint`)
   and time to note visible (`document_first_paint` / `inventory_first_paint`)
   from Okilum's native `reader-diagnostic.log`.
2. **`02-open-grove-files`**: Open the target vault in Files mode with the Tree
   sidebar visible.
3. **`03-open-note`**: Open a known note in the vault via `okilum://v/...`.
4. **`04-drafts-titles`**: Capture and OCR the `Open / Drafts` sidebar section
   using macOS Vision (`usesLanguageCorrection = false`). Fails if drafts on
   disk are missing from the list or if any listed draft title is empty or raw
   Markdown punctuation/backticks (such as `` `` ``).
5. **`05-find-note-search-and-tree`**: Find a note via Quick Switcher (`Cmd+K`)
   and verify Tree navigation (`Cmd+Shift+L` Reveal in Tree).
6. **`06-switch-project-files`**: Switch Project ↔ Files (`Cmd+Option+P`),
   record any `Manager unavailable` state, and return to Files + target note.
7. **`07-restart`**: Cleanly quit and relaunch `Okilum.app` with no arguments.
8. **`08-check-view-restored`**: Verify that mode (Files, not Project/Dashboard),
   vault, and note were restored after restart.

Every step saves a window-only PNG (`screencapture -x -l <window_id>`) plus
`result.json` (build info from `--build-info`, permissions, per-step PASS/FAIL,
timings, OCR findings). Before exit, the script restores the user's backed-up
`reader-ui.json`, `open-windows.json`, and `update-session.json` and hides the
app so no windows are left in front.

## Permissions

The script explicitly checks macOS **Accessibility** and **Screen Recording**
permissions before driving the UI and reports missing permissions with
remediation steps in `result.json` rather than failing silently.

## Usage

### Locally on macOS

```bash
python3 scripts/m4-smoke/macos_smoke.py \
  --vault ~/vaults/notes \
  --note path/to/note.md \
  --output-dir ./smoke-out
```

Use `--dry-run` to inspect `--build-info`, TCC permissions, and idle state
without touching the GUI.

### From an orchestration host via T3

Print a self-contained T3 prompt (wrapping the run in `machine-lease` and
extracting the scripts via `git archive` so the Mac checkout stays untouched):

```bash
python3 scripts/m4-smoke/run_via_t3.py \
  --print-prompt \
  --mac-repo ~/Developer/okilum \
  --ref main \
  --vault ~/vaults/notes \
  --note path/to/note.md \
  --mac-output-dir /path/to/shared/screenshots/2026-12-06
```

Read the resulting `result.json` and update the daily log note (exit `0` GREEN,
`1` RED, `2` BLOCKED):

```bash
python3 scripts/m4-smoke/run_via_t3.py \
  --read-result /path/to/shared/screenshots/2026-12-06/result.json \
  --daily-log /path/to/daily/2026-12-06.md
```

### Unit tests

```bash
python3 -m unittest scripts/m4-smoke/test_smoke.py
```
