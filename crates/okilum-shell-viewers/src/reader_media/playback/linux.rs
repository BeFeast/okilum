//! Linux backend: full-length video playback using FFmpeg
//! for video frames and the existing rodio/CPAL output path for the primary
//! audio track (Symphonia for MP4, FFmpeg PCM for the other formats),
//! synchronized by a shared playback clock.
use super::*;
use async_channel::{Sender, TryRecvError, TrySendError};
use rodio::{OutputStream, OutputStreamBuilder, Sink, Source};
use std::{
    fs::File,
    io::{self, Read},
    os::fd::{AsRawFd, OwnedFd},
    os::unix::net::UnixStream,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, LazyLock, Mutex,
    },
    thread,
    time::Instant,
};

// Raw BGRA carries no timestamps. Keep FFmpeg's output cadence and the
// playback clock on the same time base, including for variable-rate inputs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FrameRate(f64);

impl Default for FrameRate {
    fn default() -> Self {
        Self(30.)
    }
}

impl FrameRate {
    fn from_stream(line: &str) -> Self {
        // FFmpeg reports the average as fps and the nominal rate as tbr.
        // Disagreement suggests VFR. Never infer a cadence from tbn (time base).
        let field = |suffix: &str| {
            line.split(',')
                .find_map(|part| part.trim().strip_suffix(suffix))
        };
        let parse = |value: &str| {
            value
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite() && *n >= 1.)
        };
        let Some(fps) = field(" fps").and_then(parse) else {
            return Self::default();
        };
        if field(" tbr").is_some_and(|value| parse(value) != Some(fps)) {
            return Self::default();
        }
        Self(fps.min(60.))
    }

    /// The first filter of every decoder. Without `start_time` a decoder that
    /// starts inside a gap of a variable-rate clip moves the next frame up to
    /// the start, and the rest of the picture runs ahead of the sound.
    fn filter(self, from: Duration) -> String {
        let start = if from.is_zero() { "" } else { ":start_time=0" };
        format!("fps={}{start}", self.0)
    }

    fn pts(self, index: u64) -> Duration {
        Duration::from_secs_f64(index as f64 / self.0)
    }
}

/// Above this many source pixels per second (1080p60) the CPU cannot decode a
/// 10-bit HEVC camera clip in real time on a laptop (#4128).
const GPU_DECODE_PIXEL_RATE: f64 = 1920. * 1080. * 60.;

/// The display rotation of a clip. FFmpeg rotates software frames by itself,
/// but leaves frames that are still in GPU memory alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Turn {
    None,
    Clockwise,
    Half,
    Counterclockwise,
}

impl Turn {
    /// `rotation` is counterclockwise, as FFmpeg reports the display matrix.
    fn from_rotation(rotation: f64) -> Option<Self> {
        match rotation.round() as i32 {
            0 => Some(Self::None),
            -90 | 270 => Some(Self::Clockwise),
            -180 | 180 => Some(Self::Half),
            90 | -270 => Some(Self::Counterclockwise),
            _ => None,
        }
    }

    /// FFmpeg filters that scale on the GPU, then download and turn the small
    /// frame. `size` is the displayed size, after the turn.
    fn gpu_filter(self, fps: &str, (width, height): (u32, u32)) -> String {
        let (w, h, turn) = match self {
            Self::None => (width, height, ""),
            Self::Clockwise => (height, width, "transpose=clock,"),
            Self::Half => (width, height, "hflip,vflip,"),
            Self::Counterclockwise => (height, width, "transpose=cclock,"),
        };
        format!(
            "{fps},scale_vaapi=w={w}:h={h}:format=nv12,hwdownload,format=nv12,{turn}scale={width}:{height},setsar=1"
        )
    }
}

#[cfg(test)]
const FRAME_BYTES: usize = (WIDTH * HEIGHT * 4) as usize;
const FRAME_QUEUE_CAP: usize = 4;
const AUDIO_CHANNELS: u16 = 2;
const AUDIO_SAMPLE_RATE: u32 = 48_000;
const AUDIO_CHUNK_SAMPLES: usize = 4096;
const AUDIO_CHUNK_BYTES: usize = AUDIO_CHUNK_SAMPLES * std::mem::size_of::<f32>();
const AUDIO_QUEUE_CAP: usize = 16;
const AUDIO_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const STALL_TIMEOUT: Duration = Duration::from_secs(10);
const FFMPEG_EXIT_TIMEOUT: Duration = Duration::from_secs(5);
const AUDIO_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// Video decoder threads: 4K and 1080p60 HEVC camera clips need more than two
/// to keep real time on a laptop CPU (#3583); four leaves room for the UI.
fn video_decode_threads(available: Option<usize>) -> usize {
    available.unwrap_or(2).clamp(2, 4)
}

fn bundled_helper(name: &str) -> Option<PathBuf> {
    // Resolve relative to the running executable so AppImage mounts and
    // extract-and-run work without adding private helpers to PATH.
    let exe = std::env::current_exe().ok()?;
    let path = exe.parent()?.parent()?.join("libexec/okilum").join(name);
    path.is_file().then_some(path)
}

fn ffmpeg_command() -> Command {
    Command::new(bundled_helper("ffmpeg").unwrap_or_else(|| "ffmpeg".into()))
}

impl VideoContainer {
    fn ffmpeg_input_args(self) -> &'static [&'static str] {
        match self {
            Self::Mp4 | Self::QuickTime => &["-f", "mov", "-enable_drefs", "0"],
            Self::Avi => &["-f", "avi"],
            Self::Matroska => &["-f", "matroska"],
        }
    }
}

pub(super) fn supports_path(path: &Path) -> bool {
    VideoContainer::from_path(path).is_some()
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
    rate: f32,
}

