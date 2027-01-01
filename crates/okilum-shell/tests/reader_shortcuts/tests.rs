//! Shortcut sheet and shortcut hint integration tests (#4082, epic #3241).
use ::core::prelude::v1::test;
use gpui::{Focusable as _, TestAppContext};
use okilum_shell::reader_shortcuts_fixture::*;
use std::collections::BTreeSet;

/// The binders a Reader window runs, without the toolkit's own inputs.
fn reader_keymap(cx: &mut TestAppContext) -> gpui::Keymap {
    cx.update(|cx| {
        bind_keys(cx);
        reader_open::install(cx);
        reader_settings::install(cx);
        let keymap = cx.key_bindings();
        let bindings = keymap.borrow().bindings().cloned().collect();
        gpui::Keymap::new(bindings)
    })
}

#[gpui::test]
fn ui_zoom_reset_alias_has_no_reader_or_toolkit_collision(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let keymap = reader_keymap(cx);
    let reset = okilum_shell_kit::ui_zoom::Reset;
    let alias = gpui::key_binding("ctrl-shift-f9", reset.clone(), None);
    let bound: Vec<_> = keymap
        .bindings()
        .filter(|binding| binding.keystrokes().starts_with(alias.keystrokes()))
        .map(|binding| binding.action().name())
        .collect();
    if cfg!(windows) {
        assert_eq!(bound, [reset.name()]);
        let displayed = keys_for(&keymap, reset.name(), Os::Windows);
        assert_eq!(
            displayed.first(),
            Some(&Os::Windows.shortcut("ctrl-shift-f9"))
        );
    } else {
        assert!(bound.is_empty(), "{bound:?}");
    }

    let text_reset = okilum_shell_text::reader_text_zoom::Reset;
    let zero = gpui::key_binding("secondary-0", text_reset.clone(), None);
    let contexts = [KeyContext::parse("Reader").unwrap()];
    let (resolved, _) = keymap.bindings_for_input(zero.keystrokes(), &contexts);
    assert_eq!(resolved[0].action().name(), text_reset.name());
}

#[gpui::test]
fn grove3582_vault_dashboard_shortcut_is_bound_without_collision(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let keymap = reader_keymap(cx);
    let bound: Vec<_> = keymap
        .bindings()
        .filter(|binding| binding.action().name() == OpenVaultDashboard::name_for_type())
        .collect();
    assert_eq!(bound.len(), 1, "OpenVaultDashboard has one default");
    let keys = bound[0].keystrokes().to_vec();
    let expected = gpui::key_binding(OPEN_VAULT_DASHBOARD_KEY, OpenVaultDashboard, None);
    assert_eq!(keys, expected.keystrokes());
    let others: Vec<_> = keymap
        .bindings()
        .filter(|binding| binding.keystrokes() == keys.as_slice())
        .map(|binding| binding.action().name())
        .filter(|name| *name != OpenVaultDashboard::name_for_type())
        .collect();
    assert!(
        others.is_empty(),
        "{OPEN_VAULT_DASHBOARD_KEY} is taken by {others:?}"
    );
}

