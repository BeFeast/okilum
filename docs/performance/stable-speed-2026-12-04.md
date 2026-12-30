# Linux Stable speed-budget baseline

Measured 2026-12-04 for #2094 / #3557. Source
`2396a273330deff4dd7681fce60be2fab2f58219` was the pinned main snapshot and the
published source of Linux Beta 8258 at dispatch. The run used the main fallback
in #3557 because no Linux Stable candidate had been designated.

## Linux reference CT (report-only)

Debian 13, Linux 7.0.14-15-pve, 11th Gen Intel(R) Core(TM) i7-1185G7 @ 3.00GHz,
6 available logical CPUs. Xvfb at 1366 × 768 × 24,
software rendering. The release-profile shell was built from the exact source
with Rust 1.100.0 and the pinned vendor patches in the build-slot pool.
Shell SHA-256 `bc9b638cebcaf9ee8d5b28e61c08a02a2d2b13116a1ea782ea9ca8aee6b3af89`.

| Metric | Median | p90 | Strict budget | Verdict | Follow-up |
|---|---:|---:|---:|---|---|
| Cold start (launch → first note frame) | 981.2 ms | 1000.6 ms | < 300 ms | Over budget | [#3563](https://git.oklabs.uk/BeFeast/okilum/issues/3563) |
| Typing (key → post-frame) | 43.7 ms | 48.2 ms | < 16 ms | Over budget | [#3564](https://git.oklabs.uk/BeFeast/okilum/issues/3564) |
| Open 10 MiB in Source (over tiny control) | 190.3 ms | 202.6 ms | < 1000 ms | Pass | — |
| Search 10k notes (slowest query median) | 34.4 ms | 35.5 ms | < 100 ms | Pass | — |

Fresh isolated profile and vault per launch, with the OS file cache warm.
The first of six interleaved tiny/10 MiB rounds was the warmup.
Absolute 10 MiB launch to frame had a median of 1167.7 ms
and p90 of 1193.7 ms. The budget uses the paired
10 MiB launch minus the tiny launch from the same round.

The harness observed painted Source content with one visible window on each
launch. For each typing sample, it verified a newer frame generation for the
same document, a pixel change and the expected copied text. The search probe
asserted 10,000 indexed notes, the expected hit count, materialized snippets,
the path filter and the unique-term result. Search times end at materialized
rows. App times end at the software post-frame event. The CT series measures
that boundary under Xvfb. Native Linux GNOME/Wayland timing is tracked in #3562.

### Measured samples in milliseconds

| App measure | Rounds 1–5 in order |
|---|---|
| Cold start (launch → first note frame) | 981.239, 977.401, 996.557, 981.214, 1000.633 |
| Typing (key → post-frame) | 48.193, 43.686, 34.704, 47.179, 40.739 |
| Open 10 MiB in Source (over tiny control) | 178.015, 190.311, 121.479, 202.647, 193.048 |
| Absolute 10 MiB launch to frame | 1159.255, 1167.712, 1118.036, 1183.861, 1193.681 |

| Search query | Hits | Median (ms) | Samples (ms, excludes first call) |
|---|---:|---:|---|
| `commonmarker` | 100 | 34.409 | 35.155, 35.163, 34.864, 34.027, 34.145, 33.941, 33.752, 33.286, 33.487, 33.948, 34.378, 35.008, 34.064, 33.955, 33.870, 34.638, 35.956, 35.478, 35.544, 36.084, 35.254, 35.041, 36.668, 34.456, 34.439, 34.528, 34.286, 34.243, 34.296, 34.051 |
| `adjacent phrase` | 100 | 28.588 | 29.434, 29.359, 29.488, 29.451, 31.093, 29.605, 29.522, 29.004, 28.514, 28.613, 28.551, 28.602, 28.574, 28.520, 28.618, 28.675, 28.654, 28.921, 28.671, 28.010, 28.018, 27.899, 27.887, 27.863, 27.711, 27.902, 28.092, 27.854, 27.877, 27.904 |
| `שלום` | 100 | 31.624 | 31.651, 31.496, 31.633, 31.412, 31.592, 31.561, 31.626, 31.729, 32.011, 32.466, 32.235, 31.557, 31.631, 31.653, 31.556, 31.650, 31.333, 31.378, 31.636, 31.617, 31.624, 31.565, 31.494, 31.672, 31.530, 31.502, 31.625, 31.613, 32.555, 32.464 |
| `path:archive commonmarker` | 100 | 25.697 | 25.494, 25.622, 25.661, 25.443, 25.494, 25.530, 25.453, 25.718, 25.727, 26.212, 26.235, 27.654, 26.379, 26.441, 26.078, 26.134, 26.235, 26.179, 26.161, 26.412, 26.125, 26.183, 25.657, 25.667, 25.529, 25.584, 25.497, 25.676, 25.613, 25.581 |
| `unique09999` | 1 | 5.684 | 5.696, 5.657, 5.660, 5.637, 5.663, 5.684, 5.660, 5.668, 5.717, 5.696, 5.656, 5.720, 5.686, 5.657, 5.695, 5.676, 5.676, 5.684, 5.732, 5.760, 5.670, 5.718, 5.686, 5.673, 5.756, 5.702, 5.654, 5.723, 5.665, 5.765 |

## GitHub Stable job summary

The [exact-source stable-speed run](https://github.com/BeFeast/okilum/actions/runs/47284662104)
provides the job-summary table required by [the release procedure](../releases.md).
Hosted release binary SHA-256 `c7f93bc42342f4dfc101139fcd39781feaed942b7f350649f4a19ded4750935d`.
The hosted ceiling is calibrated for GitHub. The Linux CT table uses the strict
product budgets. Both runs were report-only.

### Speed budget (#2094): **PASS** (report-only)

Source `2396a273330deff4dd7681fce60be2fab2f58219`, CPU Intel(R) Xeon(R) 6975P-C / 4 vCPU, Xvfb software rendering.

| metric | median | p90 | product budget | hosted ceiling |
|---|---:|---:|---:|---:|
| Cold start (launch → first note frame) | 452.5 ms | 455.6 ms | 300 ms ✗ | 1100 ms ✓ |
| Typing (key → post-frame) | 33.5 ms | 39.6 ms | 16 ms ✗ | 75 ms ✓ |
| Open 10 MiB note (over tiny control) | 422.7 ms | 532.5 ms | 1000 ms ✓ | 1000 ms ✓ |
| Search 10k notes (slowest query median) | 27.5 ms | 27.6 ms | 100 ms ✓ | 100 ms ✓ |

The product budget is judged on reference machines; on this hosted runner it is informational. Only the hosted ceiling decides FAIL, and FAIL blocks nothing unless the workflow runs with `enforce`.

## Reproduce the Linux reference series

Stream the measured SHA with `okilum-slot run --source-git "$PWD" --source-rev "$source"`
to the Linux reference CT. Run these commands within the slot with that SHA in
`source` and Xvfb, xdotool, xwd (or ImageMagick `import`), xclip, xauth and
dbus-run-session available. Copy the JSON evidence out before cleaning the
scratch directory.

```bash
set -euo pipefail
evidence=$(mktemp -d)
scripts/vendor-setup.sh
scripts/vendor-setup.sh --verify
python3 -m unittest discover -s scripts/perf/speed -p 'test_*.py'
cargo build --release --locked -p okilum-shell --bin okilum
OKILUM_SPEED_SEARCH_REPORT="$evidence/search.json" \
  cargo test --release --locked -p okilum-core --test search_bench \
  synthetic_10k_query_latency -- --ignored --exact --nocapture --test-threads=1
xvfb-run -a -s '-screen 0 1366x768x24' dbus-run-session -- \
  python3 scripts/perf/speed/collect.py "$CARGO_TARGET_DIR/release/okilum" \
  "$evidence/speed" --search-report "$evidence/search.json" --source-commit "$source"
python3 scripts/perf/speed/judge.py "$evidence/speed/summary.json" --ceiling xvfb-ct
```

## Typing endpoint update (2026-12-13, #3564 / #2094)

On 2026-12-13, `a3c76e951` (with `0003-x11-frame-after-input.diff` and PR #3851)
measured on the idle Linux reference CT (Xvfb 1366×768×24, Mesa `lavapipe`, 5
measured rounds + 1 warmup) gave:

- `inject` 1.242 ms, `apply` 1.336 ms, `tick` 0.033 ms, `frame` 28.464 ms
  (software `lavapipe` rasterization + X11 WSI copy; `LP_NUM_THREADS=1` control
  jumped `frame` to 81.13 ms), `pacing` 3.583 ms, `total` 34.682 ms.

Because the nested `on_next_frame` endpoint imposes a 16 ms Xvfb pacing floor
even for a 0 ms frame, `typing_ms` now ends at `presented_ns` (with conservative
fallback to `monotonic_ns` when `presented_ns == 0`), keeping `frame`, `pacing`,
and all positive controls observable. Strict `< 16 ms` is gated on real-GPU
Linux (#3562); the Linux reference CT under Xvfb serves as a software-renderer
regression ceiling (`xvfb_ct_limit_ms` in `scripts/perf/speed/budgets.json`,
checked with `judge.py --ceiling xvfb-ct`). The
[speed-budget harness README](../../scripts/perf/speed/README.md) gives each
metric's timing boundary and positive controls.
