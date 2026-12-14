//! Media Foundation decodes inline video on Windows. Sources are opened as
//! local byte streams and workers own all COM objects for their lifetime.
use super::*;
use rodio::{Decoder, OutputStream, OutputStreamBuilder, Sink, Source};
use std::{fs::File, os::windows::ffi::OsStrExt as _, ptr, sync::Mutex};
use windows::{
    core::{Interface as _, GUID, PCWSTR},
    Win32::{
        Media::MediaFoundation::*,
        System::{
            Com::{
                CoInitializeEx, CoUninitialize, StructuredStorage::PROPVARIANT,
                COINIT_MULTITHREADED,
            },
            Variant::VT_I8,
        },
    },
};

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const TICKS_PER_SECOND: f64 = 10_000_000.;
const MAX_DECODE_PIXELS: u64 = 8192 * 4320;
const LATE_DROP_THRESHOLD: Duration = Duration::from_millis(80);
/// When a frame takes longer than this to paint (for example on a software
/// DirectX WARP adapter without a hardware GPU), leave an equal breathing gap
/// before sending the next frame so Windows input and DWM stay responsive
/// (#3895). Hardware GPUs paint within a vsync and pay zero delay.
const SLOW_RENDER_THRESHOLD: Duration = Duration::from_millis(35);
const MAX_RENDER_COOLDOWN: Duration = Duration::from_millis(120);
const MAX_FRAME_IN_FLIGHT: Duration = Duration::from_millis(250);

pub(super) fn supports_path(path: &Path) -> bool {
    matches!(
        VideoContainer::from_path(path),
        Some(VideoContainer::Mp4 | VideoContainer::QuickTime)
    )
}

struct MediaFoundation;

impl MediaFoundation {
    fn start() -> anyhow::Result<Self> {
        // SAFETY: no COM objects are passed between threads. Each successful
        // initialization is paired with CoUninitialize on the same thread.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                CoUninitialize();
                return Err(error.into());
            }
        }
        Ok(Self)
    }
}

impl Drop for MediaFoundation {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

struct VideoReader {
    reader: IMFSourceReader,
    rotation: u32,
    codec: Option<String>,
    audio: bool,
}

fn checked_video(root: &Path, relative: &str) -> anyhow::Result<PathBuf> {
    let path = reader_files::checked_path(root, relative)?;
    anyhow::ensure!(path.is_file(), "The video file is no longer available.");
    anyhow::ensure!(
        supports_path(&path),
        "This video format is not supported for in-app playback."
    );
    Ok(path)
}

fn dimensions(media: &IMFMediaType) -> anyhow::Result<(u32, u32)> {
    let size = unsafe { media.GetUINT64(&MF_MT_FRAME_SIZE)? };
    let width = (size >> 32) as u32;
    let height = size as u32;
    anyhow::ensure!(
        width > 0 && height > 0 && u64::from(width) * u64::from(height) <= MAX_DECODE_PIXELS,
        "Video frame exceeds the decoding limit."
    );
    Ok((width, height))
}

struct PictureRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

fn display_aperture(media: &IMFMediaType, width: u32, height: u32) -> Option<PictureRect> {
    [MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_GEOMETRIC_APERTURE]
        .iter()
        .find_map(|key| {
            let mut bytes = [0; size_of::<MFVideoArea>()];
            let mut length = 0;
            unsafe { media.GetBlob(key, &mut bytes, Some(&mut length)) }.ok()?;
            if length as usize != bytes.len() {
                return None;
            }
            // SAFETY: MFVideoArea is a C struct of integers, all bit patterns
            // are valid, and the blob has the exact size of the struct.
            let area = unsafe { bytes.as_ptr().cast::<MFVideoArea>().read_unaligned() };
            // Sample from the first whole pixel inside a fractional offset.
            let offset = |offset: MFOffset| {
                u32::try_from(i32::from(offset.value) + i32::from(offset.fract != 0)).ok()
            };
            let picture = PictureRect {
                x: offset(area.OffsetX)?,
                y: offset(area.OffsetY)?,
                width: u32::try_from(area.Area.cx).ok()?,
                height: u32::try_from(area.Area.cy).ok()?,
            };
            (picture.width > 0
                && picture.height > 0
                && picture.x.checked_add(picture.width)? <= width
                && picture.y.checked_add(picture.height)? <= height)
                .then_some(picture)
        })
}

fn copy_picture(
    bytes: &[u8],
    storage_height: u32,
    stride: i32,
    picture: &PictureRect,
    limit: u32,
) -> image::RgbaImage {
    let row_bytes = stride.unsigned_abs() as usize;
    let scale = (f64::from(limit) / f64::from(picture.width.max(picture.height))).min(1.);
    let out_w = (f64::from(picture.width) * scale).round().max(1.) as u32;
    let out_h = (f64::from(picture.height) * scale).round().max(1.) as u32;
    let mut image = image::RgbaImage::new(out_w, out_h);
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let source_y =
            picture.y + (u64::from(y) * u64::from(picture.height) / u64::from(out_h)) as u32;
        let row = if stride < 0 {
            storage_height - 1 - source_y
        } else {
            source_y
        };
        let source_x =
            picture.x + (u64::from(x) * u64::from(picture.width) / u64::from(out_w)) as u32;
        let offset = row as usize * row_bytes + source_x as usize * 4;
        pixel.0 = [bytes[offset], bytes[offset + 1], bytes[offset + 2], 255];
    }
    image
}

