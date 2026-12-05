//! macOS backend (#3568): the system AVFoundation player plays the file with
//! its sound and owns the A/V clock. An `AVPlayerItemVideoOutput` hands out
//! BGRA `CVPixelBuffer`s, which are letterboxed into a fixed frame and shown
//! as ordinary GPUI images, exactly like the Linux frames. Only system
//! frameworks are used (AVFoundation, CoreVideo, QuartzCore), so nothing is
//! added to the app bundle.
use super::*;
use objc2::{
    class,
    encode::{Encode, Encoding, RefEncode},
    msg_send,
    rc::{autoreleasepool, Allocated, Retained},
    runtime::AnyObject,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSString, NSURL};
use std::{ffi::c_void, time::Instant};

/// Frames are produced at twice the logical size so Retina screens stay sharp.
const FRAME_WIDTH: u32 = WIDTH * 2;
const FRAME_HEIGHT: u32 = HEIGHT * 2;
const FPS: u64 = 24;
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(10);
const STALL_TIMEOUT: Duration = Duration::from_secs(10);
/// AVPlayer stops a few milliseconds short of the reported duration.
const END_TOLERANCE_SECONDS: f64 = 0.05;
/// `kCVPixelFormatType_32BGRA`, GPUI's `RenderImage` byte order.
const PIXEL_FORMAT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");
const LOCK_READ_ONLY: u64 = 1;
const ITEM_STATUS_FAILED: isize = 2;

const CMTIME_VALID: u32 = 1 << 0;
const CMTIME_NOT_NUMERIC: u32 = (1 << 2) | (1 << 3) | (1 << 4);

/// CoreMedia `CMTime`, passed by value through Objective-C messages.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

// SAFETY: matches the C layout and the runtime type encoding `{?=qiIq}`.
unsafe impl Encode for CMTime {
    const ENCODING: Encoding = Encoding::Struct(
        "?",
        &[i64::ENCODING, i32::ENCODING, u32::ENCODING, i64::ENCODING],
    );
}

// SAFETY: a pointer to the struct above.
unsafe impl RefEncode for CMTime {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Self::ENCODING);
}

impl CMTime {
    fn seconds(self) -> Option<f64> {
        (self.flags & CMTIME_VALID != 0
            && self.flags & CMTIME_NOT_NUMERIC == 0
            && self.timescale > 0)
            .then(|| self.value as f64 / f64::from(self.timescale))
    }
}

/// Opaque `CVBufferRef` / `CVPixelBufferRef`.
#[repr(C)]
struct CVBuffer {
    _private: [u8; 0],
}

// SAFETY: `CVPixelBufferRef` is encoded as `^{__CVBuffer=}`.
unsafe impl RefEncode for CVBuffer {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__CVBuffer", &[]));
}

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: &'static NSString;
    fn CVPixelBufferLockBaseAddress(buffer: *mut CVBuffer, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: *mut CVBuffer, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(buffer: *mut CVBuffer) -> *mut c_void;
    fn CVPixelBufferGetBytesPerRow(buffer: *mut CVBuffer) -> usize;
    fn CVPixelBufferGetWidth(buffer: *mut CVBuffer) -> usize;
    fn CVPixelBufferGetHeight(buffer: *mut CVBuffer) -> usize;
    fn CVPixelBufferGetPixelFormatType(buffer: *mut CVBuffer) -> u32;
    fn CVBufferRelease(buffer: *mut CVBuffer);
}

#[link(name = "QuartzCore", kind = "framework")]
extern "C" {
    fn CACurrentMediaTime() -> f64;
}

#[link(name = "AVFoundation", kind = "framework")]
extern "C" {
    static AVMediaTypeVideo: &'static NSString;
    static AVMediaTypeAudio: &'static NSString;
}

/// AVFoundation plays MP4 and QuickTime (MOV, M4V); WebM, MKV and AVI keep
/// the card with "Open with default app".
pub(super) fn supports_path(path: &Path) -> bool {
    matches!(
        VideoContainer::from_path(path),
        Some(VideoContainer::Mp4 | VideoContainer::QuickTime)
    )
}

