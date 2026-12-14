//! Read-only local media surfaces. Opening a document never launches another app.
use crate::prelude::*;

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod playback;
mod timing;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub use playback::ExitVideoFullscreen;
pub use timing::duration_seconds;

pub fn bind_keys(_cx: &mut App) {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    playback::bind_keys(_cx);
}

#[cfg(all(target_os = "macos", feature = "test-support"))]
pub use playback::check_macos_paused_video_start;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VideoContainer {
    Mp4,
    QuickTime,
    Avi,
    Matroska,
}

impl VideoContainer {
    fn from_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "mp4" => Some(Self::Mp4),
            "mov" | "m4v" => Some(Self::QuickTime),
            "avi" => Some(Self::Avi),
            "mkv" | "webm" => Some(Self::Matroska),
            _ => None,
        }
    }
}

pub fn is_video(path: &Path) -> bool {
    VideoContainer::from_path(path).is_some()
}

/// Bounded, local poster decode for background file previews.
pub fn preview_frame(root: &Path, relative: &str) -> Option<anyhow::Result<Arc<RenderImage>>> {
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    if is_video(Path::new(relative)) {
        return Some(playback::preview_frame(root, relative));
    }
    let _ = (root, relative);
    None
}

/// File URLs use ordinary Windows paths; vault roots can retain a verbatim
/// prefix. Resolve both spellings before comparing their vault identities.
pub fn relative_file(root: &Path, path: &Path) -> anyhow::Result<String> {
    let root = okilum_core::vault::canonical_root(root)?;
    let path = path.canonicalize()?;
    let relative = path
        .strip_prefix(root)
        .map_err(|_| anyhow::anyhow!("The media file is outside this vault"))?;
    Ok(okilum_core::vault::note_path(relative))
}

/// A Read-mode embed supplies the identity of its occurrence in the parsed note.
pub fn video_card(
    root: &Path,
    path: &Path,
    occurrence: Option<(usize, usize)>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let mode = occurrence.map_or(VideoMode::System, |(block, image)| VideoMode::Embed {
        block,
        image,
    });
    video_card_with_mode(root, path, mode, window, cx)
}

pub fn video_file_card(root: &Path, path: &Path, window: &mut Window, cx: &mut App) -> AnyElement {
    video_card_with_mode(root, path, VideoMode::File, window, cx)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VideoMode {
    System,
    File,
    Embed { block: usize, image: usize },
}

fn video_card_with_mode(
    root: &Path,
    path: &Path,
    mode: VideoMode,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    window
        .use_keyed_state(
            SharedString::from(format!(
                "video:{mode:?}:{}:{}",
                root.display(),
                path.display()
            )),
            cx,
            |_, cx| VideoCard::new(root.to_owned(), path.to_owned(), mode, cx),
        )
        .into_any_element()
}

pub(crate) fn media_size(bytes: u64) -> String {
    let bytes = bytes as f64;
    for (unit, factor) in [("GB", 1 << 30), ("MB", 1 << 20), ("KB", 1 << 10)] {
        if bytes >= f64::from(factor) {
            return format!("{:.1} {unit}", bytes / f64::from(factor));
        }
    }
    format!("{bytes} B")
}

pub(crate) fn media_time(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let hours = seconds / 3600;
    let minutes = seconds / 60 % 60;
    let seconds = seconds % 60;
    if hours == 0 {
        format!("{minutes}:{seconds:02}")
    } else {
        format!("{hours}:{minutes:02}:{seconds:02}")
    }
}

pub(crate) fn mute_control_meta(muted: bool) -> (&'static str, &'static str, &'static str) {
    if muted {
        ("Unmute", "Unmute (M)", "volume-x")
    } else {
        ("Mute", "Mute (M)", "volume-2")
    }
}

const AUDIO_SHORTCUTS: &[(&[&str], &str)] = &[
    (&["Space"], "Play / pause"),
    (&["←", "→"], "Seek 5s"),
    (&["M"], "Mute"),
];

const VIDEO_SHORTCUTS: &[(&[&str], &str)] = &[
    (&["Space"], "Play / pause"),
    (&["←", "→"], "Seek 5s"),
    (&["F"], "Fullscreen"),
    (&["M"], "Mute"),
];

pub(crate) fn media_shortcuts(
    include_fullscreen: bool,
) -> &'static [(&'static [&'static str], &'static str)] {
    if include_fullscreen {
        VIDEO_SHORTCUTS
    } else {
        AUDIO_SHORTCUTS
    }
}

