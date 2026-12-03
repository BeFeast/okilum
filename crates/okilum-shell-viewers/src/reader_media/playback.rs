//! Bounded, mute-only local video preview using an optional host decoder.
use super::*;
use async_channel::{Sender, TrySendError};
use std::{
    fs::File,
    io::{self, Read},
    os::fd::{AsRawFd, OwnedFd},
    os::unix::net::UnixStream,
    process::{Command, Stdio},
    thread,
    time::Instant,
};

const WIDTH: u32 = 480;
const HEIGHT: u32 = 270;
const FRAME_BYTES: usize = (WIDTH * HEIGHT * 4) as usize;
const PREVIEW_SECONDS: u64 = 30;
const DECODE_TIMEOUT: Duration = Duration::from_secs(PREVIEW_SECONDS + 10);

pub(super) fn preview(
    root: &Path,
    relative: &str,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Preview> {
    window.use_keyed_state("muted-video-preview", cx, |window, cx| {
        cx.on_release_in(window, |this: &mut Preview, window, _| this.stop(window))
            .detach();
        Preview {
            root: root.to_owned(),
            relative: relative.to_owned(),
            task: None,
            frame: None,
            error: None,
        }
    })
}

pub(super) struct Preview {
    root: PathBuf,
    relative: String,
    task: Option<Task<()>>,
    frame: Option<Arc<RenderImage>>,
    error: Option<String>,
}

impl Preview {
    fn stop(&mut self, window: &mut Window) {
        self.task = None;
        self.replace_frame(None, window);
    }

    fn replace_frame(&mut self, next: Option<Arc<RenderImage>>, window: &mut Window) {
        if let Some(previous) = std::mem::replace(&mut self.frame, next) {
            let _ = window.drop_image(previous);
        }
    }

    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.task.is_some() {
            self.stop(window);
        } else {
            self.error = None;
            let root = self.root.clone();
            let relative = self.relative.clone();
            let (send, receive) = async_channel::bounded(1);
            match thread::Builder::new()
                .name("video-preview".into())
                .spawn(move || {
                    let result = decode(&root, &relative, &send);
                    let _ = send.send_blocking(DecodeEvent::Finished(result));
                }) {
                Ok(_) => {
                    self.task = Some(cx.spawn_in(window, async move |this, cx| {
                        while let Ok(event) = receive.recv().await {
                            if this
                                .update_in(cx, |this, window, cx| {
                                    match event {
                                        DecodeEvent::Frame(frame) => {
                                            this.replace_frame(Some(frame), window)
                                        }
                                        DecodeEvent::Finished(result) => {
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
                Err(_) => self.error = Some("Could not start the video preview.".into()),
            }
        }
        cx.notify();
    }
}

impl Render for Preview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_3()
            .child(
                Button::new("video-preview-toggle")
                    .label(if self.task.is_some() {
                        "Stop preview"
                    } else {
                        "Play muted preview"
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.toggle(window, cx))),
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

enum DecodeEvent {
    Frame(Arc<RenderImage>),
    Finished(anyhow::Result<()>),
}

fn decode(root: &Path, relative: &str, send: &Sender<DecodeEvent>) -> anyhow::Result<()> {
    let root = root.canonicalize()?;
    let path = reader_files::checked_path(&root, relative)?;
    anyhow::ensure!(path.is_file(), "The video file is no longer available.");
    let file = File::open(path)?;
    let opened = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    anyhow::ensure!(
        opened.starts_with(&root) && file.metadata()?.is_file(),
        "The video file is no longer available."
    );

    let (mut reader, writer) = UnixStream::pair()?;
    reader.set_read_timeout(Some(Duration::from_millis(100)))?;
    // Pass the already checked, seekable file as stdin. A file protocol and
    // MOV demuxer whitelist keeps playlists and remote inputs out of this path.
    let mut child = Command::new("ffmpeg")
        .args([
            "-nostdin", "-loglevel", "error", "-max_alloc", "67108864",
            "-protocol_whitelist", "file", "-f", "mov", "-enable_drefs", "0",
            "-threads", "2", "-re", "-i", "/proc/self/fd/0",
            "-map", "0:V:0", "-an", "-sn", "-dn", "-filter_threads", "1",
            "-vf",
            &format!("fps=12,scale=w='max(2,trunc(min({WIDTH},{HEIGHT}*dar)/2)*2)':h='max(2,trunc(min({HEIGHT},{WIDTH}/dar)/2)*2)',setsar=1,pad={WIDTH}:{HEIGHT}:(ow-iw)/2:(oh-ih)/2"),
            "-t", &PREVIEW_SECONDS.to_string(), "-c:v", "rawvideo", "-threads", "1",
            "-pix_fmt", "bgra", "-f", "rawvideo", "pipe:1",
        ])
        .stdin(file)
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| if error.kind() == io::ErrorKind::NotFound {
            anyhow::anyhow!("FFmpeg is required for in-app video previews.")
        } else {
            anyhow::anyhow!("Could not start FFmpeg.")
        })?;

    let deadline = Instant::now() + DECODE_TIMEOUT;
    let result = (|| {
        let has_frame = read_frames(&mut reader, send, deadline)?;
        while !send.is_closed() && Instant::now() < deadline {
            if let Some(status) = child.try_wait()? {
                anyhow::ensure!(
                    has_frame && status.success(),
                    "FFmpeg could not play this video."
                );
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
        anyhow::ensure!(send.is_closed(), "The video preview timed out.");
        Ok(())
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn read_frames(
    reader: &mut UnixStream,
    send: &Sender<DecodeEvent>,
    deadline: Instant,
) -> anyhow::Result<bool> {
    let mut pixels = vec![0; FRAME_BYTES];
    let mut offset = 0;
    let mut has_frame = false;
    while !send.is_closed() && Instant::now() < deadline {
        match reader.read(&mut pixels[offset..]) {
            Ok(0) => return Ok(has_frame),
            Ok(count) => offset += count,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            Err(_) => anyhow::bail!("FFmpeg stopped sending video frames."),
        }
        if offset == FRAME_BYTES {
            offset = 0;
            has_frame = true;
            if send.is_full() {
                continue;
            }
            let buffer = image::RgbaImage::from_raw(WIDTH, HEIGHT, pixels)
                .expect("raw BGRA frame has the expected length");
            // GPUI expects BGRA bytes in the image buffer.
            let frame = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
            if let Err(TrySendError::Closed(_)) = send.try_send(DecodeEvent::Frame(frame)) {
                break;
            }
            pixels = vec![0; FRAME_BYTES];
        }
    }
    anyhow::ensure!(send.is_closed(), "The video preview timed out.");
    Ok(has_frame)
}
