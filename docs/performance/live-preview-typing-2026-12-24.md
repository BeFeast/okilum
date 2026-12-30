# Live Preview typing cost, 2026-12-24 (#3564)

One letter typed into a formatted note, measured in the app's own Reader with
the platform's text shaping, release build. Median of 60 keys after 10 warm-up
keys, median of three interleaved base/fix runs of one job on one shared build
host. **Relative numbers only**: neither GPU, compositor nor a reference machine.

| key press to drawn frame, ms | 3 KB before | 3 KB after | 22 KB before | 22 KB after |
|---|---:|---:|---:|---:|
| edit | 0.06 | 0.05 | 0.12 | 0.07 |
| projection (`live_compose`) | 0.08 | 0.08 | 0.47 | 0.23 |
| display rows, marks, source maps (`live_items`) | 0.27 | 0.01 | 1.75 | 0.04 |
| row elements (`live_elements`) | 0.18 | 0.03 | 1.34 | 0.06 |
| request layout | 0.11 | 0.03 | 1.33 | 0.05 |
| layout and shaping of the window | 0.31 | 0.29 | 0.77 | 0.30 |
| prepaint (after: builds the rows in view) | 0.14 | 0.36 | 1.64 | 0.32 |
| paint | 0.23 | 0.19 | 1.07 | 0.16 |
| everything outside the note | 0.85 | 0.66 | 1.82 | 0.58 |
| **total, Live Preview** | **2.28** | **1.86** | **10.52** | **1.93** |
| total, Source mode (unchanged code, control) | 1.80 | 1.37 | 1.68 | 2.00 |

Runs of the 22 KB total: before 8.93, 12.02, 10.52; after 2.82, 1.93, 1.92.
The Source control moved between 1.37 and 2.36 in the same job: that is the
noise. The frames that follow a letter when the note is classified again cost
14.0-18.5 ms before and 1.8-2.8 ms after.

## Cause and change

The host (`okilum-shell-editor/src/live_preview_host.rs`) had no row
virtualization: each frame built, laid out, prepainted and painted every line
of the note, and looked up two source bytes for each displayed byte. Source
mode draws only the rows in view.

`live_preview_host/rows.rs` keeps the height of each laid-out row by its text
and font runs. A row out of view keeps that height and is not built. The edited
row is always laid out in the flow. Source maps are made when asked for. Kept
heights are dropped when the width, window size, fonts, text size or theme
changes; a row in view whose height differs from the kept one drops them too.

## What still grows with the note

- `live_compose`: the projection sweeps all styles of the note.
- Hashing each line for its kept height, and mapping all marks.
- Rendered blocks (tables, code, images) are built every frame wherever they
  are: their height can change by itself (an image loads).
- A drag selection builds every row, as before.

## Repeat

```sh
cargo test --release -p okilum-shell --features reader-test-support --test reader -- \
  --ignored --nocapture --test-threads=1 typing_cost_profile
```

`OKILUM_TYPING_KEYS` and `OKILUM_TYPING_LABEL` set the sample count and a label.