fn ticks_time(ticks: i64) -> Duration {
    Duration::from_secs_f64(ticks.max(0) as f64 / TICKS_PER_SECOND)
}

impl VideoReader {
    fn open(path: &Path) -> anyhow::Result<Self> {
        let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let path = PCWSTR(path.as_ptr());
        // SAFETY: the UTF-16 path lives through the calls, and the file is
        // opened with read access as a byte stream, without URL resolution.
        unsafe {
            let stream = MFCreateFile(
                MF_ACCESSMODE_READ,
                MF_OPENMODE_FAIL_IF_NOT_EXIST,
                MF_FILEFLAGS_NONE,
                path,
            )?;
            if let Ok(attributes) = stream.cast::<IMFAttributes>() {
                attributes.SetString(&MF_BYTESTREAM_ORIGIN_NAME, path)?;
            }
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 1)?;
            let attributes = attributes
                .ok_or_else(|| anyhow::anyhow!("Could not allocate Windows video settings."))?;
            attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            let reader = MFCreateSourceReaderFromByteStream(&stream, &attributes)?;
            let native = reader.GetNativeMediaType(VIDEO, 0)?;
            let audio = reader.GetNativeMediaType(AUDIO, 0).is_ok();
            dimensions(&native)?;
            let rotation = native.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0) % 360;
            let codec = native.GetGUID(&MF_MT_SUBTYPE).ok().and_then(|subtype| {
                if subtype == MFVideoFormat_H264 || subtype == MFVideoFormat_H264_ES {
                    Some("H.264".into())
                } else if subtype == MFVideoFormat_HEVC || subtype == MFVideoFormat_HEVC_ES {
                    Some("HEVC".into())
                } else {
                    let tag = subtype.data1.to_le_bytes();
                    std::str::from_utf8(&tag)
                        .ok()
                        .filter(|tag| tag.bytes().all(|byte| byte.is_ascii_alphanumeric()))
                        .map(super::codec_label)
                }
            });
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(VIDEO, true)?;
            let format = MFCreateMediaType()?;
            format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            format.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            reader.SetCurrentMediaType(VIDEO, None, &format)?;
            Ok(Self {
                reader,
                rotation,
                codec,
                audio,
            })
        }
    }

    fn seek(&self, at: Duration) -> anyhow::Result<()> {
        if !at.is_zero() {
            let mut position = PROPVARIANT::default();
            // SAFETY: VT_I8 describes the hVal union member and owns no memory.
            unsafe {
                let value = &mut *position.Anonymous.Anonymous;
                value.vt = VT_I8;
                value.Anonymous.hVal = (at.as_secs_f64() * TICKS_PER_SECOND).round() as i64;
                self.reader.SetCurrentPosition(&GUID::zeroed(), &position)?;
            }
        }
        Ok(())
    }

    fn next(
        &self,
        at: Duration,
        stopped: Option<&AtomicBool>,
    ) -> anyhow::Result<Option<(Duration, IMFSample)>> {
        // MF can report ticks without samples and can land on a preceding
        // keyframe. Leave the picture alone until it reaches the target.
        for _ in 0..4096 {
            if stopped.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return Ok(None);
            }
            let mut flags = 0;
            let mut ticks = 0;
            let mut sample = None;
            unsafe {
                self.reader.ReadSample(
                    VIDEO,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut ticks),
                    Some(&mut sample),
                )?;
            }
            if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
                return Ok(None);
            }
            let timestamp = ticks_time(ticks);
            if let Some(sample) = sample.filter(|_| timestamp >= at) {
                return Ok(Some((timestamp, sample)));
            }
        }
        anyhow::bail!("Windows could not find a video frame at this time.");
    }

    fn image(
        &self,
        sample: &IMFSample,
        limit: u32,
    ) -> anyhow::Result<(image::RgbaImage, (u32, u32))> {
        let media = unsafe { self.reader.GetCurrentMediaType(VIDEO)? };
        let (width, height) = dimensions(&media)?;
        let picture = display_aperture(&media, width, height).unwrap_or_else(|| {
            // The RGB32 type can omit the decoder's aperture while retaining
            // its padded frame size. Use the source size when it fits.
            let (width, height) = unsafe { self.reader.GetNativeMediaType(VIDEO, 0) }
                .ok()
                .and_then(|native| dimensions(&native).ok())
                .filter(|&(native_w, native_h)| native_w <= width && native_h <= height)
                .unwrap_or((width, height));
            PictureRect {
                x: 0,
                y: 0,
                width,
                height,
            }
        });
        let stride = unsafe {
            media
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|stride| stride as i32)
                .or_else(|_| MFGetStrideForBitmapInfoHeader(MFVideoFormat_RGB32.data1, width))?
        };
        let row_bytes = stride.unsigned_abs() as usize;
        let required = row_bytes
            .checked_mul(height as usize)
            .ok_or_else(|| anyhow::anyhow!("Windows returned an excessive video frame stride."))?;
        anyhow::ensure!(
            row_bytes >= width as usize * 4 && required <= MAX_DECODE_PIXELS as usize * 4,
            "Windows returned an unexpected video frame stride."
        );
        // SAFETY: the sample is kept alive while locked, and the contiguous
        // buffer length and row stride are checked before reading pixels.
        let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
        let mut data = ptr::null_mut();
        let mut length = 0;
        unsafe { buffer.Lock(&mut data, None, Some(&mut length))? };
        let image = (|| {
            anyhow::ensure!(
                !data.is_null() && length as usize >= required,
                "Windows returned a truncated video frame."
            );
            let bytes = unsafe { std::slice::from_raw_parts(data, required) };
            let image = copy_picture(bytes, height, stride, &picture, limit);
            let display_size = match self.rotation {
                90 | 270 => (picture.height, picture.width),
                _ => (picture.width, picture.height),
            };
            let image = match self.rotation {
                90 => image::imageops::rotate90(&image),
                180 => image::imageops::rotate180(&image),
                270 => image::imageops::rotate270(&image),
                _ => image,
            };
            Ok((image, display_size))
        })();
        unsafe { buffer.Unlock()? };
        image
    }
}

