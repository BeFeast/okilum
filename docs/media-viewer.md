# Media viewer

Design proposal for [#3613](https://git.oklabs.uk/BeFeast/okilum/issues/3613). Product owner approval is required before implementation. The six mockups use the same 1366 × 768 reader window in both themes. This proposal covers the dedicated file viewer. Markdown embeds keep their existing layout and playback lifecycle.

## Layout and controls

- Keep the reader's note header, sidebar, and theme tokens. Show the filename once in the header. Use a compact external-link icon there with the tooltip and accessible name “Open with default app”. It opens the checked local file only on activation and is available through header overflow in narrow panes.
- Video opens paused and requests a poster as soon as the file is selected. The stage uses the pane width and available height, accounting for the header and metadata. Apply source rotation before sizing. Contain the whole frame, width first for landscape where height permits and height first for portrait. For portrait, center the picture over a dimmed, blurred copy of the poster. Keep the backdrop static throughout playback. Use a neutral stage while the poster is pending or unavailable. Keep a centered Play affordance on the paused poster.
- Video controls overlay the lower edge. The seek rail has elapsed fill, a thumb, and a timestamped hover thumbnail. Clamp the thumbnail popover to the stage and leave the current playhead unchanged until click or drag release. Below the rail, show Play/Pause and elapsed / total on the left. Put Mute, volume, speed (default 1×), Loop (default off), and Fullscreen on the right. Loop repeats the current file. Fullscreen uses the same player and restores pane focus on exit.
- Reveal the overlay on pointer movement, keyboard interaction, or control focus. Hide it on the initial paused poster and after 2 seconds of inactivity during playback. Keep it visible during scrubbing, thumb hover, an open control menu, or control keyboard focus. Keep it visible after pausing once playback has started. Hidden controls must not intercept pointer input.
- Audio keeps an always-visible transport with a large Play/Pause button, elapsed / total, Mute, volume, and Loop. Use one peak lane for mono and aligned L/R lanes for stereo. A vertical playhead and played tint identify progress without relying on color alone. Click or drag in either lane to seek the same file time. Show a time ruler and put the metadata immediately below the player. While peaks load, keep the timeline and transport available when duration is known.
- Report an unreadable file, unsupported codec, or missing audio output in context. Disable only unavailable controls. Preserve the external-open action for an existing, checked file. Use icon tooltips and visible focus across both themes.

## Keyboard and metadata

| Key | Action with the viewer focused |
| --- | --- |
| Space | Play / pause |
| Left / Right | Seek −5 / +5 seconds, clamped to the file |
| F | Toggle video fullscreen |
| Esc | Exit video fullscreen when active |
| M | Mute / restore previous volume |

Do not intercept keys in text entry, menus, or elsewhere in the reader. Tab reaches the header action and transport. A focused timeline or volume control keeps its own accessibility keyboard behavior. The UI uses the app's existing English labels.

- Video example · `1.9 MB · 1080×1920 · H.264 · 0:10`. Report display dimensions after rotation, independent of window size.
- WAV example · `48 kHz · 24-bit · Stereo (2 ch) · 0:49 · 13.5 MB`. Bit depth is source precision when available. Report channel count and use Mono / Stereo only for the corresponding layouts.
- Format elapsed and duration as `M:SS` or `H:MM:SS`. Use compact `B`, `KB`, `MB`, and `GB` labels with 1024-based scaling to match the requested size example. Omit unknown metadata fields and show an em dash for an unknown total. Never infer source precision from decoder output or show pending probe fields as zeros.

## GPUI implementation sketch

- Use `reader_files.rs` for the dedicated file-viewer entry point and `reader_viewer_chrome.rs` for the header action. Reuse checked path resolution and the existing default-app dispatch. `reader_media.rs` already probes byte length and duration in the background. Extend that probe with stream metadata and poster requests, keyed by file identity and revision.
- `reader_media/playback.rs` already manages playback sessions, bounded BGRA `RenderImage` delivery, and Play/Pause/Stop. `playback/macos.rs` uses AVFoundation for video and audio. `playback/linux.rs` uses FFmpeg for frames and rodio/CPAL for audio with an A/V clock. Replace the dedicated viewer's fixed, pre-letterboxed 480 × 270 frame with aspect-preserving output sized for the stage. Extend the backend contract with position/seek, volume/mute, speed, and loop. Keep A/V synchronized on seek, rate change, and repeat.
- Extract a poster and small scrub thumbnails on background workers independent of the playback clock. Use AVFoundation image generation on macOS and the existing checked local FFmpeg input path on Linux. Coalesce hover requests, cap memory and decode size, and drop results for closed or replaced files. Reuse the paused poster as the backdrop source. Use an absolute GPUI control layer and a cancellable inactivity timer. No GPUI core patch is planned.
- `reader_audio.rs` already has a decoder, worker-backed transport, seek, volume/mute, keyboard handling, and an active-player coordinator. Reuse those and stream a bounded peak-envelope decode in a separate job. Draw per-channel min/max peaks with GPUI and clip the played tint at the current position. Read WAV metadata from the source stream. For multi-channel audio beyond stereo, show the channel count and start with a combined peak envelope.
- Windows currently has external-only video and needs an inline backend for parity. Evaluate Media Foundation for the initial MP4/H.264 path against the same command and snapshot contract. Audio continues to use rodio/CPAL. Codec support and native fullscreen/window chrome may differ by OS. The in-pane layout and key map are shared.

## Acceptance

1. Add native `scripts/verify` scenarios for landscape transport, rotated portrait poster, and stereo WAV waveform. Use synthetic fixtures with visible timestamp/frame changes and known audio peaks. Run against the base before the change and confirm a visible assertion fails. Run the same scenarios after implementation in both themes.
2. Video checks cover the first poster before Play, full-height portrait without cropping, thumbnail preview without seeking, click seek, Space and arrow seek, M, speed, Loop through EOF, and F/Esc. Cover overlay hide after inactivity and reveal on mouse or keyboard, with a hold while scrubbing or focused. Use screenshot assertions and record results and PNGs. Audio checks cover both lanes, played tint and playhead movement, seek while paused and playing, keyboard seek, mute/restore, and repeat. Confirm header icon and metadata without a repeated title or full-width open button.
3. Verify real usage with installed builds on M4 and idunn. Open the owner's WAV and portrait MP4 locally, demonstrate scrub and playback, and capture installed-build screenshots for each file on each host. Record OS, installed build and commit, and attach screenshots privately. Check the same viewer on Windows when a Windows desktop is available and record the backend and codec tested.
