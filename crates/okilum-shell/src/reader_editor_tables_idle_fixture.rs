//! Fixture entry points for `tests/reader.rs` (`reader_editor::tables::idle`) (#4096, epic #3241).
//! Compiled only into the `reader-test-support` library; `Reader` stays private
//! to the app and is reached through `TablesIdleNote`.
//!
//! `open` installs `UnitTestDefaults` so Readers start with the same
//! `cfg(test)` defaults as the former in-app suite.
use crate::{bind_keys, reader_features, reader_window_state, Opts, Reader};
use gpui::{App, AppContext as _, Entity, TestAppContext, VisualTestContext, Window};
use gpui_component::input::{EditorState, TextareaState};
use gpui_component::Root;
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use okilum_shell_editor::projection::SourceStamp;
use std::ops::Range;

pub fn table_range(text: &str, touched: Range<usize>) -> Option<Range<usize>> {
    Reader::tables_idle_table_range(text, touched)
}

pub fn dispatch_table_delete_row(visual: &mut VisualTestContext) {
    visual.update(|window, cx| window.dispatch_action(Reader::tables_idle_delete_row_action(), cx));
}

pub struct TablesIdleNote {
    reader: Entity<Reader>,
    pub input: Entity<EditorState>,
    pub directory: tempfile::TempDir,
}

impl TablesIdleNote {
    pub fn open<'a>(
        cx: &'a mut TestAppContext,
        source: &str,
        grid_mode: bool,
    ) -> (Self, &'a mut VisualTestContext) {
        cx.update(|cx| {
            assert!(
                okilum_write_authority::test_isolation::active(),
                "the harness runs only inside write-authority test isolation"
            );
            cx.set_global(reader_window_state::UnitTestDefaults);
            reader_features::test_init(cx);
            bind_keys(cx);
        });
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), source).unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        open_path: Some(root.join("note.md")),
                        index_dir: Some(directory.path().join("index")),
                        session_directory: Some(directory.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |reader, window, cx| {
            reader.toggle_source(window, cx);
            reader.set_live_preview(true, window, cx);
        });
        visual.run_until_parked();
        let input = reader.read_with(visual, |reader, _| reader.tables_idle_input());
        if grid_mode {
            // Both fixture tables have the same row/column debug selectors.
            // Bind the first table's exact current revision explicitly; the
            // existing grid click regression covers the native entry route.
            let range = source.find("| Имя").unwrap()..source.find("\n\nUntouched").unwrap();
            let stamp = input.read_with(visual, |state, _| state.source_stamp());
            visual.update(|window, cx| {
                assert!(Reader::tables_idle_open_cell(
                    &reader,
                    range.clone(),
                    stamp,
                    &source[range],
                    1,
                    0,
                    window,
                    cx,
                ));
            });
        } else {
            let at = source.find("old").unwrap();
            input.update(visual, |state, cx| state.set_selected_range(at..at + 3, cx));
        }
        visual.run_until_parked();
        if grid_mode {
            assert!(
                visual.debug_bounds("editable-table-grid").is_some(),
                "positive control: persistent grid mounted"
            );
        }
        (
            Self {
                reader,
                input,
                directory,
            },
            visual,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_cell(
        &self,
        range: Range<usize>,
        stamp: SourceStamp,
        source: &str,
        row: usize,
        col: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        Reader::tables_idle_open_cell(&self.reader, range, stamp, source, row, col, window, cx)
    }

    pub fn grid_cell(&self, row: usize, col: usize, cx: &App) -> Entity<TextareaState> {
        self.reader.read(cx).tables_idle_grid_cell(row, col, cx)
    }

    pub fn grid_cells_len(&self, cx: &App) -> usize {
        self.reader.read(cx).tables_idle_grid_cells_len(cx)
    }

    pub fn grid_selected(&self, cx: &App) -> (usize, usize) {
        self.reader.read(cx).tables_idle_grid_selected(cx)
    }

    pub fn grid_focus_cell(&self, row: usize, col: usize, window: &mut Window, cx: &mut App) {
        Reader::tables_idle_grid_focus_cell(&self.reader, row, col, window, cx);
    }

    pub fn grid_format_idle(
        &self,
        stamp: SourceStamp,
        text: &str,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) {
        Reader::tables_idle_grid_format_idle(&self.reader, stamp, text, range, window, cx);
    }

    pub fn grid_active_range_start(&self, cx: &App) -> Option<usize> {
        self.reader.read(cx).tables_idle_grid_active_range_start(cx)
    }

    pub fn focus_live_host(&self, window: &mut Window, cx: &mut App) {
        Reader::tables_idle_focus_live_host(&self.reader, window, cx);
    }

    pub fn save_source(&self, cx: &mut App) -> bool {
        self.reader
            .update(cx, |reader, cx| reader.tables_idle_save_source(cx))
    }
}
