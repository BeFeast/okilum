//! Shared `okilum::*` GPUI actions, key constants, and core Reader keybindings
//! below the app crate (#3237, epic #3241). Action names remain `okilum::*` so
//! user keymaps and the action inventory golden list are unchanged.
use gpui::{App, KeyBinding, Window};

#[cfg(target_os = "macos")]
use crate::actions::HIDDEN_FILES_KEY_MAC;
use crate::actions::{
    Dismiss, DismissManagerModel, FindInNote, FormatCode, PdfZoomFit, PdfZoomIn, PdfZoomOut,
    RepairCode, ToggleSoftWrap, ValidateCode, HIDDEN_FILES_KEYS, LIVE_PREVIEW_KEY,
    TREE_COLLAPSE_SUBTREE_KEY, TREE_EXPAND_SUBTREE_KEY,
};
use crate::reader_ui_state;

/// Key context of the reader window. Every binding below is scoped to it so
/// the inputs keep their own (`Input`) bindings: gpui dispatches the deepest
/// matching binding first, and an input that does not consume a key (Escape,
/// Enter on a single-line input) propagates it up to these.
pub const READER_CONTEXT: &str = "Reader";

/// Key context of a log view.
pub const LOG_CONTEXT: &str = "ReaderLog";

/// Something drawn inside the Reader in the last frame holds focus: its
/// dispatch path runs through the Reader's context. Focus on a handle that
/// was not drawn dispatches from the window root, outside the Reader, and
/// so does a window with no focus.
pub fn focus_drawn_in_reader(window: &Window) -> bool {
    window
        .context_stack()
        .iter()
        .any(|context| context.contains(READER_CONTEXT))
}

/// Menus, pickers and name fields drawn inside the Reader. While one has focus
/// the side buttons do nothing: the note must not change under it.
const OVERLAY_CONTEXTS: [&str; 13] = [
    "CommandMenu",
    "DraftTypePicker",
    "InlineCreate",
    "InlineRename",
    "LogSaving",
    "MoveFolderPicker",
    "PopupMenu",
    "ProjectsPicker",
    "QuickOpen",
    "ShortcutSheet",
    "TitleNavMenu",
    "VaultSwitcher",
    "VideoFullscreen",
];

