//! Scratch drafts of another type than Markdown (#3474).
//!
//! Pure draft retype storage, write-ahead recovery, and atomic rename live in
//! `okilum_shell_platform::reader_untitled::types`; the type table, recent
//! types and picker widget live in `okilum_shell_kit::draft_types`. This module
//! keeps the Reader UI state, picker actions, and async command wiring.
use super::*;
#[cfg(test)]
use okilum_shell_kit::draft_types::TYPES;
pub(crate) use okilum_shell_kit::draft_types::{
    bind_keys, by_extension, ChangeDraftType, CloseTypePicker, DraftType, NewDraftOfType,
    TypeAccept, TypeNext, TypePicker, TypePrevious, CHANGE_LABEL, MARKDOWN, NEW_LABEL,
};
use okilum_shell_kit::draft_types::{ordered, remember};
pub(crate) use okilum_shell_platform::reader_untitled::types::recover_before_open;
pub(super) use okilum_shell_platform::reader_untitled::types::retype;

#[derive(Default)]
struct PendingRetypes(std::collections::HashSet<PathBuf>);
impl Global for PendingRetypes {}

pub(super) fn retype_pending(folder: &Path, cx: &App) -> bool {
    cx.try_global::<PendingRetypes>()
        .is_some_and(|pending| pending.0.contains(folder))
}

/// The exact pane, document path, and navigation generation a type-change
/// picker or async rename belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ChangeTarget {
    pane: reader_panes::PaneId,
    root: PathBuf,
    rel: String,
    generation: u64,
    preparation_generation: u64,
}

impl ChangeTarget {
    fn capture(reader: &Reader) -> Self {
        Self {
            pane: reader.pane.id(),
            root: reader.vault_root.clone(),
            rel: reader.selected_file().to_owned(),
            generation: reader.pane.navigation.generation,
            preparation_generation: reader.pane.navigation.preparation_generation,
        }
    }

    fn matches(&self, reader: &Reader) -> bool {
        reader.pane.id() == self.pane
            && reader.vault_root == self.root
            && reader.selected_file() == self.rel
            && reader.pane.navigation.generation == self.generation
            && reader.pane.navigation.preparation_generation == self.preparation_generation
    }
}

/// What a chosen type is for.
#[derive(Clone, PartialEq, Eq)]
enum Purpose {
    New,
    Change(ChangeTarget),
}

impl Reader {
    pub(crate) fn render_draft_type_picker(&self, window: &Window) -> Option<impl IntoElement> {
        self.open_drafts.type_picker.as_ref().map(|picker| {
            let viewport = window.viewport_size();
            anchored()
                .position(point(
                    ((viewport.width - px(320.)) / 2.).max(px(12.)),
                    px(96.),
                ))
                .snap_to_window_with_margin(px(12.))
                .child(picker.clone())
        })
    }

    fn open_type_picker(&mut self, purpose: Purpose, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session_directory.clone() else {
            reader_toast::error(
                "Draft storage is unavailable, so no draft type can be chosen.",
                window,
                cx,
            );
            return;
        };
        let current = match &purpose {
            Purpose::New => None,
            Purpose::Change(_) => match self.current_draft() {
                Some(folder) => by_extension(&document_extension(&folder)),
                None => {
                    reader_toast::error("Change type works on a scratch draft.", window, cx);
                    return;
                }
            },
        };
        let reader = cx.weak_entity();
        let title = match purpose {
            Purpose::New => "New draft of type",
            Purpose::Change(_) => "Change draft type",
        };
        let on_done: okilum_shell_kit::draft_types::OnDone = Rc::new(move |kind, window, cx| {
            let _ = reader.update(cx, |reader, cx| {
                reader.open_drafts.type_picker = None;
                reader.focus_handle.focus(window, cx);
                match (kind, purpose.clone()) {
                    (None, _) => {}
                    (Some(kind), Purpose::New) => reader.new_untitled_of_type(kind, window, cx),
                    (Some(kind), Purpose::Change(target)) => {
                        reader.change_draft_type_for(kind, Some(target), window, cx)
                    }
                }
                cx.notify();
            });
        });
        let types = ordered(&session);
        let picker = cx.new(|cx| TypePicker::new(title, types, current, on_done, window, cx));
        self.open_drafts.type_picker = Some(picker);
        cx.notify();
    }

    fn stop_watching_draft(&mut self) {
        self.watcher = None;
        self.watcher_generation = self.watcher_generation.wrapping_add(1);
        self.watcher_poll_active = false;
        self.open_note_watch = None;
    }

    /// «New draft of type…»: choose a type, then a draft of it opens.
    pub(crate) fn choose_new_draft_type(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_type_picker(Purpose::New, window, cx);
    }

    /// «Change type…» on the scratch draft on screen.
    pub(crate) fn choose_draft_type(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = ChangeTarget::capture(self);
        self.open_type_picker(Purpose::Change(target), window, cx);
    }