/// One AVPlayer session. Objective-C objects stay on the session thread.
struct Player {
    player: Retained<AnyObject>,
    item: Retained<AnyObject>,
    output: Retained<AnyObject>,
    duration: Option<f64>,
    has_audio: bool,
}

impl Drop for Player {
    fn drop(&mut self) {
        autoreleasepool(|_| unsafe {
            let _: () = msg_send![&*self.player, pause];
            let _: () =
                msg_send![&*self.player, replaceCurrentItemWithPlayerItem: None::<&AnyObject>];
        });
    }
}

impl Player {
    fn open(path: &Path) -> anyhow::Result<Self> {
        let path = path
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("The video path is not valid UTF-8."))?;
        autoreleasepool(|_| unsafe {
            let url = NSURL::fileURLWithPath(&NSString::from_str(path));
            let asset: Retained<AnyObject> = msg_send![
                class!(AVURLAsset),
                URLAssetWithURL: &*url,
                options: None::<&AnyObject>
            ];
            // Loads the track list synchronously; this runs on the session thread.
            let video: Retained<NSArray<AnyObject>> =
                msg_send![&*asset, tracksWithMediaType: AVMediaTypeVideo];
            anyhow::ensure!(
                video.count() > 0,
                "This video has no picture macOS can play."
            );
            let audio: Retained<NSArray<AnyObject>> =
                msg_send![&*asset, tracksWithMediaType: AVMediaTypeAudio];
            let duration: CMTime = msg_send![&*asset, duration];

            let format = NSNumber::new_u32(PIXEL_FORMAT_BGRA);
            let attributes = NSDictionary::<NSString, NSNumber>::from_slices(
                &[kCVPixelBufferPixelFormatTypeKey],
                &[&*format],
            );
            let output: Allocated<AnyObject> = msg_send![class!(AVPlayerItemVideoOutput), alloc];
            let output: Retained<AnyObject> =
                msg_send![output, initWithPixelBufferAttributes: &*attributes];
            let item: Retained<AnyObject> =
                msg_send![class!(AVPlayerItem), playerItemWithAsset: &*asset];
            let _: () = msg_send![&*item, addOutput: &*output];
            let player: Retained<AnyObject> =
                msg_send![class!(AVPlayer), playerWithPlayerItem: &*item];
            Ok(Self {
                player,
                item,
                output,
                duration: duration.seconds(),
                has_audio: audio.count() > 0,
            })
        })
    }

    fn play(&self) {
        autoreleasepool(|_| unsafe {
            let _: () = msg_send![&*self.player, play];
        });
    }

    fn pause(&self) {
        autoreleasepool(|_| unsafe {
            let _: () = msg_send![&*self.player, pause];
        });
    }

    fn position(&self) -> Option<f64> {
        autoreleasepool(|_| unsafe {
            let time: CMTime = msg_send![&*self.player, currentTime];
            time.seconds()
        })
    }

    fn failure(&self) -> Option<String> {
        autoreleasepool(|_| unsafe {
            let status: isize = msg_send![&*self.item, status];
            (status == ITEM_STATUS_FAILED).then(|| {
                let error: Option<Retained<NSError>> = msg_send![&*self.item, error];
                error.map_or_else(
                    || "macOS could not play this video.".to_owned(),
                    |error| {
                        format!(
                            "macOS could not play this video: {}",
                            error.localizedDescription()
                        )
                    },
                )
            })
        })
    }

    /// The frame due now, letterboxed into the fixed BGRA frame, if it changed.
    fn next_frame(&self) -> Option<Vec<u8>> {
        autoreleasepool(|_| unsafe {
            let time: CMTime = msg_send![&*self.output, itemTimeForHostTime: CACurrentMediaTime()];
            let fresh: bool = msg_send![&*self.output, hasNewPixelBufferForItemTime: time];
            if !fresh {
                return None;
            }
            let buffer: *mut CVBuffer = msg_send![
                &*self.output,
                copyPixelBufferForItemTime: time,
                itemTimeForDisplay: std::ptr::null_mut::<CMTime>()
            ];
            if buffer.is_null() {
                return None;
            }
            let frame = read_bgra(buffer);
            CVBufferRelease(buffer);
            frame
        })
    }
}

