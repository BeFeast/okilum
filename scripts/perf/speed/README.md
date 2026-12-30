# Stable speed budget (#2094)

Oleg's budget of 31.10: **cold start < 300 ms, typing < 16 ms, open a 10 MB note
< 1 s, search 10,000 notes < 100 ms**. This directory measures all four on one
exact source and reports them. It is **report-only**: nothing here blocks
Stable promotion. The `enforce` switch exists, is off by default, and turning
it on for Stable is Oleg's decision.

## Run it on a Stable candidate

```sh
gh workflow run stable-speed.yml -R BeFeast/okilum --ref main -f source=<candidate sha>
```

`.github/workflows/stable-speed.yml` checks out the candidate, builds the shipped
release binary (`cargo build --release --locked -p okilum-shell --bin okilum`,
no measurement patch), runs the search probe, then the app probe under Xvfb,
and writes the verdict table to the job summary. Artifacts (summary, verdict,
per-launch samples, diagnostic logs) are kept 30 days. A source that predates
this harness fails at once with `predates the speed budget harness`.
Agents can measure a branch head by pushing it to `stable-speed/<name>` on the
GitHub mirror. `-f enforce=true` makes a hosted-ceiling FAIL exit 1.

## What each number is

All app metrics reuse the #1639/#1662 editor probe (`../editor/probe.py`,
`run_once`): an isolated home, state and vault per launch, the product's
post-frame diagnostic stamped with Linux `CLOCK_MONOTONIC`, which Python's
`monotonic_ns` shares. Six interleaved rounds; round 0 is a warmup; the median
of the other five is judged.

