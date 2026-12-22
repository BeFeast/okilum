//! In-app video playback shared by the platform backends: Play, Pause /
//! Resume and Stop, one active Markdown embed, and BGRA frames painted as
//! ordinary GPUI images (no surface or core GPUI patch).
//!
//! Linux decodes with FFmpeg and plays audio through rodio/CPAL
//! (`playback/linux.rs`); macOS uses the system AVFoundation player, which
//! owns audio output and the A/V clock (`playback/macos.rs`).
use super::*;
use async_channel::{Sender, TrySendError};
use gpui_component::{
    button::ButtonCustomVariant,
    menu::{DropdownMenu as _, PopupMenuItem},
    slider::{Slider, SliderEvent, SliderState},
    Icon,
};
use okilum_shell_kit::lucide;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Instant,
};

#[cfg(target_os = "linux")]
#[path = "playback/linux.rs"]
mod backend;
#[cfg(target_os = "macos")]
#[path = "playback/macos.rs"]
mod backend;
#[cfg(windows)]
#[path = "playback/windows.rs"]
mod backend;
#[cfg(any(target_os = "linux", windows))]
#[path = "playback/mp4_audio.rs"]
mod mp4_audio;

actions!(reader_media, [ExitVideoFullscreen]);

const FULLSCREEN_CONTEXT: &str = "VideoFullscreen";

fn overlay_button(id: &'static str, cx: &App) -> Button {
    let white = gpui::white();
    Button::new(id).custom(
        ButtonCustomVariant::new(cx)
            .foreground(white)
            .hover(white.opacity(0.14))
            .active(white.opacity(0.22)),
    )
}

pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys([gpui::key_binding(
        "escape",
        ExitVideoFullscreen,
        Some(FULLSCREEN_CONTEXT),
    )]);
}

#[cfg(all(target_os = "macos", feature = "test-support"))]
pub use backend::check_macos_paused_video_start;

/// Logical size of the inline picture; frames are letterboxed into it.
const WIDTH: u32 = 480;
const HEIGHT: u32 = 270;

pub(super) fn supports_path(path: &Path) -> bool {
    backend::supports_path(path)
}

#[cfg_attr(not(windows), allow(dead_code))]
enum FrameSend {
    Sent,
    Full,
    Closed,
}

/// Hands one BGRA frame (GPUI's `RenderImage` byte order) to the UI thread.
fn send_frame_to_ui_checked(
    ui_tx: &Sender<UiEvent>,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
) -> FrameSend {
    let buffer =
        image::RgbaImage::from_raw(width, height, pixels).expect("raw BGRA frame has exact length");
    let frame = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
    match ui_tx.try_send(UiEvent::Frame(frame)) {
        Ok(()) => FrameSend::Sent,
        Err(TrySendError::Full(_)) => FrameSend::Full,
        Err(TrySendError::Closed(_)) => FrameSend::Closed,
    }
}

/// Hands one BGRA frame (GPUI's `RenderImage` byte order) to the UI thread.
/// Returns false once the UI side has gone away.
#[cfg_attr(windows, allow(dead_code))]
fn send_frame_to_ui(ui_tx: &Sender<UiEvent>, width: u32, height: u32, pixels: Vec<u8>) -> bool {
    !matches!(
        send_frame_to_ui_checked(ui_tx, width, height, pixels),
        FrameSend::Closed
    )
}

fn clamp_position(position: Duration, duration: Option<Duration>) -> Duration {
    duration.map_or(position, |limit| position.min(limit))
}

pub(super) fn player(
    root: &Path,
    relative: &str,
    mode: VideoMode,
    details: &VideoDetails,
    window: &mut Window,
    cx: &mut App,
) -> Entity<VideoPlayer> {
    window.use_keyed_state(
        SharedString::from(format!(
            "video-playback:{mode:?}:{}:{relative}",
            root.display()
        )),
        cx,
        |window, cx| {
            cx.on_release_in(window, |this: &mut VideoPlayer, window, _| {
                this.stop(window);
                if this
                    .controls
                    .as_ref()
                    .is_some_and(|controls| controls.owns_fullscreen)
                    && window.is_fullscreen()
                {
                    window.toggle_fullscreen();
                }
                for image in [
                    this.poster.take().map(|poster| poster.image),
                    this.backdrop.take(),
                    this.controls
                        .as_mut()
                        .and_then(|controls| controls.thumbnail.take().map(|(_, image)| image)),
                ]
                .into_iter()
                .flatten()
                {
                    let _ = window.drop_image(image);
                }
            })
            .detach();
            VideoPlayer {
                root: root.to_owned(),
                relative: relative.to_owned(),
                inline: matches!(mode, VideoMode::Embed { .. }),
                file_details: (mode == VideoMode::File)
                    .then_some((details.bytes, details.duration)),
                controls: (mode == VideoMode::File).then(|| VideoControls::new(window, cx)),
                poster: None,
                backdrop: None,
                _poster_task: (mode == VideoMode::File).then(|| {
                    let root = root.to_owned();
                    let relative = relative.to_owned();
                    let worker = cx.background_executor().spawn(async move {
                        let poster = backend::poster(&root, &relative)?;
                        let backdrop = poster.backdrop();
                        Ok::<_, anyhow::Error>((poster, backdrop))
                    });
                    cx.spawn(async move |this, cx| {
                        let result = worker.await;
                        let _ = this.update(cx, |this: &mut VideoPlayer, cx| {
                            match result {
                                Ok((poster, backdrop)) => {
                                    this.poster = Some(poster);
                                    this.backdrop = backdrop;
                                }
                                Err(error) if this.state == PlaybackState::Idle => {
                                    this.error = Some(error.to_string());
                                }
                                Err(_) => {}
                            }
                            cx.notify();
                        });
                    })
                }),
                session: None,
                task: None,
                state: PlaybackState::Idle,
                start_playing: false,
                audio_state: None,
                frame: None,
                error: None,
            }
        },
    )
}

