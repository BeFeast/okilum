# macOS Apple Silicon (M4 Pro) Stable speed-budget baseline

Measured 2026-12-14 for #2094 / #3558. Source
`c2355ca7edbd675e1ecabc13dafc4efb56624cd8` is `main` (`8ed52d53e`, which
includes PR #3856 `presented_ns` typing endpoint and PR #3860 macOS Metal
pipeline prewarm alongside AppKit check-in) plus the inert opt-in macOS
`OKILUM_EDITOR_LATENCY_DIAGNOSTICS=1` wiring and macOS collector in this PR.

## Apple Silicon reference host (report-only)

macOS 27.2.1 (Build 26B131, Darwin 27.2.0), Apple M4 Pro (`Mac16,8`), 12 logical
CPUs, 48.0 GiB unified memory, native Metal rendering on local APFS storage.
The release-profile shell (`cargo build --release --locked -p okilum-shell --bin okilum`)
and release-profile search benchmark (`cargo test --release --locked -p okilum-core --test search_bench`)
were built from the exact source with Rust 1.96.1 (`31fca3adb 2026-06-26`) and
the pinned vendor patches.
Shell SHA-256 `8630bc63a666f5af45caa125a2e1e49766d745f5eb9144955e78fdbfa34aa862`.

| Metric | Median | p90 | Strict budget | Verdict |
|---|---:|---:|---:|---|
| Cold start (launch → first note frame) | 313.5 ms | 351.8 ms | < 300 ms | Over budget (+13.5 ms) |
| Typing (key → presented) | 50.2 ms | 51.9 ms | < 16 ms | Over budget (in-app 11.3 ms; HID inject 33.1 ms) |
| Open 10 MiB in Source (over tiny control) | 159.4 ms | 226.0 ms | < 1000 ms | Pass |
| Search 10k notes (slowest query median) | 12.2 ms | 12.4 ms | < 100 ms | Pass |

Fresh isolated profile (`0700`), state, index and vault on local APFS per launch,
with the OS file cache warm. The first of six interleaved tiny/10 MiB rounds was
the warmup (`cold_start_ms` warmup = 2124.9 ms on first uncached binary launch).
Absolute 10 MiB launch to frame had a median of 475.7 ms and p90 of 515.5 ms.
The budget uses the paired 10 MiB launch minus the tiny launch from the same
round.

All positive controls passed on every round (0–5):

- **Cold start & 10 MiB open**: painted `editor_latency_frame` (`outcome == "painted"`)
  for the isolated vault and one visible layer-0 window verified via
  `CGWindowListCopyWindowInfo`. Note: the automated collector check binding
  `open` frames to `primary_selection.path` + `source_open_layout.bytes` (and
  foreground-PID / pasteboard preservation guards for typing) was strengthened
  in this PR after the `c2355ca7e` measurement run; all 12 saved diagnostic logs
  from that run were verified to match (`tiny.md` = 3,072 B in rounds 0–5;
  `ten-mib.md` = 10,485,760 B in rounds 0–5).
- **Typing**: matching document identity, monotonically increasing generation,
  ordered `CLOCK_UPTIME_RAW` phase stamps (`sent_ns <= key_received_ns <= mutation_ns <= frame_start_ns <= presented_ns <= monotonic_ns`),
  changed decoded window pixels (`screencapture -x -l <wid>` raw RGBA SHA-256)
  verified outside the timed interval, and exact copied buffer
  (`pbpaste == b"x" + source`).
- **Search 10k notes**: 10,000 indexed notes (`33,532,000` source bytes,
  `scan_ms = 10686.4`, `build_ms = 2615.4`, `open_ms = 8.3`), expected hit
  counts, materialized snippets, `path:archive` scope filter, and unique-term
  result.

## Phase breakdowns for over-budget metrics

### Cold start (`313.5 ms` median vs `< 300 ms`)

Using the same nested `on_next_frame` (`open.monotonic_ns`) boundary as the
Linux baseline, median cold start is `313.5 ms` (`+13.5 ms` over budget; two of
five rounds were under 300 ms: `289.5 ms`, `285.5 ms`). Splitting the five
measured rounds using `reader-diagnostic.log` and `editor_latency_frame`:

| Phase | Median (ms) | Rounds 1–5 (ms) |
|---|---:|---|
| `process_start` (internal `elapsed_ms`) | 0.46 | 0.45, 0.49, 0.46, 0.44, 0.63 |
| `app_run_enter` | 2.08 | 1.68, 1.75, 6.39, 3.16, 2.08 |
| `app_run_callback` (AppKit check-in + Metal prewarm) | 74.99 | 74.99, 71.77, 84.65, 76.22, 69.29 |
| `window_platform_create` | 107.18 | 110.31, 105.32, 116.63, 107.18, 101.21 |
| `first_ui_stage` | 109.64 | 112.87, 107.81, 119.28, 109.64, 104.05 |
| `launch → open.frame_start_ns` | 233.10 | 273.72, 208.80, 243.56, 233.10, 206.80 |
| `open.frame_start_ns → open.presented_ns` (first Metal draw+present) | 46.21 | 44.25, 47.94, 46.21, 48.05, 42.37 |
| **`launch → open.presented_ns`** | **281.15** | 317.97, 256.74, 289.77, 281.15, 249.17 |
| `open.presented_ns → open.monotonic_ns` (nested `on_next_frame` pacing) | 33.85 | 33.85, 32.75, 51.59, 32.30, 36.28 |
| **`launch → open.monotonic_ns` (reported `cold_start_ms`)** | **313.46** | 351.82, 289.49, 341.35, 313.46, 285.45 |

