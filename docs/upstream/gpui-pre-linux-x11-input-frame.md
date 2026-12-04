# X11 frames after input (#3564)

Approved by Oleg on 2026-12-04. The GPUI X11 backend uses a periodic
refresh timer. Xvfb reports no RandR dot clock, so the interval is 16 ms.
An edit arriving between timer callbacks can otherwise wait a full interval
before the frame carrying the change starts.

`0003-x11-frame-after-input.diff` implements X11's existing
`PlatformWindow::schedule_frame` hook during input and IME dispatch. The
backend coalesces requests per window and services them after the X11 event
batch, outside the input callback. Only visible windows with a refresh timer
are eligible. A recent presentation defers the request to the timer. An
early frame sets the next timer deadline at least one refresh interval after
its start. If rendering overruns that deadline, the timer skips the elapsed
ticks just as it does after a periodic frame. Idle updates, animations and
outstanding frame callbacks still use the periodic timer.

## Regression check

Run `scripts/perf/speed/typing_phases.py BINARY OUTDIR --rounds 11
--max-median-tick-ms 2` on an isolated, idle X11 display. The probe loads the
pinned tiny note in Source mode, types `x` at the start of the buffer, then
verifies the changed pixels and the exact copied text. It asserts the median
mutation-to-frame-start interval, with the first round discarded. Compare
against the base binary on the same display with the same renderer. The
full typing metric is also recorded, including the next-frame callback after
presentation, and can remain above 16 ms when rendering itself is slow.

## Measurements

Release builds from `82ee2fdbe` with and without the patch, using the
same binary pair on both hosts. Each host used one isolated 1366×768
display session and 16 measured pairs, alternating which binary ran first.
The probe verified the edit buffer and changed pixels in every round.

| Environment and renderer | Before / after load1 range | Mutation → frame start, ms | Full typing metric, ms |
| --- | --- | ---: | ---: |
| Headless Linux container, Xvfb and Mesa lavapipe | 8.18–11.28 / 8.10–11.39 | 17.19 → 10.39 | 167.97 → 150.65 |
| Intel Iris Xe Linux laptop, isolated Xwayland | 1.72–2.41 / 1.72–2.41 | 10.34 → 0.05 | 26.96 → 21.17 |

The full metric improved in 16/16 pairs on the Intel Iris Xe laptop and 10/16
pairs on the headless container. The headless container was under contention,
and its paired estimate spans both improvement and regression (bootstrap 95%
interval: −57.27 to +32.02 ms). The hardware result is reproducible within the
session. Both medians remain above the 16 ms budget, so #3564 stays open.

The separate 11-round regression run on the Intel Iris Xe laptop failed the
2 ms bound on the base (10.37 ms) and passed with the patch (0.05 ms).

## Ownership and upstream plan

The [crate metadata](https://docs.rs/crate/gpui-pre-linux/0.3.3/source/Cargo.toml.orig)
identifies the snapshot as Zed's `gpui_linux` at `5b055fa`. Jason Lee
(`huacnlee`) publishes the [snapshot](https://crates.io/crates/gpui-pre-linux).
The code owner is [zed-industries/zed](https://github.com/zed-industries/zed), in
[`crates/gpui_linux/src/linux/x11`](https://github.com/zed-industries/zed/tree/5b055fa789a8b8d38ac951a6e0cde272f66b4495/crates/gpui_linux/src/linux/x11).

Shortening the timer would increase idle wakeups. Scheduling every invalidation
immediately would also affect animation pacing. The input-scoped hook applies
to any X11 GPUI app. On a GPUI upgrade, inspect the upstream frame scheduler,
drop the patch if it already provides equivalent behavior, or rebase the two
X11 files and refresh the patch and generated-tree checksums. Repeat the X11
probe and the Wayland smoke checks. A Zed submission would include the pacing
rationale and before/after measurements. Opening it requires separate approval.
