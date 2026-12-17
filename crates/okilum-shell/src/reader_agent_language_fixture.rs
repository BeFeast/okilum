//! Fixture entry points for the agent language integration harness
//! (`tests/reader_agent_language.rs`, #3987, epic #3241). Compiled only into
//! the `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the narrow handle below.
use super::*;
use gpui::{size, TestAppContext, VisualTestContext};
use gpui_component::input::{EditorState, HoverProvider};

/// Installs the app's test globals and key bindings, with reduced motion, as
/// the app's own agent language tests do.
pub fn init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
    crate::bind_keys(cx);
    cx.set_reduce_motion(true);
}

#[derive(Clone)]
pub struct AgentLanguageReader {
    entity: Entity<Reader>,
}

impl AgentLanguageReader {
    /// Opens `note` of `vault` at 1400×960.
    pub fn open<'a>(
        cx: &'a mut TestAppContext,
        vault: PathBuf,
        note: &str,
        session_directory: PathBuf,
        index_dir: PathBuf,
    ) -> (Self, &'a mut VisualTestContext) {
        let note = note.to_owned();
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
                // The app's unit tests start with both side panels closed (#321,
                // `cfg!(not(test))` in the Reader's construction). This library is
                // built without cfg(test), so apply the same default here.
                reader.panels = reader_layout::Panels::default();
                reader
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        visual.simulate_resize(size(px(1400.), px(960.)));
        (
            Self {
                entity: entity.expect("Reader view was created"),
            },
            visual,
        )
    }

    /// The replacements of the published language check, in order.
    pub fn replacements(&self, cx: &App) -> Option<Vec<String>> {
        let published = self.entity.read(cx).agent_language.as_ref()?.published()?;
        Some(
            published
                .report
                .diagnostics
                .iter()
                .map(|d| d.replacement.clone())
                .collect(),
        )
    }

    /// The ranges of the editor's language marks, when marks are installed.
    pub fn mark_ranges(&self, cx: &App) -> Option<Vec<std::ops::Range<usize>>> {
        self.entity
            .read(cx)
            .agent_language_marks
            .as_ref()
            .map(|marks| marks.collection.get_ranges(cx))
    }

    pub fn source_input(&self, cx: &App) -> Option<Entity<EditorState>> {
        self.entity.read(cx).source_input()
    }

    /// The Source editor's hover provider, as the editor installs it.
    pub fn source_hover(&self) -> Rc<dyn HoverProvider> {
        reader_image_actions::source_hover(self.entity.downgrade())
    }

    pub fn toggle_source(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| r.toggle_source(window, cx));
    }

    pub fn open_live_preview(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.open_live_preview(window, cx));
    }

    pub fn toggle_live_preview(&self, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.toggle_live_preview(window, cx));
    }

    /// Tells the Reader that the vault's language policy changed.
    pub fn policy_changed(&self, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.agent_language_policy_changed(cx));
    }
}
