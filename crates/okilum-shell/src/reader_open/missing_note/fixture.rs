//! Fixture entry points for the missing note integration harness
//! (`tests/reader.rs` (`reader_open`), #4001, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the narrow handle below.
use crate::{bind_keys, reader_layout, reader_open, reader_ui_state, Opts, Reader};
use anyhow::Result;
use gpui::{App, AppContext as _, Entity, TestAppContext, VisualTestContext};
use gpui_component::Root;
use std::path::{Path, PathBuf};

/// Resolves an explicit OS/CLI path, creating a missing Markdown note.
pub fn resolve_explicit_path(path: &Path, explicit_root: Option<&Path>) -> Result<(PathBuf, bool)> {
    super::resolve_explicit_path(path, explicit_root)
}

/// The text an open failure shows.
pub fn open_error_text(error: &anyhow::Error) -> String {
    reader_open::open_error_text(error)
}

/// Installs the app's test globals, key bindings, the open handlers and the
/// UI state store under `state`, as the app's own missing note tests do.
/// Their `TestSessionDirectory` fallback is compiled only into the unit-test
/// build; this library resolves an unset state directory through the
/// write-authority isolation instead.
pub fn init(state: &Path, cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
    bind_keys(cx);
    reader_open::install(cx);
    reader_ui_state::install(state, cx);
}

/// Delivers `urls` as the OS does on open requests.
pub fn dispatch_urls(urls: Vec<String>, cx: &mut App) {
    reader_open::dispatch_urls(urls, cx);
}

/// Opens `path` as the command line does in a running app.
pub fn open_window(path: PathBuf, cx: &mut App) -> Result<()> {
    reader_open::open_window(
        Opts {
            open_path: Some(path),
            ..Default::default()
        },
        cx,
    )
}

#[derive(Clone)]
pub struct MissingNoteReader {
    entity: Entity<Reader>,
}

fn window(cx: &mut TestAppContext, opts: Opts) -> (MissingNoteReader, &mut VisualTestContext) {
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let entity = cx.new(|cx| {
            let mut reader = Reader::new(opts, window, cx);
            // The app's unit tests start with both side panels closed (#321,
            // `cfg!(not(test))` in the Reader's construction). This library is
            // built without cfg(test), so apply the same default here.
            reader.panels = reader_layout::Panels::default();
            reader
        });
        reader = Some(entity.clone());
        Root::new(entity, window, cx)
    });
    (
        MissingNoteReader {
            entity: reader.expect("Reader view was created"),
        },
        visual,
    )
}

impl MissingNoteReader {
    /// A Reader launched as `okilum <path>` is: the arguments go through the
    /// command line parser, then the state and cache go under `state`/`cache`.
    pub fn launch_cli(
        cx: &mut TestAppContext,
        path: PathBuf,
        state: PathBuf,
        cache: PathBuf,
    ) -> (Self, &mut VisualTestContext) {
        let reader_open::Command::Launch(mut opts) =
            reader_open::parse_args([path.into_os_string()], Opts::default()).unwrap()
        else {
            panic!("CLI must dispatch a Reader open");
        };
        opts.session_directory = Some(state);
        opts.index_dir = Some(cache);
        window(cx, *opts)
    }

    /// A Reader on `vault` showing `note`.
    pub fn launch_vault<'a>(
        cx: &'a mut TestAppContext,
        vault: PathBuf,
        note: &str,
        state: PathBuf,
        cache: PathBuf,
    ) -> (Self, &'a mut VisualTestContext) {
        window(
            cx,
            Opts {
                vault: Some(vault),
                note: Some(note.into()),
                session_directory: Some(state),
                index_dir: Some(cache),
                ..Default::default()
            },
        )
    }

    /// The requested opener ran.
    pub fn loading(&self, cx: &App) -> bool {
        self.entity.read(cx).loading.is_some()
    }

    pub fn single_file(&self, cx: &App) -> bool {
        self.entity.read(cx).single_file
    }

    pub fn current_rel(&self, cx: &App) -> String {
        self.entity.read(cx).pane.current_rel.clone()
    }

    /// The Source or Live Preview editor is open.
    pub fn editing(&self, cx: &App) -> bool {
        self.entity.read(cx).pane.editing.is_some()
    }

    /// The Source editor's text.
    pub fn source_value(&self, cx: &App) -> Option<String> {
        let input = self.entity.read(cx).source_input()?;
        Some(input.read(cx).value().to_string())
    }
}