#[gpui::test]
fn markdown_copy_shortcut_has_no_reader_or_toolkit_collision(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let keymap = reader_keymap(cx);
    let expected = gpui::key_binding(
        reader_read_menu::COPY_MARKDOWN_KEY,
        reader_read_menu::CopyAsMarkdown,
        None,
    );
    let key = expected.keystrokes().to_vec();
    // Inspect every binding, including contexts these probes do not enter.
    let mut actual: Vec<_> = keymap
        .bindings()
        .filter(|binding| binding.keystrokes() == expected.keystrokes())
        .map(|binding| binding.action().name())
        .collect();
    let mut wanted = vec![reader_read_menu::CopyAsMarkdown::name_for_type(); 2];
    if !cfg!(target_os = "macos") {
        wanted.extend([reader_code_file::CopyNode::name_for_type(); 2]);
    }
    actual.sort();
    wanted.sort();
    assert_eq!(actual, wanted, "global copy collision coverage");
    for contexts in [
        vec!["Reader ReaderRead"],
        vec!["Reader ReaderSource", "Input"],
    ] {
        let contexts: Vec<_> = contexts
            .into_iter()
            .map(|value| KeyContext::parse(value).unwrap())
            .collect();
        let bindings = keymap.bindings_for_input(&key, &contexts).0;
        assert_eq!(
            bindings.first().unwrap().action().name(),
            reader_read_menu::CopyAsMarkdown::name_for_type()
        );
    }
    let node_key = gpui::key_binding("ctrl-shift-c", reader_code_file::CopyNode, None);
    let node_bindings: Vec<_> = keymap
        .bindings()
        .filter(|binding| binding.keystrokes() == node_key.keystrokes())
        .collect();
    assert_eq!(
        node_bindings
            .iter()
            .filter(|binding| binding.action().name()
                == reader_code_file::CopyNode::name_for_type())
            .count(),
        2
    );
    for contexts in [
        vec!["Reader", "ReaderCode"],
        vec!["Reader", "ReaderCode", "Input"],
    ] {
        let contexts: Vec<_> = contexts
            .into_iter()
            .map(|value| KeyContext::parse(value).unwrap())
            .collect();
        let bindings = keymap
            .bindings_for_input(node_key.keystrokes(), &contexts)
            .0;
        assert_eq!(
            bindings.first().unwrap().action().name(),
            reader_code_file::CopyNode::name_for_type()
        );
        #[cfg(target_os = "macos")]
        assert!(
            keymap.bindings_for_input(&key, &contexts).0.is_empty(),
            "Command-Shift-C has no code-view binding on Mac"
        );
    }
}

/// #1618: on Linux, Ctrl+Shift+V and Ctrl+Alt+V in a note's editor are
/// Paste as Plain Text and Paste as Titled Link, and no Okilum or toolkit
/// binding claims either chord anywhere else.
#[cfg(target_os = "linux")]
#[gpui::test]
fn linux_paste_variants_own_their_chords(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let keymap = reader_keymap(cx);
    let editor: Vec<_> = ["Reader ReaderSource", "Input"]
        .into_iter()
        .map(|value| KeyContext::parse(value).unwrap())
        .collect();
    for (chord, action) in [
        (
            "ctrl-shift-v",
            note_paste::PasteAsPlainText::name_for_type(),
        ),
        ("ctrl-alt-v", note_paste::PasteAsTitledLink::name_for_type()),
    ] {
        let key = gpui::key_binding(chord, note_paste::PasteAsPlainText, None);
        let bound: Vec<_> = keymap
            .bindings()
            .filter(|binding| binding.keystrokes() == key.keystrokes())
            .map(|binding| binding.action().name())
            .collect();
        assert_eq!(bound, [action], "{chord}");
        let resolved = keymap.bindings_for_input(key.keystrokes(), &editor).0;
        assert_eq!(
            resolved.first().map(|binding| binding.action().name()),
            Some(action),
            "{chord} in a note editor"
        );
    }
}

#[gpui::test]
fn every_bound_reader_action_is_listed(cx: &mut TestAppContext) {
    // Bound only in the separate settings window, which has no sheet.
    const NOT_IN_READER: [&str; 5] = [
        "okilum_settings::CloseSettings",
        "okilum_settings::FindSetting",
        "okilum_settings::NextFoundSetting",
        "okilum_settings::PreviousFoundSetting",
        "okilum_settings::LeaveSettingsSearch",
    ];
    let keymap = reader_keymap(cx);
    assert!(
        keymap.bindings().len() > 40,
        "positive control: the Reader keymap was installed"
    );
    let listed: BTreeSet<&str> = catalog().iter().map(|entry| entry.action).collect();
    let shown: BTreeSet<&str> = rows(&keymap, Os::CURRENT)
        .iter()
        .map(|row| row.label)
        .collect();
    for binding in keymap.bindings() {
        let name = binding.action().name();
        if NOT_IN_READER.contains(&name) {
            continue;
        }
        assert!(
            listed.contains(name),
            "{name} is bound but missing from the shortcut sheet catalog"
        );
        let label = catalog()
            .into_iter()
            .find(|entry| entry.action == name)
            .unwrap()
            .label;
        assert!(shown.contains(label), "{name} is bound but not shown");
    }
}

