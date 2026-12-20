//! Read-mode context menu by place (#2025).
//!
//! A right-click in the Reader offers what applies where it landed, in
//! separated groups: the selection (plain text or Markdown), the code block
//! under the pointer, the heading's link, a reminder for a selected date and
//! the whole note. Links, images and tables open their own menus; this one
//! then stays closed so a single press never shows two menus.
//!
//! The renderer reports right presses on code blocks and links (vendor patch
//! 0113) and on other text (0151, for a date under the pointer). The press is kept with its position and the document generation, so
//! a menu built later never acts on a block from another place or note.
//! Nothing here runs while typing or rendering: work happens on the press.

use super::*;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::text::{LinkSecondaryPress, TextSecondaryPress};
pub(crate) use okilum_shell_text::reader_context_menu_core::{LinkTarget, PressTarget, ReadPress};

/// Record right presses on links and code blocks in a Read-mode TextView.
/// Live Preview is left alone; presses always propagate.
pub(super) fn install(view: TextView, reader: Option<WeakEntity<Reader>>, live: bool) -> TextView {
    let Some(reader) = reader.filter(|_| !live) else {
        return view;
    };
    let code_reader = reader.clone();
    view.on_code_block_secondary_press(move |block, event, _, cx| {
        let Some(code) = block.copy_code() else {
            return;
        };
        let _ = code_reader.update(cx, |reader, _| {
            reader.record_press(event.position, PressTarget::Code(code))
        });
    })
    .on_link_secondary_press({
        let reader = reader.clone();
        move |press: &LinkSecondaryPress, event, _, cx| {
            let target = PressTarget::Link {
                url: press.url().clone(),
                text: press.text().clone(),
            };
            let _ = reader.update(cx, |reader, _| reader.record_press(event.position, target));
        }
    })
    .on_text_secondary_press({
        let reader = reader.clone();
        move |press: &TextSecondaryPress, event, _, cx| {
            let target = PressTarget::Text {
                text: press.text().clone(),
                offset: press.offset(),
                segment: press.segment(),
                segment_offset: press.segment_offset(),
            };
            let _ = reader.update(cx, |reader, _| reader.record_press(event.position, target));
        }
    })
    .on_text_click(move |press: &TextSecondaryPress, event, window, cx| {
        let (seg, off) = (press.segment(), press.segment_offset());
        let _ = reader.update(cx, |r, cx| {
            r.open_read_spelling_menu(event.position, seg, off, window, cx)
        });
    })
}

/// One Read surface hook. Text snapshots come from the retained #2262
/// packet; code is captured for this press, before another render can move it.
pub(super) fn menu(
    menu: PopupMenu,
    reader: &WeakEntity<Reader>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(entity) = reader.upgrade() else {
        return menu;
    };
    let state = entity.read(cx);
    let position = window.mouse_position();
    if state.pane.editing.is_some()
        || state.pointer_on_link()
        || state
            .file_menu
            .as_ref()
            .is_some_and(|(_, at)| *at == position)
    {
        return menu;
    }
    let code = state.pressed_code(position);
    let heading = state.heading_at(position, cx);
    let block_target =
        (!state.pane.outside_link && !state.single_file && code.is_none()).then(|| {
            state
                .pressed_text_segment(position)
                .map(
                    |(segment, segment_offset)| reader_block_link::ReadBlockTarget {
                        segment,
                        segment_offset,
                        text: state
                            .pressed_text(position)
                            .map(|(text, _)| text.to_string()),
                    },
                )
        });
    let menu = reader_spellcheck::context_menu(menu, reader, position, cx);
    let mut menu = reader_read_menu::menu(menu, reader, cx);
    if let Some(target) = block_target {
        let block_reader = reader.clone();
        menu = menu.item(PopupMenuItem::new("Copy link to block").on_click(
            move |_, window, cx| {
                let target = target.clone();
                let _ = block_reader.update(cx, |reader, cx| {
                    reader.copy_link_to_block(target, window, cx);
                });
            },
        ));
    }
    if let Some(code) = code {
        menu = menu.separator().item(
            PopupMenuItem::element(|_, _| {
                div()
                    .debug_selector(|| "read-menu-Copy code".into())
                    .child("Copy code")
            })
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()));
            }),
        );
    }
    let menu = reader_reminder::menu_at(menu.separator(), reader, position, cx);
    match heading {
        Some(heading) => reader_deep_link::heading_link_item(menu, reader, heading),
        None => menu,
    }
}

impl Reader {
    fn record_press(&mut self, position: Point<Pixels>, target: PressTarget) {
        self.read_press = Some(ReadPress::new(
            position,
            self.pane.navigation.preparation_generation,
            target,
        ));
    }

    /// The code block pressed at `position` in this document.
    fn pressed_code(&self, position: Point<Pixels>) -> Option<SharedString> {
        self.read_press
            .as_ref()?
            .code_at(position, self.pane.navigation.preparation_generation)
    }

    /// The displayed text pressed at `position` in this document and the
    /// press offset in it, for a date under the pointer (#724).
    pub(crate) fn pressed_text(&self, position: Point<Pixels>) -> Option<(SharedString, usize)> {
        self.read_press
            .as_ref()?
            .text_at(position, self.pane.navigation.preparation_generation)
    }

    /// The inline segment and offset pressed at `position` for lazy source resolution (#3930).
    pub(crate) fn pressed_text_segment(&self, position: Point<Pixels>) -> Option<(usize, usize)> {
        self.read_press
            .as_ref()?
            .text_segment_at(position, self.pane.navigation.preparation_generation)
    }

    /// The visible text of the link `url` pressed last in this document.
    pub(crate) fn pressed_link_text(&self, url: &str) -> Option<SharedString> {
        self.read_press
            .as_ref()?
            .link_text(url, self.pane.navigation.preparation_generation)
    }

    /// What a link points at, for «Copy link address»: a web address as
    /// written, or a note, heading, block or file of this window (a relative
    /// link or `#anchor` is resolved, never copied as written). `None` when
    /// the link does not resolve to one place. Building the menu only decides
    /// this; the `okilum:` link itself is made by the Copy (#1414).
    pub(crate) fn link_address(&self, url: &str) -> Option<LinkTarget> {
        okilum_shell_text::reader_context_menu_core::resolve_link_address(
            self.pane.prepared_links.get(url),
            &self.pane.current_rel,
            url,
        )
    }
}

/// Copy a [`LinkTarget`] to the clipboard: called from the menu item's click,
/// never while building.
pub(crate) fn copy_link_target(
    target: &LinkTarget,
    root: &Path,
    scope: reader_files::LinkScope,
    window: &mut Window,
    cx: &mut App,
) {
    match target {
        LinkTarget::Web(address) => {
            cx.write_to_clipboard(ClipboardItem::new_string(address.clone()));
            reader_toast::transient("Link copied", window, cx);
        }
        LinkTarget::Document { rel, position } => {
            reader_files::copy_link_to_clipboard(root, rel, scope, position, window, cx)
        }
    }
}