/// Install before the Reader's children so their click and selection handlers
/// never see side buttons. They move the active pane's history even when the
/// pointer is over the inactive pane, sidebar or header. `LogBack` is what Back
/// does while a log has focus.
pub fn mouse_history<LogBack: gpui::Action + Default>() -> impl gpui::IntoElement {
    use gpui::{canvas, MouseButton, MouseDownEvent, MouseUpEvent, Styled as _};

    canvas(
        |_, _, _| (),
        |_, _, window, _| {
            window.on_mouse_event(|event: &MouseDownEvent, phase, window, cx| {
                if !phase.capture() {
                    return;
                }
                if let MouseButton::Navigate(direction) = event.button {
                    cx.stop_propagation();
                    dispatch_navigation::<LogBack>(direction, window, cx);
                }
            });
            window.on_mouse_event(|event: &MouseUpEvent, phase, _, cx| {
                if phase.capture() && matches!(event.button, MouseButton::Navigate(_)) {
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
}

/// Dispatches the action itself, not the action bound to Alt+Left or Alt+Right:
/// with focus in the file tree, where opening a note leaves it, those keys fold
/// folders, and in macOS inputs they move by words.
fn dispatch_navigation<LogBack: gpui::Action + Default>(
    direction: gpui::NavigationDirection,
    window: &mut Window,
    cx: &mut App,
) {
    use gpui::NavigationDirection;
    use gpui_component::WindowExt as _;

    let contexts = window.context_stack();
    let has = |name: &str| contexts.iter().any(|context| context.contains(name));
    if !has(READER_CONTEXT)
        || OVERLAY_CONTEXTS.iter().any(|name| has(name))
        || window.has_active_dialog(cx)
        || window.has_active_sheet(cx)
    {
        return;
    }
    let action: Box<dyn gpui::Action> = match direction {
        NavigationDirection::Back if has(LOG_CONTEXT) => Box::new(LogBack::default()),
        NavigationDirection::Back => Box::new(HistoryBack),
        NavigationDirection::Forward => Box::new(HistoryForward),
    };
    window.dispatch_action(action, cx);
}

gpui::actions!(
    okilum,
    [
        NewNote,
        OpenDailyNote,
        NewUntitled,
        ShowRecentFiles,
        CloseNote,
        NewFolder,
        RenameNote,
        RenameTreeNote,
        DeleteNote,
        UndoTrash,
        RedoTrash,
        RecoverLinkMoves,
        NoteSourceHistory,
        HistoryVersionNext,
        HistoryVersionPrevious,
        RecoverUnsavedNotes,
        ToggleSource,
        OpenLivePreview,
        ToggleTask,
        SaveSource,
        RevealFile,
        CopyVaultPath,
        QuickLookFile,
        TreePreview,
        ReaderScrollDown,
        ReaderScrollUp,
        ReaderPageDown,
        ReaderPageUp,
        QuickOpen,
        FullTextSearch,
        SwitchWindowMode,
        RecentOlder,
        RecentNewer,
        PaletteNext,
        PalettePrevious,
        HistoryBack,
        HistoryForward,
        ListNext,
        ListPrev,
        ScrollTop,
        ScrollBottom,
        ToggleNotes,
        ToggleSplit,
        FocusOtherPane,
        FocusLeftPane,
        FocusRightPane,
        ToggleBacklinks,
        MaximizeNote,
        ToggleProject,
        OpenVaultDashboard,
        ToggleHiddenFiles,
        CopyFilePath,
        CopyFileWikilink,
        OpenFileDefault,
        NewFromTemplate,
        FeedUp,
        FeedDown,
        FeedLeft,
        FeedRight,
        FeedOpenRow,
        FeedFocusField,
        TreeDown,
        TreeUp,
        TreeRight,
        TreeLeft,
        TreeOpen,
        TreeReturn,
        TreeExpandSubtree,
        TreeCollapseSubtree,
        CollapseFolders,
        FocusCurrentFolder,
        ToggleLeftMode,
        ToggleShortcutSheet,
        ToggleNoteWidth,
        ToggleFocusMode,
        ToggleTypewriterMode,
    ]
);

/// F8 / F9: focus and typewriter modes in the note editor (#1643), the keys
/// Typora gives them. Free in every Reader context.
pub const FOCUS_MODE_KEY: &str = "f8";
pub const TYPEWRITER_MODE_KEY: &str = "f9";

/// A default whose chord differs on Windows (Oleg, 2026-11-14). There Ctrl+Alt
/// is AltGr, which types characters on many layouts, with or without Shift,
/// and Alt+Shift switches the input language. Windows chords use neither:
/// Ctrl+Shift+key. macOS and Linux keep `elsewhere`.
pub const fn windows_key(elsewhere: &'static str, windows: &'static str) -> &'static str {
    if cfg!(windows) {
        windows
    } else {
        elsewhere
    }
}

/// Copy as Rich Text. Not Option+Command+C on macOS: that is Copy vault path,
/// as Finder's Copy as Pathname (#4338). H as on Windows; the system takes
/// only Cmd+H and Option+Cmd+H.
pub const COPY_WITH_FORMATTING_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-shift-h"
} else {
    windows_key("ctrl-alt-c", "ctrl-shift-h")
};
/// Copy as Jira (#3292): Ctrl+Shift+J / ⇧⌘J (Alt+J on Windows, where
/// Ctrl+Shift+J validates code files in ReaderFileEdit and Ctrl+Alt /
/// Alt+Shift are reserved).
pub const COPY_AS_JIRA_KEY: &str = windows_key("secondary-shift-j", "alt-j");
/// Paste as Markdown from Jira (#3292): Ctrl+Shift+K / ⇧⌘K (Alt+K on
/// Windows, where Ctrl+Shift+K pastes titled links and Ctrl+Shift+I is
/// gpui-component's inspector).
pub const PASTE_FROM_JIRA_KEY: &str = windows_key("secondary-shift-k", "alt-k");
pub const TOGGLE_PROJECT_KEY: &str = windows_key("secondary-alt-p", "ctrl-shift-p");
/// The vault's Пульт from anywhere (#3582): ⇧⌘D / Ctrl+Shift+D (D for
/// dashboard). Alt+D on Windows, where Ctrl+Shift+D opens a block
/// externally; Ctrl+Alt is AltGr there and no new Ctrl+Alt+letter is allowed.
pub const OPEN_VAULT_DASHBOARD_KEY: &str = windows_key("secondary-shift-d", "alt-d");
pub const OPEN_BLOCK_EXTERNALLY_KEY: &str = windows_key("secondary-alt-e", "ctrl-shift-d");
pub const PASTE_AS_TITLED_LINK_KEY: &str = windows_key("secondary-alt-v", "ctrl-shift-k");
pub const MAXIMIZE_NOTE_KEY: &str = windows_key("secondary-alt-f", "ctrl-shift-enter");
/// Not Ctrl+Shift+B on Windows: Microsoft Pinyin opens its emoji panel there.
/// Y is free in every Okilum context and in the common Windows IMEs.
/// The Notes sidebar (Oleg, 2026-11-17, #773): ⌘⇧\\ / Ctrl+Shift+\\, so that
/// ⌘\\ / Ctrl+\\ is free for split view. macOS folds Shift into punctuation:
/// Cmd+Shift+backslash arrives as cmd-|. Now / Tree, which used this chord,
/// keeps its menu item and toolbar button without a default shortcut.
pub const NOTES_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-|"
} else {
    "ctrl-shift-\\"
};
pub const BACKLINKS_KEY: &str = windows_key("ctrl-alt-\\", "ctrl-shift-y");
pub const PARAGRAPH_KEY: &str = windows_key("secondary-alt-0", "ctrl-shift-t");
pub const FORMAT_CODE_KEY: &str = windows_key("alt-shift-f", "ctrl-shift-g");
pub const VALIDATE_CODE_KEY: &str = windows_key("alt-shift-v", "ctrl-shift-j");
pub const REPAIR_CODE_KEY: &str = windows_key("alt-shift-r", "ctrl-shift-r");
/// Show in Finder/folder/Explorer. Not Win+Alt+R on Windows: the Xbox Game
/// Bar records the screen there and the key never reaches Okilum (#3110).
/// Not Ctrl+Shift+S either: that is Save All in Windows apps (#3133), and
/// Ctrl+Shift+E is Live Preview. U is free in every Okilum context.
pub const REVEAL_FILE_KEY_WINDOWS: &str = "ctrl-shift-u";
pub const REVEAL_FILE_KEY: &str = windows_key("alt-cmd-r", REVEAL_FILE_KEY_WINDOWS);

/// ⌥⌘W / Ctrl+Alt+W (Ctrl+Shift+W on Windows): normal (reading width) or
/// full note width. Free in every Reader context; W for width.
pub const NOTE_WIDTH_KEY: &str = windows_key("secondary-alt-w", "ctrl-shift-w");

/// Tree shortcuts (#410) work while the folder tree has focus. Arrow keys
/// keep their modifiers on macOS, so these strings are what a Mac reports.
const TREE_KEYS: &str = "ReaderTree && !Input";

/// Toolbar and menu label: what the toggle switches to.
pub fn note_width_label(cx: &App) -> &'static str {
    if reader_ui_state::full_note_width(cx) {
        "Normal note width"
    } else {
        "Full note width"
    }
}

pub fn bind_code_format_keys(cx: &mut App) {
    for context in ["ReaderFileEdit", "ReaderFileEdit > Input"] {
        cx.bind_keys([
            gpui::key_binding(FORMAT_CODE_KEY, FormatCode, Some(context)),
            gpui::key_binding(VALIDATE_CODE_KEY, ValidateCode, Some(context)),
            gpui::key_binding(REPAIR_CODE_KEY, RepairCode, Some(context)),
        ]);
    }
    for context in ["ReaderCode", "ReaderCode > Input"] {
        cx.bind_keys([gpui::key_binding(
            REPAIR_CODE_KEY,
            RepairCode,
            Some(context),
        )]);
    }
}

pub fn bind_mode_and_surface_keys(open_in_editor: KeyBinding, cx: &mut App) {
    cx.bind_keys([
        gpui::key_binding(NOTE_WIDTH_KEY, ToggleNoteWidth, Some(READER_CONTEXT)),
        gpui::key_binding(NOTE_WIDTH_KEY, ToggleNoteWidth, Some("Reader > Input")),
        gpui::key_binding(FOCUS_MODE_KEY, ToggleFocusMode, Some(READER_CONTEXT)),
        gpui::key_binding(FOCUS_MODE_KEY, ToggleFocusMode, Some("Reader > Input")),
        gpui::key_binding(
            TYPEWRITER_MODE_KEY,
            ToggleTypewriterMode,
            Some(READER_CONTEXT),
        ),
        gpui::key_binding(
            TYPEWRITER_MODE_KEY,
            ToggleTypewriterMode,
            Some("Reader > Input"),
        ),
    ]);
    cx.bind_keys([
        gpui::key_binding(TOGGLE_PROJECT_KEY, ToggleProject, Some(READER_CONTEXT)),
        gpui::key_binding(
            OPEN_VAULT_DASHBOARD_KEY,
            OpenVaultDashboard,
            Some(READER_CONTEXT),
        ),
        gpui::key_binding(REVEAL_FILE_KEY, RevealFile, Some(READER_CONTEXT)),
        open_in_editor,
        gpui::key_binding("alt-cmd-c", CopyVaultPath, Some(READER_CONTEXT)),
        // Quick Look is a macOS service; elsewhere Space would only report that.
        #[cfg(target_os = "macos")]
        gpui::key_binding("space", QuickLookFile, Some("ReaderFile && !Input")),
    ]);
    // ⌘/Ctrl + and − arrive as `=`/`+` and `-` depending on layout and shift.
    let pdf = Some("ReaderPdf");
    cx.bind_keys([
        gpui::key_binding("secondary-=", PdfZoomIn, pdf),
        gpui::key_binding("secondary-+", PdfZoomIn, pdf),
        gpui::key_binding("secondary-shift-=", PdfZoomIn, pdf),
        gpui::key_binding("secondary--", PdfZoomOut, pdf),
        gpui::key_binding("secondary-0", PdfZoomFit, pdf),
    ]);

    cx.bind_keys([
        gpui::key_binding(
            "down",
            ReaderScrollDown,
            Some("Reader > TextView && !Input && !ReaderTree"),
        ),
        gpui::key_binding(
            "up",
            ReaderScrollUp,
            Some("Reader > TextView && !Input && !ReaderTree"),
        ),
        gpui::key_binding(
            "space",
            ReaderPageDown,
            Some("ReaderRead > TextView && !Input && !ReaderTree"),
        ),
        gpui::key_binding(
            "shift-space",
            ReaderPageUp,
            Some("ReaderRead > TextView && !Input && !ReaderTree"),
        ),
        gpui::key_binding(
            "pagedown",
            ReaderPageDown,
            Some("Reader > TextView && !Input && !ReaderTree"),
        ),
        gpui::key_binding(
            "pageup",
            ReaderPageUp,
            Some("Reader > TextView && !Input && !ReaderTree"),
        ),
    ]);

    cx.bind_keys([
        gpui::key_binding("down", HistoryVersionNext, Some("ReaderHistory")),
        gpui::key_binding("up", HistoryVersionPrevious, Some("ReaderHistory")),
        gpui::key_binding("down", HistoryVersionNext, Some("ReaderHistory > Input")),
        gpui::key_binding("up", HistoryVersionPrevious, Some("ReaderHistory > Input")),
    ]);
}

/// Bind core Reader keys while preserving the exact GPUI binding precedence
/// around editor-owned and viewer-owned bindings.
pub fn bind_reader_main_keys(
    open_rendered_block: KeyBinding,
    editor_source_bindings: Vec<KeyBinding>,
    code_find_non_macos: Vec<KeyBinding>,
    code_find_macos: Vec<KeyBinding>,
    code_key_context: &'static str,
    cx: &mut App,
) {
    let ctx = Some(READER_CONTEXT);
    // `j`/`k` are plain letters: with an input focused they stay text, and
    // in the folder tree or Now feed they jump by letter (#4540).
    let not_input = format!("{READER_CONTEXT} && !Input && !ReaderTree && !NowFeed");
    // Where macOS has both a `ctrl` alias and a `cmd` binding, the `cmd` one
    // comes later: GPUI ranks later bindings higher, and menus, tooltips and
    // the shortcut sheet (#647) all show the highest-ranked key.
    let mut bindings = vec![
        gpui::key_binding("ctrl-shift-f", FullTextSearch, ctx),
        gpui::key_binding("ctrl-shift-f", FullTextSearch, Some("Reader > Input")),
        #[cfg(target_os = "macos")]
        gpui::key_binding("cmd-shift-f", FullTextSearch, ctx),
        #[cfg(target_os = "macos")]
        gpui::key_binding("cmd-shift-f", FullTextSearch, Some("Reader > Input")),
        gpui::key_binding("ctrl-tab", RecentOlder, ctx),
        gpui::key_binding("ctrl-shift-tab", RecentNewer, ctx),
        gpui::key_binding("ctrl-tab", RecentOlder, Some("Reader > Input")),
        gpui::key_binding("ctrl-shift-tab", RecentNewer, Some("Reader > Input")),
        gpui::key_binding("secondary-/", ToggleShortcutSheet, ctx),
        gpui::key_binding("secondary-/", ToggleShortcutSheet, Some("Reader > Input")),
        gpui::key_binding("escape", Dismiss, Some("Reader > ShortcutSheet > Input")),
        gpui::key_binding("down", PaletteNext, Some("Reader > QuickOpen > Input")),
        gpui::key_binding("up", PalettePrevious, Some("Reader > QuickOpen > Input")),
        gpui::key_binding("escape", Dismiss, Some("Reader > QuickOpen > Input")),
        gpui::key_binding("escape", Dismiss, Some("ViewerFind > Input")),
        gpui::key_binding("escape", Dismiss, Some("InlineCreate > Input")),
        gpui::key_binding("escape", Dismiss, Some("LogSaving > Input")),
        #[cfg(any(unix, windows))]
        gpui::key_binding("escape", Dismiss, Some("InlineRename > Input")),
        #[cfg(any(unix, windows))]
        gpui::key_binding("f2", RenameTreeNote, Some("ReaderTree && !Input")),
        #[cfg(any(unix, windows))]
        gpui::key_binding("f2", RenameNote, Some("Reader && !ReaderTree && !Input")),
        #[cfg(any(unix, windows))]
        gpui::key_binding("f2", RenameNote, Some("ReaderSource > Input")),
        // #1642: F2 next to a rendered Live Preview block opens its source;
        // elsewhere it falls through to Rename above. Bound later, tried first.
        open_rendered_block,
        gpui::key_binding("secondary-n", NewNote, ctx),
        #[cfg(any(unix, windows))]
        gpui::key_binding("secondary-backspace", DeleteNote, Some("Reader && !Input")),
        #[cfg(any(unix, windows))]
        gpui::key_binding("secondary-z", UndoTrash, Some("Reader && !Input")),
        // Redo uses each platform's own Redo key, as the note editor does.
        #[cfg(target_os = "macos")]
        gpui::key_binding("cmd-shift-z", RedoTrash, Some("Reader && !Input")),
        #[cfg(any(target_os = "linux", windows))]
        gpui::key_binding("ctrl-y", RedoTrash, Some("Reader && !Input")),
        #[cfg(any(target_os = "linux", windows))]
        gpui::key_binding("ctrl-shift-z", RedoTrash, Some("Reader && !Input")),
        gpui::key_binding("secondary-w", CloseNote, ctx),
        gpui::key_binding("secondary-w", CloseNote, Some("Reader > Input")),
        gpui::key_binding("secondary-[", HistoryBack, ctx),
        gpui::key_binding("secondary-]", HistoryForward, ctx),
        gpui::key_binding("secondary-e", ToggleSource, ctx),
        gpui::key_binding("secondary-s", SaveSource, ctx),
        gpui::key_binding("secondary-e", ToggleSource, Some("Reader > Input")),
        // #916: straight to Live Preview from Reader, Edit or Source.
        gpui::key_binding(LIVE_PREVIEW_KEY, OpenLivePreview, ctx),
        gpui::key_binding(LIVE_PREVIEW_KEY, OpenLivePreview, Some("Reader > Input")),
        // Obsidian's «Toggle checkbox status» key (#1051).
        gpui::key_binding("secondary-l", ToggleTask, Some("Reader > Input")),
    ];
    bindings.extend(editor_source_bindings);
    bindings.push(gpui::key_binding(
        "secondary-s",
        SaveSource,
        Some("Reader > Input"),
    ));
    #[cfg(not(target_os = "macos"))]
    {
        bindings.push(gpui::key_binding("ctrl-f", FindInNote, ctx));
        // Reader commands outrank toolkit editing aliases only inside Reader inputs.
        bindings.push(gpui::key_binding(
            "ctrl-f",
            FindInNote,
            Some("Reader > Input"),
        ));
        bindings.extend(code_find_non_macos);
    }
    #[cfg(target_os = "macos")]
    let _ = code_find_non_macos;
    bindings.extend([
        gpui::key_binding("ctrl-k", QuickOpen, Some("Reader > Input")),
        gpui::key_binding("escape", DismissManagerModel, Some("ManagerModels > Input")),
        gpui::key_binding("escape", DismissManagerModel, Some("ManagerModels")),
        gpui::key_binding("escape", Dismiss, ctx),
        gpui::key_binding("ctrl-k", QuickOpen, ctx),
    ]);
    #[cfg(target_os = "macos")]
    {
        bindings.push(gpui::key_binding("cmd-f", FindInNote, ctx));
        bindings.push(gpui::key_binding(
            "cmd-f",
            FindInNote,
            Some("Reader > Input"),
        ));
        bindings.extend(code_find_macos);
        bindings.push(gpui::key_binding("cmd-k", QuickOpen, ctx));
        bindings.push(gpui::key_binding(
            "cmd-k",
            QuickOpen,
            Some("Reader > Input"),
        ));
    }
    #[cfg(not(target_os = "macos"))]
    let _ = code_find_macos;
    bindings.extend([
        gpui::key_binding("alt-left", HistoryBack, ctx),
        gpui::key_binding("alt-right", HistoryForward, ctx),
        gpui::key_binding("ctrl-down", ListNext, ctx),
        gpui::key_binding("ctrl-up", ListPrev, ctx),
        gpui::key_binding("j", ListNext, Some(&not_input)),
        gpui::key_binding("k", ListPrev, Some(&not_input)),
        gpui::key_binding("secondary-shift-l", FocusCurrentFolder, ctx),
        gpui::key_binding(
            "secondary-shift-l",
            FocusCurrentFolder,
            Some("Reader > Input"),
        ),
        // Split view (Oleg, 2026-11-17, #773); the Notes toggle moved to NOTES_KEY.
        gpui::key_binding("secondary-\\", ToggleSplit, ctx),
        gpui::key_binding("secondary-\\", ToggleSplit, Some("Reader > Input")),
        gpui::key_binding("secondary-alt-left", FocusLeftPane, ctx),
        gpui::key_binding("secondary-alt-right", FocusRightPane, ctx),
        gpui::key_binding("secondary-alt-left", FocusLeftPane, Some("Reader > Input")),
        gpui::key_binding(
            "secondary-alt-right",
            FocusRightPane,
            Some("Reader > Input"),
        ),
        gpui::key_binding(NOTES_KEY, ToggleNotes, ctx),
        // Layouts that report Shift+backslash as the bar itself.
        #[cfg(not(target_os = "macos"))]
        gpui::key_binding("ctrl-|", ToggleNotes, ctx),
        gpui::key_binding(BACKLINKS_KEY, ToggleBacklinks, ctx),
        gpui::key_binding(MAXIMIZE_NOTE_KEY, MaximizeNote, ctx),
        gpui::key_binding(MAXIMIZE_NOTE_KEY, MaximizeNote, Some("Reader > Input")),
        #[cfg(target_os = "macos")]
        gpui::key_binding("cmd-alt-\\", ToggleBacklinks, ctx),
        gpui::key_binding("up", FeedUp, Some("NowFeed && !Input")),
        gpui::key_binding("down", FeedDown, Some("NowFeed && !Input")),
        gpui::key_binding("left", FeedLeft, Some("NowFeed && !Input")),
        gpui::key_binding("right", FeedRight, Some("NowFeed && !Input")),
        gpui::key_binding("enter", FeedOpenRow, Some("NowFeed && !Input")),
        gpui::key_binding("tab", FeedFocusField, Some("NowFeed && !Input")),
        gpui::key_binding("down", TreeDown, Some("ReaderTree && !Input")),
        gpui::key_binding("up", TreeUp, Some("ReaderTree && !Input")),
        gpui::key_binding("right", TreeRight, Some("ReaderTree && !Input")),
        gpui::key_binding("left", TreeLeft, Some("ReaderTree && !Input")),
        #[cfg(not(any(unix, windows)))]
        gpui::key_binding("enter", TreeOpen, Some("ReaderTree && !Input")),
        #[cfg(any(unix, windows))]
        gpui::key_binding("enter", TreeReturn, Some("ReaderTree && !Input")),
        gpui::key_binding("space", TreePreview, Some("ReaderTree && !Input")),
        #[cfg(target_os = "macos")]
        gpui::key_binding("cmd-down", TreeOpen, Some(TREE_KEYS)),
        #[cfg(not(target_os = "macos"))]
        gpui::key_binding("ctrl-down", TreeOpen, Some(TREE_KEYS)),
        gpui::key_binding(TREE_EXPAND_SUBTREE_KEY, TreeExpandSubtree, Some(TREE_KEYS)),
        gpui::key_binding(
            TREE_COLLAPSE_SUBTREE_KEY,
            TreeCollapseSubtree,
            Some(TREE_KEYS),
        ),
        gpui::key_binding(HIDDEN_FILES_KEYS[0], ToggleHiddenFiles, ctx),
        gpui::key_binding(HIDDEN_FILES_KEYS[1], ToggleHiddenFiles, ctx),
        #[cfg(target_os = "macos")]
        gpui::key_binding(HIDDEN_FILES_KEY_MAC, ToggleHiddenFiles, ctx),
        gpui::key_binding("ctrl-home", ScrollTop, ctx),
        gpui::key_binding("ctrl-end", ScrollBottom, ctx),
        // #998: VS Code's ⌥Z / Alt+Z, only in code views and code editors:
        // elsewhere ⌥Z types a character (Ω, ż).
        gpui::key_binding("alt-z", ToggleSoftWrap, Some(code_key_context)),
    ]);
    cx.bind_keys(bindings);
}
