use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_editor_fixture::{bind_keys, test_init, EditorReader, Opts};
use okilum_shell_viewers::reader_table_copy::TableCopy;
use std::path::PathBuf;
const FIRST: &str = "| Name | Note | Code |\n\
| :--- | :---: | ---: |\n\
| שלום עולם | [site](https://example.com) and *emph* | `x` |\n\
| Ünïcode 雪 | **bold** a\\|b |  |\n\
| say \"hi\" | ~~gone~~ | end |";
const SECOND: &str = "| Key | Value |\n| --- | --- |\n| k1 | v1 |";

fn note(first: &str, second: &str, eol: &str) -> String {
    format!(
        "# Tables\n\nIntro paragraph.\n\n{first}\n\nBetween the tables.\n\n{second}\n\nAfter.\n"
    )
    .replace('\n', eol)
}

struct Fixture<'a> {
    root: PathBuf,
    reader: EditorReader,
    visual: &'a mut gpui::VisualTestContext,
}

fn open<'a>(cx: &'a mut TestAppContext, notes: &[(&str, &str)]) -> Fixture<'a> {
    let dir = crate::reader_temp::directory(cx);
    let root = dir.join("vault");
    std::fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    for (name, body) in notes {
        std::fs::write(root.join(name), body).unwrap();
    }
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        cx.set_reduce_motion(true);
    });
    let (reader, visual) = EditorReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some(notes[0].0.into()),
            session_directory: Some(dir.join("state")),
            index_dir: Some(dir.join("index")),
            ..Default::default()
        },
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
    fn bounds(&mut self, selector: &'static str) -> Bounds<Pixels> {
        self.visual.update(|window, cx| window.draw(cx).clear(cx));
        self.visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} rendered"))
    }

    fn menu_open(&mut self) -> bool {
        self.reader
            .read_with(self.visual, |reader| reader.file_menu_open())
    }

    fn right_click(&mut self, at: Point<Pixels>) {
        self.visual
            .simulate_mouse_move(at, None, Modifiers::default());
        self.visual
            .simulate_mouse_down(at, MouseButton::Right, Modifiers::default());
        self.visual
            .simulate_mouse_up(at, MouseButton::Right, Modifiers::default());
        self.visual.run_until_parked();
    }

    /// Right-click `at`, pick the menu item for `format` from the real
    /// popup and return the clipboard text it wrote.
    fn copy(&mut self, at: Point<Pixels>, format: TableCopy) -> String {
        self.visual
            .update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into())));
        self.right_click(at);
        assert!(self.menu_open(), "right-click on a table opens its menu");
        // The items are listed in `TableCopy::ALL` order.
        let steps = match format {
            TableCopy::Markdown => "down enter",
            TableCopy::Tsv => "down down enter",
        };
        self.visual.simulate_keystrokes(steps);
        self.visual.run_until_parked();
        assert!(!self.menu_open(), "choosing an item closes the menu");
        let copied = self
            .visual
            .update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
        assert_ne!(copied, "sentinel", "the item wrote the clipboard");
        copied
    }

    /// What opening and copying must leave alone.
    fn untouched(&mut self) -> (Vec<u8>, String, usize, Pixels) {
        let bytes = std::fs::read(self.root.join("note.md")).unwrap();
        self.reader.read_with(self.visual, |reader| {
            let content = reader.content();
            let top = content.list_state().logical_scroll_top();
            (
                bytes,
                content.selected_text(),
                top.item_ix,
                top.offset_in_item,
            )
        })
    }
}

const FIRST_TSV: &str = "Name\tNote\tCode\n\
שלום עולם\tsite and emph\tx\n\
Ünïcode 雪\tbold a|b\t\n\
\"say \"\"hi\"\"\"\tgone\tend";

#[gpui::test]
fn reader_table_copy_menu_copies_the_clicked_table(cx: &mut TestAppContext) {
    let mut f = open(cx, &[("note.md", &note(FIRST, SECOND, "\n"))]);
    // Only the first table has a fourth row and a third column; the
    // second table is painted later, so shared selectors name it.
    let first = f.bounds("table-cell-3-2").center();
    let second = f.bounds("table-cell-1-1").center();
    let second_frame = f.bounds("table-content-frame");
    let before = f.untouched();

    assert_eq!(
        f.copy(first, TableCopy::Markdown).as_bytes(),
        FIRST.as_bytes()
    );
    assert_eq!(
        f.copy(first, TableCopy::Tsv).as_bytes(),
        FIRST_TSV.as_bytes()
    );
    assert_eq!(
        f.copy(second, TableCopy::Markdown).as_bytes(),
        SECOND.as_bytes()
    );
    assert_eq!(
        f.copy(second, TableCopy::Tsv).as_bytes(),
        "Key\tValue\nk1\tv1".as_bytes()
    );
    // Anywhere inside the frame counts, not only a cell's text.
    let edge = point(second_frame.left() + px(2.), second_frame.top() + px(2.));
    assert_eq!(
        f.copy(edge, TableCopy::Markdown).as_bytes(),
        SECOND.as_bytes()
    );
    // Back to the first table after the sibling was clicked.
    assert_eq!(
        f.copy(first, TableCopy::Markdown).as_bytes(),
        FIRST.as_bytes()
    );
    assert_eq!(
        f.untouched(),
        before,
        "document, selection and scroll unchanged"
    );

    // Negative control: the paragraph between the tables opens no table
    // menu and copies nothing, while the same gesture on a table did.
    let first_frame_bottom = f.bounds("table-cell-3-2").bottom();
    let between = point(
        first.x,
        first_frame_bottom + (second_frame.top() - first_frame_bottom) / 2.,
    );
    f.visual
        .update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("sentinel".into())));
    f.right_click(between);
    assert!(!f.menu_open(), "no table menu outside a table");
    f.visual.simulate_keystrokes("escape");
    f.visual.run_until_parked();
    assert_eq!(
        f.visual
            .update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
        "sentinel"
    );
    assert_eq!(f.untouched(), before);
}