#[gpui::test]
fn listed_actions_are_bound_and_unique(cx: &mut TestAppContext) {
    let keymap = reader_keymap(cx);
    // Quick Look exists only on macOS. Linux, Windows and macOS bind every
    // other ordinary entry; explicitly declared menu entries must stay
    // unbound by default.
    let platform_only = [QuickLookFile::name_for_type()];
    let mut seen = BTreeSet::new();
    for entry in catalog() {
        assert!(seen.insert(entry.action), "{} listed twice", entry.action);
        let bound = !keys_for(&keymap, entry.action, Os::CURRENT).is_empty();
        if !entry.default_binding {
            assert!(
                !bound,
                "{} unexpectedly acquired a default shortcut",
                entry.action
            );
        } else if cfg!(target_os = "macos") || !platform_only.contains(&entry.action) {
            assert!(bound, "{} is listed but not bound", entry.action);
        }
    }
}

/// Keys that type nothing with AltGr on any layout. Only these are exempt from
/// the Windows Ctrl+Alt rule (2026-12-25, #4357): a key missing here, named
/// or not, stays refused.
const ARROWS: [&str; 4] = ["left", "right", "up", "down"];

/// The chord a default may not use, spelled out, or `None` when it is
/// allowed. On Windows Ctrl+Alt is AltGr, which types characters with
/// letters, digits, punctuation and Space, with or without Shift; the arrows
/// type none and are allowed by name. Alt+Shift switches the input language
/// there. Elsewhere only Ctrl+Alt+letter is refused (#2813). `windows` is a
/// parameter so both rules are tested on every OS.
fn altgr_conflict(windows: bool, m: &gpui::Modifiers, key: &str) -> Option<String> {
    if windows {
        let ctrl_alt = m.control && m.alt && !ARROWS.contains(&key);
        let alt_shift = m.alt && m.shift && !m.control && !m.platform;
        return (ctrl_alt || alt_shift).then(|| {
            let parts = [
                (m.control, "ctrl-"),
                (m.alt, "alt-"),
                (m.shift, "shift-"),
                (m.platform, "win-"),
            ];
            let held: String = parts
                .iter()
                .filter(|(on, _)| *on)
                .map(|(_, s)| *s)
                .collect();
            format!("{held}{key}")
        });
    }
    let letter = key.len() == 1 && key.chars().all(|c| c.is_ascii_alphabetic());
    (m.control && m.alt && !m.shift && letter).then(|| format!("ctrl-alt-{key}"))
}

#[test]
fn altgr2813_windows_rule_refuses_every_altgr_and_language_switch_chord() {
    let refused = |windows: bool, source: &str| {
        let stroke =
            gpui::Keystroke::parse_with_os(source, okilum_shell_editor::host_os()).unwrap();
        altgr_conflict(windows, &stroke.modifiers, &stroke.key).is_some()
    };
    // Negative controls: an alphabetic-only Ctrl+Alt filter lets every
    // chord after the first through on Windows.
    for chord in [
        "ctrl-alt-k",
        "ctrl-alt-0",
        "ctrl-alt-\\",
        "ctrl-alt-shift-k",
        "ctrl-alt-shift-0",
        "ctrl-alt-space",
        // Not an arrow: no general exception for keys with a name.
        "ctrl-alt-enter",
        "alt-shift-f",
        "alt-shift-1",
        "alt-shift-left",
    ] {
        assert!(refused(true, chord), "Windows must refuse {chord}");
    }
    if !cfg!(target_os = "macos") {
        // `secondary` is Ctrl off macOS: the old Paragraph default.
        assert!(refused(true, "secondary-alt-0"));
    }
    // Positive controls: the Windows replacements and ordinary chords.
    for chord in [
        "ctrl-shift-y",
        "ctrl-shift-t",
        "ctrl-shift-enter",
        "ctrl-shift-\\",
        "ctrl-\\",
        // The pane focus defaults (#3519).
        "ctrl-alt-left",
        "ctrl-alt-right",
        "alt-1",
        "shift-f10",
    ] {
        assert!(!refused(true, chord), "Windows must allow {chord}");
    }
    // macOS and Linux keep their Ctrl+Alt digit/punctuation and Alt+Shift
    // defaults; only a new Ctrl+Alt+letter is refused there.
    assert!(refused(false, "ctrl-alt-k"));
    for chord in [
        "ctrl-alt-0",
        "ctrl-alt-\\",
        "ctrl-alt-shift-k",
        "alt-shift-f",
    ] {
        assert!(!refused(false, chord), "macOS/Linux must allow {chord}");
    }
}

