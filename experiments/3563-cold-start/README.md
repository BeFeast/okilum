# #3563 cold-start A/B harness

`click_paint.py`, `launcher_widget.py` and `vault_fixtures.py` come from
PR #3715 (`experiments/3563-first-frame`). This copy has three changes so the
numbers in PR #3726 can be reproduced:

1. `xdotool click --delay 0 1`. Plain `xdotool click 1` sleeps 100 ms after
   the click (its default delay). Tk stamped the click 1.5 ms after xdotool
   started, but the app was spawned ~100 ms later. Every earlier click→doc
   number on #3563 (for example 425 ms cold and 277 ms warm on 2026-12-07)
   includes that constant (`click_to_spawn_wall_ms` ≈ 100.4 ms).
2. With that delay gone, the harness could read the launcher's request file
   while Tk was still writing it. It now re-reads the file until the JSON parses.
3. Warm rounds keep the app's GPU warm-up marker
   (`<state>/cache/okilum/gpu-pipelines`) between rounds, as a real second
   launch keeps its cache directory. Cold rounds start with an empty one.

`ab.sh BASE CHANGE [OUT]` runs the interleaved series. `phases_sum.py OUT`
prints `window_platform_create`, the warm-up wait, the first draw and
`document_first_paint` for each round.

The paint-time OCR control does not pass in this harness (0/6 in both arms,
as in #3715). Treat the results as diagnostics, not acceptance.