#[gpui::test]
fn reader_table_copy_keeps_crlf_and_an_existing_selection(cx: &mut TestAppContext) {
    let mut f = open(cx, &[("note.md", &note(FIRST, SECOND, "\r\n"))]);
    let first = f.bounds("table-cell-3-2").center();
    f.reader.update(f.visual, |reader| {
        reader.update_content(|content, cx| content.select_all(cx))
    });
    f.visual.run_until_parked();
    let before = f.untouched();
    assert!(!before.1.is_empty(), "positive control: a selection exists");

    assert_eq!(
        f.copy(first, TableCopy::Markdown).as_bytes(),
        FIRST.replace('\n', "\r\n").as_bytes(),
        "authored CRLF line endings survive"
    );
    assert_eq!(
        f.copy(first, TableCopy::Tsv).as_bytes(),
        FIRST_TSV.as_bytes()
    );
    assert_eq!(
        f.untouched(),
        before,
        "selection kept while copying a table"
    );
}

#[gpui::test]
fn table_popup_combines_accepted_selection_formats_without_replacing_table_copy(
    cx: &mut TestAppContext,
) {
    let source = note(FIRST, SECOND, "\r\n");
    let mut f = open(cx, &[("note.md", &source)]);
    let first = f.bounds("table-cell-3-2").center();
    f.reader.update(f.visual, |reader| {
        reader.update_content(|content, cx| content.select_all(cx))
    });
    f.visual.run_until_parked();
    let before = f.untouched();
    assert!(!before.1.is_empty(), "positive selection control");
    // Existing actions retain their first two slots and exact table bytes.
    assert_eq!(
        f.copy(first, TableCopy::Markdown),
        FIRST.replace('\n', "\r\n")
    );
    assert_eq!(f.copy(first, TableCopy::Tsv), FIRST_TSV);
    assert_eq!(f.untouched(), before);
    f.right_click(first);
    assert!(f.menu_open(), "one table popup owns this press");
    let selected = f.bounds("read-menu-Copy as Markdown");
    assert!(f.visual.debug_bounds("read-menu-Copy").is_some());
    assert!(f
        .visual
        .debug_bounds("read-menu-Copy as Rich Text")
        .is_some());
    // An accepted replacement cannot substitute another revision for the
    // selection that was already captured by this object popup.
    f.reader.update(f.visual, |reader| {
        reader.update_content(|content, cx| {
            content.set_text_with_source(
                "Later accepted render",
                Some("Later accepted render".into()),
                cx,
            )
        })
    });
    f.visual.run_until_parked();
    f.visual
        .simulate_click(selected.center(), Modifiers::default());
    f.visual.run_until_parked();
    assert_eq!(
        f.visual
            .update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
        source
    );
    assert!(!f.menu_open());
    assert_eq!(std::fs::read(f.root.join("note.md")).unwrap(), before.0);
}

#[gpui::test]
fn reader_table_copy_follows_a_replacement_document(cx: &mut TestAppContext) {
    // Same lengths, so both notes' tables sit at identical offsets.
    let replaced = FIRST.replace("Name", "Nome").replace("שלום", "ברוך");
    assert_eq!(replaced.len(), FIRST.len());
    let mut f = open(
        cx,
        &[
            ("note.md", &note(FIRST, SECOND, "\n")),
            ("other.md", &note(&replaced, SECOND, "\n")),
        ],
    );
    let first = f.bounds("table-cell-3-2").center();
    assert_eq!(
        f.copy(first, TableCopy::Markdown).as_bytes(),
        FIRST.as_bytes()
    );
    f.reader.update_in(f.visual, |reader, window| {
        reader.open_note("other.md", window)
    });
    f.visual.run_until_parked();
    let first = f.bounds("table-cell-3-2").center();
    assert_eq!(
        f.copy(first, TableCopy::Markdown).as_bytes(),
        replaced.as_bytes()
    );
    assert!(f
        .copy(first, TableCopy::Tsv)
        .starts_with("Nome\tNote\tCode\nברוך עולם\t"));
}
