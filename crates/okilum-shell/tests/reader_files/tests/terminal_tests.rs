//! #2837: «Open in terminal» reaches the folder launcher from every surface,
//! through an application-scoped fake; no real terminal is started.
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::menu::PopupMenuItem;
use okilum_shell::project_terminal_fixture::{
    self as fixture, FileAction, Launches, LinkScope, OpenInTerminal, ProjectTerminalReader,
    OPEN_IN_TERMINAL_KEY, TERMINAL_LABEL,
};
use std::path::PathBuf;

const FOLDER: &str = "-rf Папка 'q' $(x)";
const NOTE: &str = "-rf Папка 'q' $(x)/@note ✓.md";

fn launches(visual: &mut VisualTestContext) -> Vec<PathBuf> {
    visual.update(|_, cx| cx.global::<Launches>().0.clone())
}

#[gpui::test]
fn menu_shortcut_and_palette_open_the_items_folder(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join(FOLDER)).unwrap();
    std::fs::write(root.join(NOTE), "# Note\n").unwrap();
    std::fs::write(root.join("start.md"), "# Start\n").unwrap();
    let (reader, visual) = ProjectTerminalReader::open(
        cx,
        root.clone(),
        NOTE,
        temp.path().join("index"),
        temp.path().join("state"),
        temp.path().join("panels.json"),
    );
    let folder = root.join(FOLDER).canonicalize().unwrap();
    let vault = root.canonicalize().unwrap();

    // Sidebar row menus: a folder opens itself, a file its containing folder.
    for (rel, expected) in [(FOLDER, &folder), ("start.md", &vault)] {
        let item = fixture::row_items(&root, rel, LinkScope::Vault)
            .into_iter()
            .find_map(|item| match item {
                PopupMenuItem::Item {
                    label,
                    action,
                    handler,
                    ..
                } if label.as_ref() == TERMINAL_LABEL => Some((action, handler)),
                _ => None,
            })
            .expect("row menu offers Open in terminal");
        assert!(item.0.unwrap().partial_eq(&OpenInTerminal), "shortcut hint");
        let before = launches(visual).len();
        visual.update(|window, cx| item.1.unwrap()(&ClickEvent::default(), window, cx));
        assert_eq!(
            &launches(visual)[before..],
            std::slice::from_ref(expected),
            "{rel}"
        );
    }

    // The bound shortcut acts on the open note: its folder.
    visual.update(|window, cx| reader.focus(window, cx));
    let before = launches(visual).len();
    visual.simulate_keystrokes(OPEN_IN_TERMINAL_KEY);
    visual.run_until_parked();
    assert_eq!(&launches(visual)[before..], std::slice::from_ref(&folder));

    // The catalog lists it with its live key for Settings and hints.
    visual.update(|_, cx| {
        let keymap = gpui::Keymap::new(cx.key_bindings().borrow().bindings().cloned().collect());
        assert_eq!(fixture::open_in_terminal_shortcut_count(&keymap), 1);
        assert!(fixture::has_open_in_terminal_shortcuts(cx));
    });

    // The palette offers it for the open file and runs the same action.
    visual.update(|window, cx| reader.open_quick_open_with_query("in terminal", window, cx));
    visual.run_until_parked();
    let before = launches(visual).len();
    visual.update(|window, cx| reader.open_palette_open_in_terminal(window, cx));
    visual.run_until_parked();
    assert_eq!(&launches(visual)[before..], std::slice::from_ref(&folder));

    // A path outside the vault is refused before any launch.
    let before = launches(visual).len();
    visual.update(|window, cx| {
        fixture::run_file_action(FileAction::Terminal, &root, "../", window, cx)
    });
    assert_eq!(launches(visual).len(), before);
    assert!(std::fs::read_to_string(root.join(NOTE)).unwrap() == "# Note\n");
}

#[test]
fn a_file_opens_its_parent_and_a_folder_itself() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("@Assets");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("-x.pdf"), b"%PDF").unwrap();
    assert_eq!(fixture::folder_for(&folder.join("-x.pdf")), folder);
    assert_eq!(fixture::folder_for(&folder), folder);
}