/// Copies a locked BGRA pixel buffer into the fixed letterboxed frame.
///
/// # Safety
/// `buffer` must be a valid, retained `CVPixelBufferRef`.
unsafe fn read_bgra(buffer: *mut CVBuffer) -> Option<Vec<u8>> {
    if CVPixelBufferGetPixelFormatType(buffer) != PIXEL_FORMAT_BGRA
        || CVPixelBufferLockBaseAddress(buffer, LOCK_READ_ONLY) != 0
    {
        return None;
    }
    let base = CVPixelBufferGetBaseAddress(buffer).cast::<u8>();
    let width = CVPixelBufferGetWidth(buffer);
    let height = CVPixelBufferGetHeight(buffer);
    let stride = CVPixelBufferGetBytesPerRow(buffer);
    let frame = (!base.is_null() && width > 0 && height > 0 && stride >= width * 4).then(|| {
        let source = std::slice::from_raw_parts(base, stride * height);
        letterbox_bgra(source, width, height, stride, FRAME_WIDTH, FRAME_HEIGHT)
    });
    CVPixelBufferUnlockBaseAddress(buffer, LOCK_READ_ONLY);
    frame
}

/// Scales a BGRA image (nearest sample) into an opaque black `out_w × out_h`
/// frame, keeping its aspect ratio and centring it.
fn letterbox_bgra(
    source: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    out_w: u32,
    out_h: u32,
) -> Vec<u8> {
    let (out_w, out_h) = (out_w as usize, out_h as usize);
    let mut frame = [0, 0, 0, 0xff].repeat(out_w * out_h);
    let scale = (out_w as f64 / width as f64).min(out_h as f64 / height as f64);
    let fit_w = ((width as f64 * scale).round() as usize).clamp(1, out_w);
    let fit_h = ((height as f64 * scale).round() as usize).clamp(1, out_h);
    let (left, top) = ((out_w - fit_w) / 2, (out_h - fit_h) / 2);
    for y in 0..fit_h {
        let row = &source[(y * height / fit_h) * stride..];
        let out = &mut frame[((top + y) * out_w + left) * 4..][..fit_w * 4];
        for (x, pixel) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let sx = x * width / fit_w;
            pixel[..3].copy_from_slice(&row[sx * 4..sx * 4 + 3]);
        }
    }
    frame
}

