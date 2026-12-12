# Layout-vault cold start (#3667)

Second brain stage 1, slice 6: does a layout vault still start fast? Two
release binaries, parent and head, launch the same generated vault on one
runner, and the probe compares their medians. Report-only.

## Run it

```sh
git push github HEAD:refs/heads/layout-cold-start/<name>      # head vs head^
gh workflow run layout-cold-start.yml -R BeFeast/okilum --ref main \
  -f head=<sha> -f parent=<sha>
```

`.github/workflows/layout-cold-start.yml` builds both shipped release binaries
(`cargo build --release --locked -p okilum-shell --bin okilum`) in one job,
starts Xvfb and runs `probe.py parent head out`. The verdict table goes to the
job summary; `summary.json`, per-launch samples and diagnostic logs are kept
as artifacts for 30 days.

## What is measured

- **Vault** (`vault.py`, pinned by `manifest.json`): 5,000 Markdown notes,
  9 domains with area home notes, 200 contexts with context home notes
  (`kind: context`, active/parked/done), 8 state and 10 log notes per context,
  700 knowledge, 400 sources and 91 inbox notes, `.okilum/vault.json` with the
  `layout` block and `@views/out/now.json` with 48 items pointing at real notes.
- **Launch**: fresh home, state and index per launch, a fresh copy of the
  vault (OS file cache warm), no `--note`, so the vault opens on its start
  page: the Now feed in the pane.
- **Endpoint**: `now_feed_frame`, a post-frame diagnostic the app writes only
  with `OKILUM_NOW_FEED_DIAGNOSTICS=1` on Linux
  (`crates/okilum-shell/src/reader_now_feed/frame_probe.rs`). Like the #1639
  editor stamps it runs after the frame that drew the feed returned from
  draw/present (Xvfb software post-frame, not scanout), on `CLOCK_MONOTONIC`.
- **Rounds**: six, each launching both binaries; the first binary alternates
  per round. Round 0 is a warmup; the medians of rounds 1–5 are judged.
- **Verdict**: PASS when `head − parent ≤ max(10 ms, 3% of parent)` and the
  head median is under the 1100 ms hosted ceiling (the stable-speed cold-start
  ceiling). A faster head passes. A failed control (no painted feed frame, no
  rows, not exactly one visible window, app exit) is NO_EVIDENCE, exit 2.

The plan (`docs/second-brain-stage1.md`) asks for the feed "with Areas
selected". #3723 removed the Areas sidebar; a layout vault now starts on the
feed beside the file tree, and `summary.json` records the sidebar mode seen.

## Parent without the diagnostic

A parent older than the diagnostic cannot be measured. The one exception is
the commit that introduced it: when `parent == head^` and the parent lacks
`frame_probe.rs`, the workflow builds the parent with head's two diagnostic
files and records that in the summary note. For that first run the two
binaries share their product source, so the result shows the runner's noise
floor, not a product change.