pub(super) fn poster(root: &Path, relative: &str) -> anyhow::Result<Poster> {
    still_frame(root, relative, Duration::ZERO, POSTER_LIMIT)
}

pub(super) fn thumbnail(root: &Path, relative: &str, at: Duration) -> anyhow::Result<Poster> {
    still_frame(root, relative, at, 240)
}

fn still_frame(root: &Path, relative: &str, at: Duration, limit: u32) -> anyhow::Result<Poster> {
    let path = checked_video(root, relative)?;
    let _mf = MediaFoundation::start()?;
    let reader = VideoReader::open(&path)?;
    reader.seek(at)?;
    let (_, frame) = reader
        .next(at, None)?
        .ok_or_else(|| anyhow::anyhow!("Windows could not decode a picture from this video."))?;
    let (image, display_size) = reader.image(&frame, limit)?;
    Ok(Poster::new(image, Some(display_size), reader.codec))
}

struct FramePacer {
    sent_at: Option<Instant>,
    next_allowed: Instant,
}

impl FramePacer {
    fn new(now: Instant) -> Self {
        Self {
            sent_at: None,
            next_allowed: now,
        }
    }

    fn can_send(&mut self, in_flight: bool, now: Instant) -> bool {
        if in_flight {
            return self
                .sent_at
                .is_some_and(|sent| now.saturating_duration_since(sent) >= MAX_FRAME_IN_FLIGHT);
        }
        if let Some(sent) = self.sent_at.take() {
            let render_time = now.saturating_duration_since(sent);
            if render_time > SLOW_RENDER_THRESHOLD {
                self.next_allowed = now + render_time.min(MAX_RENDER_COOLDOWN);
            }
        }
        now >= self.next_allowed
    }

