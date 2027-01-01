# GPUI Kit 1.0.0 + GPUI 0.3.0 migration audit (#1814)

The slice 1 audit for [#1814](https://git.oklabs.uk/BeFeast/okilum/issues/1814)
([#3937](https://git.oklabs.uk/BeFeast/okilum/issues/3937)) compares the vendor
stack at the old pin with the migration target. [#3965](https://git.oklabs.uk/BeFeast/okilum/pulls/3965)
landed GPUI Kit 1.0.0 and GPUI 0.3.0 on 2026-12-17. The S6 section below records
verification after that switch.

| | Pre-migration pin | Migration target |
|---|---|---|
| Kit | `longbridge/gpui-kit` `928c3eb7` + `scripts/patches/*.diff` | [`v1.0.0`](https://github.com/longbridge/gpui-kit/releases/tag/v1.0.0) `9c586e3a` (1 264 commits later) |
| GPUI | `gpui-pre*` 0.3.3 crates + `scripts/patches/gpui-pre*/` | official GPUI 0.3.0 crates from [`zed-industries/gpui`](https://github.com/zed-industries/gpui) `531fd5df` |

Kit 1.0.0 already depends on official GPUI 0.3.0, so the two move together.
There is no intermediate step through `gpui-pre 0.3.12`.

## Reproduce

Run the audit from the slice 1 revision (`168d558a3`).

```sh
python3 scripts/gpui-kit-1.0-audit.py --write-doc docs/upstream/gpui-kit-1.0-migration.md
```

The script needs network access to GitHub and crates.io. It never changes the
vendor working tree, `vendor/gpui-pre*` or Cargo files.

- **Kit.** It fetches both commits into `vendor/gpui-component`'s object store
  and works in temporary git index files. Each patch is applied cumulatively on
  `928c3eb7`, which must succeed because it is the current stack. Each patch is
  also checked as is against pristine v1.0.0, forward and in reverse; a reverse
  apply means the change is already upstream. A third pass applies the whole
  stack in order on v1.0.0 and skips patches that fail. Every file the stack
  changes then gets a three-way `git merge-file`: base `928c3eb7`, ours = the
  whole stack, theirs = v1.0.0, following upstream renames.
- **GPUI.** It downloads each `gpui-pre*` 0.3.3 archive and checks it against
  the manifest sha256. It downloads the 0.3.0 crates that now hold the same
  sources and checks that `.cargo_vcs_info.json` names `531fd5df`. The patches
  are applied in manifest order, in the `vendor-setup.sh` package order,
  skipping failures. API probes run on the pristine 0.3.0 sources.

### Patch status rules

| Status | Rule |
|---|---|
| `drop` | The upstream PR merged and its merge commit is an ancestor of v1.0.0, or the patch reverse-applies on v1.0.0. |
| `upstream-candidate` | Not merged, and the patch has a PR body `docs/upstream/NNNN.md`. Rebase if its files conflict. |
| `rebase` | Not merged, no body, and at least one file it touches conflicts three-way. |
| `keep-local` | Not merged, no body, and its files merge without conflict or exist only in Okilum. Carry it as is. |

Whether a `rebase` patch should go upstream is decided as each one is rebased
(slices [#3940](https://git.oklabs.uk/BeFeast/okilum/issues/3940) and
[#3941](https://git.oklabs.uk/BeFeast/okilum/issues/3941)). A conflict count
measures textual overlap. It does not estimate effort: Kit may already contain
part of an Okilum fix in a different form, and then our side of the conflict
is deleted rather than rebased.

## Findings

- **Kit: 4 of the 187 patches drop.** Their PRs merged after our pin:
  0004 (#2948), 0006 (#2949), 0007 (#2986) and 0021 (#3365). None of them
  reverse-applies on v1.0.0, because upstream took reworked versions and our
  later patches build on our own copies. Later patches touching the same lines
  must rebase onto upstream's code.
- **No patch is dead on the current pin.** Every diff changes the tree when
  applied in order on `928c3eb7`, and no two diffs are byte-identical. Slice 1
  therefore removes no file from `scripts/patches/`, and
  `scripts/vendor-setup.sh --verify` stays green.
- **Kit files.** The stack changes 85 files. 16 are Okilum-only modules and 1
  (`.rustfmt.toml`) is unchanged upstream. 10 merge automatically, and 58
  conflict. Input/editor (17 files) and the Read text view (12) carry most of
  the conflicts, which is why Live Preview is checked first
  ([#3939](https://git.oklabs.uk/BeFeast/okilum/issues/3939)).
- **GPUI.** 4 of the 15 core and platform patches apply to 0.3.0 without
  edits. They are glyph copy, the Wayland client-inset geometry fix, the
  Wayland keymap guard (#3904) and macOS Metal pipeline preparation. The other
  11 fail on context drift, or because the code moved crates
  (`metal_renderer.rs` → `gpui_platform_apple`, `directx_atlas.rs` →
  `gpui_renderer_d3d11`, `gpui_windows.rs` → `gpui_platform_windows.rs`).
  GPUI 0.3.0 lacks `Window::set_ui_scale` and the `ExternalData` /
  `DataEntered` / `DataSubmit` drop events that Okilum calls. It still unwraps
  `keymap_state` in the Wayland keyboard handler, which is the cause of the
  #3904 crash. Re-approving these patches for 0.3.0 is slice
  [#3938](https://git.oklabs.uk/BeFeast/okilum/issues/3938). Nothing is
  applied before Oleg's OK.

Counts differ from the 2026-12-15 research note (185 patches) because two
patches landed since: 0190 and 0191, Read-mode spelling. The file-level result
(85 files: 58 / 10 / 17) and the GPUI result (4 / 11) are the same.

## Slices

1. [#3937](https://git.oklabs.uk/BeFeast/okilum/issues/3937): this audit.
2. [#3938](https://git.oklabs.uk/BeFeast/okilum/issues/3938): core GPUI 0.3.0 patch proposal for approval.
3. [#3939](https://git.oklabs.uk/BeFeast/okilum/issues/3939): Live Preview contract check and input/editor rebase plan: [gpui-kit-1.0-live-preview-plan.md](gpui-kit-1.0-live-preview-plan.md).
4. [#3940](https://git.oklabs.uk/BeFeast/okilum/issues/3940): rebase the Read-side Kit patches onto v1.0.0.
5. [#3941](https://git.oklabs.uk/BeFeast/okilum/issues/3941): rebase input/editor and switch dependencies. This is a one-way door, so it goes through a PR.
6. [#3942](https://git.oklabs.uk/BeFeast/okilum/issues/3942): cross-platform verification and speed budget.

## S6 verification (#3942)

Initial evidence was recorded on 2026-12-17 after the #3965 merge
(`7d23a3c1c`), in [`17cc5969d`](https://git.oklabs.uk/BeFeast/okilum/commit/17cc5969d1483710bf140297e26d507661767448).
The original commands, sample counts and CI run numbers are in the
[initial S6 report](https://git.oklabs.uk/BeFeast/okilum/issues/3942#issuecomment-120565).
The follow-up below reconciles that record with later platform checks and
published betas. #3942 and #1814 remain open.

**Initial Linux acceptance.** Seven scenarios passed in 20 of 20 runs:
`reader-basic`, `hr-ornament`, `ui-zoom-step` and four Live Preview scenarios.
The external-drop CI job ran five `external_drop_*` controls and the paste-router
test. [#4115](https://git.oklabs.uk/BeFeast/okilum/pulls/4115) subsequently added
`live-preview-external-drop`. It drove a native Wayland selection from a
separate GTK process and failed before the fix, then passed with it.

**Initial beta builds.** The S6 report records Linux AppImage smoke and signing
on `7d23a3c1c`, the notarized macOS build 48028 and the Windows build 48063
on `8a3c8eac7`. The publication records identify
[Linux AppImage 8597](https://updates.befeast.com/okilum/linux/builds/8597/release.json),
[macOS 48028](https://updates.befeast.com/okilum/releases/7d23a3c1cc8e03fa0c3adc81c2ec4c4208fbd259/macos/beta/notes.json)
and [Windows 48063](https://updates.befeast.com/okilum/releases/8a3c8eac7db8d0bef24640801a1143e2090b3282/windows/beta/notes.json).
The Windows build later reproduced a process with no first window in
[#4009](https://git.oklabs.uk/BeFeast/okilum/issues/4009).
Three CI breaks on the new pair, or exposed by it, were fixed on `main`:

- The cross-compiled Windows beta still looked up `gpui-pre-windows` 0.3.3 to
  stage the HLSL shaders. `scripts/build-windows-ci.sh` now uses
  `scripts/ci/stage-windows-shaders.py` (`gpui_renderer_d3d11` 0.3.0), as the
  native path does. The Windows beta then went green (build 48063).
- The Linux external-drop job tests `gpui_platform_linux` as a root crate,
  which resolves gpui 0.3.0's optional Windows `windows-capture <1.5` against
  the workspace lock's 1.5.0. The job now re-resolves only that package.
- The Windows external-drop job checked out with CRLF, so the comrak patch
  checksum failed. This was broken since 2026-12-01. The job now keeps LF, as
  the other Windows jobs do.

**Speed budget.** Measured on okilum-dev in one session, through the same
`scripts/verify reader-basic` path. The old pin is `b771d9ff6`, the parent of
the merge.

| Metric | Old pin | New pair |
|---|---|---|
| One-line shell rebuild (incremental) | 36.5 s | 18.7–33.2 s (n=3) |
| Reader acceptance, unchanged source, in slot | 9.7 s (median, n=10) | 9.4 s (median, n=4) |
| First frame, first launch after a build | 0.915 s (median, n=3) | 0.924 s (median, n=7) |
| First frame, warm binary | 0.56–0.59 s | 0.74–1.08 s (n=4, falling run by run) |

The sampled rebuild and Reader acceptance times were lower on the new pair;
the first-frame medians after a build were 9 ms apart. The old pin has only
one same-session warm sample in that run. Slow first launches after a build
(7–13 s) occurred on both pins. The follow-up below measures warm launches
from the published betas.

Old-base branches cannot run `scripts/verify` on a slot that has already built
the new pair. `vendor-setup.sh` from before #3965 does not reset the patched Kit
tree before it checks out `928c3eb7`. To compare the historical pins within
one slot, use an independent vendor tree for each revision.

### Follow-up through 2027-01-01

| Platform | Published beta observed | Runtime evidence and remaining checks |
|---|---|---|
| Linux x86-64 | AppImage **0.1.8939**, source `f3372a62c425374642cdbe59f06f6e39ae1af98f`, publication build 51301. SHA-256, detached signature and embedded build identity verified. [AppImage](https://updates.befeast.com/okilum/linux/builds/8939/Okilum-x86_64.AppImage), [publication](https://git.oklabs.uk/BeFeast/okilum/actions/runs/46301), [producer](https://github.com/BeFeast/okilum/actions/runs/53070081170). | Historical S6 zoom passed. The owner lane also verified restored zoom on Linux beta 8874 and ran a floating-window control on the rig. [#3244](https://git.oklabs.uk/BeFeast/okilum/issues/3244#issuecomment-145904) |
| macOS arm64 | Beta **0.1.51288**, source `cf1912186e4779d7e346708e98e4cd9f803a10b2`. The Sparkle appcast marks it beta, and the Forgejo tag uses the `macos-stable-` prefix. The zip passed its CRC checks and contains the expected arm64 bundle and version. [Appcast](https://updates.befeast.com/okilum/appcast.xml), [notarized release](https://git.oklabs.uk/BeFeast/okilum/releases/tag/macos-stable-51288). | M4 Sprint 48420 displayed its first window, rendered Reader in Light and Dark, and passed UI zoom from 1.00 to 1.10 and back. On 48425 the original image showcase rendered in both themes and all five AppKit payload types persisted. Drop placement followed the caret. [M4 S6](https://git.oklabs.uk/BeFeast/okilum/issues/3942#issuecomment-122819), [image retest](https://git.oklabs.uk/BeFeast/okilum/issues/4108#issuecomment-122888), [drop retest](https://git.oklabs.uk/BeFeast/okilum/issues/4111#issuecomment-122889) |
| Windows x64 | Beta **0.1.51303**, source `f3372a62c425374642cdbe59f06f6e39ae1af98f`. The full Velopack package's SHA-256 matches the feed, and the package contains the GUI executable and GPUI DirectX shader source. [Publication record](https://updates.befeast.com/okilum/releases/f3372a62c425374642cdbe59f06f6e39ae1af98f/windows/beta/notes.json), [full package](https://updates.befeast.com/okilum/windows/beta/BeFeast.Okilum-0.1.51303-beta-full.nupkg). | The #4009 owner recorded ten cold launches on beta 51042 after updating from 50839, each showing a window within 0.7 s. Native DirectX rendering, zoom and OLE drops still require desktop evidence. [First-window retest](https://git.oklabs.uk/BeFeast/okilum/issues/4009#issuecomment-145187) |

On a disposable Wayland build slot, published AppImage 8939 passed
`hr-ornament`, all four original Live Preview scenarios,
`live-preview-panel-clicks`, `live-preview-external-drop` and
`live-preview-drop-position`. The GTK selection inserted the visible
`DropMarker` in two runs. `reader-basic` passed on the diagnostic rerun with
both the AppImage wrapper and the extracted AppRun. Two earlier wrapped runs
reached the first frame and passed the Reader OCR assertion, then failed in
teardown. The diagnostic rerun traced the intermittent connection-aborted
error to Python's temporary-directory cleanup.

**Linux warm first frame.** One disposable four-vCPU Wayland slot ran
`scripts/verify reader-basic` against the pre-extracted payloads from signed
[beta 8596](https://updates.befeast.com/okilum/linux/builds/8596/release.json)
(`b771d9ff6`, old pin) and
[beta 8597](https://updates.befeast.com/okilum/linux/builds/8597/release.json)
(`7d23a3c1c`, new pair). Both builds used the same scenario and fresh isolated
profiles. After one warm-up per build, twelve trials per build alternated order
in pairs. Two 8597 trials hit the rig cleanup error after the Reader assertion
and are excluded from the summary.

| Build | Completed trials | First frame, observed median (range) | In-app first frame, median (range) |
|---|---:|---:|---:|
| 8596 | 12 | 206.5 ms (205–768) | 189.5 ms (165.2–715.8) |
| 8597 | 10 | 205.5 ms (204–260) | 191.4 ms (164.5–217.6) |

The medians differ by under 2 ms on this rig. The observed metric polls the
first-frame diagnostic every 50 ms. These samples cover warm payload launch
and the same Reader content. The December build, end-to-end Reader acceptance
and first-launch measurements remain the separate historical series above.

The M4 same-session comparison used Development 47382 (old pin) and 48420
(new pair) with fresh profiles and three repeat launches per build. Median
first frame was 147.53 ms versus 165.75 ms. The builds also differ in source
outside the vendor pair. On Development 49376, real-vault restart reached
document paint in a median of 358 ms, with 0 of 12 within 300 ms.
[#4107](https://git.oklabs.uk/BeFeast/okilum/issues/4107#issuecomment-130507)
tracks that budget. [#3797](https://git.oklabs.uk/BeFeast/okilum/issues/3797#issuecomment-129782)
records the separate updater evidence. A cold M4 comparison against the old
pin, complete M4 and Windows speed-budget measurements, and fresh desktop
checks on the published builds still require the respective device sessions.

## Generated audit

<!-- audit:begin -->
Generated by `scripts/gpui-kit-1.0-audit.py`: 187 `scripts/patches/*.diff` on `928c3eb7` → v1.0.0 `9c586e3a`; GPUI `gpui-pre*` 0.3.3 → GPUI 0.3.0 `531fd5df`.

### Kit summary

| Measure | Count |
|---|---|
| status `drop` | 4 |
| status `keep-local` | 8 |
| status `rebase` | 150 |
| status `upstream-candidate` | 25 |
| fit: applies on v1.0.0 | 2 |
| fit: conflict | 175 |
| fit: local-only files | 6 |
| fit: merged upstream | 4 |
| files changed by the whole stack | 85 |
| file 3-way: clean-merge | 10 |
| file 3-way: conflict | 58 |
| file 3-way: local-only | 16 |
| file 3-way: upstream-unchanged | 1 |

### Upstream PRs

| PR | Merge commit | Okilum patch | Contained in |
|---|---|---|---|
| [#2945](https://github.com/longbridge/gpui-kit/pull/2945) | `c3937a36db` | 0001 (dropped at #44) | pin `928c3eb7` |
| [#2946](https://github.com/longbridge/gpui-kit/pull/2946) | `65db562686` | 0002 (dropped at #44) | pin `928c3eb7` |
| [#2947](https://github.com/longbridge/gpui-kit/pull/2947) | `b0a1836b1e` | 0003 (dropped at #44) | pin `928c3eb7` |
| [#2948](https://github.com/longbridge/gpui-kit/pull/2948) | `d2304b9063` | 0004 | v1.0.0, not the pin |
| [#2949](https://github.com/longbridge/gpui-kit/pull/2949) | `48336016a3` | 0006 | v1.0.0, not the pin |
| [#2986](https://github.com/longbridge/gpui-kit/pull/2986) | `d88fc05205` | 0007 | v1.0.0, not the pin |
| [#3365](https://github.com/longbridge/gpui-kit/pull/3365) | `1269b7abc9` | 0021 | v1.0.0, not the pin |

### Conflicting files by subsystem

| Subsystem | Files (conflict hunks) |
|---|---|
| buttons (1) | `crates/component/src/button/dropdown_button.rs` (2) |
| highlighter (3) | `crates/component/src/highlighter/highlighter.rs` (7), `crates/component/src/highlighter/input_adapter.rs` (11), `crates/component/src/highlighter/mod.rs` (1) |
| input/editor (17) | `crates/base/src/input/base/element.rs` (52), `crates/base/src/input/base/layout.rs` (1), `crates/base/src/input/base/movement.rs` (10), `crates/base/src/input/base/selection.rs` (2), `crates/base/src/input/base/state.rs` (85), `crates/base/src/input/base/undo_manager.rs` (4), `crates/base/src/input/editor/display_map/display_map.rs` (3), `crates/base/src/input/editor/display_map/mod.rs` (2), `crates/base/src/input/editor/display_map/text_wrapper.rs` (23), `crates/base/src/input/editor/display_map/wrap_map.rs` (1), `crates/base/src/input/editor/indent.rs` (2), `crates/base/src/input/editor/search.rs` (3), `crates/base/src/input/mod.rs` (2), `crates/component/src/input/input.rs` (4), `crates/component/src/input/mod.rs` (1), `crates/component/src/input/overlay.rs` (1), `crates/component/src/input/state.rs` (3) |
| lists/scrolling (1) | `crates/component/src/message_scroller.rs` (1) |
| markdown parsing (4) | `crates/base/src/text/format/html.rs` (7), `crates/base/src/text/format/html5minify/mod.rs` (1), `crates/base/src/text/format/markdown.rs` (22), `crates/base/src/text/markdown_ext.rs` (2) |
| menus (2) | `crates/component/src/menu/context_menu.rs` (3), `crates/component/src/menu/popup_menu.rs` (4) |
| other (5) | `crates/base/Cargo.toml` (1), `crates/base/src/color_picker.rs` (1), `crates/base/src/global_state.rs` (2), `crates/base/src/positioner.rs` (1), `crates/base/src/resizable/resize_handle.rs` (5) |
| overlays (1) | `crates/base/src/tooltip.rs` (2) |
| selection (5) | `crates/base/src/text/selection.rs` (2), `crates/base/src/text/selection_adapter.rs` (3), `crates/base/src/text_boundary.rs` (2), `crates/base/src/text_selection.rs` (19), `crates/component/src/text/window_selection.rs` (3) |
| text view (Read) (12) | `crates/base/src/text/document.rs` (6), `crates/base/src/text/inline.rs` (31), `crates/base/src/text/inline_flow.rs` (35), `crates/base/src/text/mod.rs` (3), `crates/base/src/text/node.rs` (67), `crates/base/src/text/state.rs` (15), `crates/base/src/text/style.rs` (14), `crates/base/src/text/text_view.rs` (17), `crates/base/src/text/utils.rs` (2), `crates/component/src/text/compat.rs` (4), `crates/component/src/text/mod.rs` (2), `crates/component/src/text/style.rs` (2) |
| theme (1) | `crates/component/src/theme/color.rs` (3) |
| window chrome (6) | `crates/component/src/dialog/dialog.rs` (1), `crates/component/src/root.rs` (5), `crates/component/src/sheet.rs` (1), `crates/component/src/title_bar.rs` (4), `crates/component/src/window_border.rs` (2), `crates/component/src/window_ext.rs` (1) |

### Files that need no merge

| Class | Files |
|---|---|
| local-only (16) | `crates/base/src/font_presentation.rs`, `crates/base/src/input/attribution.rs`, `crates/base/src/input/base/marker_paint.rs`, `crates/base/src/input/base/row_copy_tests.rs`, `crates/base/src/input/bidi_geometry.rs`, `crates/base/src/input/clipboard.rs`, `crates/base/src/input/document_newlines.rs`, `crates/base/src/input/editor/display_map/projected_cache.rs`, `crates/base/src/input/projection.rs`, `crates/base/src/input/projection_layout.rs`, `crates/base/src/input/source_text.rs`, `crates/base/src/text/decorations.rs`, `crates/base/src/text/inline_geometry.rs`, `crates/base/src/text/link_pointer.rs`, `crates/base/src/text/render_model.rs`, `crates/base/src/text/table_wrap.rs` |
| upstream-unchanged (1) | `.rustfmt.toml` |
| clean-merge (10) | `crates/base/src/input/base/kind.rs`, `crates/base/src/input/editor/display_map/fold_map.rs`, `crates/base/src/input/editor/highlighting.rs`, `crates/base/src/input/editor/mod.rs`, `crates/base/src/lib.rs`, `crates/base/src/toast.rs`, `crates/component/src/button/button.rs`, `crates/component/src/input/editor.rs`, `crates/component/src/input/search.rs`, `crates/component/src/notification.rs` |

### Every Kit patch

`Alone` = the diff applies as is to pristine v1.0.0. `Seq` = it applies as is, in order, on v1.0.0 (failed ones skipped, so a failure cascades to later patches on the same lines). `Files` = 3-way classes of the stack's final versions of the files the patch touches (base `928c3eb7`, ours = whole stack, theirs = v1.0.0). `Fit` follows `Files`, not `Seq`.

| Patch | Subsystem | Alone | Seq | Files | Fit | Status |
|---|---|---|---|---|---|---|
| `0004-autoscroll-notify-participant.diff` ([body](0004.md)) | selection | no | no | conflict | merged upstream (PR #2948, `d2304b9063`) | `drop` |
| `0006-inline-code-mono-font-family.diff` ([body](0006.md)) | text view (Read) | no | no | conflict | merged upstream (PR #2949, `48336016a3`) | `drop` |
| `0007-input-crlf-cursor-boundaries.diff` | input/editor | no | no | conflict | merged upstream (PR #2986, `d88fc05205`) | `drop` |
| `0008-text-view-search-highlights.diff` | markdown parsing | no | no | conflict | conflict | `rebase` |
| `0009-text-view-original-source-copy.diff` ([body](0009.md)) | text view (Read) | no | no | conflict | conflict | `upstream-candidate` |
| `0010-input-source-projection.diff` | input/editor | no | no | clean-merge, conflict, local-only | conflict | `rebase` |
| `0011-input-projection-review.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0012-input-ime-geometry-refresh.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0013-input-exact-clipboard.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0014-input-target-active-vertical.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0015-input-native-attribution.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0016-text-inline-position-index.diff` | text view (Read) | no | no | conflict, local-only | conflict | `rebase` |
| `0017-projected-grapheme-boundaries.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0018-text-link-presentation.diff` | markdown parsing | no | no | conflict | conflict | `rebase` |
| `0019-text-selection-control-retention.diff` | selection | no | no | conflict | conflict | `rebase` |
| `0020-text-preparation-status.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0021-table-header-column-count.diff` | markdown parsing | no | no | conflict | merged upstream (PR #3365, `1269b7abc9`) | `drop` |
| `0022-table-overflow-affordances.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0023-table-persistent-overflow.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0023-utf8-ranges-source-click.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0024-document-end-space.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0024-table-content-wrapping.diff` | text view (Read) | no | no | conflict, local-only | conflict | `rebase` |
| `0025-external-link-markers.diff` ([body](0025.md)) | text view (Read) | no | no | conflict | conflict | `upstream-candidate` |
| `0026-popup-suppresses-tooltips.diff` ([body](0026.md)) | overlays | no | no | conflict | conflict | `upstream-candidate` |
| `0027-code-copy-content.diff` | markdown parsing | no | no | conflict | conflict | `rebase` |
| `0028-code-display-language.diff` ([body](0028.md)) | markdown parsing | no | no | conflict | conflict | `upstream-candidate` |
| `0029-link-hover-events.diff` ([body](0029.md)) | text view (Read) | no | no | conflict | conflict | `upstream-candidate` |
| `0030-missing-link-hover.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0031-prepared-text-scroll-position.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0032-editor-initial-highlighting.diff` | input/editor | no | no | clean-merge, conflict | conflict | `rebase` |
| `0033-prepared-code-languages.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0034-find-matching-mode.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0035-projection-color.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0036-editor-bidi-geometry.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0037-editor-layout-diagnostics.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0038-live-preview-stability.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0039-editor-bidi-selection-followup.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0040-projection-marker-policy.diff` | input/editor | no | no | local-only | local-only files | `keep-local` |
| `0041-projection-marker-paint.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0042-stable-mouse-release.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0042-text-link-tooltip-details.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0043-notification-timeout.diff` | overlays | yes | yes | clean-merge | applies on v1.0.0 | `keep-local` |
| `0043-raw-layout-scroll-anchor.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0044-presentation-anchor-boundary.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0045-editor-painted-row-boundaries.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0046-editor-document-newlines.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0047-editor-bidi-drag-anchor.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0048-editor-conceal-arrival-bias.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0049-editor-code-block-background.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0050-editor-cursor-follow-source-selection.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0051-editor-rtl-logical-wrap.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0052-editor-mouse-lease-release.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0053-text-large-documents-measure-visible.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0054-editor-row-metrics.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0055-editor-tall-rows.diff` | input/editor | no | no | clean-merge, conflict, local-only | conflict | `rebase` |
| `0056-editor-task-checkbox.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0057-editor-rtl-paragraphs.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0058-editor-rendered-blocks.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0059-editor-rtl-markers.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0060-editor-block-clip.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0061-editor-leading-bom.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0062-editor-edit-history.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0063-editor-block-press.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0064-reader-rtl-paragraphs.diff` | text view (Read) | no | no | conflict, local-only | conflict | `rebase` |
| `0065-editor-caret-margin-direction.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0066-reader-rtl-selection.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0067-editor-task-release.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0068-editor-painted-cursor.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0069-attribution-test-isolation.diff` | input/editor | no | no | local-only | local-only files | `keep-local` |
| `0070-text-link-click-after-selection.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0071-editor-task-release-dispatch.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0072-table-frame-cache.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0073-editor-top-line.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0074-text-shape-ahead-idle.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0075-pointer-gesture-cancellation.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0076-secondary-window-chrome.diff` | window chrome | no | no | conflict | conflict | `rebase` |
| `0077-retained-selection-cancellation-order.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0078-native-overlay-bounds.diff` | menus | no | no | clean-merge, conflict | conflict | `rebase` |
| `0080-text-zoom-anchor.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0081-input-exact-paste-in-command.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0082-input-shift-insert-paste.diff` | input/editor | yes | yes | conflict | conflict | `rebase` |
| `0083-input-paste-modes-and-context.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0084-link-tooltip-wrapping.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0085-editor-edit-anchor.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0086-editor-ime-settle.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0087-editor-grouped-source-edits.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0088-editor-typed-text-hook.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0089-projection-source-wrap-cache.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0090-incremental-projected-wrapping.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0091-defer-discarded-replacement-projection.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0092-reuse-projected-source-boundaries.diff` | input/editor | no | no | local-only | local-only files | `keep-local` |
| `0094-visible-projection-style-sweep.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0095-cached-text-selection-registration.diff` ([body](0095.md)) | selection | no | no | conflict | conflict | `upstream-candidate` |
| `0096-emoji-font-presentation.diff` ([body](0096.md)) | input/editor | no | no | clean-merge, conflict, local-only | conflict | `upstream-candidate` |
| `0097-scrollable-document-opening-space.diff` ([body](0097.md)) | text view (Read) | no | no | conflict | conflict | `upstream-candidate` |
| `0098-protect-generated-formatting.diff` | other | yes | yes | upstream-unchanged | applies on v1.0.0 | `keep-local` |
| `0099-input-ctrl-insert-copy.diff` | input/editor | yes | yes | conflict | conflict | `rebase` |
| `0100-highlighter-semantic-spans.diff` ([body](0100.md)) | highlighter | no | no | conflict | conflict | `upstream-candidate` |
| `0102-read-table-copy-menu.diff` | markdown parsing | no | no | conflict | conflict | `rebase` |
| `0103-projected-hanging-indent.diff` ([body](0103.md)) | input/editor | no | no | conflict, local-only | conflict | `upstream-candidate` |
| `0104-editor-focus-typewriter.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0105-editor-block-double-click.diff` ([body](0105.md)) | input/editor | no | no | conflict | conflict | `upstream-candidate` |
| `0106-input-caret-visual-edge.diff` ([body](0106.md)) | input/editor | no | no | conflict | conflict | `upstream-candidate` |
| `0107-message-scroller-anchors.diff` ([body](0107.md)) | lists/scrolling | no | no | conflict | conflict | `upstream-candidate` |
| `0108-input-native-range-rope-index.diff` ([body](0108.md)) | input/editor | no | no | conflict | conflict | `upstream-candidate` |
| `0109-color-picker-rgb-rounding.diff` | theme | no | no | conflict | conflict | `rebase` |
| `0110-text-root-list-indent.diff` ([body](0110.md)) | text view (Read) | no | no | conflict | conflict | `upstream-candidate` |
| `0111-read-copy-snapshots.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0112-editor-task-accessibility.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0113-read-object-presses.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0114-reader-link-first-click.diff` | text view (Read) | no | no | conflict, local-only | conflict | `rebase` |
| `0115-edited-block-layout-cost.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0116-one-mib-live-preview.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0117-projected-hit-local-line.diff` | input/editor | no | no | local-only | local-only files | `keep-local` |
| `0118-input-rope-revisions.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0119-writing-mode-visible-anchor.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0120-dialog-selection-fixture.diff` | selection | yes | yes | conflict | conflict | `rebase` |
| `0121-editor-block-exact-double-click.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0122-editor-narrow-container-gutters.diff` ([body](0122.md)) | input/editor | no | no | conflict, local-only | conflict | `upstream-candidate` |
| `0123-editor-find-landing-anchor.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0124-input-stable-layout-notifications.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0125-markdown-inline-text-parsers.diff` | markdown parsing | no | no | conflict | conflict | `rebase` |
| `0126-editor-batch-folding.diff` | input/editor | no | no | clean-merge, conflict | conflict | `rebase` |
| `0127-editor-retain-source-shapes.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0128-editor-ascii-bidi-fast-path.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0129-editor-visible-ascii-paint.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0130-editor-external-search-presentation.diff` ([body](0130.md)) | input/editor | no | no | clean-merge, conflict | conflict | `upstream-candidate` |
| `0131-worker-find-results.diff` ([body](0131.md)) | input/editor | no | no | conflict | conflict | `upstream-candidate` |
| `0132-title-bar-forced-client-controls.diff` | window chrome | no | no | conflict | conflict | `rebase` |
| `0133-split-button-joined-halves.diff` | buttons | no | no | clean-merge, conflict | conflict | `rebase` |
| `0134-editor-scroll-settled.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0135-editor-long-ascii-caret-bisect.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0136-editor-clamped-top-anchor.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0137-editor-stream-unwrapped-bulk-rows.diff` ([body](0137.md)) | input/editor | no | no | conflict | conflict | `upstream-candidate` |
| `0138-editor-grouped-edit-rope-boundaries.diff` ([body](0138.md)) | input/editor | no | no | conflict | conflict | `upstream-candidate` |
| `0139-editor-stream-bulk-row-tree.diff` ([body](0139.md)) | input/editor | no | no | conflict | conflict | `upstream-candidate` |
| `0140-highlighter-snapshot-identity.diff` | highlighter | no | no | conflict | conflict | `rebase` |
| `0141-highlighter-background-retirement.diff` | highlighter | no | no | conflict | conflict | `rebase` |
| `0142-highlighter-post-debounce-snapshots.diff` | highlighter | no | no | conflict | conflict | `rebase` |
| `0143-editor-full-row-string-copy.diff` ([body](0143.md)) | input/editor | no | no | conflict, local-only | conflict | `upstream-candidate` |
| `0144-highlighter-abandoned-output-retirement.diff` ([body](0144.md)) | highlighter | no | no | conflict | conflict | `upstream-candidate` |
| `0145-highlighter-published-retirement.diff` ([body](0145.md)) | highlighter | no | no | conflict | conflict | `upstream-candidate` |
| `0146-nonowning-focused-input.diff` ([body](0146.md)) | input/editor | no | no | conflict | conflict | `upstream-candidate` |
| `0147-bidi-boundary-search.diff` | input/editor | no | no | local-only | local-only files | `keep-local` |
| `0148-source-row-layout-reuse.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0149-text-markdown-parse-long-documents-in-chunks.diff` | markdown parsing | no | no | conflict | conflict | `rebase` |
| `0150-editor-fallback-frame-anchor.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0151-text-secondary-press.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0152-code-block-header-only-with-label.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0153-text-heading-color.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0154-editor-task-check-animation.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0155-text-decoration-slots.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0156-editor-one-pass-source-wrap.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0157-context-menu-release-with-window.diff` | menus | no | no | conflict | conflict | `rebase` |
| `0158-editor-borrowed-paragraph-direction.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0159-popup-ui-viewport-clamp.diff` | menus | no | no | conflict | conflict | `rebase` |
| `0160-hr-ornament.diff` | text view (Read) | no | no | conflict, local-only | conflict | `rebase` |
| `0161-italic-colour-slot.diff` | text view (Read) | no | no | conflict, local-only | conflict | `rebase` |
| `0162-markdown-html-breaks.diff` | markdown parsing | no | no | conflict | conflict | `rebase` |
| `0163-text-render-model-html.diff` | text view (Read) | no | no | conflict, local-only | conflict | `rebase` |
| `0164-markdown-ordered-start-code-spans.diff` | markdown parsing | no | no | conflict, local-only | conflict | `rebase` |
| `0165-markdown-loose-lists.diff` | markdown parsing | no | no | conflict, local-only | conflict | `rebase` |
| `0166-markdown-inline-html-marks.diff` | markdown parsing | no | no | conflict, local-only | conflict | `rebase` |
| `0167-html-tables-pre-colour.diff` | markdown parsing | no | no | conflict, local-only | conflict | `rebase` |
| `0168-markdown-html-text-indented-code-alt.diff` | markdown parsing | no | no | conflict, local-only | conflict | `rebase` |
| `0169-editor-keyboard-selection-scroll.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0170-markdown-conformance-tail.diff` | markdown parsing | no | no | conflict, local-only | conflict | `rebase` |
| `0171-editor-frame-latency-and-windowed-ascii.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0172-reuse-printable-ascii-rows-after-edits.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0173-list-marker-slot.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0174-blockquote-lead-mark.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0175-formatting-mark-slot.diff` | input/editor | no | no | local-only | local-only files | `keep-local` |
| `0176-task-box-slot.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0177-tag-pill-slot.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0179-paint-fixed-quote-lead-mark.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0180-text-view-wait-for-preparation.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0181-editor-line-adornments.diff` | input/editor | no | no | conflict | conflict | `rebase` |
| `0182-reading-density.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0183-code-block-controls.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0184-markdown-html-guard-without-lowercase-copy.diff` | markdown parsing | no | no | conflict | conflict | `rebase` |
| `0185-live-preview-typing-perf.diff` | input/editor | no | no | conflict, local-only | conflict | `rebase` |
| `0186-popup-element-item-shrink.diff` | menus | no | no | conflict | conflict | `rebase` |
| `0187-blockquote-copy-paragraphs.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0188-text-link-tooltip-opt-out.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |
| `0189-linux-csd-resize-zones.diff` | window chrome | no | no | conflict | conflict | `rebase` |
| `0190-text-view-spell-underlines.diff` | markdown parsing | no | no | conflict | conflict | `rebase` |
| `0191-text-view-source-press.diff` | text view (Read) | no | no | conflict | conflict | `rebase` |

### GPUI core and platform patches

4 of 15 apply to the GPUI 0.3.0 crates without edits; 11 do not. Each is applied in manifest order, a failed one skipped.

| Patch | 0.3.3 | GPUI 0.3.0 crate | 0.3.0 | Reason |
|---|---|---|---|---|
| `gpui-pre-windows/0001-directx-atlas-upload.diff` | yes | `gpui_renderer_d3d11` | **fails** | patch failed: src/directx_atlas.rs:3 |
| `gpui-pre-windows/0002-external-data-drops.diff` | yes | `gpui_platform_windows` | **fails** | missing in 0.3.0: `src/gpui_windows.rs`; src/gpui_windows.rs: No such file or directory |
| `gpui-pre-apple/0001-shared-background-metal-pipelines.diff` | yes | `gpui_platform_apple` | **fails** | patch failed: src/metal_renderer.rs:23 |
| `gpui-pre-apple/0002-background-metal-device-creation.diff` | yes | `gpui_platform_apple` | **fails** | patch failed: src/metal_renderer.rs:126 |
| `gpui-pre-macos/0001-skip-tab-group-without-tabbing.diff` | yes | `gpui_platform_macos` | **fails** | patch failed: src/window.rs:586 |
| `gpui-pre-macos/0002-prepare-metal-pipelines-at-startup.diff` | yes | `gpui_platform_macos` | applies | — |
| `gpui-pre-macos/0003-external-data-drops.diff` | yes | `gpui_platform_macos` | **fails** | patch failed: src/window.rs:25 |
| `gpui-pre-macos/0004-defer-startup-platform-init.diff` | yes | `gpui_platform_macos` | **fails** | patch failed: src/keyboard.rs:1 |
| `gpui-pre/0001-copy-shaped-glyphs.diff` | yes | `gpui` | applies | — |
| `gpui-pre/0002-external-data-drops.diff` | yes | `gpui` | **fails** | patch failed: src/interactive.rs:1 |
| `gpui-pre/0003-window-ui-scale.diff` | yes | `gpui` | **fails** | patch failed: src/window.rs:1191 |
| `gpui-pre-linux/0001-external-data-drops.diff` | yes | `gpui_platform_linux` | **fails** | patch failed: src/linux.rs:1 |
| `gpui-pre-linux/0002-wayland-client-inset-window-geometry.diff` | yes | `gpui_platform_linux` | applies | — |
| `gpui-pre-linux/0003-x11-frame-after-input.diff` | yes | `gpui_platform_linux` | **fails** | patch failed: src/linux/x11/client.rs:566 |
| `gpui-pre-linux/0004-wayland-ignore-keyboard-events-before-keymap.diff` | yes | `gpui_platform_linux` | applies | — |

| API in GPUI 0.3.0 | Where | Present |
|---|---|---|
| Window::set_ui_scale (0003-window-ui-scale) | `gpui/src/window.rs` | no |
| ExternalData payload (0002-external-data-drops) | `gpui/src/interactive.rs` | no |
| FileDropEvent::DataEntered | `gpui/src/interactive.rs` | no |
| FileDropEvent::DataSubmit | `gpui/src/interactive.rs` | no |
| Wayland keyboard handler unwraps keymap_state (#3904 crash cause) | `gpui_platform_linux/src/linux/wayland/client.rs` | yes |

| GPUI 0.3.0 archive | sha256 |
|---|---|
| `gpui-0.3.0.crate` | `92c8921628e3982138048a3f759d156040a440ca299c99977a8472e4c311035c` |
| `gpui_platform_apple-0.3.0.crate` | `40c66e5c761edd470af0006b280667165bc660767e4baf1f426eed6315ee7c52` |
| `gpui_platform_linux-0.3.0.crate` | `661f1ddbc3dd778f083f4bdffc931dfc13ad02c6d4c1b6b434c4b85dbcf12f51` |
| `gpui_platform_macos-0.3.0.crate` | `c824aeadb7d718d6407c7cb61912844a89e948085419446b641af737657d3afd` |
| `gpui_platform_windows-0.3.0.crate` | `95287a8a84146797f782a341fabb59650cb433cb24c5b02711406c3a5b30b700` |
| `gpui_renderer_d3d11-0.3.0.crate` | `45d177a9bb51b2ce8ec40209b89bee463d9571e4cb6844546ee8455512e07447` |
<!-- audit:end -->