fn shortcut_key_cap(key: &'static str, palette: brand::Palette) -> Div {
    div()
        .min_w(px(19.))
        .min_h(px(19.))
        .px(px(4.))
        .py(px(2.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .border_color(palette.border_subtle)
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.text)
        .child(key)
}

fn shortcut_hint_item(keys: &[&'static str], label: &'static str, palette: brand::Palette) -> Div {
    h_flex()
        .items_center()
        .gap_1()
        .flex_none()
        .children(keys.iter().map(|key| shortcut_key_cap(key, palette)))
        .child(div().child(label))
}

pub(crate) fn media_facts_row(
    metadata: Option<String>,
    include_fullscreen: bool,
    palette: brand::Palette,
) -> Div {
    let keys = h_flex().items_center().flex_wrap().gap_3().children(
        media_shortcuts(include_fullscreen)
            .iter()
            .map(|(keys, label)| shortcut_hint_item(keys, label, palette)),
    );

    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap_x_3()
        .gap_y_1()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.text_muted)
        .child(div().child(metadata.unwrap_or_default()))
        .child(keys)
}

struct VideoDetails {
    relative: String,
    bytes: u64,
    duration: Option<Duration>,
}

impl VideoDetails {
    fn read(root: &Path, path: &Path) -> anyhow::Result<Self> {
        let relative = relative_file(root, path)?;
        let checked = reader_files::checked_path(root, &relative)?;
        let metadata = std::fs::metadata(&checked)?;
        anyhow::ensure!(metadata.is_file(), "Choose a regular video file");
        let duration = duration_seconds(&checked, u64::MAX)
            .ok()
            .and_then(|seconds| std::time::Duration::try_from_secs_f64(seconds).ok());
        Ok(Self {
            relative,
            bytes: metadata.len(),
            duration,
        })
    }

    fn label(&self) -> String {
        let duration = self.duration.map_or_else(
            || "Duration unavailable".to_owned(),
            |duration| {
                let seconds = duration.as_secs();
                let hours = seconds / 3600;
                let minutes = seconds / 60 % 60;
                let seconds = seconds % 60;
                if hours == 0 {
                    format!("{minutes}:{seconds:02}")
                } else {
                    format!("{hours}:{minutes:02}:{seconds:02}")
                }
            },
        );
        format!("Video · {} bytes · {duration}", self.bytes)
    }
}

struct VideoCard {
    root: PathBuf,
    name: String,
    mode: VideoMode,
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    playback: Option<VideoMode>,
    details: Option<anyhow::Result<VideoDetails>>,
    _load: Task<()>,
}

impl VideoCard {
    fn new(root: PathBuf, path: PathBuf, _mode: VideoMode, cx: &mut Context<Self>) -> Self {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let playback = (_mode != VideoMode::System
            && (!cfg!(windows) || _mode == VideoMode::File)
            && playback::supports_path(&path))
        .then_some(_mode);
        let probe_root = root.clone();
        let probe_path = path.clone();
        let worker = cx
            .background_executor()
            .spawn(async move { VideoDetails::read(&probe_root, &probe_path) });
        let load = cx.spawn(async move |this, cx| {
            let result = worker.await;
            let _ = this.update(cx, |this, cx| {
                this.details = Some(result);
                cx.notify();
            });
        });
        Self {
            root,
            name,
            mode: _mode,
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            playback,
            details: None,
            _load: load,
        }
    }
}

impl Render for VideoCard {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.mode == VideoMode::File {
            return self.render_file(_window, cx);
        }
        let details = match &self.details {
            None => "Reading video details…".into(),
            Some(Ok(details)) => details.label(),
            Some(Err(_)) => "This video couldn’t be read.".into(),
        };
        let mut card = v_flex()
            .gap_3()
            .p_4()
            .border_1()
            .border_color(cx.theme().border)
            .rounded_md()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.name.clone()),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(details),
            );
        if let Some(Ok(details)) = &self.details {
            let root = self.root.clone();
            let rel = details.relative.clone();
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            if let Some(mode) = self.playback {
                card = card.child(playback::player(&root, &rel, mode, details, _window, cx));
            }
            card = card.child(
                Button::new("video-open-system")
                    .label("Open with default app")
                    .debug_selector(|| "video-open-system".into())
                    .on_click(move |_, window, cx| {
                        reader_files::run(reader_files::FileAction::Open, &root, &rel, window, cx);
                    }),
            );
        }
        card.into_any_element()
    }
}

