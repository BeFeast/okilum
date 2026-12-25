//! Two commands on one shortcut in the same place (#4333).
//!
//! This reads the live keymap, so each platform checks its own defaults: Linux
//! with the Reader harness, macOS and Windows in their daily native lanes.
use gpui::{KeyBinding, KeyContext, TestAppContext};
use okilum_shell::reader_shortcuts_fixture::install_every_binder;
use std::collections::BTreeSet;

/// Focus paths the app draws, outermost first. An Okilum binding that none of
/// them satisfies fails the test, so a new context has to be added here.
const FOCUS_PATHS: &[&[&str]] = &[
    &["Reader"],
    &["Reader ReaderRead"],
    &["Reader ReaderRead", "TextView"],
    &["Reader ReaderRead", "ReaderTree"],
    &["Reader", "ReaderSource", "Input"],
    &["Reader", "ReaderSource", "TableGrid", "Input"],
    &["Reader ReaderHistory ReaderRead", "ReaderHistory"],
    &["Reader ReaderHistory", "ReaderHistory", "Input"],
    &["Reader ReaderCode"],
    &["Reader ReaderCode", "ReaderTree"],
    &["Reader ReaderCode", "ReaderCode", "ReaderStructure"],
    &["Reader ReaderCode", "ReaderCode", "ViewerFind", "Input"],
    &["Reader ReaderCode", "ReaderDelimited", "DataTable"],
    &["Reader ReaderCode ReaderFileEdit"],
    &["Reader ReaderCode ReaderFileEdit", "ReaderSource", "Input"],
    &["Reader", "ReaderFile"],
    &["Reader", "ReaderFile ReaderPdf"],
    &["Reader", "ReaderFile", "VideoFullscreen"],
    &["Reader", "ReaderFile", "HarDetails"],
    &["Reader", "ReaderFile", "ReaderLog"],
    &["Reader", "ReaderFile", "ReaderLog", "Input"],
    &["Reader", "ReaderFile", "ReaderLog", "LogSaving", "Input"],
    &["Reader", "KubernetesWorkspaceList"],
    &["Reader", "ReaderTree"],
    &["Reader", "ReaderTree", "InlineRename", "Input"],
    &["Reader", "ReaderTree", "InlineCreate", "Input"],
    &["Reader", "NowFeed"],
    &["Reader", "ManagerModels", "Input"],
    &["Reader", "QuickOpen", "Input"],
    &["Reader", "ShortcutSheet", "Input"],
    &["Reader", "TitleNavMenu"],
    &["Reader", "ProjectsPicker", "Input"],
    &["Reader", "ProjectsPicker", "ProjectList"],
    &["Reader", "VaultSwitcher", "Input"],
    &["Reader", "CommandMenu", "Input"],
    &["Reader", "MoveFolderPicker", "Input"],
    &["Reader", "DraftTypePicker", "Input"],
    &["ReaderEntry"],
    &["ReaderEntry", "Input"],
    &["OkilumSettings"],
    &["OkilumSettings", "SettingsSearch", "Input"],
    &["OkilumFeedbackWindow", "OkilumFeedback", "Input"],
    &["OkilumWorkspace"],
    &["OkilumWorkspace", "Input"],
];

/// Shortcut, a context on the path, the two actions, why the pair is accepted.
#[rustfmt::skip]
const KNOWN: &[(&str, &str, &str, &str, &str)] = &[
    ("secondary-/", "ReaderSource", "ToggleCodeComment", "ToggleShortcutSheet", "passes on outside code"),
    ("f2", "ReaderSource", "OpenRenderedBlock", "RenameNote", "passes on away from a rendered block"),
    ("secondary-+", "ReaderPdf", "PdfZoomIn", "ZoomIn", "a PDF zooms its page, not the interface"),
    ("secondary-shift-=", "ReaderPdf", "PdfZoomIn", "ZoomIn", "a PDF zooms its page, not the interface"),
    // Okilum's command replaces the toolkit's in a text field.
    ("secondary-f", "Reader", "FindInNote", "Search", "Okilum's own Find"),
    ("secondary-f", "OkilumSettings", "FindSetting", "Search", "Okilum's own Find"),
    ("secondary-enter", "ReaderSource", "TableInsertRow", "Enter", "passes on outside a table"),
    ("cmd-shift-f", "Reader", "FullTextSearch", "Replace", "macOS: Okilum's own search"),
    ("ctrl-k", "Reader", "QuickOpen", "DeleteToEndOfLine", "macOS: alias of Command+K"),
    ("cmd-down", "ReaderEntry", "EntryOpen", "MoveToEnd", "macOS: opens the selected row"),
    // Real collisions, still to be fixed.
    ("alt-cmd-c", "ReaderRead", "CopyVaultPath", "CopyWithFormatting", "#4338, macOS"),
    ("ctrl-shift-c", "ReaderFileEdit", "CopyAsMarkdown", "CopyNode", "#4338, Linux and Windows"),
];

