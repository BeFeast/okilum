//! Fixture entry points for the pinned row integration harness
//! (`tests/reader.rs` (`reader_pin_row`), #3987, epic #3241). Compiled only into the
//! `reader-test-support` library; `Reader` stays private to the app and is
//! reached through the narrow handle below.
use super::*;
use gpui::{size, TestAppContext, VisualTestContext};

pub use okilum_shell_viewers::reader_pin_row::{PinnedFile, PIN_ROW_HEIGHT};

/// Installs the app's test globals and key bindings, as the app's own unit
/// tests do.
pub fn init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
    crate::bind_keys(cx);
}

#[derive(Clone)]
pub struct PinReader {
    entity: Entity<Reader>,
}

fn window(cx: &mut TestAppContext, opts: Opts) -> (PinReader, &mut VisualTestContext) {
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
        PinReader {
            entity: reader.expect("Reader view was created"),
        },
        visual,
    )
}

impl PinReader {
    /// One Reader window on `root`, its state in `fixture` so a second
    /// launch with the same arguments is a relaunch; 1400×900.
    pub fn launch<'a>(
        cx: &'a mut TestAppContext,
        fixture: &Path,
        root: &Path,
        note: &str,
    ) -> (Self, &'a mut VisualTestContext) {
        let (reader, visual) = window(
            cx,
            Opts {
                vault: Some(root.to_path_buf()),
                note: Some(note.into()),
                index_dir: Some(fixture.join("index")),
                session_directory: Some(fixture.join("state")),
                panel_settings_override: Some(fixture.join("panels.json")),
                ..Default::default()
            },
        );
        visual.simulate_resize(size(px(1400.), px(900.)));
        visual.run_until_parked();
        (reader, visual)
    }

    /// `file` opened on its own, without its vault (`--single-file`).
    pub fn launch_single_file(
        cx: &mut TestAppContext,
        file: PathBuf,
        session_directory: PathBuf,
        panel_settings: PathBuf,
    ) -> (Self, &mut VisualTestContext) {
        window(
            cx,
            Opts {
                open_path: Some(file),
                single_file: true,
                session_directory: Some(session_directory),
                panel_settings_override: Some(panel_settings),
                ..Default::default()
            },
        )
    }

    pub fn selected_file(&self, cx: &App) -> String {
        self.entity.read(cx).selected_file().to_owned()
    }

    pub fn single_file(&self, cx: &App) -> bool {
        self.entity.read(cx).single_file
    }

    pub fn inventory_complete(&self, cx: &App) -> bool {
        self.entity.read(cx).vault.inventory_complete
    }

    /// The vault inventory lists `path`.
    pub fn in_inventory(&self, path: &str, cx: &App) -> bool {
        self.entity
            .read(cx)
            .vault
            .entries
            .iter()
            .any(|e| e.path == path)
    }

    pub fn is_pinned(&self, path: &str, cx: &App) -> bool {
        self.entity.read(cx).sidebar.is_pinned(path)
    }

    /// Every persisted pin, files and folders, in pin order.
    pub fn pins(&self, cx: &App) -> Vec<String> {
        self.entity.read(cx).sidebar.pinned.clone()
    }

    /// Replaces the persisted pins without the menu, as saved state would.
    pub fn set_pins(&self, pins: Vec<String>, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.sidebar.pinned = pins;
            cx.notify();
        });
    }

    /// The row's entries.
    pub fn pinned_files(&self, cx: &App) -> Vec<PinnedFile> {
        self.entity.read(cx).pinned_files()
    }

    /// The paths of the title bar's Pinned menu (#1517).
    pub fn pinned_menu(&self, cx: &App) -> Vec<String> {
        self.entity
            .read(cx)
            .nav_entries(reader_title_nav::Menu::Pinned, reader_sidebar::now())
            .into_iter()
            .map(|entry| entry.path)
            .collect()
    }

    pub fn toggle_pin(&self, path: &str, cx: &mut App) {
        self.entity.update(cx, |r, cx| r.toggle_pin(path, cx));
    }

    /// Whether the file menus offer Pin or Unpin for `rel`.
    pub fn has_pin_menu_item(&self, rel: &str, cx: &App) -> bool {
        pin_menu_item(&self.entity.downgrade(), rel, cx).is_some()
    }

    pub fn open_note(&self, rel: &str, window: &mut Window, cx: &mut App) {
        self.entity
            .update(cx, |r, cx| r.open_note(rel, None, window, cx));
    }

    /// Re-reads the vault inventory, as after an outside change.
    pub fn refresh_inventory(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.refresh_inventory(okilum_core::Changes::default(), window, cx)
        });
    }

    /// Opens the plain Source editor (no Live Preview).
    pub fn edit_source(&self, window: &mut Window, cx: &mut App) {
        self.entity.update(cx, |r, cx| {
            r.toggle_source(window, cx);
            r.set_live_preview(false, window, cx);
        });
    }

    pub fn source_is_dirty(&self, cx: &App) -> bool {
        self.entity.read(cx).source_is_dirty(cx)
    }
}