    fn remember_draft_type(&self, kind: &'static DraftType, cx: &mut Context<Self>) {
        if let Some(session) = self.session_directory.clone() {
            cx.background_executor()
                .spawn(async move {
                    if let Err(error) = remember(&session, kind) {
                        diagnostic_error!("Could not remember the draft type: {error:#}");
                    }
                })
                .detach();
        }
    }

    pub(crate) fn new_untitled_of_type(
        &mut self,
        kind: &'static DraftType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remember_draft_type(kind, cx);
        self.new_untitled_typed(kind, window, cx);
    }

    /// Give the draft on screen another type. Its editor saves and lets go
    /// first; the rename runs off the UI thread; the window then shows the
    /// draft under its new name, or the unchanged draft when it failed.
    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(crate) fn change_draft_type(
        &mut self,
        kind: &'static DraftType,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_draft_type_for(kind, None, window, cx);
    }

    fn change_draft_type_for(
        &mut self,
        kind: &'static DraftType,
        expected: Option<ChangeTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if expected
            .as_ref()
            .is_some_and(|target| !target.matches(self))
        {
            return;
        }
        let (Some(folder), Some(session)) = (self.current_draft(), self.session_directory.clone())
        else {
            reader_toast::error("Change type works on a scratch draft.", window, cx);
            return;
        };
        let file = folder.join(self.selected_file());
        if file
            .file_name()
            .is_some_and(|name| *name == *kind.file_name())
        {
            return;
        }
        if discard::pending(&file, cx) {
            return;
        }
        if self.draft_open_elsewhere(&folder, cx) {
            reader_toast::error(
                "This draft is also open in another window. Close it there, then change its type here.",
                window,
                cx,
            );
            return;
        }
        if !self.release_draft_editor(&file, cx) {
            reader_toast::error(
                "Resolve the draft’s pending edits before changing its type.",
                window,
                cx,
            );
            return;
        }
        cx.default_global::<PendingRetypes>()
            .0
            .insert(folder.clone());
        self.remember_draft_type(kind, cx);
        let origin_target = ChangeTarget::capture(self);
        // The old name goes away on purpose: this window must not take that
        // for an outside deletion and ask to save the draft elsewhere. Loading
        // the draft again (new name, or the old one after a failure) starts
        // fresh watchers.
        self.stop_watching_draft();
        let executor = cx.background_executor().clone();
        let original = file.clone();
        let renamed = executor.clone().spawn(async move {
            for _ in 0..40 {
                if let Some(renamed) = retype(&session, &original, kind)? {
                    return Ok(renamed);
                }
                executor.timer(Duration::from_millis(50)).await;
            }
            anyhow::bail!("The draft still has an active editor. Close it and try again.")
        });
        let source = cx.entity_id();
        let handle = window.window_handle();
        cx.spawn(async move |reader, cx| {
            let renamed = renamed.await;
            cx.update(|cx| {
                cx.default_global::<PendingRetypes>().0.remove(&folder);
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = reader.update(cx, |this, cx| {
                        if origin_target.matches(this) {
                            this.finish_draft_type_change(&file, kind, renamed, window, cx);
                        } else if let Err(error) = renamed {
                            diagnostic_error!("Could not change the draft type: {error:#}");
                        }
                        this.load_open_drafts(cx);
                    });
                });
                reader_open_drafts::refresh_scratch_windows(source, cx);
                reader_open_windows::record_soon(cx);
            });
        })
        .detach();
    }

    fn finish_draft_type_change(
        &mut self,
        file: &Path,
        kind: &DraftType,
        renamed: anyhow::Result<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = match renamed {
            Ok(renamed) => {
                reader_toast::transient(format!("Draft type: {}", kind.name), window, cx);
                renamed
            }
            Err(error) => {
                diagnostic_error!("Could not change the draft type: {error:#}");
                reader_toast::error(
                    format!("Could not change the draft type. {error:#}"),
                    window,
                    cx,
                );
                // A missing document is an outside deletion, with a retained
                // buffer. Do not start an explicit open that can create it.
                if file.parent().and_then(document).as_deref() != Some(file) {
                    self.track_deleted_note(&Default::default(), cx);
                    return;
                }
                file.to_path_buf()
            }
        };
        self.pane.deleted_note = None;
        self.continue_deleted_navigation(
            Box::new(move |this, window, cx| {
                this.start_loading(
                    Opts {
                        open_path: Some(open),
                        existing_path_only: true,
                        single_file: true,
                        created_note: true,
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            }),
            window,
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use okilum_shell_kit::draft_title::is_document_name;
    use okilum_shell_platform::reader_untitled::FILE;

    #[test]
    fn every_type_is_highlighted_by_the_code_viewer() {
        for kind in TYPES.iter().filter(|kind| kind.extension != "md") {
            assert!(
                crate::reader_code_file::language(&kind.file_name()).is_some(),
                "{} must open as a code file",
                kind.extension
            );
            assert!(is_document_name(&kind.file_name()));
        }
        assert!(is_document_name(FILE));
        assert!(!is_document_name("Untitled.png"));
        assert!(!is_document_name("Other.js"));
    }
}