pub(super) fn run_session(
    root: &Path,
    relative: &str,
    cmd_rx: mpsc::Receiver<PlayerCommand>,
    ui_tx: &Sender<UiEvent>,
    stopped: &Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let root = root.canonicalize()?;
    let path = reader_files::checked_path(&root, relative)?.canonicalize()?;
    anyhow::ensure!(
        supports_path(&path),
        "This video format is not supported for in-app playback."
    );
    anyhow::ensure!(
        path.starts_with(&root) && path.is_file(),
        "The video file is no longer available."
    );
    let player = Player::open(&path)?;
    let audio_state = if player.has_audio {
        AudioState::Available
    } else {
        AudioState::NoAudioTrack
    };
    let interval = Duration::from_millis(1000 / FPS);
    let mut is_paused = false;
    let mut started = false;
    let opened_at = Instant::now();
    let mut last_progress = Instant::now();
    let mut last_position = None;
    player.play();

    loop {
        if stopped.load(Ordering::Acquire) {
            return Ok(());
        }
        match cmd_rx.recv_timeout(interval) {
            Ok(PlayerCommand::Pause) if !is_paused => {
                is_paused = true;
                player.pause();
                if started {
                    let _ = ui_tx.send_blocking(UiEvent::StateChanged(PlaybackState::Paused));
                }
            }
            Ok(PlayerCommand::Resume) if is_paused => {
                is_paused = false;
                player.play();
                last_progress = Instant::now();
                if started {
                    let _ = ui_tx.send_blocking(UiEvent::StateChanged(PlaybackState::Playing));
                }
            }
            Ok(PlayerCommand::Pause | PlayerCommand::Resume) => {}
            Ok(PlayerCommand::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                stopped.store(true, Ordering::Release);
                return Ok(());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if let Some(message) = player.failure() {
            anyhow::bail!(message);
        }
        if let Some(pixels) = player.next_frame() {
            if !started {
                started = true;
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
            }
            if !send_frame_to_ui(ui_tx, FRAME_WIDTH, FRAME_HEIGHT, pixels) {
                stopped.store(true, Ordering::Release);
                return Ok(());
            }
        } else if !started && opened_at.elapsed() >= FIRST_FRAME_TIMEOUT {
            anyhow::bail!("macOS could not play this video.");
        }
        if is_paused {
            continue;
        }
        let position = player.position();
        if let (Some(position), Some(duration)) = (position, player.duration) {
            if position >= duration - END_TOLERANCE_SECONDS {
                return Ok(());
            }
        }
        if position != last_position {
            last_position = position;
            last_progress = Instant::now();
        } else if started && last_progress.elapsed() >= STALL_TIMEOUT {
            anyhow::bail!("Video playback stalled.");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn letterbox_keeps_aspect_and_fills_bars_with_opaque_black() {
        // 4×1 source: blue, green, red, white (BGRA), with row padding.
        let source = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255, 9, 9, 9, 9,
        ];
        let frame = letterbox_bgra(&source, 4, 1, 20, 8, 8);
        assert_eq!(frame.len(), 8 * 8 * 4);
        let pixel = |x: usize, y: usize| &frame[(y * 8 + x) * 4..][..4];
        // 8×2 picture centred vertically: rows 3 and 4.
        assert_eq!(pixel(0, 0), [0, 0, 0, 255]);
        assert_eq!(pixel(0, 3), [255, 0, 0, 255]);
        assert_eq!(pixel(2, 4), [0, 255, 0, 255]);
        assert_eq!(pixel(5, 3), [0, 0, 255, 255]);
        assert_eq!(pixel(7, 4), [255, 255, 255, 255]);
        assert_eq!(pixel(7, 7), [0, 0, 0, 255]);
    }

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../okilum-core/tests/fixtures/viewers/video-playback")
            .join(name)
    }

    /// AVPlayer publishes item readiness on the main queue, which a libtest
    /// thread never services, so frame delivery is proven in the app (#3568
    /// M4 evidence). Here the real AVFoundation asset path must find the
    /// picture, the audio track and the duration, and reject a non-video.
    #[test]
    fn avfoundation_opens_mp4_and_reports_audio_tracks() {
        let prism = Player::open(&fixture("Prism.mp4")).unwrap();
        assert!(!prism.has_audio, "Prism.mp4 is video-only");
        let seconds = prism.duration.expect("Prism.mp4 has a duration");
        assert!((seconds - 7.0).abs() < 0.2, "{seconds}");
        let tone = Player::open(&fixture("Tone.mp4")).unwrap();
        assert!(tone.has_audio, "Tone.mp4 has an AAC track");
        let seconds = tone.duration.expect("Tone.mp4 has a duration");
        assert!((seconds - 18.0).abs() < 0.2, "{seconds}");
        assert_eq!(prism.failure(), None);

        let dir = tempfile::tempdir().unwrap();
        let bogus = dir.path().join("bogus.mp4");
        std::fs::write(&bogus, b"not a movie").unwrap();
        assert!(Player::open(&bogus).is_err());
    }

    #[test]
    fn avfoundation_backend_accepts_mp4_mov_and_m4v_only() {
        for file in ["a.mp4", "b.MOV", "c.m4v"] {
            assert!(supports_path(Path::new(file)), "{file}");
        }
        for file in ["a.mkv", "b.avi", "c.webm", "d.mp3"] {
            assert!(!supports_path(Path::new(file)), "{file}");
        }
    }
}
