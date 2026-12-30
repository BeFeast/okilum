//! Fixture entry points for `tests/reader.rs` (`reader_editor::spelling`) (#3999,
//! epic #3241). Compiled only into the `reader-test-support` library; `Reader`
//! stays private to the app and is reached through `SpellingReader`.
use super::*;
use gpui::{TestAppContext, VisualTestContext};

pub use okilum_core::spellcheck::{
    self,
    languagetool::{Checked, Match},
    Settings,
};

#[derive(Clone, PartialEq)]
pub struct SpellingCorrection(ApplySpellingCorrection);

#[derive(Clone, Debug, PartialEq)]
pub struct SpellingIgnore(IgnoreSpellingMatch);

#[derive(Clone, PartialEq)]
pub struct SpellingOffer {
    pub category: String,
    pub message: String,
    pub corrections: Vec<SpellingCorrection>,
    pub ignore: SpellingIgnore,
}

pub fn ignore_match_parts(action: &SpellingIgnore) -> (&str, &str) {
    (&action.0.rule_id, &action.0.word)
}

pub fn set_spellcheck(settings: Settings, cx: &mut App) {
    reader_ui_state::set_spellcheck(settings, cx);
}

#[derive(Clone)]
pub struct SpellingReader {
    entity: Entity<Reader>,
}

impl SpellingReader {
    pub fn open(
        cx: &mut TestAppContext,
        vault: PathBuf,
        open_path: PathBuf,
        index_dir: PathBuf,
        state: PathBuf,
        initial: Settings,
    ) -> (Self, Entity<EditorState>, &mut VisualTestContext) {
        cx.update(|cx| {
            assert!(
                okilum_write_authority::test_isolation::active(),
                "the harness runs only inside write-authority test isolation"
            );
            crate::reader_features::test_init(cx);
            crate::bind_keys(cx);
            reader_ui_state::install(&state, cx);
            reader_ui_state::set_spellcheck(initial, cx);
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(vault),
                        open_path: Some(open_path),
                        index_dir: Some(index_dir),
                        session_directory: Some(state),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                reader.panels = reader_layout::Panels::default();
                reader
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let entity = reader.expect("Reader view was created");
        visual.run_until_parked();
        entity.update_in(visual, |reader, window, cx| {
            reader.toggle_source(window, cx)
        });
        visual.run_until_parked();
        let input = entity.read_with(visual, |reader, _| {
            reader.pane.editing.as_ref().unwrap().input.clone()
        });
        (Self { entity }, input, visual)
    }

    pub fn sent(&self, cx: &App) -> Vec<(SourceStamp, Range<usize>)> {
        self.entity
            .read(cx)
            .pane
            .editing
            .as_ref()
            .unwrap()
            .spelling
            .sent
            .clone()
    }

    pub fn deliver_answer(
        &self,
        stamp: SourceStamp,
        range: Range<usize>,
        matches: Vec<Match>,
        clear_request: bool,
        cx: &mut App,
    ) {
        self.entity.update(cx, |reader, cx| {
            if clear_request {
                reader.pane.editing.as_mut().unwrap().spelling.request = None;
            }
            reader.spelling_result(
                stamp,
                range,
                Ok(Some(Checked {
                    matches,
                    ..Checked::default()
                })),
                cx,
            )
        });
    }

    pub fn underlined(&self, cx: &App) -> Vec<String> {
        let editing = self.entity.read(cx).pane.editing.as_ref().unwrap();
        let text = editing.input.read(cx).text().to_string();
        editing
            .spelling
            .decorations
            .as_ref()
            .map(|d| d.get_ranges(cx))
            .unwrap_or_default()
            .into_iter()
            .map(|range| text[range].to_string())
            .collect()
    }

    pub fn offered(&self, word: &str, cx: &App) -> Option<SpellingOffer> {
        let editing = self.entity.read(cx).pane.editing.as_ref().unwrap();
        let state = editing.input.read(cx);
        let at = state.text().to_string().find(word)? + 1;
        let offer = corrections(
            &editing.spelling.shared.borrow(),
            Some((state.source_stamp(), at)),
        )?;
        Some(SpellingOffer {
            category: offer.category,
            message: offer.message,
            corrections: offer
                .corrections
                .into_iter()
                .map(SpellingCorrection)
                .collect(),
            ignore: SpellingIgnore(offer.ignore),
        })
    }

    pub fn apply_correction(
        &self,
        correction: &SpellingCorrection,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.entity.update(cx, |reader, cx| {
            reader.apply_spelling_correction(&correction.0, window, cx)
        });
    }

    pub fn ignore_match(&self, action: &SpellingIgnore, cx: &mut App) {
        self.entity
            .update(cx, |reader, cx| reader.ignore_spelling_match(&action.0, cx));
    }
}
