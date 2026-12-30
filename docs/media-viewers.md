# Read-only media viewers

Video files (`mp4`, `webm`, `mov`, `m4v`, `mkv`, `avi`) and local Markdown
embeds show their filename, size, duration when available, and **Open with default
app**. A background probe reads bounded container metadata for MP4, MOV, M4V,
WebM and MKV, using the same timing parser as Feedback. The player action
remains available for files with missing or unsupported timing. It uses the
vault-checked file action and the OS default file association.

On Linux, standalone MP4, AVI, and MKV files and local embeds of those formats
in Markdown Read mode offer full-length in-app playback with **Play**,
**Pause** / **Resume**, and **Stop** (#3477, #3478, #3479, #3480).
Starting an embed stops the previously active embed. Scrolling an embed out
of view or navigating away stops it, and returning requires another explicit
Play. Explicit Play starts FFmpeg from PATH with a container-specific
demuxer whitelist (`mov`, `avi`, `matroska`) to decode the first playable video
stream at 30 frames per second, skipping obsolete frames when a newer frame is
ready. File playback uses the native display size up to a 3840-pixel long edge.
The player sends the primary audio track
through the existing rodio/CPAL output path (Symphonia for MP4, host FFmpeg PCM
for AVI and MKV), synchronized by a shared playback clock with bounded decode
queues and per-frame stall timeouts. Clips without an audio track show **No
audio track** and play silently. Stop or leaving the viewer cancels all audio
and video playback. When FFmpeg is unavailable or cannot decode the clip, the
card shows an error and still offers **Open with default app**. Okilum invokes
the separately installed executable, whose license depends on the host build.
This adds no bundled decoder.

On macOS, standalone MP4, MOV and M4V files and local embeds of those formats
in Markdown Read mode offer the same **Play**, **Pause** / **Resume** and
**Stop** controls (#3568). Explicit Play opens the file with the system
AVFoundation player (`AVPlayer`), which decodes whatever the OS supports
(H.264, HEVC, AAC, ALAC), plays the sound through CoreAudio and owns the A/V
clock. An `AVPlayerItemVideoOutput` delivers BGRA frames, which are
letterboxed into a 960 × 540 frame (480 × 270 points) at up to 24 frames per
second and painted as ordinary GPUI images, like the Linux frames; no core
GPUI patch and no bundled library is involved. The embed, scroll-out and
navigation rules above apply unchanged. Clips without an audio track show
**No audio track**; a file macOS cannot decode shows its error next to **Open
with default app**. WebM, MKV and AVI keep the card on macOS.

The video acceptance fixtures are synthetic solid-color clips. They exercise
MP4 and MOV embeds and a WebM file opened through Quick Open.

HEIC/HEIF files and local embeds decode in a bounded child process with the
platform's codec: libheif in the Linux AppImage or from PATH (#2984), macOS
`sips`/ImageIO, and Windows WIC when Microsoft's HEIF and HEVC Store
extensions are installed (#2177). A missing decoder is named in the viewer.
See [HEIC/HEIF previews](linux-heic-viewer.md) for limits, packaging and the
separate open broader-HEIF scope (#2177).

Public synthetic JPEG/BMP and virtual-log examples live in
`crates/okilum-core/tests/fixtures/viewers/`. The image examples cover baseline
and progressive JPEG, EXIF orientation 6 and 24-bit BMP. The `.okilog` sample
selects two relative log sources without a clock-dependent time window. Open
its definition and press **Start**; expect four interleaved records. These
fixtures also seed the QA vault showcase. They contain no private data.

Image file previews show the image and its type, size and modification time
without the generic file icon and repeated extension above it (#2983). The
generic file card remains the fallback for files without a dedicated viewer;
unreadable images retain the image viewer's explicit error message.

Delivery and native evidence are recorded in issues #2687 and #2689. A passing
unit test or a merge does not by itself certify native beta behavior.

MP3 and WAV files and local embeds use the same streaming rodio 0.21.1 /
Symphonia 0.5.5 decoder and CPAL output (ALSA/CoreAudio/WASAPI). Only MP3 and
PCM/WAV features are enabled. Play/Pause, seek, volume and replay share the
same sink implementation. The output device opens on Play, never on selection;
closing the view disconnects its command channel and releases output. The Linux
AppImage includes libasound.so.2 as a startup fallback. Its launcher prefers an
installed native ALSA loader so the host's PipeWire/Pulse plugins retain their
matching ABI and plugin directory; device configuration remains native. The
fallback alone cannot provide a missing system audio stack. Decoder
and device errors are visible and can be retried. Seek replaces the source on
the worker rather than waiting for a potentially disconnected output callback.
Audio samples are synthetic three-second tones, not external recordings.

JSON Canvas 1.0 opens as a native read-only scene with text, file, link and group
cards, directed edges and labels. File paths name exact vault-root identities;
the background scene loader checks each distinct file against the canonical
vault root, independently of a still-loading note inventory. Note navigation
retains heading/block intent through the ordinary Reader navigation handler.
Missing, outside-vault and unsupported targets stay visible with disabled actions. Link cards open only http(s)
on explicit activation. Group background images are identified but not previewed.

Fit to content, zoom buttons, Ctrl/Cmd + wheel and pinch control zoom. Ordinary
scroll and middle-button dragging pan. Offscreen cards are culled. Loading and
validation run off the UI thread with an 8 MiB source limit, at most 4000 cards
and 8000 edges, unique IDs and finite positive bounded geometry. Broken edge
references stay visible as a warning. Replacing/deleting a selected Canvas
uses the existing directory watcher and never leaves an editable source view.

Hosted native source checks are available in `viewers-native.yml` on
`viewers-native/**` refs or workflow dispatch. They execute decoder/mixer controls,
shipping image decoding, Reader dispatch, Canvas input/navigation and core fixture
tests on Windows and macOS. These complement the required exact-HEAD gh-check;
installed beta playback and visual evidence are recorded separately in issues
#2687–#2690.
