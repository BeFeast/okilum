//! Toolbar space allocation and ordered overflow actions for the note header.

pub struct NoteToolbar {
    pub reveal: bool,
    pub presentation: bool,
    pub save: bool,
    pub find: bool,
    pub width: bool,
    pub labels: bool,
    pub open_in: bool,
    pub open_in_labelled: bool,
    pub collapse_parents: bool,
}

impl NoteToolbar {
    pub fn layout(
        available: f32,
        parent_width: f32,
        editing: bool,
        dirty: bool,
        allow_find: bool,
        labels_width: impl FnOnce(bool) -> Option<f32>,
        open_in_widths: impl FnOnce() -> Option<(f32, f32)>,
    ) -> Self {
        let compact_parent = if parent_width > 0. { 32. } else { 0. };
        let mut spare = available - compact_parent;
        let mut take = |width| {
            if spare >= width {
                spare -= width;
                true
            } else {
                false
            }
        };
        let reveal = take(32.);
        let presentation = editing && take(32.);
        let save = dirty && take(32.);
        let find = allow_find && take(32.);
        let width = take(32.);
        let labels = labels_width(presentation).is_some_and(&mut take);
        let (open_in, open_in_labelled) =
            open_in_widths().map_or((false, false), |(wide, narrow)| {
                let open = take(narrow + 4.);
                (open, open && labels && take(wide - narrow))
            });
        Self {
            reveal,
            presentation,
            save,
            find,
            width,
            labels,
            open_in,
            open_in_labelled,
            collapse_parents: parent_width > compact_parent + spare.max(0.),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoteMenuItem {
    RevealInSidebar,
    Separator,
    ToggleWidth,
    ZoomIn,
    ZoomOut,
    ResetZoom,
    ZoomInUi,
    ZoomOutUi,
    ResetZoomUi,
    Find,
    Save,
    LivePreview,
    FocusMode,
    TypewriterMode,
    Source,
    Rename,
    MoveToFolder,
    History,
    Check,
    RevealFile,
    Terminal,
    CopyPath,
    CopyLink,
    Share,
    OpenIn,
    Split,
    NewWindow,
    Pin,
    SaveAs,
    ChangeDraftType,
    DiscardDraft,
    Trash,
    Close,
}

#[derive(Default)]
pub struct NoteMenuState {
    pub writable: bool,
    pub editing: bool,
    pub dirty: bool,
    pub live: bool,
    pub allow_find: bool,
    pub can_check: bool,
    pub draft: bool,
}

impl NoteMenuState {
    pub fn items(&self, toolbar: &NoteToolbar) -> Vec<NoteMenuItem> {
        use NoteMenuItem::*;

        let mut items = vec![RevealInSidebar, Separator];
        if !toolbar.width {
            items.push(ToggleWidth);
        }
        items.extend([
            ZoomIn,
            ZoomOut,
            ResetZoom,
            Separator,
            ZoomInUi,
            ZoomOutUi,
            ResetZoomUi,
            Separator,
        ]);
        if self.allow_find && !toolbar.find {
            items.push(Find);
        }
        if self.writable {
            if self.editing && self.dirty && !toolbar.save {
                items.push(Save);
            }
            if !self.editing || (!self.live && !toolbar.presentation) {
                items.push(LivePreview);
            }
            if self.editing {
                items.extend([FocusMode, TypewriterMode]);
                if self.live && !toolbar.presentation {
                    items.push(Source);
                }
            }
            items.extend([Rename, MoveToFolder, History]);
            if self.can_check {
                items.push(Check);
            }
            items.push(Separator);
        }
        items.extend([
            RevealFile, Terminal, CopyPath, CopyLink, Share, OpenIn, Split, NewWindow, Pin,
        ]);
        if self.draft {
            items.extend([Separator, SaveAs, ChangeDraftType]);
        }
        if self.writable {
            items.extend([Separator, if self.draft { DiscardDraft } else { Trash }]);
        }
        items.extend([Separator, Close]);
        items
    }
}

#[cfg(test)]
mod tests {
    use super::{NoteMenuItem::*, *};

    fn toolbar(width: f32, state: &NoteMenuState) -> NoteToolbar {
        NoteToolbar::layout(
            width,
            0.,
            state.editing,
            state.dirty,
            state.allow_find,
            |_| None,
            || None,
        )
    }

    #[test]
    fn narrow_live_draft_keeps_action_order() {
        let state = NoteMenuState {
            writable: true,
            editing: true,
            dirty: true,
            live: true,
            allow_find: true,
            can_check: true,
            draft: true,
        };
        assert_eq!(
            state.items(&toolbar(32., &state)),
            [
                RevealInSidebar,
                Separator,
                ToggleWidth,
                ZoomIn,
                ZoomOut,
                ResetZoom,
                Separator,
                ZoomInUi,
                ZoomOutUi,
                ResetZoomUi,
                Separator,
                Find,
                Save,
                FocusMode,
                TypewriterMode,
                Source,
                Rename,
                MoveToFolder,
                History,
                Check,
                Separator,
                RevealFile,
                Terminal,
                CopyPath,
                CopyLink,
                Share,
                OpenIn,
                Split,
                NewWindow,
                Pin,
                Separator,
                SaveAs,
                ChangeDraftType,
                Separator,
                DiscardDraft,
                Separator,
                Close,
            ]
        );
    }

    #[test]
    fn toolbar_consumes_space_in_priority_order() {
        let state = NoteMenuState {
            writable: true,
            editing: true,
            dirty: true,
            allow_find: true,
            ..Default::default()
        };
        let narrow = toolbar(127., &state);
        assert!(narrow.reveal && narrow.presentation && narrow.save);
        assert!(!narrow.find && !narrow.width);
        let wide = state.items(&toolbar(160., &state));
        for item in [
            LivePreview,
            Source,
            Save,
            Find,
            ToggleWidth,
            Check,
            DiscardDraft,
        ] {
            assert!(!wide.contains(&item), "unexpected {item:?}");
        }
        assert!(wide.contains(&Trash));
    }

    #[test]
    fn read_only_outside_note_keeps_navigation_but_not_find_or_edit_commands() {
        let state = NoteMenuState {
            editing: true,
            dirty: true,
            can_check: true,
            ..Default::default()
        };
        assert_eq!(
            state.items(&toolbar(0., &state)),
            [
                RevealInSidebar,
                Separator,
                ToggleWidth,
                ZoomIn,
                ZoomOut,
                ResetZoom,
                Separator,
                ZoomInUi,
                ZoomOutUi,
                ResetZoomUi,
                Separator,
                RevealFile,
                Terminal,
                CopyPath,
                CopyLink,
                Share,
                OpenIn,
                Split,
                NewWindow,
                Pin,
                Separator,
                Close,
            ]
        );
    }

    #[test]
    fn labels_and_open_in_share_the_remaining_parent_space() {
        let layout = |available| {
            NoteToolbar::layout(
                available,
                72.,
                false,
                false,
                true,
                |_| Some(20.),
                || Some((64., 28.)),
            )
        };
        let narrow = layout(180.);
        assert!(
            narrow.labels && narrow.open_in && !narrow.open_in_labelled && narrow.collapse_parents
        );
        let wide = layout(256.);
        assert!(wide.open_in_labelled && !wide.collapse_parents);
    }

    #[test]
    fn live_preview_is_offered_from_reader_or_when_the_mode_toggle_overflows() {
        let mut state = NoteMenuState {
            writable: true,
            ..Default::default()
        };
        assert!(state.items(&toolbar(160., &state)).contains(&LivePreview));
        state.editing = true;
        assert!(state.items(&toolbar(32., &state)).contains(&LivePreview));
        assert!(!state.items(&toolbar(64., &state)).contains(&LivePreview));
    }
}