    fn note_sent(&mut self, now: Instant) {
        self.sent_at = Some(now);
        self.next_allowed = now;
    }
}

struct AudioOutput {
    _stream: OutputStream,
    sink: Sink,
    output_error: Arc<Mutex<Option<String>>>,
}

impl AudioOutput {
    fn open(path: &Path, from: Duration, rate: f32, volume: f32) -> anyhow::Result<Self> {
        Self::open_with(
            || {
                let output_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
                let error_slot = output_error.clone();
                let mut stream = OutputStreamBuilder::from_default_device()?
                    .with_error_callback(move |error| {
                        *error_slot.lock().unwrap() = Some(error.to_string());
                    })
                    .open_stream()?;
                stream.log_on_drop(false);
                Ok((stream, output_error))
            },
            path,
            from,
            rate,
            volume,
        )
    }

    fn open_with<F>(
        open_stream: F,
        path: &Path,
        from: Duration,
        rate: f32,
        volume: f32,
    ) -> anyhow::Result<Self>
    where
        F: FnOnce() -> anyhow::Result<(OutputStream, Arc<Mutex<Option<String>>>)>,
    {
        // Probe the default output device first so a missing endpoint fails
        // fast without enumerating fallback devices or opening the decoder.
        let (stream, output_error) = open_stream()?;
        let mut decoder = Decoder::try_from(File::open(path)?)?;
        if !from.is_zero() {
            decoder
                .try_seek(from)
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        }
        let sink = Sink::connect_new(stream.mixer());
        sink.pause();
        sink.set_speed(rate);
        sink.set_volume(volume);
        sink.append(decoder);
        Ok(Self {
            _stream: stream,
            sink,
            output_error,
        })
    }

    fn has_output_error(&self) -> bool {
        self.output_error.lock().unwrap().is_some()
    }
}

