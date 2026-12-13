# Linux real-GPU Stable speed-budget baseline

Measured 2026-12-13 for #2094 / #3562 / #3564. Source
`419ddca614792c828e280b15ff73d98449f1e149` (main after PR #3856 switched
`typing_ms` to the `presented_ns` endpoint). This series is separate from the
software-rendered Xvfb CT report in
[stable-speed-2026-12-04.md](stable-speed-2026-12-04.md).

## Native Linux real-GPU hardware (strict product budgets)

Omarchy 4.6.1, Linux 7.3.6-17-omarchy, 11th Gen Intel(R) Core(TM) i7-1185G7 @
3.00GHz, 8 logical CPUs. GPU: `Intel(R) Iris(R) Xe Graphics (TGL GT2)`
(`Intel open-source Mesa driver`, `Mesa 26.3.1-arch1.3`, Vulkan 1.4.363).
Isolated headless Sway 1.12 (`1366 × 768 @ 60 Hz`) with XWayland hardware
rendering (`VK_LOADER_DEBUG=info` confirmed physical device `[0] Intel(R)
Iris(R) Xe Graphics (TGL GT2)` with no software Vulkan fallback).

The shipped, unpatched release-profile shell and `search_bench` test binary
were built from the exact source with `rustc 1.100.0 (0ef1bc386 2026-11-09)`
and the pinned vendor patches (`scripts/vendor-setup.sh --verify` passed,
`scripts/perf/speed/test_*.py` 16/16 passed):

- Shell binary (`okilum`) SHA-256:
  `c9c3fedb47756ce8717656d545c1ddf73c7bae5ab326aa3071086b870f754cdb`
- Search probe (`search_bench`) SHA-256:
  `195ee16ab25e05e3bb4080443344f096e633a643d0a9f91a5a24a6958f14c551`

| Metric | Median | p90 | Strict budget | Verdict |
|---|---:|---:|---:|---|
| Cold start (launch → first note frame) | 241.2 ms | 270.3 ms | < 300 ms | **PASS** |
| Typing (key → `presented_ns`) | 8.2 ms | 9.1 ms | < 16 ms | **PASS** |
| Open 10 MiB in Source (over tiny control) | 312.0 ms | 321.0 ms | < 1000 ms | **PASS** |
| Search 10k notes (slowest query median) | 17.1 ms | 17.9 ms | < 100 ms | **PASS** |

All four strict product budgets passed with all positive controls verified
(`errors: {}`).

Fresh isolated profile, home, state, index, and vault per launch, with the OS
file cache warm. The first of six interleaved `tiny.md` / `ten-mib.md` rounds
was the warmup. Absolute 10 MiB launch-to-frame had a median of 541.2 ms and
p90 of 562.1 ms; the budget uses the paired 10 MiB launch minus the tiny launch
from the same round.

Positive controls verified on every measured round:
- Painted Source content frame of the exact document with one visible window on
  each launch.
- For each typing sample (`x` at BOF): newer frame generation for the same
  document, ordered `CLOCK_MONOTONIC` phase stamps (`sent_ns <= key_received_ns
  <= mutation_ns <= frame_start_ns <= presented_ns <= monotonic_ns`), window
  pixels changed (checked outside the latency interval), and the copied editor
  buffer matched `b"x" + source`.
- For 10k-note search (`synthetic_10k_query_latency`): 10,000 indexed notes
  (`33,532,000` bytes; scan `122.8 ms`, build `590.9 ms`, open `0.05 ms`), exact
  hit counts, materialized snippets, `path:` filter scope, and unique-term
  lookup.

Timing boundaries:
- `cold_start_ms` and `open_10mib_ms`: process launch to the product's
  post-frame diagnostic (`monotonic_ns`).
