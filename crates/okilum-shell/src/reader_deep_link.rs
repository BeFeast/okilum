//! Landing for external `okilum:` links (#1049, docs/deep-links.md): a line
//! scrolls the Reader to its block or puts the editor's caret on it; a
//! `#heading` or `#^block` uses the wikilink landing. A link never switches
//! between Reader and editing.
//!
//! Pure routing, landing state and caret math live in
//! `okilum_shell_kit::reader_deep_link` (#3241).

use super::*;
use gpui_component::input::{EditorState, RopeExt as _};
use okilum_core::deep_link::Position;
pub(crate) use okilum_shell_kit::reader_deep_link::EditLanding;
use okilum_shell_kit::reader_deep_link::{
    self as deep_link, EditorLandingAction, FirstLinkRoute, OpenLinkRoute, ReaderLanding,
};

/// The «Copy link to heading» menu item for `heading` in this Reader's note.
pub(crate) fn heading_link_item(
    menu: gpui_component::menu::PopupMenu,
    reader: &WeakEntity<Reader>,
    heading: String,
) -> gpui_component::menu::PopupMenu {
    let reader = reader.clone();
    menu.item(
        gpui_component::menu::PopupMenuItem::new("Copy link to heading").on_click(
            move |_, window, cx| {
                let heading = heading.clone();
                let _ = reader.update(cx, |this, cx| this.copy_heading_link(heading, window, cx));
            },
        ),
    )
}

impl Reader {
    /// Use the ordinary opener/save guard and its generation-bound editor handoff.
    pub(crate) fn open_created_note(
        &mut self,
        rel: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before = self.pane.navigation.preparation_generation;
        self.open_note(rel, None, window, cx);
        if self.pane.navigation.preparation_generation != before {
            self.pending_link_edit = Some(EditLanding::for_created_note(
                self.pane.navigation.preparation_generation,
                rel,
            ));
        }
    }

    /// Open `rel` at a link's position. A fragment and a line together: the
    /// line wins. While editing, the caret moves without asking: unsaved
    /// edits stay, nothing is lost.
    pub(crate) fn open_link(
        &mut self,
        rel: &str,
        position: Position,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_workspace_restore();
        let before = self.pane.navigation.preparation_generation;
        match deep_link::route_open_link(
            self.pane.editing.is_some(),
            self.selected_file() == rel,
            &position,
        ) {
            OpenLinkRoute::SameEditingNote(action) => {
                self.apply_editor_landing_action(action, window, cx);
                return;
            }
            OpenLinkRoute::SwitchEditingNote => {
                // Another note: save this one, open the link's note, then edit it.
                self.open_note_landing(rel, None, None, None, window, cx);
                // The save of this note may still run; the landing waits with it.
                if self.pane.editing.as_ref().is_none_or(|e| e.leaving()) {
                    self.pending_link_edit = Some(EditLanding::for_link(
                        Some(self.pane.navigation.preparation_generation),
                        rel,
                        &position,
                    ));
                }
            }
            OpenLinkRoute::Reader { fragment, landing } => {
                let landing = landing.map(|l| match l {
                    ReaderLanding::Top => prepared_links::Landing::Top,
                    ReaderLanding::Line(line) => prepared_links::Landing::Line(line),
                });
                self.open_note_landing(rel, None, fragment.as_deref(), landing, window, cx);
            }
        }
        let nav = &mut self.pane.navigation;
        if cfg!(target_os = "linux") && nav.preparation_generation != before {
            if let Some((_, _, _, landing)) = &mut nav.preparing_note {
                *landing = Some(position);
            }
        }
    }

    /// Called after a prepared note is accepted: an editing link returns to
    /// the editor on the link's note.
    pub(crate) fn finish_link_edit(
        &mut self,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(landing) = deep_link::take_prepared_edit_landing(
            &mut self.pending_link_edit,
            generation,
            self.pane.editing.is_some(),
            &self.pane.current_rel,
        ) else {
            return;
        };
        self.toggle_source(window, cx);
        self.land_in_editor(landing, window, cx);
    }

    /// A new window opened by a link: it opens as the vault was left. In the
    /// Reader the link lands now; a window restoring its editor lands the
    /// caret once the editor is back (`restore_ui_source`).
    pub(crate) fn open_first_link(
        &mut self,
        position: Position,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if position == Position::default() {
            return;
        }
        let rel = self.pane.current_rel.clone();
        let retarget = self.retarget_restored_editor();
        match deep_link::route_first_link(&rel, &position, retarget) {
            FirstLinkRoute::Noop => {}
            FirstLinkRoute::OpenLink => self.open_link(&rel, position, window, cx),
            FirstLinkRoute::DeferRestoredEditor(landing) => self.pending_link_edit = Some(landing),
        }
    }

