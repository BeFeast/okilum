//! In-app video playback shared by the platform backends: Play, Pause /
//! Resume and Stop, one active Markdown embed, and BGRA frames painted as
//! ordinary GPUI images (no surface or core GPUI patch).
//!
//! Linux decodes with FFmpeg and plays audio through rodio/CPAL
//! (`playback/linux.rs`); macOS uses the system AVFoundation player, which
//! owns audio output and the A/V clock (`playback/macos.rs`).
use super::*;
use async_channel::{Sender, TrySendError};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

#[cfg(target_os = "linux")]
#[path = "playback/linux.rs"]
mod backend;
#[cfg(target_os = "macos")]
#[path = "playback/macos.rs"]
mod backend;

/// Logical size of the inline picture; frames are letterboxed into it.
const WIDTH: u32 = 480;
const HEIGHT: u32 = 270;

pub(super) fn supports_path(path: &Path) -> bool {
    backend::supports_path(path)
}

/// Hands one BGRA frame (GPUI's `RenderImage` byte order) to the UI thread.
/// Returns false once the UI side has gone away.
fn send_frame_to_ui(ui_tx: &Sender<UiEvent>, width: u32, height: u32, pixels: Vec<u8>) -> bool {
    let buffer =
        image::RgbaImage::from_raw(width, height, pixels).expect("raw BGRA frame has exact length");
    let frame = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
    !matches!(
        ui_tx.try_send(UiEvent::Frame(frame)),
        Err(TrySendError::Closed(_))
    )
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
                for image in [
                    this.poster.take().map(|poster| poster.image),
                    this.backdrop.take(),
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
                audio_state: None,
                frame: None,
                error: None,
            }
        },
    )
}

const POSTER_LIMIT: u32 = 960;

fn codec_label(name: &str) -> String {
    match name {
        "h264" | "avc1" => "H.264".into(),
        "hevc" | "hvc1" | "hev1" => "HEVC".into(),
        "mpeg4" | "mp4v" => "MPEG-4".into(),
        name => name.to_ascii_uppercase(),
    }
}

struct Poster {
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
            image: Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])),
            display_size,
            codec,
        }
    }

    fn frame_size(&self) -> (u32, u32) {
        let size = self.image.size(0);
        (size.width.0 as u32, size.height.0 as u32)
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AudioState {
    Available,
    NoAudioTrack,
    /// Linux only: AVPlayer on macOS routes audio itself.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    OutputUnavailable,
}

enum PlayerCommand {
    Pause,
    Resume,
    Stop,
}

struct SessionHandle {
    cmd_tx: mpsc::Sender<PlayerCommand>,
    stopped: Arc<AtomicBool>,
}

#[derive(Default)]
struct ActiveEmbed(Option<(WeakEntity<VideoPlayer>, AnyWindowHandle)>);

impl Global for ActiveEmbed {}

pub(super) struct VideoPlayer {
    root: PathBuf,
    relative: String,
    inline: bool,
    file_details: Option<(u64, Option<Duration>)>,
    poster: Option<Poster>,
    backdrop: Option<Arc<RenderImage>>,
    _poster_task: Option<Task<()>>,
    session: Option<SessionHandle>,
    task: Option<Task<()>>,
    state: PlaybackState,
    audio_state: Option<AudioState>,
    frame: Option<Arc<RenderImage>>,
    error: Option<String>,
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.stop_session();
    }
}

impl VideoPlayer {
    fn stop_session(&mut self) {
        if let Some(session) = self.session.take() {
            session.stopped.store(true, Ordering::Release);
            let _ = session.cmd_tx.send(PlayerCommand::Stop);
        }
        self.task = None;
        self.state = PlaybackState::Idle;
        self.audio_state = None;
    }

    fn stop(&mut self, window: &mut Window) {
        self.stop_session();
        self.replace_frame(None, window);
    }

    fn replace_frame(&mut self, next: Option<Arc<RenderImage>>, window: &mut Window) {
        if let Some(previous) = std::mem::replace(&mut self.frame, next) {
            let _ = window.drop_image(previous);
        }
    }

    fn toggle_play_pause(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.state {
            PlaybackState::Idle => self.start(window, cx),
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
        cx.notify();
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop(window);
        if self.inline {
            self.claim_embed(window, cx);
        }
        self.error = None;
        self.state = PlaybackState::Starting;

        let root = self.root.clone();
        let relative = self.relative.clone();
        let frame_size = self.poster.as_ref().map(Poster::frame_size);
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_worker = stopped.clone();
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ui_tx, ui_rx) = async_channel::bounded(8);

        match thread::Builder::new()
            .name("video-player".into())
            .spawn(move || {
                let result = backend::run_session(
                    &root,
                    &relative,
                    frame_size,
                    cmd_rx,
                    &ui_tx,
                    &stopped_worker,
                );
                if !stopped_worker.load(Ordering::Acquire) {
                    let _ = ui_tx.send_blocking(UiEvent::Finished(result));
                }
            }) {
            Ok(_) => {
                self.session = Some(SessionHandle { cmd_tx, stopped });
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
                                    UiEvent::Frame(frame) => {
                                        this.replace_frame(Some(frame), window);
                                    }
                                    UiEvent::Finished(result) => {
                                        this.stop(window);
                                        this.error = result.err().map(|err| err.to_string());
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
            (PlaybackState::Idle, _) => None,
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((bytes, duration)) = self.file_details {
            return self.render_file(bytes, duration, cx);
        }
        let primary_label = match self.state {
            PlaybackState::Idle => "Play",
            PlaybackState::Starting | PlaybackState::Playing => "Pause",
            PlaybackState::Paused => "Resume",
        };
        let active = self.state != PlaybackState::Idle;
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
    fn render_file(
        &self,
        bytes: u64,
        duration: Option<Duration>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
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
        let label = match self.state {
            PlaybackState::Idle => "Play",
            PlaybackState::Starting | PlaybackState::Playing => "Pause",
            PlaybackState::Paused => "Play",
        };
        let frame = self
            .frame
            .as_ref()
            .or_else(|| self.poster.as_ref().map(|poster| &poster.image));
        v_flex()
            .size_full()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .rounded_md()
                    .bg(cx.theme().muted)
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
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Button::new("video-playback-toggle")
                                    .label(label)
                                    .debug_selector(|| "video-playback-toggle".into())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_play_pause(window, cx)
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .py_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(metadata.join(" · "))
                    .when_some(self.error.as_ref(), |footer, error| {
                        footer.child(div().text_color(cx.theme().danger).child(error.clone()))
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
    Frame(Arc<RenderImage>),
    Finished(anyhow::Result<()>),
}
