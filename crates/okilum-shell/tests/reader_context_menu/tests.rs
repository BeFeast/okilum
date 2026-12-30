use ::core::prelude::v1::test;
use gpui::{
    point, px, size, Bounds, ClipboardItem, Modifiers, MouseButton, Pixels, Point, TestAppContext,
};
use okilum_shell::reader_read_menu_fixture::{bind_keys, ReadMenuReader, BODY_FONT_SIZE};
use std::path::PathBuf;

const NOTE: &str = "# Plan\n\n[Example](https://example.com/page) and [jump](#plan) then **bold** words.\n\n```rust\nfn main() {}\n```\n\nLast *plain* paragraph.\n";

struct Fixture<'a> {
    root: PathBuf,
    reader: ReadMenuReader,
    visual: &'a mut gpui::VisualTestContext,
}

fn open(cx: &mut TestAppContext) -> Fixture<'_> {
    let dir = crate::reader_temp::directory(cx);
    let root = dir.join("vault");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    std::fs::write(root.join("note.md"), NOTE).unwrap();
    cx.update(|cx| {
        gpui_component::init(cx);
        bind_keys(cx);
        cx.set_reduce_motion(true);
    });
    let (reader, visual) = ReadMenuReader::open(
        root.clone(),
        "note.md",
        dir.join("state"),
        dir.join("index"),
        cx,
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    Fixture {
        root,
        reader,
        visual,
    }
}

impl Fixture<'_> {
    fn block(&mut self, ix: usize) -> Bounds<Pixels> {
        self.visual.update(|window, cx| window.draw(cx).clear(cx));
        self.visual.update(|_, cx| {
            self.reader
                .content_item_bounds(ix, cx)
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
        self.visual
            .update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into())));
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
                self.visual
                    .update(|_, cx| self.reader.pointer_link_contains(url, cx))
            })
            .unwrap_or_else(|| panic!("positive control: hovering {url} is reported"))
    }

    fn link_menu(&mut self, at: Point<Pixels>, steps: &str) -> String {
        self.seed();
        self.right_click(at);
        assert!(
            self.visual
                .update(|_, cx| self.reader.file_menu_is_some(cx)),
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
    let selected = f.visual.update(|_, cx| f.reader.selected_text(cx));
    assert!(selected.contains("Last"), "{selected:?}");

    let plain = f.pick(last, "Copy");
    assert!(
        plain.contains("then bold words") && plain.contains("Last plain"),
        "{plain:?}"
    );
    assert!(!plain.contains("**"), "{plain:?}");
    // The clipboard payload is snapshotted without changing selection.
    f.visual.update(|_, cx| f.reader.select_all(cx));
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
        f.visual.update(|_, cx| f.reader.file_menu_is_some(cx)),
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
    f.visual.update(|_, cx| f.reader.select_all(cx));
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