/// How deep in `path` a binding applies; GPUI ranks a global one deepest.
fn depth(binding: &KeyBinding, path: &[KeyContext]) -> Option<usize> {
    let Some(predicate) = binding.predicate() else {
        return Some(path.len());
    };
    predicate.depth_of(path)
}

fn named(binding: &KeyBinding) -> String {
    let keys = binding.keystrokes().iter();
    let keys: Vec<_> = keys
        .map(|key| key.unparse(okilum_shell_editor::host_os()))
        .collect();
    format!("{} {}", keys.join(" "), binding.action().name())
}

fn is_known(place: &str, first: &KeyBinding, second: &KeyBinding) -> bool {
    let is = |binding: &KeyBinding, name: &str| {
        binding.action().name().rsplit("::").next() == Some(name)
    };
    KNOWN.iter().any(|(chord, context, a, b, _)| {
        place.contains(context)
            && gpui::key_binding(chord, gpui::NoAction, None).keystrokes() == first.keystrokes()
            && ((is(first, a) && is(second, b)) || (is(first, b) && is(second, a)))
    })
}

/// A binding in a deeper context wins on purpose: a picker answers Escape
/// before the Reader does. At one depth only the order of registration
/// decides, and the loser is a dead shortcut, so that needs a reason above.
#[gpui::test]
fn issue4333_no_two_commands_share_a_shortcut_in_one_place(cx: &mut TestAppContext) {
    let (toolkit, all) = cx.update(|cx| {
        gpui_component::init(cx);
        let toolkit = cx.key_bindings().borrow().bindings().len();
        install_every_binder(cx);
        let keymap = cx.key_bindings();
        let all: Vec<KeyBinding> = keymap.borrow().bindings().cloned().collect();
        (toolkit, all)
    });
    assert!(
        toolkit > 100 && all.len() > toolkit + 250,
        "positive control"
    );
    let mut reached = BTreeSet::new();
    let mut shared = BTreeSet::new();
    for path in FOCUS_PATHS {
        let place = path.join(" > ");
        let contexts: Vec<_> = path.iter().map(|c| KeyContext::parse(c).unwrap()).collect();
        let live: Vec<_> = (0..all.len())
            .filter_map(|index| Some((index, depth(&all[index], &contexts)?)))
            .collect();
        reached.extend(live.iter().map(|(index, _)| *index));
        for (position, (first, at)) in live.iter().enumerate() {
            for (second, also_at) in &live[position + 1..] {
                let (a, b) = (&all[*first], &all[*second]);
                if at != also_at
                    || a.keystrokes() != b.keystrokes()
                    || a.action().partial_eq(b.action())
                {
                    continue;
                }
                // The toolkit's own pairs are not ours, and Okilum's pickers
                // take unmodified keys such as arrows from its text field.
                let held = a.keystrokes()[0].modifiers();
                let plain = !(held.control || held.alt || held.platform);
                if *second < toolkit || (*first < toolkit && plain) || is_known(&place, a, b) {
                    continue;
                }
                shared.insert(format!("{}, {} in {place}", named(a), named(b)));
            }
        }
    }
    let unreached: Vec<_> = (toolkit..all.len())
        .filter(|index| !reached.contains(index))
        .map(|index| format!("{} {:?}", named(&all[index]), all[index].predicate()))
        .collect();
    assert!(unreached.is_empty(), "add a focus path for {unreached:#?}");
    assert!(shared.is_empty(), "one shortcut, two commands: {shared:#?}");
}