impl PlaybackClock {
    fn new_paused() -> Self {
        Self {
            playing: false,
            accumulated: Duration::ZERO,
            started_at: None,
            last_audio_pos: Duration::ZERO,
            using_audio: false,
            rate: 1.,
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
            self.accumulated + elapsed.mul_f32(self.rate)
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

impl FrameRate {
    fn sync_decision(
        self,
        pts: Duration,
        clock_pos: Duration,
        has_queued_frames: bool,
    ) -> SyncAction {
        if pts > clock_pos {
            SyncAction::Wait((pts - clock_pos).min(Duration::from_millis(20)))
        } else if clock_pos.saturating_sub(pts) >= self.pts(1) && has_queued_frames {
            SyncAction::DropLate
        } else {
            SyncAction::Present
        }
    }
}

struct PcmStreamSource {
    current: Vec<f32>,
    cursor: usize,
    sample_rate: u32,
    rx: mpsc::Receiver<Vec<f32>>,
    stopped: Arc<AtomicBool>,
}

impl PcmStreamSource {
    fn new(
        first: Vec<f32>,
        sample_rate: u32,
        rx: mpsc::Receiver<Vec<f32>>,
        stopped: Arc<AtomicBool>,
    ) -> Self {
        Self {
            current: first,
            cursor: 0,
            sample_rate,
            rx,
            stopped,
        }
    }
}

impl Iterator for PcmStreamSource {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.stopped.load(Ordering::Acquire) {
                return None;
            }
            if self.cursor < self.current.len() {
                let sample = self.current[self.cursor];
                self.cursor += 1;
                return Some(sample);
            }
            match self.rx.recv_timeout(Duration::from_millis(20)) {
                Ok(chunk) => {
                    self.current = chunk;
                    self.cursor = 0;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            }
        }
    }
}

impl Source for PcmStreamSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        AUDIO_CHANNELS
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

struct AudioWorker {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl AudioWorker {
    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for AudioWorker {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

enum AudioPipeline {
    Ready {
        _stream: OutputStream,
        sink: Sink,
        output_error: Arc<Mutex<Option<String>>>,
        worker: Option<AudioWorker>,
    },
    NoAudioTrack,
    OutputUnavailable,
}

impl Drop for AudioPipeline {
    fn drop(&mut self) {
        if let Self::Ready { sink, worker, .. } = self {
            if let Some(worker) = worker {
                worker.stop.store(true, Ordering::Release);
            }
            sink.stop();
            if let Some(mut worker) = worker.take() {
                worker.stop_and_join();
            }
        }
    }
}

impl AudioPipeline {
    fn open(
        file: File,
        container: VideoContainer,
        paused: Arc<AtomicBool>,
        session_stopped: &Arc<AtomicBool>,
        from: Duration,
    ) -> Self {
        match container {
            VideoContainer::Mp4 => {
                let Ok(mut audio) = super::mp4_audio::Mp4Audio::from_file(file) else {
                    return Self::NoAudioTrack;
                };
                if !from.is_zero() && audio.seek(from).is_err() {
                    return Self::OutputUnavailable;
                }
                Self::open_with_source(audio, None)
            }
            VideoContainer::QuickTime | VideoContainer::Avi | VideoContainer::Matroska => {
                Self::open_ffmpeg(file, container, paused, session_stopped, from)
            }
        }
    }

    fn open_ffmpeg(
        file: File,
        container: VideoContainer,
        paused: Arc<AtomicBool>,
        session_stopped: &Arc<AtomicBool>,
        from: Duration,
    ) -> Self {
        let output_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let error_slot = output_error.clone();
        let opened_stream = OutputStreamBuilder::from_default_device()
            .ok()
            .and_then(|builder| {
                builder
                    .with_error_callback(move |error| {
                        *error_slot.lock().unwrap() = Some(error.to_string());
                    })
                    .open_stream()
                    .ok()
            });
        // Match the output stream's native sample rate so FFmpeg handles any
        // resampling cleanly and rodio passes frames through without rate-converter drops.
        let sample_rate = opened_stream
            .as_ref()
            .map_or(AUDIO_SAMPLE_RATE, |stream| stream.config().sample_rate());

        let audio_stop = Arc::new(AtomicBool::new(false));
        let worker_stop = audio_stop.clone();
        let (pcm_tx, pcm_rx) = mpsc::sync_channel::<Vec<f32>>(AUDIO_QUEUE_CAP);
        let Ok(handle) = thread::Builder::new()
            .name("video-audio-decode".into())
            .spawn(move || {
                decode_audio_ffmpeg(
                    file,
                    container,
                    from,
                    sample_rate,
                    pcm_tx,
                    paused,
                    worker_stop,
                )
            })
        else {
            return Self::NoAudioTrack;
        };
        let mut worker = AudioWorker {
            stop: audio_stop.clone(),
            handle: Some(handle),
        };

        let deadline = Instant::now() + AUDIO_PROBE_TIMEOUT;
        let first_chunk = loop {
            if session_stopped.load(Ordering::Acquire) || Instant::now() >= deadline {
                drop(pcm_rx);
                worker.stop_and_join();
                return Self::NoAudioTrack;
            }
            match pcm_rx.recv_timeout(Duration::from_millis(25)) {
                Ok(chunk) if !chunk.is_empty() => break chunk,
                Ok(_) => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    drop(pcm_rx);
                    worker.stop_and_join();
                    return Self::NoAudioTrack;
                }
            }
        };

        let Some(mut stream) = opened_stream else {
            drop(pcm_rx);
            worker.stop_and_join();
            return Self::OutputUnavailable;
        };
        stream.log_on_drop(false);
        let sink = Sink::connect_new(stream.mixer());
        sink.pause();
        sink.append(PcmStreamSource::new(
            first_chunk,
            sample_rate,
            pcm_rx,
            audio_stop,
        ));
        Self::Ready {
            _stream: stream,
            sink,
            output_error,
            worker: Some(worker),
        }
    }

    fn open_with_source<S>(source: S, mut worker: Option<AudioWorker>) -> Self
    where
        S: Source + Send + 'static,
    {
        let output_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let error_slot = output_error.clone();
        let Ok(builder) = OutputStreamBuilder::from_default_device() else {
            drop(source);
            if let Some(worker) = worker.as_mut() {
                worker.stop_and_join();
            }
            return Self::OutputUnavailable;
        };
        let Ok(mut stream) = builder
            .with_error_callback(move |error| {
                *error_slot.lock().unwrap() = Some(error.to_string());
            })
            .open_stream()
        else {
            drop(source);
            if let Some(worker) = worker.as_mut() {
                worker.stop_and_join();
            }
            return Self::OutputUnavailable;
        };
        stream.log_on_drop(false);
        let sink = Sink::connect_new(stream.mixer());
        sink.pause();
        sink.append(source);
        Self::Ready {
            _stream: stream,
            sink,
            output_error,
            worker,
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

    fn set_volume(&self, volume: f32) {
        if let Self::Ready { sink, .. } = self {
            sink.set_volume(volume);
        }
    }

    fn set_rate(&self, rate: f32) {
        if let Self::Ready { sink, .. } = self {
            sink.set_speed(rate);
        }
    }

    fn position(&self) -> Option<Duration> {
        match self {
            Self::Ready { sink, .. } if !sink.empty() => Some(sink.get_pos().mul_f32(sink.speed())),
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
        *self = Self::NoAudioTrack;
    }
}

fn bytes_to_f32_samples(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<{ std::mem::size_of::<f32>() }>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect()
}

fn send_audio_chunk(
    pcm_tx: &mpsc::SyncSender<Vec<f32>>,
    mut samples: Vec<f32>,
    stopped: &Arc<AtomicBool>,
) -> bool {
    loop {
        if stopped.load(Ordering::Acquire) {
            return false;
        }
        match pcm_tx.try_send(samples) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Full(returned)) => {
                samples = returned;
                thread::sleep(Duration::from_millis(15));
            }
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
        }
    }
}

fn decode_audio_ffmpeg(
    file: File,
    container: VideoContainer,
    from: Duration,
    sample_rate: u32,
    pcm_tx: mpsc::SyncSender<Vec<f32>>,
    paused: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
) {
    let Ok((mut reader, writer)) = UnixStream::pair() else {
        return;
    };
    if reader
        .set_read_timeout(Some(Duration::from_millis(100)))
        .is_err()
    {
        return;
    }
    let seek = from.as_secs_f64().to_string();
    let sample_rate_arg = sample_rate.to_string();
    let Ok(mut child) = ffmpeg_command()
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-max_alloc",
            "67108864",
            "-protocol_whitelist",
            "file",
        ])
        .args(container.ffmpeg_input_args())
        .args(
            (!from.is_zero())
                .then_some(["-ss", seek.as_str()])
                .into_iter()
                .flatten(),
        )
        .args([
            "-threads",
            "1",
            "-i",
            "/proc/self/fd/0",
            "-map",
            "0:a:0",
            "-vn",
            "-sn",
            "-dn",
            "-ac",
            "2",
            "-ar",
            &sample_rate_arg,
            "-c:a",
            "pcm_f32le",
            "-f",
            "f32le",
            "pipe:1",
        ])
        .stdin(file)
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };

    let mut raw = vec![0u8; AUDIO_CHUNK_BYTES];
    let mut offset = 0usize;
    let mut last_progress = Instant::now();

    while !stopped.load(Ordering::Acquire) {
        if paused.load(Ordering::Acquire) {
            last_progress = Instant::now();
            thread::sleep(Duration::from_millis(20));
            continue;
        }
        match reader.read(&mut raw[offset..]) {
            Ok(0) => {
                let aligned = offset - (offset % std::mem::size_of::<f32>());
                if aligned > 0 {
                    let samples = bytes_to_f32_samples(&raw[..aligned]);
                    let _ = send_audio_chunk(&pcm_tx, samples, &stopped);
                }
                break;
            }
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
                    break;
                }
                continue;
            }
            Err(_) => break,
        }
        if offset == AUDIO_CHUNK_BYTES {
            let samples = bytes_to_f32_samples(&raw);
            offset = 0;
            if !send_audio_chunk(&pcm_tx, samples, &stopped) {
                break;
            }
            last_progress = Instant::now();
        }
    }

