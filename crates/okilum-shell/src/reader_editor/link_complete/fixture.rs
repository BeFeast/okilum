//! Fixture entry points for `tests/reader.rs` (`reader_editor::link_complete`) (#4079,
//! epic #3241). Compiled only into the `reader-test-support` library; `Reader`
//! and the completion state stay private to the app and are reached through
//! `LinkCompleteReader`.
//!
//! `init` installs `UnitTestDefaults` so Readers start with the same
//! `cfg(test)` defaults as the former in-app suite.
use super::*;
use gpui::{TestAppContext, VisualTestContext};
use std::path::PathBuf;

pub use okilum_shell_text::inline_completion::Open;

/// The key that asks the open list for its highlighted row.
#[derive(Clone, Copy, Debug)]
pub enum Trigger {
    Enter,
    Tab,
}

impl From<Trigger> for super::Trigger {
    fn from(trigger: Trigger) -> Self {
        match trigger {
            Trigger::Enter => Self::Enter,
            Trigger::Tab => Self::Tab,
        }
    }
}

/// The worker hold points of `refresh_link_complete` and the heading accept.
#[derive(Clone, Copy, Debug)]
pub enum Hold {
    NoteRead,
    HeadingRead,
    HeadingAccept,
}

pub type HoldSlot = (
    futures::channel::oneshot::Sender<()>,
    futures::channel::oneshot::Receiver<()>,
);

fn with_hold<R>(hold: Hold, f: impl FnOnce(&std::cell::RefCell<Option<HeadingHold>>) -> R) -> R {
    match hold {
        Hold::NoteRead => NOTE_READ_HOLD.with(f),
        Hold::HeadingRead => HEADING_READ_HOLD.with(f),
        Hold::HeadingAccept => HEADING_ACCEPT_HOLD.with(f),
    }
}

/// Whether nothing is waiting in this hold.
pub fn hold_is_empty(hold: Hold) -> bool {
    with_hold(hold, |slot| slot.borrow().is_none())
}

/// The next worker that reaches `hold` signals `ready` and waits for `held`.
pub fn set_hold(hold: Hold, slot: HoldSlot) {
    with_hold(hold, |cell| *cell.borrow_mut() = Some(slot));
}

/// Forgets every recorded `refresh_link_complete` duration.
pub fn clear_refresh_times() {
    REFRESH_TIMES.with(|times| times.borrow_mut().clear());
}

/// The recorded `refresh_link_complete` thread CPU durations, in ms.
pub fn refresh_times() -> Vec<f64> {
    REFRESH_TIMES.with(|times| times.borrow().clone())
}

/// Installs the components, key bindings and the unit-test Reader defaults.
pub fn init(cx: &mut App) {
    assert!(
        okilum_write_authority::test_isolation::active(),
        "the harness runs only inside write-authority test isolation"
    );
    gpui_component::init(cx);
    crate::bind_keys(cx);
    cx.set_global(crate::reader_window_state::UnitTestDefaults);
}

/// Launch options used by the completion tests.
pub struct Opts {
    pub vault: PathBuf,
    pub open_path: PathBuf,
    pub index_dir: PathBuf,
    pub session_directory: PathBuf,
}

/// Handle around a private `Reader` entity.
#[derive(Clone)]
pub struct LinkCompleteReader {
    entity: Entity<Reader>,
}

/// Mutable access inside `LinkCompleteReader::update_in`.
pub struct LinkCompleteMut<'a, 'b> {
    reader: &'a mut Reader,
    cx: &'a mut Context<'b, Reader>,
}

impl LinkCompleteMut<'_, '_> {
    /// Whether the open list may take keys now.
    pub fn input_available(&self, window: &Window) -> bool {
        self.reader.link_complete_input(window, self.cx).is_some()
    }

    /// The list's accept path for `trigger`, as the captured key calls it.
    pub fn accept(&mut self, trigger: Trigger, window: &mut Window) {
        self.reader
            .link_complete_accept(None, trigger.into(), window, self.cx);
    }

    pub fn toggle_source(&mut self, window: &mut Window) {
        self.reader.toggle_source(window, self.cx);
    }

    pub fn set_live_preview(&mut self, enabled: bool, window: &mut Window) {
        self.reader.set_live_preview(enabled, window, self.cx);
    }
}

impl LinkCompleteReader {
    pub fn open(opts: Opts, cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    crate::Opts {
                        vault: Some(opts.vault),
                        open_path: Some(opts.open_path),
                        index_dir: Some(opts.index_dir),
                        session_directory: Some(opts.session_directory),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        (
            Self {
                entity: reader.unwrap(),
            },
            visual,
        )
    }

    pub fn update_in<R>(
        &self,
        visual: &mut VisualTestContext,
        f: impl FnOnce(&mut LinkCompleteMut<'_, '_>, &mut Window) -> R,
    ) -> R {
        self.entity.update_in(visual, |reader, window, cx| {
            f(&mut LinkCompleteMut { reader, cx }, window)
        })
    }

    /// The editor of the open Source mode.
    pub fn editing_input(&self, visual: &VisualTestContext) -> Entity<EditorState> {
        self.entity.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        })
    }

    /// The open list; `None` while it is closed or no editor is open.
    pub fn with_open<R>(
        &self,
        visual: &VisualTestContext,
        f: impl FnOnce(Option<&Open>) -> R,
    ) -> R {
        self.entity.read_with(visual, |r, _| {
            f(r.pane
                .editing
                .as_ref()
                .and_then(|editing| editing.link_complete.open.as_ref()))
        })
    }

    /// Enter or Tab waits for a pending note query.
    pub fn accept_pending(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| {
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .link_complete
                .accept_pending
                .is_some()
        })
    }

    pub fn live_preview_enabled(&self, visual: &VisualTestContext) -> bool {
        self.entity.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().live_preview.enabled
        })
    }

    pub fn vault_notes_len(&self, visual: &VisualTestContext) -> usize {
        self.entity.read_with(visual, |r, _| r.vault.notes.len())
    }

    /// The link target the resolver writes for `path` from note `from`.
    pub fn target_for(&self, visual: &VisualTestContext, path: &str, from: &str) -> String {
        self.entity.read_with(visual, |r, _| {
            okilum_shell_text::inline_completion::target_for(&r.vault, path, from)
        })
    }
}
