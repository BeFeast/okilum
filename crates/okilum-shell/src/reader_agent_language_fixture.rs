//! Fixture entry points for the agent language and agent imports integration
//! harnesses (`tests/reader.rs` (`reader_agent_language_tests`) #3987,
//! `tests/reader.rs` (`reader_agent_imports_tests`) #3999, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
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

    /// Window bounds of a source range in the painted editor, as last
    /// prepainted: the Live Preview host in Live Preview (#4007).
    pub fn painted_range_bounds(
        &self,
        range: std::ops::Range<usize>,
        cx: &App,
    ) -> Option<gpui::Bounds<gpui::Pixels>> {
        let reader = self.entity.read(cx);
        reader.pane.editing.as_ref()?.range_to_bounds(&range, cx)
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

    pub fn import_targets(&self, cx: &App) -> Vec<String> {
        self.entity
            .read(cx)
            .agent_document
            .as_ref()
            .unwrap()
            .imports
            .links()
            .iter()
            .map(|link| link.import.target.clone())
            .collect()
    }

    pub fn ignored_imports(&self, cx: &App) -> Vec<(usize, String)> {
        self.entity
            .read(cx)
            .agent_document
            .as_ref()
            .unwrap()
            .imports
            .ignored()
    }

    pub fn has_agent_document_panel(&self, cx: &mut App) -> bool {
        self.entity
            .update(cx, |r, cx| r.render_agent_document(cx).is_some())
    }

    pub fn current_rel(&self, cx: &App) -> String {
        self.entity.read(cx).pane.current_rel.clone()
    }

    pub fn open_note(&self, rel: &str, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.open_note_at(rel, None, None, window, cx));
    }

    pub fn close_source_and_open_note(&self, rel: &str, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            if r.pane.editing.is_some() {
                r.toggle_source(window, cx);
            }
            r.open_note_at(rel, None, None, window, cx);
        });
    }

    pub fn enter_fixture_project(&self, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.project_open = true;
            r.project_navigation.active = Some(okilum_t3::projects::Project {
                folder: r.vault_root.clone(),
                name: "Fixture project".into(),
                kind: okilum_t3::projects::Kind::Code,
                environment: None,
                manager_project: None,
                manager: okilum_t3::projects::Manager::NotStarted,
                appearance: Default::default(),
            });
            cx.notify();
        });
    }
}

pub fn set_agents_feature_enabled(enabled: bool, cx: &mut App) {
    reader_features::set_enabled(reader_features::Feature::Agents, enabled, cx);
}