    let _ = child.kill();
    let _ = child.wait();
}

fn open_video(root: &Path, relative: &str) -> anyhow::Result<(File, VideoContainer)> {
    let root = root.canonicalize()?;
    let path = reader_files::checked_path(&root, relative)?;
    let container = VideoContainer::from_path(&path).ok_or_else(|| {
        anyhow::anyhow!("This video format is not supported for in-app playback.")
    })?;
    anyhow::ensure!(path.is_file(), "The video file is no longer available.");
    let video_file = File::open(&path)?;
    let fd_path = format!("/proc/self/fd/{}", video_file.as_raw_fd());
    let opened = std::fs::read_link(&fd_path)?;
    anyhow::ensure!(
        opened.starts_with(&root) && video_file.metadata()?.is_file(),
        "The video file is no longer available."
    );
    Ok((video_file, container))
}

pub(super) fn poster(root: &Path, relative: &str) -> anyhow::Result<Poster> {
    still_frame(root, relative, Duration::ZERO, POSTER_LIMIT)
}

pub(super) fn thumbnail(root: &Path, relative: &str, at: Duration) -> anyhow::Result<Poster> {
    still_frame(root, relative, at, 240)
}

fn still_frame(root: &Path, relative: &str, at: Duration, limit: u32) -> anyhow::Result<Poster> {
    let (file, container) = open_video(root, relative)?;
    still_frame_from_file(file, container, at, limit)
}

fn still_frame_from_file(
    file: File,
    container: VideoContainer,
    at: Duration,
    limit: u32,
) -> anyhow::Result<Poster> {
    let scale = format!(
        "scale=w='max(2,trunc(min(min(iw,{limit}),{limit}*dar)/2)*2)':h='max(2,trunc(ow/dar/2)*2)',setsar=1"
    );
    let seek = at.as_secs_f64().to_string();
    let mut child = ffmpeg_command()
        .args([
            "-hide_banner",
            "-nostdin",
            "-max_alloc",
            "67108864",
            "-protocol_whitelist",
            "file",
        ])
        .args(container.ffmpeg_input_args())
        .args(
            (!at.is_zero())
                .then_some(["-ss", seek.as_str()])
                .into_iter()
                .flatten(),
        )
        .args([
            "-threads",
            "2",
            "-i",
            "/proc/self/fd/0",
            "-map",
            "0:V:0",
            "-an",
            "-sn",
            "-dn",
            "-frames:v",
            "1",
            "-filter_threads",
            "1",
            "-vf",
            &scale,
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
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| anyhow::anyhow!("FFmpeg is required for in-app video playback."))?;
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let pixels = thread::spawn(move || {
        let mut data = Vec::new();
        stdout
            .take(u64::from(limit * limit * 4) + 1)
            .read_to_end(&mut data)?;
        Ok::<_, io::Error>(data)
    });
    let diagnostics = thread::spawn(move || {
        let mut prefix = Vec::new();
        stderr.by_ref().take(65536).read_to_end(&mut prefix)?;
        io::copy(&mut stderr, &mut io::sink())?;
        Ok::<_, io::Error>(prefix)
    });
    let deadline = Instant::now() + FFMPEG_EXIT_TIMEOUT;
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break false;
            }
        }
    };
    let pixels = pixels
        .join()
        .map_err(|_| anyhow::anyhow!("Poster worker failed."))??;
    let diagnostics = diagnostics
        .join()
        .map_err(|_| anyhow::anyhow!("Poster worker failed."))??;
    poster_from_process(success, pixels, &String::from_utf8_lossy(&diagnostics))
}

const UNSUPPORTED_VIDEO_CODEC: &str = "This FFmpeg build does not support the video codec.";

fn is_unsupported_video_codec(diagnostics: &str) -> bool {
    // FFmpeg's poster log includes file metadata. Even continuation lines in
    // metadata values have an indented field separator, so match from column one.
    static MISSING_DECODER: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?m)^(?:\[vist#\d+:\d+/[^\s\]]+ @ 0x[[:xdigit:]]+\] ",
            r"Decoding requested, but no decoder found for: \S+",
            r"|Decoder \(codec \S+\) not found for input stream #\d+:\d+",
            r"|Decoder not found)\r?$",
        ))
        .expect("valid FFmpeg diagnostic pattern")
    });
    MISSING_DECODER.is_match(diagnostics)
}

fn poster_from_process(
    success: bool,
    pixels: Vec<u8>,
    diagnostics: &str,
) -> anyhow::Result<Poster> {
    if !success {
        if is_unsupported_video_codec(diagnostics) {
            anyhow::bail!("{UNSUPPORTED_VIDEO_CODEC}");
        }
        anyhow::bail!("FFmpeg could not read a poster from this video.");
    }
    poster_from_output(pixels, diagnostics).map_err(|error| {
        if is_unsupported_video_codec(diagnostics) {
            anyhow::anyhow!("{UNSUPPORTED_VIDEO_CODEC}")
        } else {
            error
        }
    })
}

