//! Full-length standalone MP4 playback on Linux using host FFmpeg for video
//! frames and the existing rodio/CPAL output path for the primary AAC audio
//! track, synchronized by a shared playback clock.
use super::*;
use async_channel::{Sender, TryRecvError, TrySendError};
use rodio::{Decoder, OutputStream, OutputStreamBuilder, Sink};
use std::{
    fs::File,
    io::{self, Read},
    os::fd::{AsRawFd, OwnedFd},
    os::unix::net::UnixStream,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex,
    },
    thread,
    time::Instant,
};

const WIDTH: u32 = 480;
const HEIGHT: u32 = 270;
const FPS: u32 = 12;
const FRAME_BYTES: usize = (WIDTH * HEIGHT * 4) as usize;
const FRAME_QUEUE_CAP: usize = 4;
const STALL_TIMEOUT: Duration = Duration::from_secs(10);
const FFMPEG_EXIT_TIMEOUT: Duration = Duration::from_secs(5);
const AUDIO_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
const LATE_DROP_THRESHOLD: Duration = Duration::from_millis(250);

pub(super) fn player(
    root: &Path,
    relative: &str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<VideoPlayer> {
    window.use_keyed_state(
        SharedString::from(format!("video-playback:{}:{}", root.display(), relative)),
        cx,
        |window, cx| {
            cx.on_release_in(window, |this: &mut VideoPlayer, window, _| {
                this.stop(window)
            })
            .detach();
            VideoPlayer {
                root: root.to_owned(),
                relative: relative.to_owned(),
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

pub(super) struct VideoPlayer {
    root: PathBuf,
    relative: String,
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
        self.error = None;
        self.state = PlaybackState::Starting;

        let root = self.root.clone();
        let relative = self.relative.clone();
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_worker = stopped.clone();
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ui_tx, ui_rx) = async_channel::bounded(8);

        match thread::Builder::new()
            .name("video-player".into())
            .spawn(move || {
                let result = run_session(&root, &relative, cmd_rx, &ui_tx, &stopped_worker);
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
        let primary_label = match self.state {
            PlaybackState::Idle => "Play",
            PlaybackState::Starting | PlaybackState::Playing => "Pause",
            PlaybackState::Paused => "Resume",
        };
        let active = self.state != PlaybackState::Idle;

        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("video-playback-toggle")
                            .label(primary_label)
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
    }
}

enum UiEvent {
    Started {
        audio_state: AudioState,
        playing: bool,
    },
    StateChanged(PlaybackState),
    AudioStateChanged(AudioState),
    Frame(Arc<RenderImage>),
    Finished(anyhow::Result<()>),
}

struct DecodedFrame {
    index: u64,
    pixels: Vec<u8>,
}

/// Shared playback clock: follows the audio sink while audio is active and
/// falls back seamlessly to a pause-aware monotonic clock for video-only clips
/// or when audio finishes before the final video frames.
struct PlaybackClock {
    playing: bool,
    accumulated: Duration,
    started_at: Option<Instant>,
    last_audio_pos: Duration,
    using_audio: bool,
}

impl PlaybackClock {
    fn new_paused() -> Self {
        Self {
            playing: false,
            accumulated: Duration::ZERO,
            started_at: None,
            last_audio_pos: Duration::ZERO,
            using_audio: false,
        }
    }

    fn position(&mut self, audio_pos: Option<Duration>, now: Instant) -> Duration {
        if let Some(pos) = audio_pos {
            self.using_audio = true;
            self.last_audio_pos = pos;
            self.accumulated = pos;
            if self.playing {
                self.started_at = Some(now);
            }
            return pos;
        }
        if self.using_audio {
            self.using_audio = false;
            self.accumulated = self.last_audio_pos;
            self.started_at = self.playing.then_some(now);
        }
        if self.playing {
            let elapsed = self.started_at.map_or(Duration::ZERO, |started| {
                now.saturating_duration_since(started)
            });
            self.accumulated + elapsed
        } else {
            self.accumulated
        }
    }

    fn pause(&mut self, audio_pos: Option<Duration>, now: Instant) {
        if self.playing {
            self.accumulated = self.position(audio_pos, now);
            self.started_at = None;
            self.playing = false;
        }
    }

    fn resume(&mut self, now: Instant) {
        if !self.playing {
            self.playing = true;
            self.started_at = Some(now);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncAction {
    Wait(Duration),
    Present,
    DropLate,
}

fn frame_pts(index: u64) -> Duration {
    Duration::from_secs_f64(index as f64 / FPS as f64)
}

fn sync_decision(pts: Duration, clock_pos: Duration, has_queued_frames: bool) -> SyncAction {
    if pts > clock_pos {
        SyncAction::Wait((pts - clock_pos).min(Duration::from_millis(20)))
    } else if clock_pos.saturating_sub(pts) > LATE_DROP_THRESHOLD && has_queued_frames {
        SyncAction::DropLate
    } else {
        SyncAction::Present
    }
}

enum AudioPipeline {
    Ready {
        _stream: OutputStream,
        sink: Sink,
        output_error: Arc<Mutex<Option<String>>>,
    },
    NoAudioTrack,
    OutputUnavailable,
}

impl AudioPipeline {
    fn open(file: File) -> Self {
        let Ok(decoder) = Decoder::try_from(file) else {
            return Self::NoAudioTrack;
        };
        let output_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let error_slot = output_error.clone();
        let Ok(builder) = OutputStreamBuilder::from_default_device() else {
            return Self::OutputUnavailable;
        };
        let Ok(mut stream) = builder
            .with_error_callback(move |error| {
                *error_slot.lock().unwrap() = Some(error.to_string());
            })
            .open_stream()
        else {
            return Self::OutputUnavailable;
        };
        stream.log_on_drop(false);
        let sink = Sink::connect_new(stream.mixer());
        sink.pause();
        sink.append(decoder);
        Self::Ready {
            _stream: stream,
            sink,
            output_error,
        }
    }

    fn state(&self) -> AudioState {
        match self {
            Self::Ready { .. } => AudioState::Available,
            Self::NoAudioTrack => AudioState::NoAudioTrack,
            Self::OutputUnavailable => AudioState::OutputUnavailable,
        }
    }

    fn play(&self) {
        if let Self::Ready { sink, .. } = self {
            sink.play();
        }
    }

    fn pause(&self) {
        if let Self::Ready { sink, .. } = self {
            sink.pause();
        }
    }

    fn position(&self) -> Option<Duration> {
        match self {
            Self::Ready { sink, .. } if !sink.empty() => Some(sink.get_pos()),
            _ => None,
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Self::Ready { sink, .. } => sink.empty(),
            Self::NoAudioTrack | Self::OutputUnavailable => true,
        }
    }

    fn has_output_error(&self) -> bool {
        match self {
            Self::Ready { output_error, .. } => output_error.lock().unwrap().is_some(),
            _ => false,
        }
    }

    fn stop_and_clear(&mut self) {
        if let Self::Ready { sink, .. } = self {
            sink.stop();
        }
        *self = Self::NoAudioTrack;
    }
}

fn send_frame_to_ui(ui_tx: &Sender<UiEvent>, pixels: Vec<u8>) -> bool {
    let buffer =
        image::RgbaImage::from_raw(WIDTH, HEIGHT, pixels).expect("raw BGRA frame has exact length");
    // GPUI expects BGRA bytes in the image buffer.
    let frame = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
    !matches!(
        ui_tx.try_send(UiEvent::Frame(frame)),
        Err(TrySendError::Closed(_))
    )
}

fn run_session(
    root: &Path,
    relative: &str,
    cmd_rx: mpsc::Receiver<PlayerCommand>,
    ui_tx: &Sender<UiEvent>,
    stopped: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let root = root.canonicalize()?;
    let path = reader_files::checked_path(&root, relative)?;
    anyhow::ensure!(path.is_file(), "The video file is no longer available.");
    let video_file = File::open(&path)?;
    let fd_path = format!("/proc/self/fd/{}", video_file.as_raw_fd());
    let opened = std::fs::read_link(&fd_path)?;
    anyhow::ensure!(
        opened.starts_with(&root) && video_file.metadata()?.is_file(),
        "The video file is no longer available."
    );
    let audio_file = File::open(&fd_path)?;

    let paused = Arc::new(AtomicBool::new(false));
    let paused_decode = paused.clone();
    let decode_stop = Arc::new(AtomicBool::new(false));
    let decode_stop_worker = decode_stop.clone();
    let (frame_tx, frame_rx) = async_channel::bounded::<DecodedFrame>(FRAME_QUEUE_CAP);

    let decode_handle = thread::Builder::new()
        .name("video-decode".into())
        .spawn(move || decode_video(video_file, frame_tx, paused_decode, decode_stop_worker))
        .map_err(|_| anyhow::anyhow!("Could not start the video decoder."))?;

    let mut audio = AudioPipeline::open(audio_file);
    let mut clock = PlaybackClock::new_paused();
    let mut is_paused = false;

    let session_result = (|| -> anyhow::Result<()> {
        // Wait for the first decoded frame before starting audio output so A/V
        // start in sync and invalid files report FFmpeg's error cleanly.
        let first_frame = loop {
            if stopped.load(Ordering::Acquire) {
                return Ok(());
            }
            match cmd_rx.try_recv() {
                Ok(PlayerCommand::Pause) => {
                    is_paused = true;
                    paused.store(true, Ordering::Release);
                }
                Ok(PlayerCommand::Resume) => {
                    is_paused = false;
                    paused.store(false, Ordering::Release);
                }
                Ok(PlayerCommand::Stop) | Err(mpsc::TryRecvError::Disconnected) => {
                    stopped.store(true, Ordering::Release);
                    return Ok(());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            match frame_rx.try_recv() {
                Ok(frame) => break frame,
                Err(TryRecvError::Empty) => thread::sleep(Duration::from_millis(15)),
                Err(TryRecvError::Closed) => return Ok(()),
            }
        };

        let audio_state = audio.state();
        if !is_paused {
            audio.play();
            clock.resume(Instant::now());
        }
        if ui_tx
            .send_blocking(UiEvent::Started {
                audio_state,
                playing: !is_paused,
            })
            .is_err()
        {
            stopped.store(true, Ordering::Release);
            return Ok(());
        }
        if !send_frame_to_ui(ui_tx, first_frame.pixels) {
            stopped.store(true, Ordering::Release);
            return Ok(());
        }

        let mut pending: Option<DecodedFrame> = None;
        let mut reported_audio_error = false;

        loop {
            if stopped.load(Ordering::Acquire) {
                return Ok(());
            }
            if !reported_audio_error && audio.has_output_error() {
                reported_audio_error = true;
                audio.stop_and_clear();
                let _ =
                    ui_tx.send_blocking(UiEvent::AudioStateChanged(AudioState::OutputUnavailable));
            }
            if !drain_commands(
                &cmd_rx,
                &mut is_paused,
                &paused,
                &audio,
                &mut clock,
                ui_tx,
                stopped,
            ) {
                return Ok(());
            }
            if is_paused {
                if !wait_command(
                    &cmd_rx,
                    Duration::from_millis(25),
                    &mut is_paused,
                    &paused,
                    &audio,
                    &mut clock,
                    ui_tx,
                    stopped,
                ) {
                    return Ok(());
                }
                continue;
            }
            if pending.is_none() {
                match frame_rx.try_recv() {
                    Ok(frame) => pending = Some(frame),
                    Err(TryRecvError::Empty) => {
                        if !wait_command(
                            &cmd_rx,
                            Duration::from_millis(10),
                            &mut is_paused,
                            &paused,
                            &audio,
                            &mut clock,
                            ui_tx,
                            stopped,
                        ) {
                            return Ok(());
                        }
                        continue;
                    }
                    Err(TryRecvError::Closed) => break,
                }
            }
            if let Some(frame) = pending.take() {
                let pts = frame_pts(frame.index);
                let now_pos = clock.position(audio.position(), Instant::now());
                match sync_decision(pts, now_pos, !frame_rx.is_empty()) {
                    SyncAction::Wait(delay) => {
                        pending = Some(frame);
                        if !wait_command(
                            &cmd_rx,
                            delay,
                            &mut is_paused,
                            &paused,
                            &audio,
                            &mut clock,
                            ui_tx,
                            stopped,
                        ) {
                            return Ok(());
                        }
                    }
                    SyncAction::DropLate => continue,
                    SyncAction::Present => {
                        if !send_frame_to_ui(ui_tx, frame.pixels) {
                            stopped.store(true, Ordering::Release);
                            return Ok(());
                        }
                    }
                }
            }
        }

        // Video reached EOF: let any remaining tail of audio finish cleanly.
        let mut drain_elapsed = Duration::ZERO;
        let mut last_tick = Instant::now();
        while !stopped.load(Ordering::Acquire) && !audio.is_empty() {
            let now = Instant::now();
            if !is_paused {
                drain_elapsed += now.saturating_duration_since(last_tick);
                if drain_elapsed >= AUDIO_DRAIN_TIMEOUT {
                    break;
                }
            }
            last_tick = now;
            if !wait_command(
                &cmd_rx,
                Duration::from_millis(25),
                &mut is_paused,
                &paused,
                &audio,
                &mut clock,
                ui_tx,
                stopped,
            ) {
                return Ok(());
            }
        }
        Ok(())
    })();

    decode_stop.store(true, Ordering::Release);
    drop(frame_rx);
    audio.stop_and_clear();
    let decode_result = decode_handle
        .join()
        .unwrap_or_else(|_| Err(anyhow::anyhow!("Video decoding failed unexpectedly.")));
    session_result.and(decode_result)
}

#[allow(clippy::too_many_arguments)]
fn apply_command(
    command: PlayerCommand,
    is_paused: &mut bool,
    paused: &Arc<AtomicBool>,
    audio: &AudioPipeline,
    clock: &mut PlaybackClock,
    ui_tx: &Sender<UiEvent>,
    stopped: &Arc<AtomicBool>,
) -> bool {
    match command {
        PlayerCommand::Pause => {
            if !*is_paused {
                *is_paused = true;
                paused.store(true, Ordering::Release);
                audio.pause();
                clock.pause(audio.position(), Instant::now());
                let _ = ui_tx.send_blocking(UiEvent::StateChanged(PlaybackState::Paused));
            }
            true
        }
        PlayerCommand::Resume => {
            if *is_paused {
                *is_paused = false;
                paused.store(false, Ordering::Release);
                audio.play();
                clock.resume(Instant::now());
                let _ = ui_tx.send_blocking(UiEvent::StateChanged(PlaybackState::Playing));
            }
            true
        }
        PlayerCommand::Stop => {
            stopped.store(true, Ordering::Release);
            false
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn drain_commands(
    cmd_rx: &mpsc::Receiver<PlayerCommand>,
    is_paused: &mut bool,
    paused: &Arc<AtomicBool>,
    audio: &AudioPipeline,
    clock: &mut PlaybackClock,
    ui_tx: &Sender<UiEvent>,
    stopped: &Arc<AtomicBool>,
) -> bool {
    loop {
        match cmd_rx.try_recv() {
            Ok(command) => {
                if !apply_command(command, is_paused, paused, audio, clock, ui_tx, stopped) {
                    return false;
                }
            }
            Err(mpsc::TryRecvError::Empty) => return true,
            Err(mpsc::TryRecvError::Disconnected) => {
                stopped.store(true, Ordering::Release);
                return false;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn wait_command(
    cmd_rx: &mpsc::Receiver<PlayerCommand>,
    timeout: Duration,
    is_paused: &mut bool,
    paused: &Arc<AtomicBool>,
    audio: &AudioPipeline,
    clock: &mut PlaybackClock,
    ui_tx: &Sender<UiEvent>,
    stopped: &Arc<AtomicBool>,
) -> bool {
    match cmd_rx.recv_timeout(timeout) {
        Ok(command) => apply_command(command, is_paused, paused, audio, clock, ui_tx, stopped),
        Err(mpsc::RecvTimeoutError::Timeout) => true,
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            stopped.store(true, Ordering::Release);
            false
        }
    }
}

fn decode_video(
    file: File,
    frame_tx: Sender<DecodedFrame>,
    paused: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let (mut reader, writer) = UnixStream::pair()?;
    reader.set_read_timeout(Some(Duration::from_millis(100)))?;
    // Pass the already checked, seekable file as stdin. A file protocol and
    // MOV demuxer whitelist keeps playlists and remote inputs out of this path.
    let mut child = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-max_alloc",
            "67108864",
            "-protocol_whitelist",
            "file",
            "-f",
            "mov",
            "-enable_drefs",
            "0",
            "-threads",
            "2",
            "-i",
            "/proc/self/fd/0",
            "-map",
            "0:V:0",
            "-an",
            "-sn",
            "-dn",
            "-filter_threads",
            "1",
            "-vf",
            &format!(
                "fps={FPS},scale=w='max(2,trunc(min({WIDTH},{HEIGHT}*dar)/2)*2)':h='max(2,trunc(min({HEIGHT},{WIDTH}/dar)/2)*2)',setsar=1,pad={WIDTH}:{HEIGHT}:(ow-iw)/2:(oh-ih)/2"
            ),
            "-c:v",
            "rawvideo",
            "-threads",
            "1",
            "-pix_fmt",
            "bgra",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .stdin(file)
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                anyhow::anyhow!("FFmpeg is required for in-app video playback.")
            } else {
                anyhow::anyhow!("Could not start FFmpeg.")
            }
        })?;

    let result = (|| {
        let has_frame = read_frames(&mut reader, &frame_tx, &paused, &stopped)?;
        if stopped.load(Ordering::Acquire) || frame_tx.is_closed() {
            return Ok(());
        }
        let exit_deadline = Instant::now() + FFMPEG_EXIT_TIMEOUT;
        while !stopped.load(Ordering::Acquire) && Instant::now() < exit_deadline {
            if let Some(status) = child.try_wait()? {
                anyhow::ensure!(
                    has_frame && status.success(),
                    "FFmpeg could not play this video."
                );
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
        anyhow::ensure!(stopped.load(Ordering::Acquire), "Video decoding timed out.");
        Ok(())
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn read_frames(
    reader: &mut UnixStream,
    frame_tx: &Sender<DecodedFrame>,
    paused: &Arc<AtomicBool>,
    stopped: &Arc<AtomicBool>,
) -> anyhow::Result<bool> {
    let mut pixels = vec![0; FRAME_BYTES];
    let mut offset = 0;
    let mut frame_index = 0u64;
    let mut has_frame = false;
    let mut last_progress = Instant::now();

    while !stopped.load(Ordering::Acquire) && !frame_tx.is_closed() {
        if paused.load(Ordering::Acquire) {
            last_progress = Instant::now();
            thread::sleep(Duration::from_millis(20));
            continue;
        }
        match reader.read(&mut pixels[offset..]) {
            Ok(0) => return Ok(has_frame),
            Ok(count) => {
                offset += count;
                last_progress = Instant::now();
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                if last_progress.elapsed() >= STALL_TIMEOUT {
                    anyhow::bail!("Video decoding stalled.");
                }
                continue;
            }
            Err(_) => anyhow::bail!("FFmpeg stopped sending video frames."),
        }
        if offset == FRAME_BYTES {
            offset = 0;
            has_frame = true;
            let mut frame = DecodedFrame {
                index: frame_index,
                pixels,
            };
            frame_index += 1;
            loop {
                if stopped.load(Ordering::Acquire) {
                    return Ok(has_frame);
                }
                match frame_tx.try_send(frame) {
                    Ok(()) => {
                        last_progress = Instant::now();
                        break;
                    }
                    Err(TrySendError::Full(returned)) => {
                        // Consumer is pacing or paused; keep backpressure bounded
                        // without tripping the decode stall timer.
                        frame = returned;
                        thread::sleep(Duration::from_millis(15));
                    }
                    Err(TrySendError::Closed(_)) => return Ok(has_frame),
                }
            }
            pixels = vec![0; FRAME_BYTES];
        }
    }
    Ok(has_frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use rodio::Source;

    #[test]
    fn playback_clock_tracks_audio_pauses_resumes_and_hands_off() {
        let mut clock = PlaybackClock::new_paused();
        let t0 = Instant::now();
        assert_eq!(clock.position(None, t0), Duration::ZERO);

        clock.resume(t0);
        assert_eq!(
            clock.position(
                Some(Duration::from_millis(1200)),
                t0 + Duration::from_millis(1200)
            ),
            Duration::from_millis(1200)
        );

        // Pausing freezes the clock even as wall time advances.
        clock.pause(
            Some(Duration::from_millis(1500)),
            t0 + Duration::from_millis(1500),
        );
        assert_eq!(
            clock.position(None, t0 + Duration::from_secs(10)),
            Duration::from_millis(1500)
        );

        // Resuming after audio ends hands off smoothly from last_audio_pos.
        let t_resume = t0 + Duration::from_secs(10);
        clock.resume(t_resume);
        assert_eq!(
            clock.position(None, t_resume + Duration::from_millis(400)),
            Duration::from_millis(1900)
        );
    }

    #[test]
    fn playback_clock_wall_mode_freezes_while_paused() {
        let mut clock = PlaybackClock::new_paused();
        let t0 = Instant::now();
        clock.resume(t0);
        assert_eq!(
            clock.position(None, t0 + Duration::from_millis(750)),
            Duration::from_millis(750)
        );
        clock.pause(None, t0 + Duration::from_millis(750));
        assert_eq!(
            clock.position(None, t0 + Duration::from_secs(5)),
            Duration::from_millis(750)
        );
        clock.resume(t0 + Duration::from_secs(5));
        assert_eq!(
            clock.position(None, t0 + Duration::from_millis(5250)),
            Duration::from_millis(1000)
        );
    }

    #[test]
    fn sync_decision_waits_presents_and_drops_late_frames() {
        assert_eq!(
            sync_decision(Duration::from_millis(500), Duration::from_millis(490), true),
            SyncAction::Wait(Duration::from_millis(10))
        );
        assert_eq!(
            sync_decision(Duration::from_millis(500), Duration::from_millis(400), true),
            SyncAction::Wait(Duration::from_millis(20))
        );
        assert_eq!(
            sync_decision(Duration::from_millis(500), Duration::from_millis(550), true),
            SyncAction::Present
        );
        assert_eq!(
            sync_decision(Duration::from_millis(500), Duration::from_millis(800), true),
            SyncAction::DropLate
        );
        // Never drop when there are no newer frames queued.
        assert_eq!(
            sync_decision(
                Duration::from_millis(500),
                Duration::from_millis(800),
                false
            ),
            SyncAction::Present
        );
    }

    #[test]
    fn aac_mp4_fixture_decodes_audio_and_video_only_reports_no_audio() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../okilum-core/tests/fixtures/viewers/video-playback");
        let tone = File::open(dir.join("Tone.mp4")).unwrap();
        let mut decoder = Decoder::try_from(tone).expect("Tone.mp4 should have playable AAC audio");
        assert_eq!(decoder.sample_rate(), 48_000);
        let samples: Vec<f32> = decoder.by_ref().take(4800).collect();
        let peak = samples
            .iter()
            .copied()
            .map(f32::abs)
            .fold(0.0_f32, f32::max);
        assert!(
            peak > 0.05,
            "expected audible sine tone samples, got peak {peak}"
        );

        let video_only = File::open(dir.join("Prism.mp4")).unwrap();
        assert!(
            Decoder::try_from(video_only).is_err(),
            "Prism.mp4 is video-only and must not report an audio track"
        );
    }
}