At `open.presented_ns`, cold start is already `281.2 ms` median (4 of 5 rounds
under 300 ms); the nested `on_next_frame` pacing wait (`33.9 ms` median) pushes
the reported post-frame total slightly over 300 ms.

### Typing (`50.2 ms` median vs `< 16 ms`)

`sent_ns` is stamped with `clock_gettime_nsec_np(CLOCK_UPTIME_RAW)` immediately
before `CGEvent.post(tap: .cghidEventTap)` (excluding Swift helper process
startup). End-to-end `typing_ms` (`sent_ns → presented_ns`) is `50.2 ms` median
(`post_frame` = `57.3 ms`), dominated by `inject` (`33.1 ms`, 66% of total):

| Phase | Median (ms) | Rounds 1–5 (ms) |
|---|---:|---|
| `inject` (`CGEvent.post` → GPUI `intercept_keystrokes`) | 33.11 | 27.32, 38.98, 33.11, 32.84, 40.81 |
| `apply` (`key_received_ns → mutation_ns`) | 1.30 | 1.28, 1.28, 1.30, 1.33, 1.30 |
| `tick` (`mutation_ns → frame_start_ns`) | 6.51 | 6.51, 6.51, 12.41, 6.77, 6.35 |
| `frame` (`frame_start_ns → presented_ns`, Metal draw+present) | 3.54 | 3.54, 3.41, 3.97, 3.69, 3.45 |
| **In-app `key_received_ns → presented_ns` (`apply + tick + frame`)** | **11.32** | 11.32, 11.19, 17.68, 11.79, 11.10 |
| **`typing_ms` (`sent_ns → presented_ns`)** | **50.17** | 38.65, 50.17, 50.78, 44.63, 51.91 |
| `pacing` (`presented_ns → monotonic_ns`) | 6.64 | 4.78, 7.08, 8.59, 4.60, 6.64 |
| `total` (`sent_ns → monotonic_ns`, post-frame) | 57.25 | 43.42, 57.25, 59.38, 49.23, 58.55 |

Inside the application (`key_received_ns → presented_ns`), median latency is
`11.3 ms` (4 of 5 rounds well under `< 16 ms`: `11.32, 11.19, 17.68, 11.79, 11.10 ms`).
The remaining `33.1 ms` is macOS `.cghidEventTap` → WindowServer → AppKit
synthetic key delivery latency under the measurement harness.

## Measured samples in milliseconds

| App measure | Rounds 1–5 in order |
|---|---|
| Cold start (launch → first note frame) | 351.820, 289.488, 341.355, 313.457, 285.453 |
| Typing (key → presented) | 38.645, 50.171, 50.785, 44.631, 51.910 |
| Typing (key → post-frame) | 43.423, 57.251, 59.376, 49.228, 58.554 |
| Open 10 MiB in Source (over tiny control) | 123.848, 225.974, 125.310, 159.431, 191.333 |
| Absolute 10 MiB launch to frame | 475.668, 515.461, 466.664, 472.888, 476.786 |

| Search query | Hits | Median (ms) | p90 (ms) | First call (ms) |
|---|---:|---:|---:|---:|
| `commonmarker` | 100 | 0.781 | 0.872 | 4.118 |
| `adjacent phrase` | 100 | 0.679 | 0.717 | 0.863 |
| `שלום` | 100 | 0.643 | 0.686 | 0.659 |
| `path:archive commonmarker` | 100 | 12.240 | 12.406 | 12.620 |
| `unique09999` | 1 | 0.047 | 0.053 | 0.103 |

## Reproduce on Apple Silicon macOS

Run from a clean checkout on local APFS with `umask 077` (so writer authority
accepts the isolated state directory) and Python 3.12+:

```bash
set -euo pipefail
umask 077
evidence=$(mktemp -d)
scripts/vendor-setup.sh
scripts/vendor-setup.sh --verify
python3 scripts/updater/sparkle.py prepare
python3 -m unittest discover -s scripts/perf/speed -p 'test_*.py'
cargo build --release --locked -p okilum-shell --bin okilum
OKILUM_SPEED_SEARCH_REPORT="$evidence/search.json" \
  cargo test --release --locked -p okilum-core --test search_bench \
  synthetic_10k_query_latency -- --ignored --exact --nocapture --test-threads=1
SPARKLE_DIR="$PWD/vendor/sparkle" python3 scripts/perf/speed/collect.py \
  target/release/okilum "$evidence/speed" \
  --search-report "$evidence/search.json" --source-commit "$(git rev-parse HEAD)"
```