const POSTER_LIMIT: u32 = 960;

/// Longest edge for decoded playback frames. The poster stays capped at
/// `POSTER_LIMIT` for a cheap preview, but playback must not reuse that cap:
/// a 1080p/4K source decoded at 960px is visibly upscaled in the file pane
/// and in fullscreen (#3717). Native up to 4K keeps fullscreen sharp while
/// bounding one BGRA frame to about 33 MiB.
const PLAYBACK_FRAME_LIMIT: u32 = 3840;

fn bounded_native_frame_size((width, height): (u32, u32)) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (width, height);
    }
    let scale = (f64::from(PLAYBACK_FRAME_LIMIT) / f64::from(width.max(height))).min(1.);
    let even = |value: u32| {
        let scaled = ((f64::from(value) * scale).floor() as u32).max(2);
        scaled - scaled % 2
    };
    (even(width), even(height))
}

/// The window's display in device pixels, for the size fullscreen can reach.
#[cfg(target_os = "linux")]
fn display_pixels(window: &Window, cx: &App) -> Option<(u32, u32)> {
    let size = window.display(cx)?.bounds().size;
    let scale = display_scale(
        cx.compositor_name(),
        window.scale_factor() / window.ui_scale(),
    );
    let pixels = |length: Pixels| (f32::from(length) * scale).round() as u32;
    Some((pixels(size.width), pixels(size.height)))
}

/// The scale the platform divided the display bounds by. Wayland uses the
/// output's integer scale, the window's fractional scale rounded up; X11 uses
/// the window's scale itself.
#[cfg(target_os = "linux")]
fn display_scale(compositor: &str, window_scale: f32) -> f32 {
    if compositor == "Wayland" {
        window_scale.ceil()
    } else {
        window_scale
    }
}

/// `size` scaled down to fit the display, never up.
#[cfg(target_os = "linux")]
fn fit_display((width, height): (u32, u32), display: Option<(u32, u32)>) -> (u32, u32) {
    let Some((display_width, display_height)) = display.filter(|(w, h)| *w > 0 && *h > 0) else {
        return (width, height);
    };
    let scale = (f64::from(display_width) / f64::from(width))
        .min(f64::from(display_height) / f64::from(height));
    if scale >= 1. {
        return (width, height);
    }
    let even = |value: u32| ((f64::from(value) * scale / 2.).round() as u32 * 2).max(2);
    (even(width), even(height))
}

fn codec_label(name: &str) -> String {
    match name {
        "h264" | "avc1" => "H.264".into(),
        "hevc" | "hvc1" | "hev1" => "HEVC".into(),
        "mpeg4" | "mp4v" => "MPEG-4".into(),
        name => name.to_ascii_uppercase(),
    }
}

pub(super) fn preview_frame(root: &Path, relative: &str) -> anyhow::Result<Arc<RenderImage>> {
    backend::poster(root, relative).map(|poster| poster.image)
}

struct Poster {
    #[cfg(target_os = "linux")]
    frame_rate: backend::FrameRate,
    /// Set when the clip is too heavy for the CPU; the turn it needs.
    #[cfg(target_os = "linux")]
    gpu_turn: Option<backend::Turn>,
    image: Arc<RenderImage>,
    display_size: Option<(u32, u32)>,
    codec: Option<String>,
}

