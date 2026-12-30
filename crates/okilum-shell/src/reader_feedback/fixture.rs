//! Fixture entry points for the Feedback window integration harness
//! (`tests/reader.rs` (`reader_feedback`), #3977, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the window functions below.
use super::*;
use gpui_component::input::EditorState;

/// Installs the app's test globals, a launch trace whose state directory is
/// `state`, version info and the app's key bindings, as the Feedback unit
/// tests did.
pub fn init(state: PathBuf, cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
    install_diagnostics(state, cx);
}

/// Recovery tests use the unit-test panel and first-publication defaults.
pub fn init_recovery(state: PathBuf, cx: &mut App) {
    crate::reader_open::fixture::test_init(cx);
    install_diagnostics(state, cx);
}

fn install_diagnostics(state: PathBuf, cx: &mut App) {
    cx.set_global(reader_diagnostics::LaunchTrace(
        reader_diagnostics::Trace::new(Some(state), None),
    ));
    version_info::install(cx);
    crate::bind_keys(cx);
}

/// Builds a Reader window's root view over `vault`, opening `note`.
pub fn root(
    vault: PathBuf,
    note: &str,
    session_directory: PathBuf,
    index_dir: PathBuf,
    window: &mut Window,
    cx: &mut Context<Root>,
) -> Root {
    let reader = cx.new(|cx| {
        let mut reader = Reader::new(
            Opts {
                vault: Some(vault),
                note: Some(note.into()),
                session_directory: Some(session_directory),
                index_dir: Some(index_dir),
                ..Default::default()
            },
            window,
            cx,
        );
        // The app's unit tests start with both side panels closed (#321,
        // `cfg!(not(test))` in `Reader::new`); this library is built without
        // cfg(test), so apply the same default here.
        reader.panels = reader_layout::Panels::default();
        reader
    });
    Root::new(reader, window, cx)
}

/// Opens Feedback for `window` with the app's hooks, as Help does.
pub fn show(window: &mut Window, cx: &mut App) {
    okilum_shell_platform::reader_feedback::install_hooks(hooks());
    okilum_shell_platform::reader_feedback::show(window, cx);
}

/// Opens Feedback for `window` with the app's hooks; `send_immediately`
/// sends the draft as the one-click Sprint report does.
pub fn show_mode(window: &mut Window, cx: &mut App, send_immediately: bool) {
    okilum_shell_platform::reader_feedback::install_hooks(hooks());
    okilum_shell_platform::reader_feedback::show_mode(window, cx, send_immediately);
}

fn reader(window: &mut Window, cx: &App) -> Entity<Reader> {
    let root = window.root::<Root>().flatten().expect("a Reader window");
    root.read(cx)
        .view()
        .clone()
        .downcast::<Reader>()
        .expect("the root view is a Reader")
}

/// Whether Find is open in the Reader of `window`.
pub fn find_open(window: &mut Window, cx: &App) -> bool {
    reader(window, cx).read(cx).pane.find_open
}

/// Toggles the source editor of the Reader in `window`.
pub fn toggle_source(window: &mut Window, cx: &mut App) {
    let entity = reader(window, cx);
    entity.update(cx, |reader, cx| reader.toggle_source(window, cx));
}

/// The source editor's input of the Reader in `window`.
pub fn source_input(window: &mut Window, cx: &App) -> Option<Entity<EditorState>> {
    reader(window, cx).read(cx).source_input()
}

/// Whether this build sends one-click Sprint reports.
pub fn sprint_enabled() -> bool {
    sprint::enabled()
}
