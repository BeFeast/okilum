//! Media Foundation decodes inline video on Windows. Sources are opened as
//! local byte streams and workers own all COM objects for their lifetime.
use super::*;
use rodio::{Decoder, OutputStream, OutputStreamBuilder, Sink, Source};
use std::{fs::File, os::windows::ffi::OsStrExt as _, ptr};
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
    display_size: (u32, u32),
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
            let (width, height) = dimensions(&native)?;
            let rotation = native.GetUINT32(&MF_MT_VIDEO_ROTATION).unwrap_or(0) % 360;
            let display_size = if rotation == 90 || rotation == 270 {
                (height, width)
            } else {
                (width, height)
            };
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
                display_size,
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

    fn image(&self, sample: &IMFSample, limit: u32) -> anyhow::Result<image::RgbaImage> {
        let media = unsafe { self.reader.GetCurrentMediaType(VIDEO)? };
        let (width, height) = dimensions(&media)?;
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
        let scale = (f64::from(limit) / f64::from(width.max(height))).min(1.);
        let out_w = (f64::from(width) * scale).round().max(1.) as u32;
        let out_h = (f64::from(height) * scale).round().max(1.) as u32;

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
            let mut image = image::RgbaImage::new(out_w, out_h);
            for (x, y, pixel) in image.enumerate_pixels_mut() {
                let source_y = (u64::from(y) * u64::from(height) / u64::from(out_h)) as usize;
                let row = if stride < 0 {
                    height as usize - 1 - source_y
                } else {
                    source_y
                };
                let source_x = (u64::from(x) * u64::from(width) / u64::from(out_w)) as usize;
                let offset = row * row_bytes + source_x * 4;
                pixel.0 = [bytes[offset], bytes[offset + 1], bytes[offset + 2], 255];
            }
            Ok(match self.rotation {
                90 => image::imageops::rotate90(&image),
                180 => image::imageops::rotate180(&image),
                270 => image::imageops::rotate270(&image),
                _ => image,
            })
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
    Ok(Poster::new(
        reader.image(&frame, limit)?,
        Some(reader.display_size),
        reader.codec.clone(),
    ))
}

struct AudioOutput {
    _stream: OutputStream,
    sink: Sink,
}

impl AudioOutput {
    fn open(path: &Path, from: Duration, rate: f32, volume: f32) -> anyhow::Result<Self> {
        let mut decoder = Decoder::try_from(File::open(path)?)?;
        if !from.is_zero() {
            decoder
                .try_seek(from)
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        }
        let mut stream = OutputStreamBuilder::open_default_stream()?;
        stream.log_on_drop(false);
        let sink = Sink::connect_new(stream.mixer());
        sink.pause();
        sink.set_speed(rate);
        sink.set_volume(volume);
        sink.append(decoder);
        Ok(Self {
            _stream: stream,
            sink,
        })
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
    let audio = reader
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
    let mut last_tick = Instant::now();
    let mut last_sent = last_tick;
    let mut audio_was_active = false;
    let mut next = reader.next(position, Some(stopped))?;
    if let Some((_, frame)) = next.take() {
        let first = reader.image(&frame, POSTER_LIMIT)?;
        if ui
            .send_blocking(UiEvent::Started {
                audio_state,
                playing,
            })
            .is_err()
            || !send_frame_to_ui(ui, first.width(), first.height(), first.into_raw())
        {
            return Ok(());
        }
        if playing {
            if let Some(audio) = &audio {
                audio.sink.play();
            }
        }
    } else {
        return Ok(());
    }

    while !stopped.load(Ordering::Acquire) {
        let now = Instant::now();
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
                let _ = ui.try_send(UiEvent::Position(position));
            }
            if next.is_none() {
                next = reader.next(Duration::ZERO, Some(stopped))?;
            }
            if let Some((timestamp, _)) = &next {
                if *timestamp <= position {
                    let (_, frame) = next.take().unwrap();
                    let frame = reader.image(&frame, POSTER_LIMIT)?;
                    if !send_frame_to_ui(ui, frame.width(), frame.height(), frame.into_raw()) {
                        break;
                    }
                }
            } else if audio.as_ref().is_none_or(|audio| audio.sink.empty()) {
                break;
            }
        }
        last_tick = now;
        match commands.recv_timeout(Duration::from_millis(8)) {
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
}