fn poster_from_output(pixels: Vec<u8>, diagnostics: &str) -> anyhow::Result<Poster> {
    let (input, output) = diagnostics
        .split_once("Output #0")
        .unwrap_or((diagnostics, ""));
    let dimensions = regex::Regex::new(r", (\d+)x(\d+)(?:[ ,]|$)").unwrap();
    let size = |line: &str| -> Option<(u32, u32)> {
        let captures = dimensions.captures(line)?;
        Some((captures[1].parse().ok()?, captures[2].parse().ok()?))
    };
    let (width, height) = output
        .lines()
        .find(|line| line.contains("Video: rawvideo"))
        .and_then(size)
        .ok_or_else(|| anyhow::anyhow!("FFmpeg did not report the poster size."))?;
    anyhow::ensure!(
        width <= POSTER_LIMIT && height <= POSTER_LIMIT,
        "Video poster exceeds the decoding limit."
    );
    let mut frame_rate = FrameRate::default();
    let mut codec = None;
    let mut display_size = None;
    let mut turn = None;
    let mut source_rate = FrameRate::default().0;
    // The mapped stream, which need not be the first stream when cover art exists.
    if let Some(stream_id) = input
        .split("Stream mapping:")
        .nth(1)
        .and_then(|mapping| mapping.lines().find_map(|line| line.split_once(" -> ")))
        .map(|(stream, _)| stream.trim())
    {
        let tracks = input.split("Stream #");
        for track in tracks {
            if let Some(header) = track
                .strip_prefix(stream_id.trim_start_matches("Stream #"))
                .filter(|rest| rest.starts_with([':', '[', '(']))
            {
                let line = header.lines().next().unwrap_or_default();
                let name = line
                    .split_once("Video: ")
                    .and_then(|(_, video)| video.split_whitespace().next());
                let rotation = header
                    .lines()
                    .find_map(|line| {
                        line.split_once("rotation of ")?
                            .1
                            .split_whitespace()
                            .next()?
                            .parse::<f64>()
                            .ok()
                    })
                    .unwrap_or(0.);
                turn = Turn::from_rotation(rotation);
                display_size = size(line).map(|(w, h)| {
                    let (sin, cos) = rotation.to_radians().sin_cos();
                    (
                        (f64::from(w) * cos.abs() + f64::from(h) * sin.abs()).round() as u32,
                        (f64::from(w) * sin.abs() + f64::from(h) * cos.abs()).round() as u32,
                    )
                });
                frame_rate = FrameRate::from_stream(line);
                // Every source frame is decoded, also above the playback cap.
                source_rate = line
                    .split(',')
                    .find_map(|part| part.trim().strip_suffix(" fps")?.parse().ok())
                    .unwrap_or(frame_rate.0);
                codec = name.map(super::codec_label);
                break;
            }
        }
    }
    let gpu_turn = turn.filter(|_| {
        display_size
            .is_some_and(|(w, h)| f64::from(w) * f64::from(h) * source_rate > GPU_DECODE_PIXEL_RATE)
    });
    // Without stream mapping, the first input video stream is the only
    // source-size report left; playback needs it to avoid the poster cap.
    if display_size.is_none() {
        display_size = input
            .lines()
            .find(|line| line.contains("Video: "))
            .and_then(size);
    }
    let frame = image::RgbaImage::from_raw(width, height, pixels)
        .ok_or_else(|| anyhow::anyhow!("FFmpeg returned an incomplete video poster."))?;
    Ok(Poster {
        frame_rate,
        gpu_turn,
        ..Poster::new(frame, display_size, codec)
    })
}