impl Poster {
    fn new(
        pixels: image::RgbaImage,
        display_size: Option<(u32, u32)>,
        codec: Option<String>,
    ) -> Self {
        Self {
            #[cfg(target_os = "linux")]
            frame_rate: backend::FrameRate::default(),
            #[cfg(target_os = "linux")]
            gpu_turn: None,
            image: Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])),
            display_size,
            codec,
        }
    }

    fn frame_size(&self) -> (u32, u32) {
        let size = self.image.size(0);
        (size.width.0 as u32, size.height.0 as u32)
    }

    fn playback_frame_size(&self) -> (u32, u32) {
        self.display_size
            .map_or_else(|| self.frame_size(), bounded_native_frame_size)
    }

    fn backdrop(&self) -> Option<Arc<RenderImage>> {
        let (width, height) = self.frame_size();
        if width >= height {
            return None;
        }
        let bytes = self.image.as_bytes(0)?;
        let frame = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(width, height, bytes)?;
        let small = image::imageops::resize(&frame, 48, 48, image::imageops::FilterType::Triangle);
        let mut blurred = image::imageops::blur(&small, 4.);
        for pixel in blurred.pixels_mut() {
            for channel in &mut pixel.0[..3] {
                *channel = (*channel as f32 * 0.42) as u8;
            }
        }
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(blurred)])))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaybackState {
    Idle,
    Starting,
    Playing,
    Paused,
    Ended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AudioState {
    Available,
    NoAudioTrack,
    /// The Linux or Windows backend could not start audio playback.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    OutputUnavailable,
}

enum PlayerCommand {
    Pause,
    Resume,
    Stop,
    Volume(f32),
}

struct SessionHandle {
    cmd_tx: mpsc::Sender<PlayerCommand>,
    stopped: Arc<AtomicBool>,
    worker: thread::JoinHandle<()>,
}

#[derive(Clone)]
struct SessionOptions {
    #[cfg(target_os = "linux")]
    frame_rate: Option<backend::FrameRate>,
    #[cfg(target_os = "linux")]
    gpu_turn: Option<backend::Turn>,
    frame_size: Option<(u32, u32)>,
    #[cfg_attr(not(windows), allow(dead_code))]
    duration: Option<Duration>,
    from: Duration,
    playing: bool,
    rate: f32,
    volume: f32,
    #[cfg_attr(not(windows), allow(dead_code))]
    frame_in_flight: Arc<AtomicBool>,
}

struct VideoControls {
    focus: FocusHandle,
    transport_focus: FocusHandle,
    rail_focus: FocusHandle,
    volume_focus: FocusHandle,
    volume_slider: Entity<SliderState>,
    menu_open: bool,
    rail_bounds: Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    position: Duration,
    volume: f32,
    muted: bool,
    rate: f32,
    looping: bool,
    fullscreen: bool,
    owns_fullscreen: bool,
    visible: bool,
    seen_playback: bool,
    last_input: Instant,
    hide: Option<Task<()>>,
    scrubbing: Option<f32>,
    hovering: Option<f32>,
    thumbnail: Option<(u64, Arc<RenderImage>)>,
    thumbnail_job: Option<Task<()>>,
    thumbnail_requested: Option<u64>,
}

impl VideoControls {
    fn new(window: &mut Window, cx: &mut Context<VideoPlayer>) -> Self {
        let volume_slider = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(100.)
                .step(1.)
                .default_value(80.)
        });
        cx.subscribe_in(
            &volume_slider,
            window,
            |this, _, event: &SliderEvent, _, cx| {
                let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
                if let Some(controls) = &mut this.controls {
                    controls.volume = value.start() / 100.;
                    controls.muted = false;
                    this.apply_volume();
                    cx.notify();
                }
            },
        )
        .detach();
        let focus = cx.focus_handle().tab_stop(true);
        let player = cx.weak_entity();
        window
            .on_focus_in(&focus, cx, move |window, cx| {
                let _ = player.update(cx, |view, cx| view.reveal(window, cx));
            })
            .detach();
        let transport_focus = cx.focus_handle();
        let player = cx.weak_entity();
        window
            .on_focus_out(&transport_focus, cx, move |_, window, cx| {
                let _ = player.update(cx, |view, cx| view.reveal(window, cx));
            })
            .detach();
        Self {
            focus,
            transport_focus,
            rail_focus: cx.focus_handle().tab_stop(true),
            volume_focus: cx.focus_handle().tab_stop(true),
            volume_slider,
            menu_open: false,
            rail_bounds: Default::default(),
            position: Duration::ZERO,
            volume: 0.8,
            muted: false,
            rate: 1.,
            looping: false,
            fullscreen: false,
            owns_fullscreen: false,
            visible: false,
            seen_playback: false,
            last_input: Instant::now(),
            hide: None,
            scrubbing: None,
            hovering: None,
            thumbnail: None,
            thumbnail_job: None,
            thumbnail_requested: None,
        }
    }
}

#[derive(Default)]
struct ActiveEmbed(Option<(WeakEntity<VideoPlayer>, AnyWindowHandle)>);

impl Global for ActiveEmbed {}

pub(super) struct VideoPlayer {
    root: PathBuf,
    relative: String,
    inline: bool,
    file_details: Option<(u64, Option<Duration>)>,
    controls: Option<VideoControls>,
    poster: Option<Poster>,
    backdrop: Option<Arc<RenderImage>>,
    _poster_task: Option<Task<()>>,
    session: Option<SessionHandle>,
    task: Option<Task<()>>,
    state: PlaybackState,
    /// While `state` is `Starting`: whether that session was asked to play.
    /// A seek while paused restarts the session too, and must stay paused.
    start_playing: bool,
    audio_state: Option<AudioState>,
    frame: Option<Arc<RenderImage>>,
    error: Option<String>,
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        let _ = self.stop_session();
    }
}

impl VideoPlayer {
    fn stop_session(&mut self) -> Option<thread::JoinHandle<()>> {
        let mut worker = None;
        if let Some(session) = self.session.take() {
            session.stopped.store(true, Ordering::Release);
            let _ = session.cmd_tx.send(PlayerCommand::Stop);
            worker = Some(session.worker);
        }
        self.task = None;
        self.state = PlaybackState::Idle;
        self.audio_state = None;
        worker
    }

    fn stop(&mut self, window: &mut Window) {
        let _ = self.stop_session();
        self.replace_frame(None, window);
    }

    fn replace_frame(&mut self, next: Option<Arc<RenderImage>>, window: &mut Window) {
        if let Some(previous) = std::mem::replace(&mut self.frame, next) {
            let _ = window.drop_image(previous);
        }
    }

    /// Playing, or starting a session that will play (not a paused seek).
    fn wants_playing(&self) -> bool {
        match self.state {
            PlaybackState::Playing => true,
            PlaybackState::Starting => self.start_playing,
            PlaybackState::Idle | PlaybackState::Paused | PlaybackState::Ended => false,
        }
    }

    fn toggle_play_pause(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.controls.is_some() && self.poster.is_none() {
            return;
        }
        match self.state {
            PlaybackState::Idle => {
                let from = self
                    .controls
                    .as_ref()
                    .map_or(Duration::ZERO, |controls| controls.position);
                self.start_at(from, true, window, cx);
            }
            PlaybackState::Ended => self.start_at(Duration::ZERO, true, window, cx),
            PlaybackState::Starting | PlaybackState::Playing => {
                if let Some(session) = &self.session {
                    let _ = session.cmd_tx.send(PlayerCommand::Pause);
                    self.state = PlaybackState::Paused;
                }
            }
            PlaybackState::Paused => {
                if let Some(session) = &self.session {
                    let _ = session.cmd_tx.send(PlayerCommand::Resume);
                    self.state = PlaybackState::Playing;
                }
            }
        }
        self.reveal(window, cx);
        cx.notify();
    }