pub(super) fn run_session(
    root: &Path,
    relative: &str,
    options: SessionOptions,
    commands: mpsc::Receiver<PlayerCommand>,
    ui: &Sender<UiEvent>,
    stopped: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let path = checked_video(root, relative)?;
    let _mf = MediaFoundation::start()?;
    let reader = VideoReader::open(&path)?;
    reader.seek(options.from)?;
    let mut audio = reader
        .audio
        .then(|| AudioOutput::open(&path, options.from, options.rate, options.volume).ok())
        .flatten();
    let audio_state = match (&audio, reader.audio) {
        (Some(_), _) => AudioState::Available,
        (_, true) => AudioState::OutputUnavailable,
        (_, false) => AudioState::NoAudioTrack,
    };
    let mut playing = options.playing;
    let mut position = options.from;
    let mut audio_was_active = false;
    let mut next = reader.next(position, Some(stopped))?;
    let mut pacer = FramePacer::new(Instant::now());
    if let Some((_, frame)) = next.take() {
        let (first, _) = reader.image(&frame, POSTER_LIMIT)?;
        if ui
            .send_blocking(UiEvent::Started {
                audio_state,
                playing,
            })
            .is_err()
        {
            return Ok(());
        }
        options.frame_in_flight.store(true, Ordering::Release);
        match send_frame_to_ui_checked(ui, first.width(), first.height(), first.into_raw()) {
            FrameSend::Sent => pacer.note_sent(Instant::now()),
            FrameSend::Full => options.frame_in_flight.store(false, Ordering::Release),
            FrameSend::Closed => return Ok(()),
        }
        if playing {
            if let Some(audio) = &audio {
                audio.sink.play();
            }
        }
    } else {
        return Ok(());
    }

    let mut last_tick = Instant::now();
    let mut last_sent = last_tick;

    while !stopped.load(Ordering::Acquire) {
        let now = Instant::now();
        if audio.as_ref().is_some_and(AudioOutput::has_output_error) {
            audio = None;
            let _ = ui.try_send(UiEvent::AudioStateChanged(AudioState::OutputUnavailable));
        }
        if playing {
            if let Some(audio) = audio.as_ref().filter(|audio| !audio.sink.empty()) {
                position = options.from + audio.sink.get_pos().mul_f32(options.rate);
                audio_was_active = true;
            } else if !std::mem::take(&mut audio_was_active) {
                position += now
                    .saturating_duration_since(last_tick)
                    .mul_f32(options.rate);
            }
            if now.duration_since(last_sent) >= Duration::from_millis(100) {
                last_sent = now;
                let _ = ui.try_send(UiEvent::Position(clamp_position(
                    position,
                    options.duration,
                )));
            }
            let can_send = pacer.can_send(options.frame_in_flight.load(Ordering::Acquire), now);
            if next.is_none() {
                next = reader.next(position, Some(stopped))?;
            } else if can_send
                && next
                    .as_ref()
                    .is_some_and(|(ts, _)| position.saturating_sub(*ts) > LATE_DROP_THRESHOLD)
            {
                next = reader.next(position, Some(stopped))?;
            }
            if let Some((timestamp, _)) = &next {
                if *timestamp <= position && can_send {
                    let (_, frame) = next.take().unwrap();
                    let (frame, _) = reader.image(&frame, POSTER_LIMIT)?;
                    options.frame_in_flight.store(true, Ordering::Release);
                    match send_frame_to_ui_checked(
                        ui,
                        frame.width(),
                        frame.height(),
                        frame.into_raw(),
                    ) {
                        FrameSend::Sent => pacer.note_sent(Instant::now()),
                        FrameSend::Full => {
                            options.frame_in_flight.store(false, Ordering::Release);
                        }
                        FrameSend::Closed => break,
                    }
                }
            } else if audio.as_ref().is_none_or(|audio| audio.sink.empty()) {
                break;
            }
        }
        last_tick = now;
        let poll_interval = Duration::from_millis(if playing { 8 } else { 100 });
        match commands.recv_timeout(poll_interval) {
            Ok(PlayerCommand::Pause) => {
                playing = false;
                if let Some(audio) = &audio {
                    audio.sink.pause();
                }
                let _ = ui.try_send(UiEvent::StateChanged(PlaybackState::Paused));
            }
            Ok(PlayerCommand::Resume) => {
                playing = true;
                last_tick = Instant::now();
                if let Some(audio) = &audio {
                    audio.sink.play();
                }
                let _ = ui.try_send(UiEvent::StateChanged(PlaybackState::Playing));
            }
            Ok(PlayerCommand::Volume(volume)) => {
                if let Some(audio) = &audio {
                    audio.sink.set_volume(volume);
                }
            }
            Ok(PlayerCommand::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn windows_video_crop_keeps_the_padded_stride_and_row_order() {
        let _mf = MediaFoundation::start().unwrap();
        let media = unsafe { MFCreateMediaType() }.unwrap();
        // MFVideoArea with integral offsets (1, 1) and a 2×2 picture.
        let aperture = [0, 0, 1, 0, 0, 0, 1, 0, 2, 0, 0, 0, 2, 0, 0, 0];
        unsafe { media.SetBlob(&MF_MT_GEOMETRIC_APERTURE, &aperture) }.unwrap();
        let picture = display_aperture(&media, 4, 4).unwrap();

        // Four storage rows, with five pixels' worth of bytes per row.
        // In bottom-up order the green picture row comes before the red one.
        let mut bytes = [0; 80];
        for pixel in bytes[24..32].chunks_exact_mut(4) {
            pixel.copy_from_slice(&[0, 255, 0, 0]);
        }
        for pixel in bytes[44..52].chunks_exact_mut(4) {
            pixel.copy_from_slice(&[0, 0, 255, 0]);
        }
        let image = copy_picture(&bytes, 4, -20, &picture, 960);
        assert_eq!(image.dimensions(), (2, 2));
        assert_eq!(image.get_pixel(0, 0).0, [0, 0, 255, 255]);
        assert_eq!(image.get_pixel(1, 1).0, [0, 255, 0, 255]);
    }

    #[test]
    fn windows_media_foundation_decodes_poster_and_seeks() {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../okilum-core/tests/fixtures/viewers/video-playback");
        let first = poster(&fixtures, "Prism.mp4").unwrap();
        assert_eq!(first.codec.as_deref(), Some("H.264"));
        assert_eq!(first.frame_size(), (96, 54));
        let bytes = first.image.as_bytes(0).unwrap();
        let bottom_row = &bytes[53 * 96 * 4..54 * 96 * 4];
        assert!(
            bottom_row
                .chunks_exact(4)
                .all(|pixel| pixel[2] > 210 && pixel[1] < 30),
            "the bottom row should contain the red picture"
        );
        let center_pixel = |frame: &Poster| {
            let (width, height) = frame.frame_size();
            let offset = ((height / 2 * width + width / 2) * 4) as usize;
            let bytes = frame.image.as_bytes(0).unwrap();
            [bytes[offset], bytes[offset + 1], bytes[offset + 2]]
        };
        let [_, green, red] = center_pixel(&first);
        assert!(red > 210 && green < 30);
        let seek = thumbnail(&fixtures, "Prism.mp4", Duration::from_secs(5)).unwrap();
        let [_, green, red] = center_pixel(&seek);
        assert!(green > 210 && red < 30);
    }

    #[test]
    fn windows_audio_open_fails_fast_without_opening_decoder() {
        let started = Instant::now();
        let err = AudioOutput::open_with(
            || anyhow::bail!("no audio endpoint"),
            Path::new("does-not-exist.mp4"),
            Duration::ZERO,
            1.,
            1.,
        )
        .err()
        .expect("missing audio endpoint should return an error");
        assert!(err.to_string().contains("no audio endpoint"));
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn windows_frame_pacer_waits_for_paint_and_cools_down_only_on_slow_renders() {
        let t0 = Instant::now();
        let mut pacer = FramePacer::new(t0);
        assert!(pacer.can_send(false, t0));
        pacer.note_sent(t0);

        // While the frame is in flight, hold back until MAX_FRAME_IN_FLIGHT.
        assert!(!pacer.can_send(true, t0 + Duration::from_millis(20)));
        assert!(pacer.can_send(true, t0 + MAX_FRAME_IN_FLIGHT));

        // Fast hardware GPU render (16 ms <= 35 ms): zero cooldown.
        assert!(pacer.can_send(false, t0 + Duration::from_millis(16)));

        // Slow software WARP render (65 ms > 35 ms): equal cooldown (65 ms).
        let t1 = t0 + Duration::from_millis(20);
        pacer.note_sent(t1);
        let painted = t1 + Duration::from_millis(65);
        assert!(!pacer.can_send(false, painted));
        assert!(!pacer.can_send(false, painted + Duration::from_millis(64)));
        assert!(pacer.can_send(false, painted + Duration::from_millis(65)));

        // Cooldown is capped at MAX_RENDER_COOLDOWN (120 ms).
        let t2 = painted + Duration::from_millis(70);
        pacer.note_sent(t2);
        let very_slow = t2 + Duration::from_millis(400);
        assert!(!pacer.can_send(false, very_slow));
        assert!(pacer.can_send(false, very_slow + MAX_RENDER_COOLDOWN));
    }
}