- `typing_ms`: key injection (`sent_ns`) to `presented_ns` (first foreground
  task after the edit frame's draw/present returns, matching PR #3856 / #2094).
  The legacy nested `on_next_frame` span (`post_frame`, which adds one 60 Hz
  pacing interval) is recorded alongside below for continuity.
- `search_10k_ms`: query dispatch to materialized rows with snippets (no UI
  paint).

### Measured samples in milliseconds (`collect.py`, 5 measured rounds)

| App measure | Rounds 1–5 in order |
|---|---|
| Cold start (launch → first note frame) | 245.945, 229.199, 241.203, 219.950, 270.261 |
| Typing (key → `presented_ns`) | 8.161, 8.802, 9.072, 8.174, 8.185 |
| Typing legacy (`post_frame` / nested `on_next_frame`) | 19.637, 20.053, 20.186, 19.648, 19.632 |
| Open 10 MiB in Source (over tiny control) | 316.135, 312.032, 279.275, 321.002, 284.379 |
| Absolute 10 MiB launch to frame | 562.080, 541.231, 520.478, 540.953, 554.639 |

| Search query | Hits | Median (ms) | p90 (ms) | Samples (ms, excludes first call) |
|---|---:|---:|---:|---|
| `commonmarker` | 100 | 1.158 | 1.522 | 0.975, 0.942, 0.947, 0.921, 0.874, 0.921, 0.858, 0.925, 0.859, 0.918, 0.924, 0.931, 0.934, 0.887, 1.146, 1.293, 1.290, 1.279, 1.292, 1.294, 1.522, 1.535, 1.577, 1.571, 1.275, 1.193, 1.263, 1.200, 1.170, 1.228 |
| `adjacent phrase` | 100 | 0.874 | 0.915 | 0.896, 0.897, 0.874, 0.869, 0.878, 0.865, 0.860, 0.862, 0.870, 0.871, 0.922, 0.876, 0.897, 0.915, 0.867, 0.866, 0.854, 0.923, 0.889, 0.863, 0.864, 0.882, 0.930, 0.862, 0.894, 0.883, 0.873, 0.874, 0.873, 0.897 |
| `שלום` | 100 | 0.890 | 0.954 | 0.854, 0.889, 0.832, 0.850, 0.824, 0.831, 0.824, 0.856, 0.871, 0.825, 0.894, 0.868, 0.912, 0.865, 0.895, 0.868, 0.890, 1.234, 1.069, 0.991, 0.954, 0.937, 0.904, 0.873, 0.928, 0.931, 0.914, 0.903, 0.839, 0.894 |
| `path:archive commonmarker` | 100 | 17.056 | 17.859 | 17.590, 17.328, 21.941, 17.252, 17.427, 17.113, 17.307, 17.828, 17.128, 18.200, 16.762, 16.416, 17.736, 17.728, 16.998, 17.983, 17.859, 17.558, 16.389, 16.996, 16.971, 16.571, 16.314, 16.500, 16.269, 16.896, 16.520, 16.852, 16.883, 16.830 |
| `unique09999` | 1 | 0.041 | 0.064 | 0.088, 0.082, 0.046, 0.038, 0.038, 0.061, 0.064, 0.040, 0.058, 0.065, 0.048, 0.055, 0.042, 0.039, 0.038, 0.038, 0.038, 0.038, 0.038, 0.037, 0.038, 0.038, 0.041, 0.058, 0.043, 0.061, 0.041, 0.052, 0.037, 0.036 |

### Typing phase breakdown (`typing_phases.py`, 10 measured rounds + 1 warmup)

Run in the same session and compositor on the same binary (load1 1.64–1.67):

| Phase | Median (ms) | Range across rounds 1–10 (ms) | Notes |
|---|---:|---:|---|
| `inject` | 1.722 | 1.603 – 3.480 | `xdotool` + XWayland + event loop to GPUI key dispatch |
| `apply` | 1.592 | 1.375 – 2.195 | key dispatch → source mutation |
| `tick` | 0.049 | 0.037 – 0.088 | mutation → frame start (`0003-x11-frame-after-input.diff` eliminates tick wait) |
| `frame` | 6.584 | 5.762 – 8.781 | GPUI draw + hardware Intel Iris Xe Vulkan present (vs 28.46 ms on software `lavapipe`) |
| **`typing_ms` (`presented_ns`)** | **10.128** | **8.941 – 13.769** | `inject + apply + tick + frame` (all 10 rounds < 16 ms) |
| `pacing` | 10.182 | 7.984 – 10.977 | wait for next 60 Hz tick (`frame + pacing` ≈ 16.8 ms) |
| `total` (`monotonic_ns`) | 20.205 | 19.903 – 21.753 | legacy nested `on_next_frame` endpoint |

| Round | `inject` | `apply` | `tick` | `frame` | `typing_ms` | `pacing` | `total` |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | 2.030 | 2.195 | 0.057 | 7.742 | 12.024 | 9.020 | 21.044 |
| 2 | 1.880 | 1.630 | 0.039 | 6.533 | 10.081 | 10.245 | 20.326 |
| 3 | 1.648 | 1.493 | 0.037 | 5.762 | 8.941 | 10.977 | 19.918 |
| 4 | 3.480 | 1.375 | 0.048 | 7.375 | 12.278 | 9.378 | 21.656 |
| 5 | 1.751 | 1.730 | 0.058 | 6.635 | 10.174 | 10.119 | 20.293 |
| 6 | 2.872 | 2.027 | 0.088 | 8.781 | 13.769 | 7.984 | 21.753 |
| 7 | 1.661 | 1.635 | 0.051 | 6.319 | 9.666 | 10.445 | 20.111 |
| 8 | 1.659 | 1.555 | 0.047 | 7.287 | 10.547 | 9.558 | 20.105 |
| 9 | 1.603 | 1.477 | 0.039 | 6.031 | 9.151 | 10.753 | 19.903 |
| 10 | 1.693 | 1.509 | 0.052 | 6.337 | 9.591 | 10.526 | 20.117 |

## Reproduce on real-GPU Linux

Build `okilum` (`cargo build --release --locked -p okilum-shell --bin okilum`)
and the `search_bench` release test binary from the pinned commit with
`scripts/vendor-setup.sh --verify` green, then run on the real-GPU Linux host
inside an isolated headless Sway + XWayland session (keeping the interactive
desktop undisturbed):

```bash
set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

OKILUM_SPEED_SEARCH_REPORT="$work/search.json" \
  "$SEARCH_BENCH_BIN" synthetic_10k_query_latency --ignored --exact --nocapture --test-threads=1

cat > "$work/sway.conf" <<EOF
output HEADLESS-1 mode 1366x768@60Hz
xwayland enable
exec_always sh -c "
  dbus-run-session -- python3 scripts/perf/speed/collect.py \
    '$OKILUM_BIN' '$work/speed' \
    --search-report '$work/search.json' \
    --source-commit '$SOURCE_COMMIT' &&
  dbus-run-session -- python3 scripts/perf/speed/typing_phases.py \
    '$OKILUM_BIN' '$work/phases' --rounds 11
  swaymsg exit
"
EOF

WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 XDG_RUNTIME_DIR="$work" \
  sway -c "$work/sway.conf"
```