    fn start_at(
        &mut self,
        from: Duration,
        playing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self.stop_session();
        if self.inline {
            self.replace_frame(None, window);
            self.claim_embed(window, cx);
        }
        self.error = None;
        self.state = PlaybackState::Starting;
        self.start_playing = playing;

        let root = self.root.clone();
        let relative = self.relative.clone();
        let duration = self.file_details.and_then(|(_, duration)| duration);
        let frame_in_flight = Arc::new(AtomicBool::new(false));
        let frame_in_flight_ui = frame_in_flight.clone();
        let mut options = SessionOptions {
            #[cfg(target_os = "linux")]
            frame_rate: self.poster.as_ref().map(|poster| poster.frame_rate),
            #[cfg(target_os = "linux")]
            gpu_turn: self.poster.as_ref().and_then(|poster| poster.gpu_turn),
            // File playback fills the pane/fullscreen, so decode at native
            // (bounded) size; inline embeds stay at the poster size they
            // are displayed at.
            frame_size: self.poster.as_ref().map(|poster| {
                if self.controls.is_some() {
                    let size = poster.playback_frame_size();
                    // Every frame is copied to the window on the CPU: send no
                    // more pixels than the screen can show (#4128).
                    #[cfg(target_os = "linux")]
                    let size = fit_display(size, display_pixels(window, cx));
                    size
                } else {
                    poster.frame_size()
                }
            }),
            duration,
            from,
            playing,
            rate: 1.,
            volume: 1.,
            frame_in_flight,
        };
        if let Some(controls) = &mut self.controls {
            controls.position = clamp_position(from, duration);
            controls.seen_playback |= playing;
            options.rate = controls.rate;
            options.volume = if controls.muted { 0. } else { controls.volume };
        }
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_worker = stopped.clone();
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ui_tx, ui_rx) = async_channel::bounded(8);

        match thread::Builder::new()
            .name("video-player".into())
            .spawn(move || {
                if let Some(previous) = previous {
                    let _ = previous.join();
                }
                if stopped_worker.load(Ordering::Acquire) {
                    return;
                }
                let result = backend::run_session(
                    &root,
                    &relative,
                    options,
                    cmd_rx,
                    &ui_tx,
                    &stopped_worker,
                );
                if !stopped_worker.load(Ordering::Acquire) {
                    let _ = ui_tx.send_blocking(UiEvent::Finished(result));
                }
            }) {
            Ok(worker) => {
                self.session = Some(SessionHandle {
                    cmd_tx,
                    stopped,
                    worker,
                });
                self.task = Some(cx.spawn_in(window, async move |this, cx| {
                    while let Ok(event) = ui_rx.recv().await {
                        if this
                            .update_in(cx, |this, window, cx| {
                                match event {
                                    UiEvent::Started {
                                        audio_state,
                                        playing,
                                    } => {
                                        this.audio_state = Some(audio_state);
                                        this.state = if playing {
                                            PlaybackState::Playing
                                        } else {
                                            PlaybackState::Paused
                                        };
                                    }
                                    UiEvent::StateChanged(state) => {
                                        this.state = state;
                                    }
                                    UiEvent::AudioStateChanged(audio_state) => {
                                        this.audio_state = Some(audio_state);
                                    }
                                    UiEvent::Position(position) => {
                                        if let Some(controls) = &mut this.controls {
                                            let duration = this
                                                .file_details
                                                .and_then(|(_, duration)| duration);
                                            controls.position = clamp_position(position, duration);
                                        }
                                    }
                                    UiEvent::Frame(frame) => {
                                        this.replace_frame(Some(frame), window);
                                        let in_flight = frame_in_flight_ui.clone();
                                        window.on_next_frame(move |_, _| {
                                            in_flight.store(false, Ordering::Release);
                                        });
                                    }
                                    UiEvent::Finished(result) => {
                                        this.finish_session(result, window, cx);
                                    }
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }));
            }
            Err(_) => {
                self.state = PlaybackState::Idle;
                self.error = Some("Could not start video playback.".into());
            }
        }
    }

    fn finish_session(
        &mut self,
        result: anyhow::Result<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let (Ok(()), Some(controls), Some(_)) = (&result, &self.controls, &self.frame) {
            if controls.looping {
                self.start_at(Duration::ZERO, self.wants_playing(), window, cx);
            } else {
                // EOF has no live session to resume. Keep its last frame and
                // place the playhead at the duration, past the last frame's PTS.
                let _ = self.stop_session();
                self.state = PlaybackState::Ended;
                if let Some(duration) = self.file_details.and_then(|(_, duration)| duration) {
                    self.controls.as_mut().unwrap().position = duration;
                }
            }
            return;
        }
        self.stop(window);
        if let Some(controls) = &mut self.controls {
            controls.position = Duration::ZERO;
        }
        self.error = result.err().map(|err| err.to_string());
    }

    fn claim_embed(&self, window: &mut Window, cx: &mut Context<Self>) {
        let current = cx.weak_entity();
        let current_window = window.window_handle();
        let previous = cx
            .default_global::<ActiveEmbed>()
            .0
            .replace((current.clone(), current_window));
        let Some((previous, owner)) =
            previous.filter(|(previous, _)| previous.entity_id() != current.entity_id())
        else {
            return;
        };
        let stop = |window: &mut Window, cx: &mut App| {
            let _ = previous.update(cx, |player, cx| {
                player.stop(window);
                cx.notify();
            });
        };
        if owner == current_window {
            stop(window, cx);
        } else {
            let _ = cx.update_window(owner, |_, window, cx| stop(window, cx));
        }
    }

    fn status_label(&self) -> Option<&'static str> {
        match (self.state, self.audio_state) {
            (PlaybackState::Idle | PlaybackState::Ended, _) => None,
            (PlaybackState::Starting, _) => Some("Starting…"),
            (PlaybackState::Playing, Some(AudioState::NoAudioTrack)) => {
                Some("Playing · No audio track")
            }
            (PlaybackState::Playing, Some(AudioState::OutputUnavailable)) => {
                Some("Playing · Audio output unavailable")
            }
            (PlaybackState::Playing, _) => Some("Playing"),
            (PlaybackState::Paused, Some(AudioState::NoAudioTrack)) => {
                Some("Paused · No audio track")
            }
            (PlaybackState::Paused, Some(AudioState::OutputUnavailable)) => {
                Some("Paused · Audio output unavailable")
            }
            (PlaybackState::Paused, _) => Some("Paused"),
        }
    }
}

impl Render for VideoPlayer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((bytes, duration)) = self.file_details {
            return self.render_file(bytes, duration, window, cx);
        }
        let primary_label = match self.state {
            PlaybackState::Idle | PlaybackState::Ended => "Play",
            PlaybackState::Starting | PlaybackState::Playing => "Pause",
            PlaybackState::Paused => "Resume",
        };
        let active = !matches!(self.state, PlaybackState::Idle | PlaybackState::Ended);
        let player = cx.weak_entity();

        v_flex()
            .gap_3()
            .when(active && self.inline, |view| {
                view.on_children_prepainted(move |bounds, window, cx| {
                    let clip = window.content_mask().bounds;
                    if !bounds.iter().any(|child| child.intersects(&clip)) {
                        // A virtualized list can retain overscan rows. Stop
                        // after prepaint even if the keyed view is still alive.
                        let player = player.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = player.update(cx, |player, cx| {
                                player.stop(window);
                                cx.notify();
                            });
                        });
                    }
                })
            })
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("video-playback-toggle")
                            .label(primary_label)
                            .debug_selector(|| "video-playback-toggle".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_play_pause(window, cx)
                            })),
                    )
                    .when(active, |row| {
                        row.child(Button::new("video-playback-stop").label("Stop").on_click(
                            cx.listener(|this, _, window, cx| {
                                this.stop(window);
                                cx.notify();
                            }),
                        ))
                    })
                    .when_some(self.status_label(), |row, label| {
                        row.child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(label),
                        )
                    }),
            )
            .when_some(self.error.clone(), |view, error| {
                view.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(error),
                )
            })
            .when_some(self.frame.as_ref(), |view, frame| {
                view.child(
                    img(ImageSource::Render(frame.clone()))
                        .w(px(WIDTH as f32))
                        .max_w_full()
                        .h(px(HEIGHT as f32))
                        .object_fit(ObjectFit::Contain),
                )
            })
            .into_any_element()
    }
}

