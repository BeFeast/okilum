//! Fixture entry points for `tests/reader.rs` (`reader_image_actions::save`) (#3999,
//! epic #3241). Compiled only into the `reader-test-support` library; `Reader`
//! stays private to the app and is reached through `ImageSaveReader`.
use super::*;
use gpui::{size, TestAppContext, VisualTestContext};

pub fn hold_next_publication() -> futures::channel::oneshot::Sender<()> {
    let (release, held) = futures::channel::oneshot::channel();
    HOLD.with(|hold| *hold.borrow_mut() = Some(held));
    release
}

/// Captures a synthetic remote image target without touching the network.
pub fn capture_remote_address(root: &Path, url: Option<&str>, placeholder: bool) -> Result<String> {
    let target = Target {
        root: root.into(),
        note: "note.md".into(),
        generation: 1,
        url: url.map(str::to_owned),
        local: None,
        relative: None,
        placeholder,
        accepted_source: Some("![image](url)".into()),
    };
    match Original::capture(&target)? {
        Original::Remote(address) => Ok(address),
        Original::Local { .. } => anyhow::bail!("expected URL-only remote identity"),
    }
}

#[derive(Clone)]
pub struct ImageSaveReader {
    entity: Entity<Reader>,
}

impl ImageSaveReader {
    pub fn open<'a>(
        cx: &'a mut TestAppContext,
        vault: PathBuf,
        note: &str,
        session_directory: PathBuf,
        index_dir: PathBuf,
    ) -> (Self, &'a mut VisualTestContext) {
        let note = note.to_owned();
        cx.update(|cx| {
            assert!(
                okilum_write_authority::test_isolation::active(),
                "the harness runs only inside write-authority test isolation"
            );
            crate::reader_features::test_init(cx);
            crate::bind_keys(cx);
            cx.set_reduce_motion(true);
        });
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(vault),
                        note: Some(note),
                        session_directory: Some(session_directory),
                        index_dir: Some(index_dir),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                reader.panels = reader_layout::Panels::default();
                reader
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        visual.simulate_resize(size(px(1400.), px(960.)));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        (
            Self {
                entity: entity.expect("Reader view was created"),
            },
            visual,
        )
    }

    pub fn has_file_menu(&self, cx: &App) -> bool {
        self.entity.read(cx).file_menu.is_some()
    }

    pub fn select_all(&self, cx: &mut App) {
        self.entity.update(cx, |reader, cx| {
            reader
                .pane
                .content
                .update(cx, |content, cx| content.select_all(cx))
        });
    }

    pub fn set_content_source(&self, text: &str, source: Option<&str>, cx: &mut App) {
        let source = source.map(|s| SharedString::from(s.to_owned()));
        self.entity.update(cx, |reader, cx| {
            reader.pane.content.update(cx, |content, cx| {
                content.set_text_with_source(text, source, cx)
            })
        });
    }

    pub fn save_image(&self, image_path: &Path, window: &mut Window, cx: &mut App) {
        let url = url::Url::from_file_path(image_path).unwrap();
        self.entity.update(cx, |reader, cx| {
            let mut target = Target::captured(reader, Some(url.as_str()));
            target.accepted_source = reader.pane.content.read(cx).document_source();
            assert!(
                target.accepted_source.is_some(),
                "accepted Read source exists"
            );
            reader.image_command(
                &ImageCommand {
                    target,
                    command: Command::SaveAs,
                },
                window,
                cx,
            );
        });
    }
}