impl VideoCard {
    fn render_file(&self, _window: &mut Window, cx: &mut App) -> AnyElement {
        let mut label = String::new();
        let mut stage = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .rounded_md()
            .bg(cx.theme().muted);
        match &self.details {
            Some(Ok(details)) => {
                #[cfg(any(target_os = "linux", target_os = "macos", windows))]
                if let Some(mode) = self.playback {
                    return playback::player(
                        &self.root,
                        &details.relative,
                        mode,
                        details,
                        _window,
                        cx,
                    )
                    .into_any_element();
                }
                label = media_size(details.bytes);
                if let Some(duration) = details.duration {
                    label.push_str(&format!(" · {}", media_time(duration)));
                }
                stage = stage
                    .flex()
                    .items_center()
                    .justify_center()
                    .child("In-app playback is unavailable for this video.");
            }
            Some(Err(_)) => {
                stage = stage
                    .flex()
                    .items_center()
                    .justify_center()
                    .child("This video couldn’t be read.");
            }
            None => {}
        }
        v_flex()
            .size_full()
            .child(stage)
            .child(
                div()
                    .py_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn media_file_urls_share_the_canonical_vault_identity_and_reject_outside_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let file = root.join("clip #1.MOV");
        std::fs::write(&file, b"video").unwrap();
        let canonical = okilum_core::vault::canonical_root(&root).unwrap();
        let from_url = url::Url::from_file_path(canonical.join("clip #1.MOV"))
            .unwrap()
            .to_file_path()
            .unwrap();
        assert_eq!(relative_file(&canonical, &from_url).unwrap(), "clip #1.MOV");
        #[cfg(windows)]
        assert_ne!(
            canonical.components().next(),
            from_url.components().next(),
            "the control must exercise verbatim versus ordinary prefixes"
        );
        let outside = dir.path().join("outside.mp3");
        std::fs::write(&outside, b"audio").unwrap();
        assert!(relative_file(&root, &outside).is_err());
        #[cfg(unix)]
        {
            let alias = dir.path().join("alias");
            std::os::unix::fs::symlink(&root, &alias).unwrap();
            assert_eq!(relative_file(&alias, &from_url).unwrap(), "clip #1.MOV");
            std::os::unix::fs::symlink(&outside, root.join("escape.mp3")).unwrap();
            assert!(relative_file(&root, &root.join("escape.mp3")).is_err());
        }
    }

    struct Card(PathBuf);
    impl Render for Card {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            video_card(self.0.parent().unwrap(), &self.0, None, window, cx)
        }
    }