    /// `restore_ui_source` brought the editor back.
    pub(crate) fn land_restored_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(landing) = deep_link::take_restored_edit_landing(
            &mut self.pending_link_edit,
            &self.pane.current_rel,
        ) {
            self.land_in_editor(landing, window, cx);
        }
    }

    fn land_in_editor(
        &mut self,
        landing: EditLanding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.pane.editing.is_none() {
            return;
        }
        self.apply_editor_landing_action(landing.action(), window, cx);
    }

    fn apply_editor_landing_action(
        &mut self,
        action: EditorLandingAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            EditorLandingAction::MoveCaret { line, column } => {
                self.move_caret(line, column, window, cx);
            }
            EditorLandingAction::Notice(notice) => {
                self.link_notice = Some(notice.into());
                cx.notify();
            }
            EditorLandingAction::None => {}
        }
    }

    /// Highlight a Reader block once, fading out (#1049: a link's line
    /// shows where it landed). Reduced motion keeps it still, then clears.
    pub(crate) fn flash_block(&mut self, block: usize, cx: &mut Context<Self>) {
        let serial = deep_link::next_flash_serial(self.pane.navigation.flash);
        self.pane.navigation.flash = Some((block, serial));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(deep_link::FLASH_DURATION)
                .await;
            let _ = this.update(cx, |this, cx| {
                if deep_link::flash_matches_serial(this.pane.navigation.flash, serial) {
                    this.pane.navigation.flash = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The highlight over the flashed block, drawn where the list put it.
    pub(crate) fn render_landing_flash(&self, cx: &App) -> Option<AnyElement> {
        let (block, serial) = self.pane.navigation.flash?;
        let bounds = self
            .pane
            .content
            .read(cx)
            .list_state()
            .bounds_for_item(block)?;
        let color = cx.theme().primary.opacity(0.18);
        let mark = div()
            .debug_selector(|| "reader-landing-flash".into())
            .w(bounds.size.width)
            .h(bounds.size.height)
            .rounded(px(6.))
            .bg(color);
        let mark = if cx.reduce_motion() {
            mark.into_any_element()
        } else {
            mark.with_animation(
                ("reader-landing-flash", serial),
                Animation::new(deep_link::FLASH_DURATION),
                |mark, t| mark.opacity(1. - t),
            )
            .into_any_element()
        };
        Some(deferred(anchored().position(bounds.origin).child(mark)).into_any_element())
    }

    /// The heading under `position` in the Reader, by the list's real block
    /// bounds; `None` off a heading.
    pub(crate) fn heading_at(&self, position: Point<Pixels>, cx: &App) -> Option<String> {
        // A right-click on a link belongs to the link's own menu (#943).
        if self.pane.editing.is_some() || self.pane.file_preview.is_some() || self.pointer_on_link()
        {
            return None;
        }
        let list = self.pane.content.read(cx).list_state();
        self.pane
            .outline
            .iter()
            .find(|heading| {
                list.bounds_for_item(heading.target.block)
                    .is_some_and(|bounds| bounds.contains(&position))
            })
            .map(|heading| heading.text.clone())
    }

    /// «Copy link to heading»: this note at `#heading` (#1049); in a
    /// single-file view, this file's own link (#1439).
    pub(crate) fn copy_heading_link(
        &mut self,
        heading: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::reader_files::copy_link_to_clipboard(
            &self.vault_root,
            &self.pane.current_rel,
            self.link_scope(),
            &deep_link::heading_position(heading),
            window,
            cx,
        );
    }

    /// «Copy link to line»: the caret's line and column in this note (#1049).
    pub(crate) fn copy_link_to_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.source_input() else {
            return;
        };
        let caret = input.read(cx).cursor_position();
        crate::reader_files::copy_link_to_clipboard(
            &self.vault_root,
            self.selected_file(),
            self.link_scope(),
            &deep_link::caret_position(caret.line, caret.character),
            window,
            cx,
        );
    }

    /// Caret at a 1-based `line:column` (column in characters), scrolled into
    /// view. Out of range clamps to the last line or column.
    fn move_caret(
        &mut self,
        line: u32,
        column: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.source_input() else {
            return;
        };
        let place =
            move |input: &mut EditorState, window: &mut Window, cx: &mut Context<EditorState>| {
                let (line, character) =
                    deep_link::clamp_caret_position(line, column, input.text().lines_len());
                input.set_cursor_position(
                    gpui_component::input::Position { line, character },
                    window,
                    cx,
                );
            };
        // Now, so the caret is right at once; again after the next frame,
        // because the editor scrolls only once it has a layout.
        input.update(cx, |input, cx| place(input, window, cx));
        window.on_next_frame(move |window, cx| {
            input.update(cx, |input, cx| place(input, window, cx));
        });
    }
}