#[gpui::test]
fn altgr2813_no_default_uses_ctrl_alt_letter(cx: &mut TestAppContext) {
    // AltGr arrives as Ctrl+Alt on Windows layouts that type characters
    // with it (with or without Shift, on letters, digits and punctuation),
    // and Alt+Shift switches the input language there. So on Windows no
    // default may be Ctrl+Alt with a key other than an arrow, nor
    // Alt+Shift+key. macOS (⌥⌘) and Linux keep these six Ctrl+Alt+letter
    // chords, which predate the toolbar series (#2813 asks for no *new* ones).
    const EXISTING: [&str; 6] = [
        "reader_read_menu::CopyWithFormatting ctrl-alt-c",
        "okilum::ToggleNoteWidth ctrl-alt-w",
        "okilum::ToggleProject ctrl-alt-p",
        "okilum::OpenBlockExternally ctrl-alt-e",
        "okilum_paste::PasteAsTitledLink ctrl-alt-v",
        "okilum::MaximizeNote ctrl-alt-f",
    ];
    let keymap = reader_keymap(cx);
    assert!(keymap.bindings().len() > 40, "positive control");
    let offenders: Vec<String> = keymap
        .bindings()
        .flat_map(|binding| {
            binding.keystrokes().iter().filter_map(move |stroke| {
                altgr_conflict(cfg!(windows), stroke.modifiers(), stroke.key())
                    .map(|chord| format!("{} {chord}", binding.action().name()))
            })
        })
        .filter(|found| cfg!(windows) || !EXISTING.contains(&found.as_str()))
        .collect();
    assert!(
        offenders.is_empty(),
        "AltGr / input-language defaults: {offenders:?}"
    );
    // Moved, not dropped: each keeps a default on every OS.
    let moved = [
        ToggleBacklinks::name_for_type(),
        reader_editor::format::Paragraph::name_for_type(),
        reader_editor::FormatCode::name_for_type(),
        reader_editor::ValidateCode::name_for_type(),
        reader_editor::RepairCode::name_for_type(),
    ];
    for action in EXISTING
        .iter()
        .map(|existing| existing.split(' ').next().unwrap())
        .chain(moved)
    {
        assert!(
            keymap
                .bindings()
                .any(|binding| binding.action().name() == action),
            "{action} lost its default"
        );
    }
}

#[gpui::test]
fn reveal3110_windows_reveal_key_is_not_a_game_bar_chord(cx: &mut TestAppContext) {
    // Win+Alt+R starts an Xbox Game Bar recording; Windows takes it before
    // any app sees it, so the menu advertised a dead key (#3110).
    let keymap = reader_keymap(cx);
    let strokes: Vec<String> = keymap
        .bindings()
        .filter(|binding| binding.action().name() == RevealFile::name_for_type())
        .flat_map(|binding| binding.keystrokes().iter())
        .map(|stroke| {
            let m = stroke.modifiers();
            format!(
                "{}{}{}{}{}",
                if m.control { "ctrl-" } else { "" },
                if m.alt { "alt-" } else { "" },
                if m.shift { "shift-" } else { "" },
                if m.platform { "win-" } else { "" },
                stroke.key()
            )
        })
        .collect();
    // Positive control: the action has a default on every OS.
    assert!(!strokes.is_empty(), "RevealFile lost its default");
    if cfg!(windows) {
        assert_eq!(strokes, ["ctrl-shift-u"]);
    } else if cfg!(target_os = "macos") {
        assert_eq!(strokes, ["alt-win-r"]);
    }
    // The Windows chord obeys the AltGr / language-switch rule too, and
    // is not Ctrl+Shift+S, which Windows apps use for Save All (#3133).
    let windows = gpui::Keystroke::parse(REVEAL_FILE_KEY_WINDOWS).unwrap();
    assert!(altgr_conflict(true, &windows.modifiers, &windows.key).is_none());
    assert_ne!(REVEAL_FILE_KEY_WINDOWS, "ctrl-shift-s");
}

/// The Win+Alt chords Windows 11 keeps for itself (Xbox Game Bar and the
/// shell); a default on one of them is a dead key there.
fn windows_reserved(m: &gpui::Modifiers, key: &str) -> bool {
    m.platform
        && m.alt
        && !m.control
        && !m.shift
        && ["b", "d", "g", "k", "m", "r", "t", "printscreen"].contains(&key)
}

