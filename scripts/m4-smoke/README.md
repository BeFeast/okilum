# Daily macOS Smoke Test (`scripts/m4-smoke/`)

End-to-end daily smoke of the installed macOS `Okilum.app` bundle along the
real user workflow, designed to run locally on macOS or remotely via a T3 Code
agent thread (never SSH, never `sudo`).

## Isolated profile guarantee

The driver always runs inside a **separate isolated Okilum profile**
(`OKILUM_STATE_DIR` in a temporary directory, refusing the live Application
Support state directory), pointed read-only at the real target vault:

- Never touches, backs up, or modifies the user's live `reader-ui.json`,
  `open-windows.json`, `update-session.json`, or live `editor-drafts/`.
- Never quits or sends input to a running live Okilum process: all window
  discovery (`--find-window-pid`), keystrokes, and teardown target strictly
  the isolated process PID.
- Opens and searches the real vault without writing or modifying any notes.

## What it checks

1. **`01-cold-start`**: Launch the isolated profile on the real target vault
   (`--vault`) and measure time to first frame (`ui_scale` `first_frame` /
   `reader_first_paint`) and time to note visible (`document_first_paint` /
   `inventory_first_paint`) from the isolated profile's `reader-diagnostic.log`.
2. **`02-open-grove-files`**: Leave Project/Dashboard mode into Files mode with
   the Tree sidebar visible. In a vault with a lifecycle layout the step returns
   to the areas and chooses **All files** there: Files and `Cmd+Shift+\` only
   reveal the tree until the window closes, and step 08c expects the choice
   after the restart. The step fails if All files could not be chosen, and its
   summary names the wait that ran out and the click before it. `details.events`
   lists every wait (limit, time taken, polls) and click (time, position) with
   the sidebar's OCR lines; the frame before each click and at each timeout is
   kept as `02-<n>-before-<click>.png` / `02-<n>-timeout-<wait>.png`. A timeout
   also records whether the app was frontmost and the choice it had saved:
   `all_files_at: 0` after a click means the click never reached the row.
3. **`03-open-note`**: Open a known note in the vault via `okilum://v/...`
   (forwarded to the isolated instance via `OKILUM_STATE_DIR`).
4. **`04-drafts-titles`**: Capture and OCR the `Open / Drafts` sidebar section
   using Apple Vision (`usesLanguageCorrection = false`) against seeded drafts
   in the isolated profile. Fails if drafts are omitted or if any listed draft
   title is empty or raw Markdown punctuation/backticks (such as `` `` ``).
5. **`05-find-note-search-and-tree`**: Find a note via Quick Switcher (`Cmd+K`)
   and verify Tree reveal/navigation (`Cmd+Shift+L`).
6. **`06-switch-project-files`**: Switch Project ↔ Files (`Cmd+Option+P`),
   record any `Manager unavailable` state, return to Files + target note, and
   reveal the note in the Tree before quit.
7. **`07-restart`**: Cleanly quit the isolated instance (`Cmd+Q`) and relaunch
   with no arguments under the same `OKILUM_STATE_DIR`.
8. **`08-check-view-restored`**: Verify that mode (Files, not Project/Dashboard),
   vault, and note were restored after restart.
9. **`08b-restored-note-header`** (`#3655`): Verify the note header/breadcrumb
   after restart equals the pre-quit header (e.g. H1 title, not reverted to
   filename).
10. **`08c-restored-tree-selection`** (`#3656`): Verify the restored note is
    revealed and remains selected in the file tree (focus/selection highlight).
11. **`08d-no-scratch-vault`** (`#3658`): Seeds a UUID scratch draft whose file
    is deleted before restart and verifies after restart that no UUID vault
    title appears, internal `draft.json` is not shown in the tree, and clicking
    `Open / Drafts` entries never triggers a `"couldn't be opened"` toast.

Every step saves a window-only PNG (`screencapture -x -l <window_id>` via local
temp file before copying to `--output-dir`) plus `result.json` (build info from
`--build-info`, permissions, per-step PASS/FAIL, timings, OCR findings).

## Waiting for the UI

No check that waits for a UI change reads the screen or a state file once after
a fixed sleep. After each action the driver re-captures until the step's
condition holds or a bounded timeout (3–10 s) passes, and judges the last frame,
so a slow repaint costs time instead of a false RED:

- The current note comes from the isolated `reader-ui.json` (`vaults.<root>.note`,
  rewritten ~250 ms after every note change). `open-windows.json` changes only
  when a window opens, closes, switches vault, gains focus or the app quits, so
  it is not a signal for a note switch inside a running window.
- Step 05 first returns to the startup note when the search target is already
  open (it is, after step 03), so opening the result has to change the note.
  `details.search_proof` records what proved it (`state`, `header`, or the old
  `breadcrumb-unchanged-note` fallback when switching away failed).
- Steps 08, 08b and 08c judge one capture together, re-taken for up to 10 s
  until all three hold (tree reveal and header can land after the first frame).

## Usage

### Locally on macOS

```bash
python3 scripts/m4-smoke/macos_smoke.py \
  --vault ~/vaults/notes \
  --note path/to/note.md \
  --output-dir ./smoke-out
```

### From an orchestration host via T3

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