impl VideoPlayer {
    fn reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(controls) = &mut self.controls else {
            return;
        };
        controls.last_input = Instant::now();
        if !controls.visible {
            controls.visible = true;
            cx.notify();
        }
        if controls.hide.is_none() {
            controls.hide = Some(cx.spawn_in(window, async move |this, cx| {
                let mut wait = Duration::from_secs(2);
                loop {
                    cx.background_executor().timer(wait).await;
                    let next = this.update_in(cx, |this, window, cx| {
                        let playing = this.wants_playing();
                        let controls = this.controls.as_mut()?;
                        let remaining =
                            Duration::from_secs(2).saturating_sub(controls.last_input.elapsed());
                        if !remaining.is_zero() {
                            return Some(remaining);
                        }
                        if !playing
                            || controls.scrubbing.is_some()
                            || controls.hovering.is_some()
                            || controls.menu_open
                            || controls.transport_focus.contains_focused(window, cx)
                        {
                            controls.hide = None;
                            return None;
                        }
                        controls.visible = false;
                        controls.hide = None;
                        cx.notify();
                        None
                    });
                    match next {
                        Ok(Some(remaining)) => wait = remaining,
                        _ => break,
                    }
                }
            }));
        }
    }

    fn apply_volume(&self) {
        if let (Some(session), Some(controls)) = (&self.session, &self.controls) {
            let volume = if controls.muted { 0. } else { controls.volume };
            let _ = session.cmd_tx.send(PlayerCommand::Volume(volume));
        }
    }

    fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        if let Some(controls) = &mut self.controls {
            controls.muted = !controls.muted;
            self.apply_volume();
            cx.notify();
        }
    }

    fn key_volume(&mut self, delta: f32, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(controls) = &mut self.controls {
            controls.volume = (controls.volume + delta).clamp(0., 1.);
            controls.muted = false;
            controls.volume_slider.update(cx, |slider, cx| {
                slider.set_value(controls.volume * 100., window, cx);
            });
            self.apply_volume();
            cx.notify();
        }
    }

    fn seek(&mut self, seconds: f64, window: &mut Window, cx: &mut Context<Self>) {
        if self.poster.is_none() {
            return;
        }
        let Some(duration) = self.file_details.and_then(|(_, duration)| duration) else {
            return;
        };
        let end = duration
            .saturating_sub(Duration::from_millis(90))
            .as_secs_f64();
        let position = Duration::from_secs_f64(seconds.clamp(0., end));
        let playing = self.wants_playing();
        self.start_at(position, playing, window, cx);
        self.reveal(window, cx);
    }

    fn cycle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(controls) = &mut self.controls else {
            return;
        };
        if !controls.fullscreen {
            controls.owns_fullscreen = !window.is_fullscreen();
            if controls.owns_fullscreen {
                window.toggle_fullscreen();
            }
        } else if controls.owns_fullscreen && window.is_fullscreen() {
            window.toggle_fullscreen();
            controls.owns_fullscreen = false;
        }
        controls.fullscreen = !controls.fullscreen;
        controls.focus.focus(window, cx);
        self.reveal(window, cx);
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(controls) = &self.controls else {
            return;
        };
        let mods = event.keystroke.modifiers;
        if mods.control
            || mods.alt
            || mods.platform
            || mods.function
            || mods.shift
            || controls.menu_open
        {
            return;
        }
        let position = controls.position.as_secs_f64();
        let control_focused = controls.transport_focus.contains_focused(window, cx);
        let rail_focused = controls.rail_focus.is_focused(window);
        let volume_focused = controls.volume_focus.is_focused(window);
        match event.keystroke.key.as_str() {
            "space" if !control_focused => self.toggle_play_pause(window, cx),
            "left" | "down" if volume_focused => self.key_volume(-0.05, window, cx),
            "right" | "up" if volume_focused => self.key_volume(0.05, window, cx),
            "left" if !control_focused || rail_focused => self.seek(position - 5., window, cx),
            "right" if !control_focused || rail_focused => self.seek(position + 5., window, cx),
            "f" => self.cycle_fullscreen(window, cx),
            "m" => self.toggle_mute(cx),
            _ => return,
        }
        self.reveal(window, cx);
        cx.stop_propagation();
    }

    fn rail_fraction(&self, x: Pixels) -> Option<f32> {
        let bounds = self.controls.as_ref()?.rail_bounds.get()?;
        (bounds.size.width > px(0.))
            .then(|| ((x - bounds.left()) / bounds.size.width).clamp(0., 1.))
    }

    fn rail_hover(&mut self, fraction: Option<f32>, window: &mut Window, cx: &mut Context<Self>) {
        let duration = self.file_details.and_then(|(_, duration)| duration);
        let controls = self.controls.as_mut().unwrap();
        controls.hovering = fraction;
        controls.thumbnail_requested = fraction.zip(duration).map(|(value, duration)| {
            duration
                .mul_f32(value)
                .as_secs()
                .min(duration.as_secs().saturating_sub(1))
        });
        self.request_thumbnail(window, cx);
        self.reveal(window, cx);
        cx.notify();
    }

    fn request_thumbnail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let controls = self.controls.as_mut().unwrap();
        let Some(at) = controls.thumbnail_requested else {
            return;
        };
        if controls.thumbnail_job.is_some()
            || controls
                .thumbnail
                .as_ref()
                .is_some_and(|(time, _)| *time == at)
        {
            return;
        }
        let root = self.root.clone();
        let relative = self.relative.clone();
        let worker = cx.background_executor().spawn(async move {
            backend::thumbnail(&root, &relative, Duration::from_secs(at)).map(|poster| poster.image)
        });
        controls.thumbnail_job = Some(cx.spawn_in(window, async move |this, cx| {
            let result = worker.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let controls = this.controls.as_mut().unwrap();
                controls.thumbnail_job = None;
                if controls.thumbnail_requested == Some(at) {
                    if let Ok(image) = result {
                        if let Some((_, previous)) = controls.thumbnail.replace((at, image)) {
                            let _ = window.drop_image(previous);
                        }
                    }
                } else {
                    this.request_thumbnail(window, cx);
                }
                cx.notify();
            });
        }));
    }

    fn video_toggle(&self, central: bool, cx: &mut Context<Self>) -> Button {
        let playing = self.wants_playing();
        let label = if playing { "Pause" } else { "Play" };
        let button = if central {
            Button::new("video-playback-toggle")
                .custom(
                    ButtonCustomVariant::new(cx)
                        .foreground(gpui::white())
                        .hover(gpui::rgba(0x14191df0).into())
                        .active(gpui::rgb(0x14191d).into()),
                )
                .when(self.poster.is_some(), |button| {
                    button.bg(gpui::rgba(0x14191dc2))
                })
                .with_size(px(44.))
                .rounded_full()
                .size(px(68.))
                .border_1()
                .border_color(gpui::white().opacity(0.4))
                .debug_selector(|| "video-playback-toggle".into())
        } else {
            overlay_button("video-transport-toggle", cx)
        };
        button
            .disabled(self.poster.is_none())
            .icon(if playing {
                IconName::Pause
            } else {
                IconName::Play
            })
            .accessibility_label(label)
            .tooltip(label)
            .on_click(cx.listener(move |this, _, window, cx| {
                if central {
                    this.controls.as_ref().unwrap().focus.focus(window, cx);
                }
                this.toggle_play_pause(window, cx);
            }))
    }

    fn render_transport(
        &self,
        duration: Option<Duration>,
        controls: &VideoControls,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let enabled = duration.is_some();
        let position = controls.scrubbing.zip(duration).map_or_else(
            || clamp_position(controls.position, duration),
            |(fraction, duration)| duration.mul_f32(fraction),
        );
        let fraction = duration
            .filter(|duration| !duration.is_zero())
            .map_or(0., |duration| {
                (position.as_secs_f32() / duration.as_secs_f32()).clamp(0., 1.)
            });
        let bounds = controls.rail_bounds.clone();
        let white = gpui::white();
        let rail_color = white.opacity(0.32);
        let thumb = controls
            .thumbnail
            .as_ref()
            .filter(|(at, _)| Some(*at) == controls.thumbnail_requested);
        let mut rail = div()
            .id("video-scrubber")
            .track_focus(&controls.rail_focus.clone().tab_stop(enabled))
            .when(controls.rail_focus.is_focused(window), |rail| {
                rail.border_1().border_color(white)
            })
            .relative()
            .h(px(18.))
            .w_full()
            .when(enabled, |rail| {
                rail.cursor_pointer()
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                        let fraction = this.rail_fraction(event.position.x);
                        if let Some(controls) = &mut this.controls {
                            if controls.scrubbing.is_some()
                                && event.pressed_button == Some(MouseButton::Left)
                            {
                                controls.scrubbing = fraction;
                            }
                        }
                        this.rail_hover(fraction, window, cx);
                    }))
                    .on_hover(cx.listener(|this, entered: &bool, window, cx| {
                        if !entered {
                            this.rail_hover(None, window, cx);
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            let fraction = this.rail_fraction(event.position.x);
                            let controls = this.controls.as_mut().unwrap();
                            controls.rail_focus.focus(window, cx);
                            controls.scrubbing = fraction;
                            this.rail_hover(fraction, window, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::finish_scrub))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(Self::finish_scrub))
            })
            .child(
                canvas(
                    move |measured, _, _| bounds.set(Some(measured)),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .top(px(7.))
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(rail_color),
            )
            .child(
                div()
                    .absolute()
                    .top(px(7.))
                    .w(relative(fraction))
                    .h(px(4.))
                    .rounded_full()
                    .bg(white),
            )
            .child(
                div()
                    .absolute()
                    .top(px(3.))
                    .left(relative(fraction))
                    .ml(px(-6.))
                    .size(px(12.))
                    .rounded_full()
                    .bg(white),
            );
        if let (Some(hover), Some(duration), Some(bounds)) =
            (controls.hovering, duration, controls.rail_bounds.get())
        {
            let width = px(144.).min(bounds.size.width);
            let left =
                (bounds.size.width * hover - width / 2.).clamp(px(0.), bounds.size.width - width);
            rail = rail.child(
                v_flex()
                    .absolute()
                    .bottom(px(24.))
                    .left(left)
                    .w(width)
                    .items_center()
                    .overflow_hidden()
                    .rounded_md()
                    .bg(gpui::rgba(0x13131bfa))
                    .p_1()
                    .when_some(thumb, |popover, (_, frame)| {
                        popover.child(
                            img(ImageSource::Render(frame.clone()))
                                .w_full()
                                .h(px(82.))
                                .object_fit(ObjectFit::Contain),
                        )
                    })
                    .child(
                        div()
                            .text_xs()
                            .text_color(gpui::white())
                            .child(media_time(duration.mul_f32(hover))),
                    ),
            );
        }
        let menu_owner = cx.weak_entity();
        let change_owner = menu_owner.clone();
        let speed = overlay_button("video-speed", cx)
            .label(format!("{}×", controls.rate))
            .dropdown_caret(true)
            .accessibility_label(format!("Playback speed, {}×", controls.rate))
            .tooltip("Playback speed")
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
                for rate in [0.5, 0.75, 1., 1.25, 1.5, 2.] {
                    let player = menu_owner.clone();
                    menu = menu.item(PopupMenuItem::new(format!("{rate}×")).on_click(
                        move |_, window, cx| {
                            let _ =
                                player.update(cx, |player, cx| player.set_rate(rate, window, cx));
                        },
                    ));
                }
                menu
            })
            .on_open_change(move |opened, window, cx| {
                let _ = change_owner.update(cx, |player, cx| {
                    player.controls.as_mut().unwrap().menu_open = *opened;
                    player.reveal(window, cx);
                });
            });
        let (mute_label, mute_tooltip, mute_icon) = mute_control_meta(controls.muted);
        let speaker = Icon::empty().path(lucide::asset_path(mute_icon));
        let audio_disabled = matches!(
            self.audio_state,
            Some(AudioState::NoAudioTrack | AudioState::OutputUnavailable)
        );
        v_flex()
            .id("video-transport")
            .track_focus(&controls.transport_focus)
            .absolute()
            .bottom(px(14.))
            .left(px(14.))
            .right(px(14.))
            .p_3()
            .gap_1()
            .rounded(px(9.))
            .border_1()
            .border_color(white.opacity(0.15))
            .bg(gpui::rgba(0x13191be8))
            .text_color(white)
            .child(rail)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(self.video_toggle(false, cx))
                    .child(div().text_sm().child(format!(
                        "{} / {}",
                        media_time(position),
                        duration.map(media_time).unwrap_or_else(|| "—".into())
                    )))
                    .child(div().flex_1())
                    .child(
                        overlay_button("video-mute", cx)
                            .icon(speaker)
                            .accessibility_label(mute_label)
                            .tooltip(mute_tooltip)
                            .disabled(audio_disabled)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_mute(cx))),
                    )
                    .child(
                        div()
                            .id("video-volume-slider")
                            .track_focus(&controls.volume_focus.clone().tab_stop(!audio_disabled))
                            .when(controls.volume_focus.is_focused(window), |volume| {
                                volume.border_1().border_color(white)
                            })
                            .w(px(76.))
                            .child(
                                Slider::new(&controls.volume_slider)
                                    .horizontal()
                                    .bg(white)
                                    .text_color(white)
                                    .disabled(audio_disabled),
                            ),
                    )
                    .child(speed)
                    .child(
                        overlay_button("video-loop", cx)
                            .icon(IconName::RotateCw)
                            .accessibility_label("Loop")
                            .tooltip(if controls.looping {
                                "Turn loop off"
                            } else {
                                "Turn loop on"
                            })
                            .selected(controls.looping)
                            .when(controls.looping, |button| button.bg(white.opacity(0.2)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let controls = this.controls.as_mut().unwrap();
                                controls.looping = !controls.looping;
                                cx.notify();
                            })),
                    )
                    .child(
                        overlay_button("video-fullscreen", cx)
                            .icon(if controls.fullscreen {
                                IconName::Minimize
                            } else {
                                IconName::Maximize
                            })
                            .accessibility_label("Fullscreen")
                            .tooltip("Toggle fullscreen")
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.cycle_fullscreen(window, cx)
                                }),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn finish_scrub(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let fraction = self.rail_fraction(event.position.x);
        if self.controls.as_mut().unwrap().scrubbing.take().is_some() {
            if let Some((fraction, duration)) =
                fraction.zip(self.file_details.and_then(|(_, duration)| duration))
            {
                self.seek(duration.as_secs_f64() * f64::from(fraction), window, cx);
            }
        }
    }

    fn set_rate(&mut self, rate: f32, window: &mut Window, cx: &mut Context<Self>) {
        let controls = self.controls.as_mut().unwrap();
        if controls.rate != rate {
            controls.rate = rate;
            if self.session.is_some() {
                let from = controls.position;
                let playing = self.wants_playing();
                self.start_at(from, playing, window, cx);
            }
            cx.notify();
        }
    }

    fn render_file(
        &self,
        bytes: u64,
        duration: Option<Duration>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let controls = self.controls.as_ref().unwrap();
        let mut metadata = vec![media_size(bytes)];
        if let Some(poster) = &self.poster {
            if let Some((width, height)) = poster.display_size {
                metadata.push(format!("{width}×{height}"));
            }
            if let Some(codec) = &poster.codec {
                metadata.push(codec.clone());
            }
        }
        if let Some(duration) = duration {
            metadata.push(media_time(duration));
        }
        let frame = self
            .frame
            .as_ref()
            .or_else(|| self.poster.as_ref().map(|poster| &poster.image));
        let visible = controls.visible
            || (controls.seen_playback
                && matches!(self.state, PlaybackState::Paused | PlaybackState::Ended));
        let stage = div()
            .id("video-stage")
            .track_focus(&controls.focus)
            .when(controls.fullscreen, |stage| {
                stage.key_context(FULLSCREEN_CONTEXT).on_action(cx.listener(
                    |this, _: &ExitVideoFullscreen, window, cx| {
                        this.cycle_fullscreen(window, cx);
                    },
                ))
            })
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.controls.as_ref().unwrap().focus.focus(window, cx);
                    this.reveal(window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, _, window, cx| this.reveal(window, cx)))
            .relative()
            .flex_1()
            .min_h_0()
            .rounded_md()
            .overflow_hidden()
            .bg(if frame.is_some() {
                gpui::rgb(0x111117).into()
            } else {
                cx.theme().muted
            })
            .when_some(self.backdrop.clone(), |stage, backdrop| {
                stage.child(
                    img(ImageSource::Render(backdrop))
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Fill),
                )
            })
            .when_some(frame, |stage, frame| {
                stage.child(
                    img(ImageSource::Render(frame.clone()))
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                )
            })
            .when(
                !controls.seen_playback || self.state == PlaybackState::Idle,
                |stage| {
                    stage.child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(self.video_toggle(true, cx)),
                    )
                },
            )
            .when(visible, |stage| {
                stage.child(self.render_transport(duration, controls, window, cx))
            });
        if controls.fullscreen {
            return deferred(
                anchored().position(point(px(0.), px(0.))).child(
                    // The anchored overlay has no remaining pane space to
                    // distribute. Keep the explicit viewport dimensions.
                    stage
                        .flex_none()
                        .w(window.viewport_size().width)
                        .h(window.viewport_size().height)
                        .rounded(px(0.))
                        .occlude(),
                ),
            )
            .into_any_element();
        }
        let palette = brand::palette(cx);
        v_flex()
            .size_full()
            .child(stage)
            .child(
                v_flex()
                    .py_2()
                    .gap_1()
                    .child(media_facts_row(Some(metadata.join(" · ")), true, palette))
                    .when(
                        self.audio_state == Some(AudioState::OutputUnavailable),
                        |footer| {
                            footer.child(
                                div()
                                    .text_sm()
                                    .text_color(palette.text_muted)
                                    .child("Audio output unavailable"),
                            )
                        },
                    )
                    .when_some(self.error.as_ref(), |footer, error| {
                        footer.child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().danger)
                                .child(error.clone()),
                        )
                    }),
            )
            .into_any_element()
    }
}

enum UiEvent {
    Started {
        audio_state: AudioState,
        playing: bool,
    },
    StateChanged(PlaybackState),
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    AudioStateChanged(AudioState),
    Position(Duration),
    Frame(Arc<RenderImage>),
    Finished(anyhow::Result<()>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn clamp_position_caps_playhead_at_known_duration() {
        let ten = Duration::from_secs(10);
        assert_eq!(
            clamp_position(Duration::from_secs(4), Some(ten)),
            Duration::from_secs(4)
        );
        assert_eq!(clamp_position(ten, Some(ten)), ten);
        assert_eq!(clamp_position(Duration::from_secs(20), Some(ten)), ten);
        assert_eq!(
            clamp_position(Duration::from_secs(20), None),
            Duration::from_secs(20)
        );
    }
}