#[gpui::test]
fn terminal3134_windows_open_in_terminal_key_reaches_okilum(cx: &mut TestAppContext) {
    // Win+Alt+T shows or hides the Game Bar recording timer; Windows takes
    // it before any app sees it, so the file menu advertised a dead key
    // (#3134), as Win+Alt+R did for Reveal (#3110).
    let keymap = reader_keymap(cx);
    let strokes: Vec<String> = keymap
        .bindings()
        .filter(|binding| {
            binding.action().name() == project_terminal::OpenInTerminal::name_for_type()
        })
        .flat_map(|binding| binding.keystrokes().iter())
        .map(|stroke| {
            let m = stroke.modifiers();
            format!(
                "{}{}{}{}{}",
                if m.control { "ctrl-" } else { "" },
                if m.alt { "alt-" } else { "" },
                if m.shift { "shift-" } else { "" },
                if m.platform { "win-" } else { "" },
                stroke.key()
            )
        })
        .collect();
    // Positive control: the action has a default on every OS.
    assert!(!strokes.is_empty(), "OpenInTerminal lost its default");
    if cfg!(windows) {
        assert_eq!(strokes, ["alt-c"]);
    } else if cfg!(target_os = "macos") {
        assert_eq!(strokes, ["alt-win-t"]);
    }
    let windows = gpui::Keystroke::parse(OPEN_IN_TERMINAL_KEY_WINDOWS).unwrap();
    assert!(altgr_conflict(true, &windows.modifiers, &windows.key).is_none());
    assert!(!windows_reserved(&windows.modifiers, &windows.key));
    // Reveal and Open in terminal both left Win+Alt on Windows; they must
    // not land on the same chord there (#3133, #3134).
    assert_ne!(OPEN_IN_TERMINAL_KEY_WINDOWS, REVEAL_FILE_KEY_WINDOWS);
    // On Windows nothing else in the Reader keymap shares the chord.
    if cfg!(windows) {
        let sharing: Vec<_> = keymap
            .bindings()
            .filter(|binding| {
                binding.action().name() != project_terminal::OpenInTerminal::name_for_type()
                    && binding.keystrokes().len() == 1
                    && binding.keystrokes()[0].modifiers() == &windows.modifiers
                    && binding.keystrokes()[0].key() == windows.key
            })
            .map(|binding| binding.action().name())
            .collect();
        assert!(
            sharing.is_empty(),
            "{OPEN_IN_TERMINAL_KEY_WINDOWS} is also {sharing:?}"
        );
    }
    // Negative controls: the old Windows defaults are reserved chords.
    for old in ["alt-cmd-t", "alt-cmd-r"] {
        let stroke = gpui::Keystroke::parse(old).unwrap();
        assert!(windows_reserved(&stroke.modifiers, &stroke.key), "{old}");
    }
    // No Windows default sits on a reserved chord.
    if cfg!(windows) {
        let offenders: Vec<_> = keymap
            .bindings()
            .filter(|binding| {
                binding
                    .keystrokes()
                    .iter()
                    .any(|stroke| windows_reserved(stroke.modifiers(), stroke.key()))
            })
            .map(|binding| binding.action().name())
            .collect();
        assert!(offenders.is_empty(), "Win+Alt system chords: {offenders:?}");
    }
}

#[gpui::test]
fn file_menu_actions_are_catalogued_without_unsolicited_shortcuts(cx: &mut TestAppContext) {
    let keymap = reader_keymap(cx);
    for (action, label) in [
        (CopyFileContent::name_for_type(), "Copy file content"),
        (CopyFilePath::name_for_type(), "Copy path"),
        (CopyFileWikilink::name_for_type(), "Copy wikilink"),
        (OpenFileDefault::name_for_type(), "Open with default app"),
    ] {
        let item = catalog()
            .into_iter()
            .find(|entry| entry.action == action)
            .expect("menu action is registered for live labels and user bindings");
        assert_eq!(item.label, label);
        assert!(!item.default_binding);
        assert!(keys_for(&keymap, action, Os::CURRENT).is_empty());
        assert!(!rows(&keymap, Os::CURRENT)
            .iter()
            .any(|row| row.label == label));
    }
}