| metric | boundary | positive controls |
|---|---|---|
| `cold_start_ms` | process launch → first painted Source content frame of `tiny.md` (3 KiB), fresh profile, OS file cache warm | painted frame of the exact document; one visible window |
| `typing_ms` | one key (`x` at the start) → `presented_ns` of the matching document generation (foreground task right after that frame's draw/present returns, avoiding the nested `on_next_frame` 16 ms pacing floor; conservative fallback to `monotonic_ns` when `presented_ns == 0`); includes X11 injection and queue time | the copied buffer holds the edit; window pixels changed (checked outside the interval); ordered `CLOCK_MONOTONIC` phase stamps |
| `open_10mib_ms` | launch → first painted frame of `ten-mib.md` (10,485,760 bytes, 10,240 sections), **minus** the same round's tiny launch, so the shared startup cancels | painted frame of the exact document; one visible window |
| `search_10k_ms` | slowest of five queries' median over 30 timed calls: the palette's `search_in_paths` over all 10,000 owned notes, limit 100, rows with snippets | exact hit counts, every row has a snippet, `path:` rows in scope, unique term finds its note |

`search_10k_ms` comes from `synthetic_10k_query_latency` in
`crates/okilum-core/tests/search_bench.rs` (release profile): a 10,000-note,
~33 MB vault written to disk, scanned and indexed through the product path.
No UI paint is included. The absolute 10 MiB open (launch → frame) is kept in
the summary as `open_10mib_ms.absolute`.

`notes.py` reuses the editor generator; `manifest.json` pins both notes and the
collector refuses drift. The 10 MiB launch may take up to 120 s to its first
frame (the editor probe's default wait is 12 s), so a slow open is a measured
over-budget value, not missing evidence. A failed control makes that metric `NO_EVIDENCE`
(exit 2 in every mode, never a pass); the other metrics are still measured.

## Two verdicts per metric

- **product**: the strict 31.10 budget. It belongs to the reference machines
  (real-GPU Linux `#3562`, Mac M4, Windows VM 150). An Xvfb software rasteriser
  (hosted runner or Linux reference CT `lavapipe`) is not one, so here it is
  shown and never enforced.
- **hosted / xvfb-ct ceiling** (`budgets.json`): a regression ceiling for
  software-rendered runners (`--ceiling hosted` for GitHub `ubuntu-24.04`,
  `--ceiling xvfb-ct` for the Linux reference CT under Xvfb), calibrated from
  measured runs (numbers and margins in `budgets.json`). Only this can make the
  result `FAIL`.

For `typing_ms`, the endpoint is `presented_ns` (with the nested `on_next_frame`
`post_frame` span preserved in `summary.json` and `typing_phases.py` so `frame`
and `pacing` remain observable). This is still a software post-present boundary
under Xvfb: neither GPU completion nor scanout. Reference-machine series
(real-GPU Linux `#3562`, M4 night window, VM 150, and the Hedva slow-machine
series queued on #2094) are follow-up work on the same collector; the
Reader-mode 10 MiB open lands with #653's Reader probe.

## Hosted baseline (17.11, six runs, three CPU classes)

| metric | Xeon 6975P-C | EPYC 9V74 | EPYC 7763 | product | hosted ceiling |
|---|---:|---:|---:|---:|---:|
| cold start | 427–428 ms | 470–481 ms | 787 ms | 300 | 1100 |
| typing | 30–31 ms | 39–43 ms | 48 ms | 16 | 75 |
| open 10 MiB (over control) | 56.7–57.0 s | — | 34.5 s | 1000 | 1000 |
| search 10k | 11.4 ms | 12.4–12.5 ms | 16.0 ms | 100 | 100 |

The hosted CPU classes differ up to 1.8x on unchanged code, so a ceiling
judged on whichever runner GitHub assigns only catches gross regressions;
same-runner comparison is what #1662's A/B does for typing.

Ceilings follow the #1639 editor margin, `max(slowest median × 1.35, + 25 ms)`,
never below the product budget (`budgets.json` keeps the arithmetic and run ids).
The 10 MiB ceiling is deliberately not ratcheted to the measured 34.5–57 s: it stays
at the product budget, so that metric reports FAIL until the open is fixed.
In the diagnostic log the worker has the note's source after ~1 s; the UI
thread then spends ~55 s after `first_ui_stage` before `note_open_set_text`.

## Consuming exact-source reports for Stable (#3561)

Stable promotion consumes one or more exact-source reports (`summary.json` from
`collect.py` or `report.json` from `judge.py`) for a candidate SHA via
`consume.py`:

```sh
python3 scripts/perf/speed/consume.py \
  --candidate-sha <40-char candidate sha> \
  --report linux-gpu:reference=/path/to/linux-gpu-summary.json \
  --report m4:reference=/path/to/m4-summary.json \
  --report hosted=/path/to/hosted-summary.json \
  --report linux-ct:xvfb-ct=/path/to/ct-summary.json
```

Rules enforced by `consume.py`:

- **Exact-source SHA matching:** every report must carry a valid 40-char hex
  `source_commit` matching `--candidate-sha` (case-insensitive). A different
  commit is rejected as `STALE`; missing or invalid provenance is `UNAVAILABLE`.
- **Unavailable evidence:** zero reports, missing files, corrupt JSON, or any
  metric without finite `measured` samples produces `UNAVAILABLE` (never a
  silent pass).
- **Reference machines are required:** each label in `REFERENCE_MACHINES`
  (`linux-gpu`, `m4`; override with repeated `--require-reference LABEL`) must
  be supplied with the `reference` profile, otherwise it appears as its own
  `UNAVAILABLE` row ("required reference-machine report not supplied"). With
  no passing exact-source reference report the result is never `PASS`:
  hosted and `xvfb-ct` reports cannot stand in for a reference machine.
  Duplicate labels are an error.
- **Profiles:** `reference` judges against the strict `product_budget_ms`
  thresholds and flags breaches as `P1_REGRESSION`. `hosted` and `xvfb-ct`
  judge only against their runner-specific ceilings (`CEILING_FAIL`), keeping
  strict product budgets informational.
- **Report-only default:** without `--enforce`, `consume.py` exits `0` for every
  verdict so Stable promotion is never blocked until Oleg authorizes enforcement
  in `docs/releases.md`. With `--enforce`, exit codes are `0` (`PASS`), `1`
  (`P1_REGRESSION` / `CEILING_FAIL`), or `2` (`STALE` / `UNAVAILABLE`).
- **Hosted workflow:** `stable-speed.yml` runs `consume.py` on its own
  `summary.json` (`github-hosted:hosted`) after `judge.py`, appends the table to
  the job summary and uploads `stable-consume.json`. That step never passes
  `--enforce`; the workflow's `enforce` input still applies to the hosted
  ceilings in `judge.py` only. Its verdict reads `UNAVAILABLE` until the
  reference reports are added in the Stable report.

## Native Linux GNOME Wayland collector (#3562, #3564)

`collect_gnome_wayland.py` runs the same isolated-profile protocol and positive
controls on a real-GPU Linux GNOME Wayland session (no Xvfb, no X11):

- **Single-binary full run:**
  ```sh
  python3 scripts/perf/speed/collect_gnome_wayland.py /path/to/okilum OUTDIR \
    --source-commit <40-char sha> --measured-rounds 10
  ```
- **Single-session interleaved typing comparison:**
  ```sh
  python3 scripts/perf/speed/collect_gnome_wayland.py \
    --compare base=/path/to/base --compare fix=/path/to/fix \
    OUTDIR --measured-rounds 10
  ```

### Harness isolation against screenshot overlap (#3564)

Taking a full-screen GNOME Shell screenshot immediately (`0 ms`) before `sent_ns`
queues a compositor/GPU readback that overlaps a fast Vulkan `present` (~7–9 ms
stall on 60 Hz integrated GPUs), whereas inserting a long idle sleep lets
`powersave` CPU governors ramp down clocks. To measure realistic continuous
typing without harness-induced compositor contention:

1. The `before` screenshot is captured first, and `before_shot_done_ns` is
   recorded when it completes.
2. The harness waits for at least `--settle-frames` (default `2`) GNOME Shell
   compositor `after-update` cycles (each spaced by at least one display refresh
   period) so the screenshot readback finishes draining.
3. A short continuous-typing warmup burst (`--warmup-keys`, default `"abc"`,
   paced at `--burst-interval-ms`, default `50` ms, waiting for each key's
   painted `edit` frame) keeps the CPU and compositor in an active typing state
   before injecting the measured key (`x`).
4. Every measured round enforces `check_harness_isolation`: if
   `post_screenshot_gap_ms < --min-post-screenshot-gap-ms` (default `50.0` ms)
   or fewer than `--settle-frames` compositor updates completed, the round fails
   as `NoEvidence`.
5. Positive controls remain unchanged in strength: painted `open` and `edit`
   frames with matching document and strictly increasing generation, one visible
   GNOME window, visible screenshot pixel change (`after_png != before_hash`),
   and Wayland clipboard match (`wl-paste --no-newline == warmup_keys + "x" + source`).

Additive result fields (all existing `#2094` fields are preserved):

- Per-round `evidence[]`: `before_shot_done_ns`, `post_screenshot_gap_ms`,
  `compositor_settle` (`frames`, `elapsed_ms`, `refresh_hz`), `warmup_keys`,
  `burst_interval_ms`, `warmup_key_events`, `harness_isolation`, `in_app_ms`.
- `summary.json`: `telemetry_before`, `telemetry_after`, `harness_config`,
  `metrics.typing_ms.in_app` (`key_received_ns → presented_ns` stats), and
  `metrics.typing_ms.harness_isolation`.

## Files

| file | what |
|---|---|
| `collect.py` | runs the app rounds, reads the search JSON, writes `summary.json` |
| `collect_gnome_wayland.py` | #3562/#3564: native Linux GNOME Wayland collector and `--compare` typing harness with screenshot-overlap isolation |
| `judge.py` | verdict, Markdown table, exit code (`--enforce`) |
| `consume.py` | #3561: exact-source Stable report consumer (`reference`, `hosted`, `xvfb-ct`), report-only by default |
| `budgets.json` | product budgets and hosted ceilings |
| `notes.py`, `manifest.json` | the pinned notes |
| `test_speed.py` | verdict, pairing, controls and pin tests |
| `test_collect_gnome_wayland.py` | #3564: screenshot-overlap guard, warmup burst ordering, and GNOME Wayland flow tests |
| `test_consume.py` | #3561: exact-source SHA, unavailable evidence, P1 vs ceiling, and report-only CLI tests |
| `typing_phases.py` | #3564: splits each typing sample into inject / apply / tick wait / frame / pacing / `typing_ms` (`presented_ns`) / total (`monotonic_ns`) from the app's own stamps; with a `build-linux-trace.sh` binary and `--trace`, the frame into draw phases and present |
