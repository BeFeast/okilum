# M4 Sprint visual gate

Sprint runs this gate after code signing and before any replacement when
`OKILUM_SPRINT_VISUAL_GATE_DIR` names the shared report directory. With the gate
enabled, Sprint defers if the installed Okilum is running and installs without
launching the replacement. Set `OKILUM_SPRINT_VISUAL_PYTHON` to the absolute
path to a Python 3.9+ interpreter with Pillow. The Mac also needs Xcode's Swift
compiler and the runner's existing Screen Recording permission.

The staged executable opens the Reader on a temporary copy of the lifecycle
fixture with its own `OKILUM_STATE_DIR`. The debug-only mode exposes one
test window at desktop level with no key status or physical mouse input.
LaunchServices requests a fresh background instance of that exact bundle.
GPUI receives test input in that Reader alone. The driver verifies its
background status and captures the window ID belonging to its PID. The fixture includes enough
vaults to exercise the overflow switcher and is writable for the editor
scenario. Production files are never opened as fixtures.

The capture set encodes toolbar B (both themes), vault menu A (compact and
overflow) and language tooltip C. Vision asserts labels, order and position;
the comparison uses images from the accepted app. Stable crops use a per-channel
tolerance of 8, a changed-pixel budget of 0.1% per region and at most 40 changed
pixels in a 64-pixel tile. The editor samples the area above the C++ block after
each of 30 keystrokes with a zero-pixel budget. Fence captures accompany the
cursor-line assertions. What's new compares its frame and checks the real body
for published notes for the exact build or the app's local commit-history
fallback. Without that fallback, publish notes for the staged build number
and source before the test.

Each attempt lives under `<gate-dir>/<build>/run-*/` and contains a
`result.json`, `before/`, `after/`, and `diff/` where the inputs exist.
The one-line `M4 visual gate: {...}` receipt goes through the normal Sprint log.
A capture or probe error exits nonzero. Sprint writes `accepted.json` atomically
after it verifies the installed copy; a refused installation or dry run cannot
advance it. The published pointer also verifies hashes of the captured regions
and the installed app identity before the next comparison.

For intentional pixel changes or the first accepted baseline, the manager writes
the candidate's full source SHA as the only line of `<gate-dir>/override/<build>`.
This approves that build and source only, even when a Sprint build number is
reused. It still requires complete captures and all mockup assertions. A
crashed gate, mismatched installed identity or failed mockup assertion blocks.

## Dry run

Use the build and full source written in the bundle's `Contents/Info.plist`.
An older installed app without the focus-safe fixture mode reports an error
before opening a window. Use the same flags with a compatible staged app and
the installed app's path supplied separately when checking a first candidate.
For a native build and rehearsal in one command, set
`OKILUM_SPRINT_VISUAL_DRY_RUN=1` alongside the report directory before invoking
Sprint. It exits with the gate result, before replacement, and removes the
staged rehearsal bundle.

```sh
python3 scripts/m4-visual-gate/gate.py check --dry-run \
  --app "$app" --installed "$app" --build "$build" --source "$source" \
  --report-root "$gate_dir"
```

```sh
python3 -m unittest discover -s scripts/m4-visual-gate
```