#[gpui::test]
fn rows_are_grouped_and_use_platform_labels(cx: &mut TestAppContext) {
    // Paste's Shift+Insert alias belongs to the toolkit input keymap.
    // Install it as a real Reader window does before checking all aliases.
    cx.update(gpui_component::init);
    let keymap = reader_keymap(cx);
    let rows = rows(&keymap, Os::CURRENT);
    let groups: Vec<Group> = rows.iter().map(|row| row.group).collect();
    let mut sorted = groups.clone();
    sorted.sort();
    assert_eq!(groups, sorted, "rows stay grouped");
    for group in [
        Group::Navigation,
        Group::Notes,
        Group::Format,
        Group::Search,
        Group::View,
        Group::StartScreen,
    ] {
        assert!(groups.contains(&group), "{group:?} has rows");
    }
    let row = |label: &str| rows.iter().find(|row| row.label == label).unwrap();
    assert_eq!(row("New note").keys, [Os::CURRENT.shortcut("secondary-n")]);
    assert_eq!(
        row("New scratch").keys,
        [
            Os::CURRENT.shortcut(reader_open::NEW_SCRATCH_KEY),
            Os::CURRENT.shortcut("secondary-f7"),
        ]
    );
    assert_eq!(row("New scratch").group, Group::Notes);
    // #3208: the start screen's own keys are listed under their group.
    assert_eq!(row("New file").keys, [Os::CURRENT.shortcut("secondary-n")]);
    assert_eq!(row("New file").group, Group::StartScreen);
    // One row for the parameterized ⌘1–⌘9, every key in order (#3213).
    let numbers: Vec<String> = (1..=9)
        .map(|n| Os::CURRENT.shortcut(&format!("secondary-{n}")))
        .collect();
    assert_eq!(row("Open recent vault or draft by number").keys, numbers);
    assert_eq!(
        row("Copy as Markdown").keys,
        [Os::CURRENT.shortcut(reader_read_menu::COPY_MARKDOWN_KEY)]
    );
    assert_eq!(
        row("Copy as Rich Text").keys,
        [Os::CURRENT.shortcut(COPY_WITH_FORMATTING_KEY)]
    );
    assert_eq!(
        row("Copy as Jira").keys,
        [Os::CURRENT.shortcut(COPY_AS_JIRA_KEY)]
    );
    assert_eq!(
        row("Paste as Markdown from Jira").keys,
        [Os::CURRENT.shortcut(PASTE_FROM_JIRA_KEY)]
    );
    let paste = keys_for(
        &keymap,
        gpui_component::input::Paste::name_for_type(),
        Os::CURRENT,
    );
    assert_eq!(paste.first(), Some(&Os::CURRENT.shortcut("secondary-v")));
    assert_eq!(row("Paste").keys, paste);
    #[cfg(not(target_os = "macos"))]
    assert!(paste.contains(&Os::CURRENT.shortcut("shift-insert")));
    assert_eq!(
        row("Keyboard shortcuts").keys,
        [Os::CURRENT.shortcut("secondary-/")]
    );
    assert_eq!(row("Close or clear").keys, ["Esc"]);
    assert_eq!(
        row("Choose destination folder").keys,
        [Os::CURRENT.shortcut("enter")]
    );
    assert_eq!(row("Next destination folder").keys, ["↓"]);
    assert_eq!(row("Previous destination folder").keys, ["↑"]);
    assert_eq!(row("Close destination picker").keys, ["Esc"]);
    // The two hidden-files bindings X11 needs (#395) read as one key.
    assert_eq!(row("Show hidden files").keys.len(), 1);
    #[cfg(not(target_os = "macos"))]
    {
        assert_eq!(row("Quick open").keys, ["Ctrl+K"]);
        assert_eq!(row("Back (Mouse Back)").keys, ["Alt+←", "Ctrl+["]);
        for row in &rows {
            for key in &row.keys {
                assert!(!key.contains('⌘'), "{} shows {key}", row.label);
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        // ⌃K is a muscle-memory alias of ⌘K and is not shown.
        assert_eq!(row("Quick open").keys, ["⌘K"]);
        assert_eq!(row("Show hidden files").keys, ["⇧⌘."]);
    }
}

#[gpui::test]
fn hint_uses_the_highest_precedence_binding(cx: &mut TestAppContext) {
    let _ = reader_keymap(cx);
    cx.update(|cx| {
        // Menus render the binding GPUI ranks highest; hints must agree.
        // An action with a payload (⌘1–⌘9) is checked per bound value.
        let keymap = cx.key_bindings();
        let keymap = keymap.borrow();
        for entry in catalog() {
            let mut checked = 0;
            for (ix, binding) in keymap.bindings().enumerate() {
                let payload = binding.action();
                if payload.name() != entry.action {
                    continue;
                }
                let first_of_value = keymap
                    .bindings()
                    .position(|other| other.action().partial_eq(payload))
                    == Some(ix);
                if !first_of_value {
                    continue;
                }
                let last = keymap
                    .bindings()
                    .rfind(|binding| binding.action().partial_eq(payload))
                    .map(|binding| {
                        Os::CURRENT.shortcut(
                            &binding.keystrokes()[0].unparse(okilum_shell_editor::host_os()),
                        )
                    });
                let first = formatted_keys(&keymap, payload, Os::CURRENT)
                    .into_iter()
                    .next();
                assert_eq!(first, last, "{}", entry.label);
                checked += 1;
            }
            if entry.action == reader_welcome::OpenRecent::name_for_type() {
                assert_eq!(checked, 9, "positive control: every ⌘1–⌘9 value is checked");
            }
        }
        drop(keymap);
        assert_eq!(
            hint("New note", &NewNote, cx),
            SharedString::from(format!("New note {}", Os::CURRENT.shortcut("secondary-n")))
        );
        assert_eq!(hint("Next", &FindNext, cx), SharedString::from("Next"));
    });
}

#[gpui::test]
fn shortcut_opens_filters_and_escape_closes_the_sheet(cx: &mut TestAppContext) {
    let fixture = std::env::temp_dir().join(format!("okilum-shortcuts-{}", uuid::Uuid::new_v4()));
    let root = fixture.join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("One.md"), "# One\n\nBody\n").unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
        set_test_session_directory(fixture.join("state"), cx);
    });
    let (reader, visual) = ShortcutReader::open(
        Opts {
            vault: Some(root.clone()),
            note: Some("One.md".into()),
            index_dir: Some(fixture.join("index")),
            panel_settings_override: Some(fixture.join("panels.json")),
        },
        cx,
    );
    visual.run_until_parked();
    visual.update(|window, cx| {
        assert_eq!(
            reader.current_rel(cx),
            "One.md",
            "loaded-note positive control"
        );
        reader.focus(window, cx);
    });
    assert!(visual.debug_bounds("shortcut-sheet").is_none());
    let toggle = "secondary-/";
    visual.simulate_keystrokes(toggle);
    visual.run_until_parked();
    assert!(visual.debug_bounds("shortcut-sheet").is_some());
    visual.update(|window, cx| {
        assert!(reader.sheet_open(cx));
        assert!(reader
            .sheet_input(cx)
            .read(cx)
            .focus_handle(cx)
            .is_focused(window));
    });
    visual.simulate_input("trash");
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert_eq!(reader.sheet_input(cx).read(cx).value(), "trash");
    });
    // Escape clears a non-empty filter first, then closes (#483).
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    visual.update(|_, cx| {
        assert!(reader.sheet_open(cx));
        assert!(reader.sheet_input(cx).read(cx).value().is_empty());
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    visual.update(|_, cx| assert!(!reader.sheet_open(cx)));
    assert!(visual.debug_bounds("shortcut-sheet").is_none());
    // The same chord closes the sheet from inside its filter field.
    visual.simulate_keystrokes(toggle);
    visual.run_until_parked();
    visual.simulate_keystrokes(toggle);
    visual.run_until_parked();
    visual.update(|_, cx| assert!(!reader.sheet_open(cx)));
    assert_eq!(
        std::fs::read_to_string(root.join("One.md")).unwrap(),
        "# One\n\nBody\n"
    );
    let _ = std::fs::remove_dir_all(&fixture);
}

#[gpui::test]
fn new_scratch_3458_primary_shortcut_and_file_menu(cx: &mut TestAppContext) {
    let keymap = reader_keymap(cx);
    // Primary binding is discoverable and highest-precedence for menus,
    // tooltips, and the start screen; secondary-f7 remains as fallback.
    let keys = keys_for(&keymap, NewUntitled::name_for_type(), Os::CURRENT);
    assert_eq!(
        keys,
        [
            Os::CURRENT.shortcut(reader_open::NEW_SCRATCH_KEY),
            Os::CURRENT.shortcut("secondary-f7"),
        ]
    );
    assert_eq!(Os::Mac.shortcut("cmd-alt-n"), "⌥⌘N");
    assert_eq!(Os::Linux.shortcut("alt-n"), "Alt+N");
    assert_eq!(Os::Windows.shortcut("alt-n"), "Alt+N");
    let shown = cx.read(|cx| shortcut(&NewUntitled, cx));
    assert_eq!(
        shown.as_deref(),
        Some(Os::CURRENT.shortcut(reader_open::NEW_SCRATCH_KEY).as_str())
    );
    // File menu exposes NewUntitled so native menus render the live key.
    let file_menu = reader_open::file_menu();
    assert!(
        file_menu.items.iter().any(|item| matches!(
            item,
            gpui::MenuItem::Action { action, .. }
                if action.name() == NewUntitled::name_for_type()
        )),
        "File menu must contain NewUntitled"
    );
}

#[gpui::test]
fn jira_shortcuts_bind_and_resolve_without_collision(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let keymap = reader_keymap(cx);

    let copy_expected = gpui::key_binding(COPY_AS_JIRA_KEY, reader_read_menu::CopyAsJira, None);
    let copy_bindings: Vec<_> = keymap
        .bindings()
        .filter(|binding| binding.keystrokes() == copy_expected.keystrokes())
        .map(|binding| binding.action().name())
        .collect();
    assert_eq!(
        copy_bindings,
        vec![reader_read_menu::CopyAsJira::name_for_type(); 2],
        "Copy as Jira shortcut must not collide with any reader or toolkit binding"
    );
    for contexts in [
        vec!["Reader ReaderRead"],
        vec!["Reader ReaderSource", "Input"],
    ] {
        let contexts: Vec<_> = contexts
            .into_iter()
            .map(|value| KeyContext::parse(value).unwrap())
            .collect();
        let resolved = keymap
            .bindings_for_input(copy_expected.keystrokes(), &contexts)
            .0;
        assert_eq!(
            resolved.first().map(|binding| binding.action().name()),
            Some(reader_read_menu::CopyAsJira::name_for_type()),
            "Copy as Jira in {contexts:?}"
        );
    }

    let paste_expected = gpui::key_binding(PASTE_FROM_JIRA_KEY, note_paste::PasteFromJira, None);
    let paste_bindings: Vec<_> = keymap
        .bindings()
        .filter(|binding| binding.keystrokes() == paste_expected.keystrokes())
        .map(|binding| binding.action().name())
        .collect();
    assert_eq!(
        paste_bindings,
        vec![note_paste::PasteFromJira::name_for_type()],
        "Paste as Markdown from Jira shortcut must not collide with any reader or toolkit binding"
    );
    let editor_contexts: Vec<_> = ["Reader ReaderSource", "Input"]
        .into_iter()
        .map(|value| KeyContext::parse(value).unwrap())
        .collect();
    let paste_resolved = keymap
        .bindings_for_input(paste_expected.keystrokes(), &editor_contexts)
        .0;
    assert_eq!(
        paste_resolved
            .first()
            .map(|binding| binding.action().name()),
        Some(note_paste::PasteFromJira::name_for_type()),
        "Paste as Markdown from Jira in note editor"
    );

    for chord in [
        "secondary-shift-j",
        "secondary-shift-k",
        "ctrl-shift-j",
        "cmd-shift-j",
        "ctrl-shift-k",
        "cmd-shift-k",
    ] {
        let stroke = gpui::Keystroke::parse_with_os(chord, okilum_shell_editor::host_os()).unwrap();
        assert!(
            altgr_conflict(false, &stroke.modifiers, &stroke.key).is_none(),
            "macOS/Linux must allow {chord}"
        );
    }
    for chord in ["alt-j", "alt-k"] {
        let stroke = gpui::Keystroke::parse_with_os(chord, okilum_shell_editor::host_os()).unwrap();
        assert!(
            altgr_conflict(true, &stroke.modifiers, &stroke.key).is_none(),
            "Windows must allow {chord}"
        );
        assert!(
            !windows_reserved(&stroke.modifiers, &stroke.key),
            "Windows must not reserve {chord}"
        );
    }
}