pub(super) fn run_session(
    root: &Path,
    relative: &str,
    options: SessionOptions,
    cmd_rx: mpsc::Receiver<PlayerCommand>,
    ui_tx: &Sender<UiEvent>,
    stopped: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let (video_file, container) = open_video(root, relative)?;
    let fd_path = format!("/proc/self/fd/{}", video_file.as_raw_fd());
    let (frame_width, frame_height) = options.frame_size.unwrap_or((WIDTH, HEIGHT));
    let audio_file = File::open(&fd_path)?;
    // Inline embeds and playback started before the poster arrives have no
    // cached metadata. Probe a tiny still from the same checked file.
    let frame_rate = options.frame_rate.unwrap_or_else(|| {
        File::open(&fd_path)
            .ok()
            .and_then(|file| still_frame_from_file(file, container, Duration::ZERO, 16).ok())
            .map(|poster| poster.frame_rate)
            .unwrap_or_default()
    });

    let paused = Arc::new(AtomicBool::new(false));
    let paused_decode = paused.clone();
    let paused_audio = paused.clone();
    let decode_stop = Arc::new(AtomicBool::new(false));
    let decode_stop_worker = decode_stop.clone();
    let (frame_tx, frame_rx) = async_channel::bounded::<DecodedFrame>(FRAME_QUEUE_CAP);

    let decode_handle = thread::Builder::new()
        .name("video-decode".into())
        .spawn(move || {
            decode_video(
                video_file,
                container,
                VideoOutput {
                    frame_size: options.frame_size,
                    frame_rate,
                    gpu: bundled_helper("ffmpeg-vaapi").zip(options.gpu_turn),
                },
                options.from,
                frame_tx,
                paused_decode,
                decode_stop_worker,
            )
        })
        .map_err(|_| anyhow::anyhow!("Could not start the video decoder."))?;

    let mut audio = AudioPipeline::open(audio_file, container, paused_audio, stopped, options.from);
    audio.set_rate(options.rate);
    audio.set_volume(options.volume);
    let mut clock = PlaybackClock::new_paused();
    clock.rate = options.rate;
    let mut is_paused = !options.playing;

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
                }
                Ok(PlayerCommand::Resume) => {
                    is_paused = false;
                    paused.store(false, Ordering::Release);
                }
                Ok(PlayerCommand::Volume(volume)) => audio.set_volume(volume),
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

        paused.store(is_paused, Ordering::Release);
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
        if !send_frame_to_ui(ui_tx, frame_width, frame_height, first_frame.pixels) {
            stopped.store(true, Ordering::Release);
            return Ok(());
        }

        let mut pending: Option<DecodedFrame> = None;
        let mut reported_audio_error = false;
        let mut last_position = Instant::now();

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
                let pts = frame_rate.pts(frame.index);
                let now = Instant::now();
                let now_pos = clock.position(audio.position(), now);
                if options.frame_size.is_some()
                    && now.duration_since(last_position) >= Duration::from_millis(100)
                {
                    last_position = now;
                    let _ = ui_tx.try_send(UiEvent::Position(options.from + now_pos));
                }
                match frame_rate.sync_decision(pts, now_pos, !frame_rx.is_empty()) {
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
                        if !send_frame_to_ui(ui_tx, frame_width, frame_height, frame.pixels) {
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
        PlayerCommand::Volume(volume) => {
            audio.set_volume(volume);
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

#[derive(Default)]
struct VideoOutput {
    frame_size: Option<(u32, u32)>,
    frame_rate: FrameRate,
    /// The GPU decoder and the turn it must apply, for clips the CPU cannot keep up with.
    gpu: Option<(PathBuf, Turn)>,
}

fn decode_video(
    file: File,
    container: VideoContainer,
    output: VideoOutput,
    from: Duration,
    frame_tx: Sender<DecodedFrame>,
    paused: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let mut sent = 0;
    if let Some(((helper, turn), size)) = output.gpu.as_ref().zip(output.frame_size) {
        let filter = turn.gpu_filter(&output.frame_rate.filter(from), size);
        // A second open file, so the software fallback starts with its own offset.
        let gpu_file = File::open(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
        let mut command = Command::new(helper);
        command.args(["-hwaccel", "vaapi", "-hwaccel_output_format", "vaapi"]);
        let result = decode_with(
            command, "1", &filter, gpu_file, container, &output, from, &mut sent, &frame_tx,
            &paused, &stopped,
        );
        if result.is_ok() {
            return result;
        }
        // No usable driver, or it gave up: continue on the CPU from the next frame.
        log::info!("GPU video decoding stopped after {sent} frames; using the CPU");
    }
    let threads =
        video_decode_threads(thread::available_parallelism().ok().map(usize::from)).to_string();
    let from = from + output.frame_rate.pts(sent);
    let fps = output.frame_rate.filter(from);
    let filter = output.frame_size.map_or_else(
        || format!(
            "{fps},scale=w='max(2,trunc(min({WIDTH},{HEIGHT}*dar)/2)*2)':h='max(2,trunc(min({HEIGHT},{WIDTH}/dar)/2)*2)',setsar=1,pad={WIDTH}:{HEIGHT}:(ow-iw)/2:(oh-ih)/2"
        ),
        |(width, height)| format!("{fps},scale={width}:{height},setsar=1"),
    );
    decode_with(
        ffmpeg_command(),
        &threads,
        &filter,
        file,
        container,
        &output,
        from,
        &mut sent,
        &frame_tx,
        &paused,
        &stopped,
    )
}

/// Runs one FFmpeg decoder and counts the frames it delivered in `sent`.
#[allow(clippy::too_many_arguments)]
fn decode_with(
    mut command: Command,
    decode_threads: &str,
    filter: &str,
    file: File,
    container: VideoContainer,
    output: &VideoOutput,
    from: Duration,
    sent: &mut u64,
    frame_tx: &Sender<DecodedFrame>,
    paused: &Arc<AtomicBool>,
    stopped: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let (mut reader, writer) = UnixStream::pair()?;
    reader.set_read_timeout(Some(Duration::from_millis(100)))?;
    let (width, height) = output.frame_size.unwrap_or((WIDTH, HEIGHT));
    // Pass the already checked, seekable file as stdin. A file protocol and
    // container-specific demuxer whitelist keeps playlists and remote inputs out of this path.
    let seek = from.as_secs_f64().to_string();
    let mut child = command
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-max_alloc",
            "67108864",
            "-protocol_whitelist",
            "file",
        ])
        .args(container.ffmpeg_input_args())
        .args(
            (!from.is_zero())
                .then_some(["-ss", seek.as_str()])
                .into_iter()
                .flatten(),
        )
        .args([
            "-threads",
            decode_threads,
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
            filter,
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
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                anyhow::anyhow!("FFmpeg is required for in-app video playback.")
            } else {
                anyhow::anyhow!("Could not start FFmpeg.")
            }
        })?;

    // The command keeps our copy of the writing end; the reader sees the end of
    // the video only once it is closed.
    drop(command);

    let mut stderr = child.stderr.take().expect("FFmpeg stderr is piped");
    let diagnostics = thread::spawn(move || {
        let mut prefix = Vec::new();
        let _ = stderr.by_ref().take(8192).read_to_end(&mut prefix);
        let _ = io::copy(&mut stderr, &mut io::sink());
        prefix
    });

    let result = (|| {
        let has_frame = read_frames(
            &mut reader,
            frame_tx,
            paused,
            stopped,
            (width * height * 4) as usize,
            sent,
        )?;
        if stopped.load(Ordering::Acquire) || frame_tx.is_closed() {
            return Ok(true);
        }
        let exit_deadline = Instant::now() + FFMPEG_EXIT_TIMEOUT;
        while !stopped.load(Ordering::Acquire) && Instant::now() < exit_deadline {
            if let Some(status) = child.try_wait()? {
                return Ok(has_frame && status.success());
            }
            thread::sleep(Duration::from_millis(10));
        }
        anyhow::ensure!(stopped.load(Ordering::Acquire), "Video decoding timed out.");
        Ok(true)
    })();
    let _ = child.kill();
    let _ = child.wait();
    let diagnostics = diagnostics.join().unwrap_or_default();
    if result? {
        return Ok(());
    }
    let diagnostic = String::from_utf8_lossy(&diagnostics);
    if is_unsupported_video_codec(&diagnostic) {
        anyhow::bail!("{UNSUPPORTED_VIDEO_CODEC}");
    }
    anyhow::bail!("FFmpeg could not play this video.")
}

fn read_frames(
    reader: &mut UnixStream,
    frame_tx: &Sender<DecodedFrame>,
    paused: &Arc<AtomicBool>,
    stopped: &Arc<AtomicBool>,
    frame_bytes: usize,
    sent: &mut u64,
) -> anyhow::Result<bool> {
    let mut pixels = vec![0; frame_bytes];
    let mut offset = 0;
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
        if offset == frame_bytes {
            offset = 0;
            has_frame = true;
            let mut frame = DecodedFrame {
                index: *sent,
                pixels,
            };
            loop {
                if stopped.load(Ordering::Acquire) {
                    return Ok(has_frame);
                }
                match frame_tx.try_send(frame) {
                    Ok(()) => {
                        *sent += 1;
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
            pixels = vec![0; frame_bytes];
        }
    }
    Ok(has_frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn poster_uses_the_mapped_video_stream_and_its_rotation() {
        let diagnostics = "\
  Stream #0:0: Video: mjpeg, yuvj420p, 600x600 (attached pic)
  Stream #0:1[0x2](und): Video: h264 (High), yuv420p, 1920x1080, 25 fps, 25 tbr
    Side data:
      displaymatrix: rotation of -90.00 degrees
Stream mapping:
  Stream #0:1 -> #0:0 (h264 (native) -> rawvideo (native))
Output #0, rawvideo, to 'pipe:1':
  Stream #0:0: Video: rawvideo, rgba, 2x4, 30 fps";
        let poster = poster_from_output(vec![0; 2 * 4 * 4], diagnostics).unwrap();
        assert_eq!(poster.frame_rate, FrameRate(25.));
        assert_eq!(poster.frame_size(), (2, 4));
        assert_eq!(poster.display_size, Some((1080, 1920)));
        assert_eq!(poster.codec.as_deref(), Some("H.264"));
    }

    #[test]
    fn heavy_camera_clips_decode_on_the_gpu_at_display_size() {
        let poster = |size: &str, rotation: &str, fps: u32| {
            let diagnostics = format!(
                "\
  Stream #0:0[0x1](und): Video: hevc (Main 10), yuv420p10le(tv), {size}, 49227 kb/s, {fps} fps, {fps} tbr
    Side data:
      Display Matrix: rotation of {rotation} degrees
Stream mapping:
  Stream #0:0 -> #0:0 (hevc (native) -> rawvideo (native))
Output #0, rawvideo, to 'pipe:1':
  Stream #0:0: Video: rawvideo, bgra, 2x4, 30 fps"
            );
            poster_from_output(vec![0; 2 * 4 * 4], &diagnostics).unwrap()
        };
        let phone = poster("3840x2160", "-90.00", 30);
        assert_eq!(phone.gpu_turn, Some(Turn::Clockwise));
        let size = super::super::fit_display(phone.playback_frame_size(), Some((3840, 2160)));
        assert_eq!(size, (1216, 2160));
        assert_eq!(
            Turn::Clockwise.gpu_filter("fps=30", size),
            "fps=30,scale_vaapi=w=2160:h=1216:format=nv12,hwdownload,format=nv12,transpose=clock,scale=1216:2160,setsar=1"
        );
        // Smaller clips and unusual rotations stay on the CPU decoder.
        assert_eq!(poster("1920x1080", "-90.00", 60).gpu_turn, None);
        assert_eq!(poster("3840x2160", "12.00", 30).gpu_turn, None);
        // Slow-motion clips play at 60 FPS but decode every source frame.
        let slow_motion = poster("1920x1080", "0.00", 120);
        assert_eq!(slow_motion.frame_rate, FrameRate(60.));
        assert_eq!(slow_motion.gpu_turn, Some(Turn::None));
        // Wayland bounds use the integer output scale, X11 bounds the exact one.
        assert_eq!(super::super::display_scale("Wayland", 1.5), 2.);
        assert_eq!(super::super::display_scale("X11", 1.5), 1.5);
        // Never scaled up, and unlimited while the display is unknown.
        assert_eq!(
            super::super::fit_display((640, 360), Some((3840, 2160))),
            (640, 360)
        );
        assert_eq!(super::super::fit_display((3840, 2160), None), (3840, 2160));
    }

    #[test]
    fn poster_requires_raw_output_dimensions() {
        let diagnostics = "  Stream #0:0: Video: h264, yuv420p, 1920x1080";
        let error = poster_from_output(Vec::new(), diagnostics).err().unwrap();
        assert_eq!(error.to_string(), "FFmpeg did not report the poster size.");
    }

    #[test]
    fn poster_reports_unsupported_video_codec() {
        // FFmpeg 8.1.4 without an AV1 decoder (poster and playback).
        let av1_poster = r"Input #0, mov,mp4,m4a,3gp,3g2,mj2, from '/proc/self/fd/0':
  Metadata:
    major_brand     : isom
    minor_version   : 512
    compatible_brands: isomav01iso2mp41
    encoder         : Lavf62.3.100
  Duration: 00:00:01.00, start: 0.000000, bitrate: 7 kb/s
  Stream #0:0[0x1](und): Video: av1 (av01 / 0x31307661), none(progressive), 64x64, 0 kb/s, SAR 1:1 DAR 1:1, 4 fps, 4 tbr, 16384 tbn (default)
    Metadata:
      handler_name    : VideoHandler
      encoder         : Lavc62.11.100 libsvtav1
[in#0/mov,mp4,m4a,3gp,3g2,mj2 @ 0x648722eac9c0] Codec AVOption threads (set the number of threads) has not been used for any stream. The most likely reason is either wrong type (e.g. a video option with no video streams) or that it is a private option of some decoder which was not actually used for any stream.
[vist#0:0/av1 @ 0x648722eb71c0] Decoding requested, but no decoder found for: av1
Error opening output file pipe:1.
Error opening output files: Invalid argument";
        let av1_playback = r"[vist#0:0/av1 @ 0x5741e3a55180] Decoding requested, but no decoder found for: av1
Error opening output file pipe:1.
Error opening output files: Invalid argument";
        for diagnostics in [
            av1_poster,
            av1_playback,
            "Decoder (codec av1) not found for input stream #0:0",
            "Decoder not found",
        ] {
            let error = poster_from_process(false, Vec::new(), diagnostics)
                .err()
                .unwrap();
            assert_eq!(
                error.to_string(),
                "This FFmpeg build does not support the video codec."
            );
            let error = poster_from_process(true, Vec::new(), diagnostics)
                .err()
                .unwrap();
            assert_eq!(
                error.to_string(),
                "This FFmpeg build does not support the video codec."
            );
        }
    }

    #[test]
    fn damaged_video_is_not_an_unsupported_codec() {
        // Excerpts from the same FFmpeg build with zeroed H.264 samples.
        let damaged = r"[h264 @ 0x5ffffc121d80] Invalid NAL unit size (0 > 715).
[h264 @ 0x5ffffc121d80] missing picture in access unit with size 719
[h264 @ 0x5ffffc121d80] Invalid NAL unit size (0 > 715).
[h264 @ 0x5ffffc121d80] Error splitting the input into NAL units.";
        let titled_poster = r"Input #0, mov,mp4,m4a,3gp,3g2,mj2, from '/proc/self/fd/0':
  Metadata:
    major_brand     : isom
    minor_version   : 512
    compatible_brands: isomiso2avc1mp41
    title           : Decoder not found
    encoder         : Lavf62.3.100
    comment         : First line
                    : [vist#0:0/av1 @ 0x619357f44800] Decoding requested, but no decoder found for: av1
                    : Decoder (codec av1) not found for input stream #0:0
                    : Decoder not found
  Duration: 00:00:01.00, start: 0.000000, bitrate: 15 kb/s
  Stream #0:0[0x1](und): Video: h264 (avc1 / 0x31637661), none, 64x64, 6 kb/s, SAR 1:1 DAR 1:1, 4 fps, 4 tbr, 16384 tbn (default)
    Metadata:
      handler_name    : VideoHandler
      encoder         : Lavc62.11.100 libx264
Stream mapping:
  Stream #0:0 -> #0:0 (h264 (native) -> rawvideo (native))";
        let titled_playback = r"[h264 @ 0x5a14bffe1d80] Invalid NAL unit size (0 > 715).
[h264 @ 0x5a14bffe1d80] missing picture in access unit with size 719
[h264 @ 0x5a14bffe1d80] Invalid NAL unit size (0 > 715).
[h264 @ 0x5a14bffe1d80] Error splitting the input into NAL units.";

        for (name, diagnostics) in [
            ("damaged H.264", damaged),
            ("damaged H.264 with metadata (poster)", titled_poster),
            ("damaged H.264 with metadata (playback)", titled_playback),
        ] {
            let error = poster_from_process(false, Vec::new(), diagnostics)
                .err()
                .unwrap();
            assert_eq!(
                error.to_string(),
                "FFmpeg could not read a poster from this video.",
                "{name}"
            );
        }
    }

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
    fn video_decode_threads_stay_between_two_and_four() {
        assert_eq!(video_decode_threads(None), 2);
        assert_eq!(video_decode_threads(Some(1)), 2);
        assert_eq!(video_decode_threads(Some(3)), 3);
        assert_eq!(video_decode_threads(Some(16)), 4);
    }

    #[test]
    fn source_rate_paces_frames_and_bounds_lateness() {
        for fps in [24, 25, 30, 60, 120] {
            let rate = FrameRate::from_stream(&format!("Video: h264, {fps} fps, {fps} tbr"));
            assert_eq!(rate.pts(fps.min(60)), Duration::from_secs(1));
            assert_eq!(
                rate.sync_decision(Duration::ZERO, rate.pts(1), true),
                SyncAction::DropLate
            );
            assert_eq!(
                rate.sync_decision(Duration::ZERO, rate.pts(1), false),
                SyncAction::Present
            );
        }
        assert_eq!(
            FrameRate::from_stream("29.97 fps, 29.97 tbr"),
            FrameRate(29.97)
        );
    }

    #[test]
    fn uncertain_cadence_uses_thirty_fps() {
        for line in [
            "",
            "90k tbn",
            "0 fps",
            "0/0 fps",
            "-1 fps",
            "0.5 fps, 0.5 tbr",
            "1e-300 fps, 1e-300 tbr",
            "NaN fps",
            "inf fps",
            "23.5 fps, 60 tbr",
        ] {
            assert_eq!(FrameRate::from_stream(line), FrameRate(30.), "{line}");
        }
    }

    #[test]
    fn sync_decision_waits_presents_and_drops_late_frames() {
        let rate = FrameRate::default();
        assert_eq!(
            rate.sync_decision(Duration::from_millis(500), Duration::from_millis(490), true),
            SyncAction::Wait(Duration::from_millis(10))
        );
        assert_eq!(
            rate.sync_decision(Duration::from_millis(500), Duration::from_millis(400), true),
            SyncAction::Wait(Duration::from_millis(20))
        );
        assert_eq!(
            rate.sync_decision(Duration::from_millis(500), Duration::from_millis(520), true),
            SyncAction::Present
        );
        assert_eq!(
            rate.sync_decision(Duration::from_millis(500), Duration::from_millis(800), true),
            SyncAction::DropLate
        );
        // Never drop when there are no newer frames queued.
        assert_eq!(
            rate.sync_decision(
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
        let mut decoder = super::super::mp4_audio::Mp4Audio::from_file(tone)
            .expect("Tone.mp4 should have playable AAC audio");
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
            super::super::mp4_audio::Mp4Audio::from_file(video_only).is_err(),
            "Prism.mp4 is video-only and must not report an audio track"
        );
    }

    #[test]
    fn video_container_maps_supported_extensions_and_ffmpeg_args() {
        assert_eq!(
            VideoContainer::from_path(Path::new("clip.mp4")),
            Some(VideoContainer::Mp4)
        );
        assert_eq!(
            VideoContainer::from_path(Path::new("CLIP.AVI")),
            Some(VideoContainer::Avi)
        );
        assert_eq!(
            VideoContainer::from_path(Path::new("movie.Mkv")),
            Some(VideoContainer::Matroska)
        );
        for name in ["clip.mov", "Portrait.MOV", "export.M4v"] {
            assert_eq!(
                VideoContainer::from_path(Path::new(name)),
                Some(VideoContainer::QuickTime)
            );
        }
        assert_eq!(
            VideoContainer::from_path(Path::new("clip.webm")),
            Some(VideoContainer::Matroska)
        );
        assert_eq!(
            VideoContainer::Mp4.ffmpeg_input_args(),
            &["-f", "mov", "-enable_drefs", "0"]
        );
        assert_eq!(VideoContainer::Avi.ffmpeg_input_args(), &["-f", "avi"]);
        assert_eq!(
            VideoContainer::Matroska.ffmpeg_input_args(),
            &["-f", "matroska"]
        );
    }

    #[test]
    fn pcm_stream_source_yields_chunks_and_honors_stop() {
        let (tx, rx) = mpsc::sync_channel(4);
        let stopped = Arc::new(AtomicBool::new(false));
        tx.send(vec![0.5, -0.5]).unwrap();
        drop(tx);

        let source =
            PcmStreamSource::new(vec![0.25, -0.25], AUDIO_SAMPLE_RATE, rx, stopped.clone());
        assert_eq!(source.channels(), AUDIO_CHANNELS);
        assert_eq!(source.sample_rate(), AUDIO_SAMPLE_RATE);
        let samples: Vec<f32> = source.collect();
        assert_eq!(samples, vec![0.25, -0.25, 0.5, -0.5]);

        let (_tx2, rx2) = mpsc::sync_channel(4);
        stopped.store(true, Ordering::Release);
        let mut stopped_source = PcmStreamSource::new(vec![1.0], AUDIO_SAMPLE_RATE, rx2, stopped);
        assert_eq!(stopped_source.next(), None);
    }

    #[test]
    fn ffmpeg_decodes_avi_and_mkv_video_and_audio_and_rejects_corrupt() {
        let ffmpeg_ok = Command::new("ffmpeg")
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ffmpeg_ok {
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let avi_path = dir.path().join("sample.avi");
        let mkv_path = dir.path().join("sample.mkv");
        let corrupt_path = dir.path().join("corrupt.mkv");
        std::fs::write(&corrupt_path, b"not a valid matroska file").unwrap();

        for (path, container, vcodec, acodec) in [
            (&avi_path, "avi", "mpeg4", "pcm_s16le"),
            (&mkv_path, "matroska", "mpeg4", "aac"),
        ] {
            let status = Command::new("ffmpeg")
                .args([
                    "-y",
                    "-nostdin",
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=red:s=160x90:r=12:d=1",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:sample_rate=48000:duration=1",
                    "-c:v",
                    vcodec,
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    acodec,
                    "-ac",
                    "2",
                    "-ar",
                    "48000",
                    "-f",
                    container,
                ])
                .arg(path)
                .status()
                .unwrap();
            assert!(status.success(), "failed to generate {}", path.display());
        }

        for (path, container) in [
            (&avi_path, VideoContainer::Avi),
            (&mkv_path, VideoContainer::Matroska),
        ] {
            let (frame_tx, frame_rx) = async_channel::bounded(FRAME_QUEUE_CAP);
            let paused = Arc::new(AtomicBool::new(false));
            let stopped = Arc::new(AtomicBool::new(false));
            let file = File::open(path).unwrap();
            let stopped_worker = stopped.clone();
            let handle = thread::spawn(move || {
                decode_video(
                    file,
                    container,
                    VideoOutput::default(),
                    Duration::ZERO,
                    frame_tx,
                    paused,
                    stopped_worker,
                )
            });
            let first_frame = frame_rx
                .recv_blocking()
                .expect("expected at least one decoded video frame");
            assert_eq!(first_frame.pixels.len(), FRAME_BYTES);
            stopped.store(true, Ordering::Release);
            drop(frame_rx);
            handle.join().unwrap().unwrap();

            let (pcm_tx, pcm_rx) = mpsc::sync_channel(AUDIO_QUEUE_CAP);
            let audio_paused = Arc::new(AtomicBool::new(false));
            let audio_stopped = Arc::new(AtomicBool::new(false));
            let audio_file = File::open(path).unwrap();
            let audio_stopped_worker = audio_stopped.clone();
            let audio_handle = thread::spawn(move || {
                decode_audio_ffmpeg(
                    audio_file,
                    container,
                    Duration::ZERO,
                    AUDIO_SAMPLE_RATE,
                    pcm_tx,
                    audio_paused,
                    audio_stopped_worker,
                );
            });
            let chunk = pcm_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("expected decoded primary audio samples");
            let peak = chunk.iter().copied().map(f32::abs).fold(0.0_f32, f32::max);
            assert!(peak > 0.05, "expected audible PCM tone, got peak {peak}");
            audio_stopped.store(true, Ordering::Release);
            drop(pcm_rx);
            audio_handle.join().unwrap();
        }

        let (frame_tx, frame_rx) = async_channel::bounded(FRAME_QUEUE_CAP);
        let paused = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        let corrupt = File::open(&corrupt_path).unwrap();
        let result = decode_video(
            corrupt,
            VideoContainer::Matroska,
            VideoOutput::default(),
            Duration::ZERO,
            frame_tx,
            paused,
            stopped,
        );
        drop(frame_rx);
        assert!(
            result.is_err(),
            "corrupt MKV must fail with a readable error"
        );
    }

    #[test]
    fn playback_frame_size_uses_native_source_not_the_poster_cap() {
        // #3717: the poster is capped at 960px, but file playback must decode
        // at the source size or the pane/fullscreen view upscales a low-res frame.
        let poster = Poster::new(image::RgbaImage::new(960, 540), Some((1920, 1080)), None);
        assert_eq!(poster.frame_size(), (960, 540));
        assert_eq!(poster.playback_frame_size(), (1920, 1080));

        let portrait = Poster::new(image::RgbaImage::new(540, 960), Some((1080, 1920)), None);
        assert_eq!(portrait.playback_frame_size(), (1080, 1920));

        // Small sources are never upscaled beyond native.
        let small = Poster::new(image::RgbaImage::new(640, 360), Some((640, 360)), None);
        assert_eq!(small.playback_frame_size(), (640, 360));

        // Very large sources stay bounded for BGRA frame memory.
        let huge = Poster::new(image::RgbaImage::new(960, 540), Some((7680, 4320)), None);
        assert_eq!(huge.playback_frame_size(), (3840, 2160));

        // Odd native sizes become even, as the poster scaler produces.
        let odd = Poster::new(image::RgbaImage::new(852, 480), Some((853, 480)), None);
        assert_eq!(odd.playback_frame_size(), (852, 480));

        // Without a reported source size, fall back to the poster frame.
        let unknown = Poster::new(image::RgbaImage::new(320, 180), None, None);
        assert_eq!(unknown.playback_frame_size(), (320, 180));
    }

    #[test]
    fn ffmpeg_playback_decodes_at_native_size_above_the_poster_cap() {
        let ffmpeg_ok = Command::new("ffmpeg")
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ffmpeg_ok {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sharp.mp4");
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=1280x720:r=12:d=1",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-f",
                "mp4",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let poster = poster(dir.path(), "sharp.mp4").unwrap();
        assert!(
            poster.frame_size().0 <= 960,
            "poster must stay capped, got {:?}",
            poster.frame_size()
        );
        let size = poster.playback_frame_size();
        assert_eq!(size, (1280, 720));
        let (frame_tx, frame_rx) = async_channel::bounded(FRAME_QUEUE_CAP);
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_worker = stopped.clone();
        let file = File::open(&path).unwrap();
        let handle = thread::spawn(move || {
            decode_video(
                file,
                VideoContainer::Mp4,
                VideoOutput {
                    frame_size: Some(size),
                    frame_rate: poster.frame_rate,
                    gpu: None,
                },
                Duration::ZERO,
                frame_tx,
                Arc::new(AtomicBool::new(false)),
                stopped_worker,
            )
        });
        let first = frame_rx
            .recv_blocking()
            .expect("expected a native-size decoded frame");
        assert_eq!(first.pixels.len(), 1280 * 720 * 4);
        stopped.store(true, Ordering::Release);
        drop(frame_rx);
        handle.join().unwrap().unwrap();
    }

    #[test]
    fn cpu_decoder_continues_where_the_gpu_decoder_failed() {
        use std::os::unix::fs::PermissionsExt;
        let ffmpeg_ok = Command::new("ffmpeg")
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ffmpeg_ok {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("two-halves.mp4");
        // Red for one second, then green: 10 + 10 frames.
        let status = Command::new("ffmpeg")
            .args(["-y", "-nostdin", "-loglevel", "error"])
            .args(["-f", "lavfi", "-i", "color=c=red:s=64x36:r=10:d=1"])
            .args(["-f", "lavfi", "-i", "color=c=lime:s=64x36:r=10:d=1"])
            .args(["-filter_complex", "concat=n=2:v=1", "-c:v", "libx264"])
            .args(["-pix_fmt", "yuv420p"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let decode = |path: &Path, script: &str| {
            let helper = dir.path().join("gpu-helper");
            std::fs::write(&helper, script).unwrap();
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
            let (frame_tx, frame_rx) = async_channel::bounded(64);
            decode_video(
                File::open(path).unwrap(),
                VideoContainer::Mp4,
                VideoOutput {
                    frame_size: Some((64, 36)),
                    frame_rate: FrameRate(10.),
                    gpu: Some((helper, Turn::None)),
                },
                Duration::ZERO,
                frame_tx,
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap();
            std::iter::from_fn(|| frame_rx.try_recv().ok()).collect::<Vec<_>>()
        };
        let green = |frame: &DecodedFrame| frame.pixels[1] > 200 && frame.pixels[2] < 60;

        // No driver at all: the CPU decodes the whole clip.
        let frames = decode(&path, "#!/bin/sh\nexit 1\n");
        assert_eq!(frames.len(), 20);
        assert!(!green(&frames[0]) && green(&frames[19]));

        // Ten black frames, then a failure: no frame is lost, repeated or late.
        let frames = decode(&path, "#!/bin/sh\nhead -c 92160 /dev/zero\nexit 1\n");
        let indices: Vec<_> = frames.iter().map(|frame| frame.index).collect();
        assert_eq!(indices, (0..20).collect::<Vec<_>>());
        assert!(frames[9].pixels.iter().all(|byte| *byte == 0));
        assert!(frames[10..].iter().all(green));

        // The switch falls into a gap of a variable-rate clip (frames 10-14
        // missing): the picture stays on the original timeline.
        let gap = dir.path().join("gap.mp4");
        let status = Command::new("ffmpeg")
            .args(["-y", "-nostdin", "-loglevel", "error"])
            .args(["-f", "lavfi", "-i", "testsrc2=s=64x36:r=10:d=4"])
            .args(["-vf", "select='not(between(n,10,14))'", "-fps_mode"])
            .args(["passthrough", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(&gap)
            .status()
            .unwrap();
        assert!(status.success());
        let whole = decode(&gap, "#!/bin/sh\nexit 1\n");
        let switched = decode(&gap, "#!/bin/sh\nhead -c 92160 /dev/zero\nexit 1\n");
        assert_eq!((whole.len(), switched.len()), (40, 40));
        for (whole, switched) in whole.iter().zip(&switched).skip(15) {
            assert!(whole.pixels == switched.pixels, "frame {}", whole.index);
        }
    }

    #[test]
    fn audio_pipeline_drop_and_stop_and_clear_do_not_recurse() {
        let mut pipeline = AudioPipeline::NoAudioTrack;
        pipeline.stop_and_clear();
        assert_eq!(pipeline.state(), AudioState::NoAudioTrack);
    }
}
