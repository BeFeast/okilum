//! Fixture entry points for `tests/reader.rs` (`reader_capture`) (#3988, epic #3241).
//! Compiled only into the `reader-test-support` library. The production menu
//! item is mounted unmodified in a small host; `Reader` stays private and is
//! reached through `CaptureReader`. The preparation hold below is the only
//! hook in the capture path, as it was for the app's unit tests.
use super::*;
use futures::channel::oneshot;
use gpui::{TestAppContext, VisualTestContext};
use gpui_component::menu::DropdownMenu as _;

struct Hold {
    root: PathBuf,
    reached: oneshot::Sender<()>,
    release: oneshot::Receiver<()>,
    finished: oneshot::Sender<()>,
}
thread_local! { static HOLD: RefCell<Option<Hold>> = const { RefCell::new(None) }; }

thread_local! { static PREPARATION: RefCell<Option<(PathBuf, Option<String>)>> = const { RefCell::new(None) }; }

pub(super) async fn pause_prepared(
    root: &Path,
    error: Option<String>,
) -> Option<oneshot::Sender<()>> {
    PREPARATION.with(|slot| *slot.borrow_mut() = Some((root.to_owned(), error)));
    let hold = HOLD.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.as_ref().is_some_and(|hold| hold.root == root) {
            slot.take()
        } else {
            None
        }
    });
    let hold = hold?;
    let _ = hold.reached.send(());
    hold.release
        .await
        .expect("fixture releases actual completed preparation");
    Some(hold.finished)
}

/// Holds the next completed preparation for `root` before publication.
/// Returns (reached, release, finished).
pub fn hold(
    root: &Path,
) -> (
    oneshot::Receiver<()>,
    oneshot::Sender<()>,
    oneshot::Receiver<()>,
) {
    let (reached, waiting) = oneshot::channel();
    let (release, held) = oneshot::channel();
    let (finished, completed) = oneshot::channel();
    HOLD.with(|slot| {
        assert!(slot.borrow().is_none());
        *slot.borrow_mut() = Some(Hold {
            root: root.to_owned(),
            reached,
            release: held,
            finished,
        });
    });
    (waiting, release, completed)
}

/// The last preparation result seen by the hold: root and error, if any.
pub fn preparation() -> Option<(PathBuf, Option<String>)> {
    PREPARATION.with(|slot| slot.borrow().clone())
}

/// The live composer registered for `root`, if any.
pub fn composer(root: &Path) -> Option<Entity<CaptureComposer>> {
    ENTRIES.with(|entries| {
        entries
            .borrow()
            .iter()
            .find(|((_, path), _)| path == root)
            .and_then(|(_, slot)| slot.composer.as_ref())
            .and_then(WeakEntity::upgrade)
    })
}

/// Installs the app's test globals and key bindings.
pub fn init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    crate::reader_features::test_init(cx);
    crate::bind_keys(cx);
}

// A small menu host mounts the production menu command unmodified. The shared
// Reader menu route is the separately cleared two-line integration, not a test hook.
struct MenuHost {
    reader: Option<Entity<Reader>>,
    root: PathBuf,
}
impl Render for MenuHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mut surface = v_flex().size_full();
        if let Some(reader) = &self.reader {
            let weak = reader.downgrade();
            let root = self.root.clone();
            surface = surface
                .child(
                    Button::new("capture-test-menu")
                        .label("Capture menu")
                        .debug_selector(|| "capture-test-menu".into())
                        .dropdown_menu(move |menu, _, cx| {
                            let run = command(weak.clone(), root.clone(), cx);
                            menu.item(
                                gpui_component::menu::PopupMenuItem::new("Quick capture…")
                                    .on_click(move |_, window, cx| run(window, cx)),
                            )
                        }),
                )
                .child(reader.clone());
        }
        surface
    }
}

/// The window's menu host; it keeps the mounted Reader alive until detached.
pub struct CaptureMenuHost {
    entity: Entity<MenuHost>,
}

impl CaptureMenuHost {
    /// Unmounts the Reader from the host window.
    pub fn detach_reader(&self, cx: &mut App) {
        self.entity.update(cx, |host, cx| {
            host.reader = None;
            cx.notify();
        });
    }
}

/// Handle around the private `Reader` entity under test.
pub struct CaptureReader {
    entity: Entity<Reader>,
}

impl CaptureReader {
    /// Opens a Reader over `root` at `note` inside the menu host window.
    pub fn open<'a>(
        root: PathBuf,
        note: &str,
        session_directory: PathBuf,
        index_dir: PathBuf,
        panel_settings_override: PathBuf,
        cx: &'a mut TestAppContext,
    ) -> (Self, CaptureMenuHost, &'a mut VisualTestContext) {
        let note = note.to_owned();
        let mut entities = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                let mut reader = Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some(note),
                        session_directory: Some(session_directory),
                        index_dir: Some(index_dir),
                        panel_settings_override: Some(panel_settings_override),
                        ..Default::default()
                    },
                    window,
                    cx,
                );
                // Side panels start closed, as in the app's unit tests (#321).
                reader.panels = reader_layout::Panels::default();
                reader
            });
            let host = cx.new(|_| MenuHost {
                reader: Some(reader.clone()),
                root: root.clone(),
            });
            entities = Some((reader, host.clone()));
            Root::new(host, window, cx)
        });
        let (entity, host) = entities.expect("capture host was created");
        (Self { entity }, CaptureMenuHost { entity: host }, visual)
    }

    /// Waits until the Reader's capture binding is ready.
    pub async fn ready(&self, visual: &mut VisualTestContext) {
        visual
            .condition(&self.entity, |reader, _| binding(reader).ready)
            .await;
    }

    pub fn set_vault_root(&self, root: PathBuf, cx: &mut App) {
        self.entity.update(cx, |reader, cx| {
            reader.vault_root = root;
            cx.notify();
        });
    }

    pub fn set_session_directory(&self, directory: PathBuf, cx: &mut App) {
        self.entity.update(cx, |reader, cx| {
            reader.session_directory = Some(directory);
            cx.notify();
        });
    }
}
