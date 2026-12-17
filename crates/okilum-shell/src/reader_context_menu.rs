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

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    const NOTE: &str = "# Plan\n\n[Example](https://example.com/page) and [jump](#plan) then **bold** words.\n\n```rust\nfn main() {}\n```\n\nLast *plain* paragraph.\n";

    struct Fixture<'a> {
        _dir: tempfile::TempDir,
        root: PathBuf,
        reader: Entity<Reader>,
        visual: &'a mut gpui::VisualTestContext,
    }

    fn open(cx: &mut TestAppContext) -> Fixture<'_> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("note.md"), NOTE).unwrap();
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_keys(cx);
            cx.set_reduce_motion(true);
        });
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("note.md".into()),
                        session_directory: Some(dir.path().join("state")),
                        index_dir: Some(dir.path().join("index")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        visual.simulate_resize(size(px(1400.), px(960.)));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        Fixture {
            _dir: dir,
            root,
            reader: entity.unwrap(),
            visual,
        }
    }

    impl Fixture<'_> {
        fn block(&mut self, ix: usize) -> Bounds<Pixels> {
            self.visual.update(|window, cx| window.draw(cx).clear(cx));
            self.reader.read_with(self.visual, |reader, cx| {
                reader
                    .pane
                    .content
                    .read(cx)
                    .list_state()
                    .bounds_for_item(ix)
                    .expect("block rendered")
            })
        }

        fn right_click(&mut self, at: Point<Pixels>) {
            self.visual
                .simulate_mouse_move(at, None, Modifiers::default());
            self.visual.run_until_parked();
            self.visual
                .simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
            self.visual
                .simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
            self.visual.run_until_parked();
            self.visual.update(|window, cx| window.draw(cx).clear(cx));
        }

        fn offered(&mut self, label: &str) -> Option<Bounds<Pixels>> {
            self.visual
                .debug_bounds(Box::leak(format!("read-menu-{label}").into_boxed_str()))
        }

        fn close(&mut self) {
            self.visual.simulate_keystrokes("escape");
            self.visual.run_until_parked();
        }

        fn clipboard(&mut self) -> String {
            self.visual
                .update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap())
        }

        fn seed(&mut self) {
            self.visual.update(|_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into()))
            });
        }

        /// Right-click `at`, choose `label` in the Read menu, return the clipboard.
        fn pick(&mut self, at: Point<Pixels>, label: &str) -> String {
            self.seed();
            self.right_click(at);
            let item = self
                .offered(label)
                .unwrap_or_else(|| panic!("{label} offered"));
            self.visual
                .simulate_click(item.center(), Modifiers::default());
            self.visual.run_until_parked();
            self.clipboard()
        }

        /// The link under the pointer while scanning the first paragraph.
        fn find_link(&mut self, url: &str) -> Point<Pixels> {
            let paragraph = self.block(1);
            let y = paragraph.top() + px(BODY_FONT_SIZE * 0.8);
            (0..120)
                .map(|step| point(paragraph.left() + px(step as f32 * 6.), y))
                .find(|at| {
                    self.visual
                        .simulate_mouse_move(*at, None, Modifiers::default());
                    self.visual.run_until_parked();
                    self.reader.read_with(self.visual, |reader, _| {
                        reader
                            .pointer_link
                            .as_ref()
                            .is_some_and(|(link, _)| link.contains(url))
                    })
                })
                .unwrap_or_else(|| panic!("positive control: hovering {url} is reported"))
        }

        fn link_menu(&mut self, at: Point<Pixels>, steps: &str) -> String {
            self.seed();
            self.right_click(at);
            assert!(
                self.reader
                    .read_with(self.visual, |r, _| r.file_menu.is_some()),
                "the link opens its menu"
            );
            assert!(self.offered("Select all").is_none(), "one menu per press");
            self.visual.simulate_keystrokes(steps);
            self.visual.run_until_parked();
            self.clipboard()
        }
    }

    #[gpui::test]
    fn read_menu_copies_code_note_and_selection_by_place(cx: &mut TestAppContext) {
        let mut f = open(cx);
        let code = f.block(2).center();
        let last = f.block(3).center();

        // Exactly what the block's Copy button copies.
        assert_eq!(f.pick(code, "Copy code"), "fn main() {}\n");
        // Negative control: a paragraph offers no code item.
        f.right_click(last);
        assert!(f.offered("Copy code").is_none());
        assert!(
            f.offered("Copy").is_none(),
            "no selection, no selection group"
        );
        f.close();

        assert_eq!(
            f.pick(last, "Copy entire document as Markdown").as_bytes(),
            NOTE.as_bytes()
        );
        assert_eq!(
            f.pick(code, "Copy entire document as Markdown"),
            NOTE,
            "groups combine"
        );

        f.pick(last, "Select all");
        let selected = f
            .reader
            .read_with(f.visual, |r, cx| r.pane.content.read(cx).selected_text());
        assert!(selected.contains("Last"), "{selected:?}");

        let plain = f.pick(last, "Copy");
        assert!(
            plain.contains("then bold words") && plain.contains("Last plain"),
            "{plain:?}"
        );
        assert!(!plain.contains("**"), "{plain:?}");
        // The clipboard payload is snapshotted without changing selection.
        f.reader.update(f.visual, |r, cx| {
            r.pane.content.update(cx, |c, cx| c.select_all(cx))
        });
        f.visual.run_until_parked();
        let markdown = f.pick(last, "Copy as Markdown");
        assert!(
            markdown.contains("**bold**")
                && markdown.contains("*plain*")
                && markdown.contains("[jump](#plan)"),
            "{markdown:?}"
        );
        assert_eq!(
            std::fs::read_to_string(f.root.join("note.md")).unwrap(),
            NOTE,
            "the note is never written"
        );
    }

    #[gpui::test]
    fn read_menu_copies_a_links_full_address_and_text(cx: &mut TestAppContext) {
        let mut f = open(cx);
        let metadata = f.root.join(".okilum");
        // #1414: the Read menu over a heading offers its link, writes nothing.
        let heading = f.block(0).center();
        f.right_click(heading);
        assert!(
            f.offered("Select all").is_some(),
            "positive control: the Read menu is open"
        );
        assert!(!metadata.exists(), "opening the menu writes nothing");
        f.close();
        let web = f.find_link("example.com");
        assert_eq!(f.link_menu(web, "down enter"), "https://example.com/page");
        assert_eq!(f.link_menu(web, "down down enter"), "Example");

        assert!(!metadata.exists(), "a web address needs no vault identity");

        let anchor = f.find_link("plan");
        // #1414: opening the menu computes nothing on disk; only Copy does.
        f.right_click(anchor);
        assert!(
            f.reader.read_with(f.visual, |r, _| r.file_menu.is_some()),
            "the link's own menu is open"
        );
        assert!(!metadata.exists(), "opening the menu writes nothing");
        f.close();
        assert_eq!(f.link_menu(anchor, "down down enter"), "jump");
        assert!(!metadata.exists(), "copying the text writes nothing");
        let address = f.link_menu(anchor, "down enter");
        let id = okilum_core::vault_link_identity::read(&f.root)
            .unwrap()
            .expect("the Copy created the vault's identity");
        let parsed = okilum_core::deep_link::parse(&address).unwrap();
        assert_eq!(
            parsed.address,
            okilum_core::deep_link::Address::VaultId {
                id,
                vault: "vault".into(),
                path: "note.md".into(),
            },
            "{address}"
        );
        assert!(parsed
            .position
            .heading
            .is_some_and(|h| h.eq_ignore_ascii_case("plan")));

        // With text selected the link keeps its own menu and its text.
        f.reader.update(f.visual, |r, cx| {
            r.pane.content.update(cx, |c, cx| c.select_all(cx))
        });
        f.visual.run_until_parked();
        assert_eq!(f.link_menu(web, "down down enter"), "Example");
        f.right_click(web);
        let copy = f
            .offered("Copy as Markdown")
            .expect("selection group joins the link popup");
        f.visual.simulate_click(copy.center(), Modifiers::default());
        f.visual.run_until_parked();
        assert_eq!(
            f.clipboard(),
            NOTE,
            "the accepted source snapshot is copied"
        );
        assert_eq!(
            std::fs::read_to_string(f.root.join("note.md")).unwrap(),
            NOTE
        );
    }
}