    #[gpui::test]
    fn video_card_only_opens_its_checked_file_after_an_explicit_click(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip #1.MOV");
        std::fs::write(&path, b"synthetic movie identity").unwrap();
        cx.update(crate::test_init);
        let (_, visual) = cx.add_window_view(|window, cx| {
            let card = cx.new(|_| Card(path.clone()));
            Root::new(card, window, cx)
        });
        visual.run_until_parked();
        assert!(visual.opened_url().is_none());
        let button = visual
            .debug_bounds("video-open-system")
            .expect("the actual button must render");
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        let expected = url::Url::from_file_path(path.canonicalize().unwrap()).unwrap();
        assert_eq!(visual.opened_url().as_deref(), Some(expected.as_str()));
        assert_eq!(std::fs::read(&path).unwrap(), b"synthetic movie identity");
        // Deletion between render and click must never open a stale identity.
        std::fs::remove_file(&path).unwrap();
        visual.update(|_, cx| cx.open_url("https://sentinel.invalid"));
        visual.simulate_click(button.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual.opened_url().as_deref(),
            Some("https://sentinel.invalid")
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    struct FileCard(PathBuf, bool);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    impl Render for FileCard {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let root = self.0.parent().unwrap();
            if self.1 {
                video_card(root, &self.0, Some((0, 0)), window, cx)
            } else {
                video_file_card(root, &self.0, window, cx)
            }
        }
    }

    /// #3568: macOS showed only "Open with default app" because playback was
    /// compiled for Linux alone. Files and Read-mode embeds must offer Play.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[gpui::test]
    fn video_files_and_embeds_offer_inline_play(cx: &mut TestAppContext) {
        // Linux plays every video container through FFmpeg; macOS plays
        // what AVFoundation decodes and keeps the card for the rest.
        let all = [
            "clip.mp4",
            "clip.MOV",
            "clip.m4v",
            "clip.AVI",
            "clip.mkv",
            "clip.webm",
        ];
        let playable = |file: &str| {
            cfg!(target_os = "linux") || ["clip.mp4", "clip.MOV", "clip.m4v"].contains(&file)
        };
        cx.update(crate::test_init);
        for (file, embed) in all.iter().flat_map(|file| [(*file, false), (*file, true)]) {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(file);
            std::fs::write(&path, b"synthetic movie identity").unwrap();
            let (_, visual) = cx.add_window_view(|window, cx| {
                let card = cx.new(|_| FileCard(path.clone(), embed));
                Root::new(card, window, cx)
            });
            visual.run_until_parked();
            assert_eq!(
                visual.debug_bounds("video-open-system").is_some(),
                embed,
                "{file} embed={embed}"
            );
            assert_eq!(
                visual.debug_bounds("video-playback-toggle").is_some(),
                playable(file),
                "{file} embed={embed}"
            );
        }
    }

    #[test]
    fn mute_control_meta_and_media_shortcuts_match_approved_layout() {
        assert_eq!(mute_control_meta(false), ("Mute", "Mute (M)", "volume-2"));
        assert_eq!(
            mute_control_meta(true),
            ("Unmute", "Unmute (M)", "volume-x")
        );

        let audio = media_shortcuts(false);
        assert_eq!(
            audio,
            &[
                (&["Space"][..], "Play / pause"),
                (&["←", "→"][..], "Seek 5s"),
                (&["M"][..], "Mute"),
            ]
        );

        let video = media_shortcuts(true);
        assert_eq!(
            video,
            &[
                (&["Space"][..], "Play / pause"),
                (&["←", "→"][..], "Seek 5s"),
                (&["F"][..], "Fullscreen"),
                (&["M"][..], "Mute"),
            ]
        );
    }

    #[test]
    fn video_extensions_do_not_capture_audio_or_images() {
        for file in [
            "clip.mp4",
            "clip.WEBM",
            "clip.MOV",
            "clip.m4v",
            "clip.mkv",
            "clip.avi",
        ] {
            assert!(is_video(Path::new(file)));
        }
        for file in ["voice.mp3", "voice.wav", "image.jpg", "clip.mp4.md", "mp4"] {
            assert!(!is_video(Path::new(file)));
        }
    }

    #[gpui::test]
    fn showcase_images_use_the_shipping_decoder_and_apply_exif(cx: &mut TestAppContext) {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../okilum-core/tests/fixtures/viewers");
        cx.update(|cx| {
            for (file, format) in [
                ("photo.jpg", ImageFormat::Jpeg),
                ("progressive.jpeg", ImageFormat::Jpeg),
                ("oriented.JPG", ImageFormat::Jpeg),
                ("bitmap.bmp", ImageFormat::Bmp),
            ] {
                let path = reader_files::checked_path(&root, &format!("images/{file}")).unwrap();
                let decoded = Image::from_bytes(format, std::fs::read(path).unwrap())
                    .to_image_data(cx.svg_renderer())
                    .unwrap();
                assert_eq!(
                    decoded.size(0),
                    size(DevicePixels(240), DevicePixels(144)),
                    "{file}"
                );
                // GPUI uploads BGRA. EXIF must place red at top left and green at bottom right.
                let pixels = decoded.as_bytes(0).unwrap();
                let red = &pixels[(30 * 240 + 30) * 4..][..4];
                let green = &pixels[(110 * 240 + 180) * 4..][..4];
                assert!(red[2] > red[1] * 2, "{file}: {red:?}");
                assert!(green[1] > green[2], "{file}: {green:?}");
            }
        });
    }
}
