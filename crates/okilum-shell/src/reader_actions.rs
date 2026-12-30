use super::*;

#[allow(unused_imports)]
pub(crate) use okilum_shell_kit::actions::{
    ArchiveExtractAll, ArchiveExtractSelected, CanvasFit, CanvasZoomIn, CanvasZoomOut,
    CopyDrawingDetails, CopyFileContent, CopyViewerImage, Dismiss, DismissManagerModel,
    ExpandDrawing, FindInNote, FindNext, FindPrev, OpenDrawingExternally, PdfZoomFit, PdfZoomIn,
    PdfZoomOut, ShowDrawingDetails, ToggleSoftWrap, OPEN_IN_TERMINAL_KEY,
    OPEN_IN_TERMINAL_KEY_WINDOWS,
};

#[allow(unused_imports)]
pub(crate) use okilum_shell_kit::reader_actions::{
    focus_drawn_in_reader, note_width_label, CloseNote, CollapseFolders, CopyFilePath,
    CopyFileWikilink, CopyVaultPath, DeleteNote, FeedDown, FeedFocusField, FeedLeft, FeedOpenRow,
    FeedRight, FeedUp, FocusCurrentFolder, FocusLeftPane, FocusOtherPane, FocusRightPane,
    FullTextSearch, HistoryBack, HistoryForward, HistoryVersionNext, HistoryVersionPrevious,
    ListNext, ListPrev, MaximizeNote, NewFolder, NewFromTemplate, NewNote, NewUntitled,
    NoteSourceHistory, OpenDailyNote, OpenFileDefault, OpenLivePreview, OpenVaultDashboard,
    PaletteNext, PalettePrevious, QuickLookFile, QuickOpen, ReaderPageDown, ReaderPageUp,
    ReaderScrollDown, ReaderScrollUp, RecentNewer, RecentOlder, RecoverLinkMoves,
    RecoverUnsavedNotes, RedoTrash, RenameNote, RenameTreeNote, RevealFile, SaveSource,
    ScrollBottom, ScrollTop, ShowRecentFiles, SwitchWindowMode, ToggleBacklinks, ToggleFocusMode,
    ToggleHiddenFiles, ToggleLeftMode, ToggleNoteWidth, ToggleNotes, ToggleProject,
    ToggleShortcutSheet, ToggleSource, ToggleSplit, ToggleTask, ToggleTypewriterMode,
    TreeCollapseSubtree, TreeDown, TreeExpandSubtree, TreeLeft, TreeOpen, TreePreview, TreeReturn,
    TreeRight, TreeUp, UndoTrash, BACKLINKS_KEY, COPY_AS_JIRA_KEY, COPY_WITH_FORMATTING_KEY,
    FORMAT_CODE_KEY, MAXIMIZE_NOTE_KEY, NOTES_KEY, NOTE_WIDTH_KEY, OPEN_BLOCK_EXTERNALLY_KEY,
    OPEN_VAULT_DASHBOARD_KEY, PARAGRAPH_KEY, PASTE_AS_TITLED_LINK_KEY, PASTE_FROM_JIRA_KEY,
    READER_CONTEXT, REPAIR_CODE_KEY, REVEAL_FILE_KEY, REVEAL_FILE_KEY_WINDOWS, VALIDATE_CODE_KEY,
};

/// One app-wide, remembered toggle; every window follows it.
pub(crate) fn toggle_note_width(cx: &mut App) {
    reader_ui_state::set_full_note_width(!reader_ui_state::full_note_width(cx), cx);
    #[cfg(all(unix, feature = "brain"))]
    brain::app_quit::set_menus(cx);
    #[cfg(not(all(unix, feature = "brain")))]
    reader_app_menu::set_menus(cx);
}

pub(crate) fn view_menu(cx: &App) -> Menu {
    Menu {
        name: "View".into(),
        disabled: false,
        items: vec![
            MenuItem::action("Zoom In UI", ui_zoom::ZoomIn),
            MenuItem::action("Zoom Out UI", ui_zoom::ZoomOut),
            MenuItem::action("Actual UI Size", ui_zoom::Reset),
            MenuItem::separator(),
            MenuItem::action("Zoom In", reader_text_zoom::ZoomIn),
            MenuItem::action("Zoom Out", reader_text_zoom::ZoomOut),
            MenuItem::action("Actual Size", reader_text_zoom::Reset),
            MenuItem::separator(),
            MenuItem::action("Now / Tree", ToggleLeftMode),
            MenuItem::action("Split View", ToggleSplit),
            MenuItem::action("Focus Other Pane", FocusOtherPane),
            MenuItem::action("Reveal in Tree", FocusCurrentFolder),
            MenuItem::action("Maximize Note", MaximizeNote),
            MenuItem::action("Full Note Width", ToggleNoteWidth)
                .checked(reader_ui_state::full_note_width(cx)),
            MenuItem::separator(),
            MenuItem::action("Focus Mode", ToggleFocusMode)
                .checked(reader_ui_state::focus_mode(cx)),
            MenuItem::action("Typewriter Mode", ToggleTypewriterMode)
                .checked(reader_ui_state::typewriter_mode(cx)),
        ],
    }
}

pub(super) fn bind_keys(cx: &mut App) {
    reader_vaults::bind_keys(cx);
    cx.bind_keys([gpui::key_binding(
        reader_read_menu::COPY_MARKDOWN_KEY,
        reader_read_menu::CopyAsMarkdown,
        Some("ReaderRead && !Input && !ReaderTree"),
    )]);
    cx.bind_keys([
        gpui::key_binding(
            reader_read_menu::COPY_MARKDOWN_KEY,
            reader_read_menu::CopyAsMarkdown,
            Some("ReaderSource > Input"),
        ),
        gpui::key_binding(
            COPY_WITH_FORMATTING_KEY,
            reader_read_menu::CopyWithFormatting,
            Some("ReaderRead && !Input && !ReaderTree"),
        ),
        gpui::key_binding(
            COPY_AS_JIRA_KEY,
            reader_read_menu::CopyAsJira,
            Some("ReaderRead && !Input && !ReaderTree"),
        ),
        gpui::key_binding(
            COPY_AS_JIRA_KEY,
            reader_read_menu::CopyAsJira,
            Some("ReaderSource > Input"),
        ),
        // Prefer the standard chord in note menus; Shift+Insert remains bound.
        gpui::key_binding(
            "secondary-v",
            gpui_component::input::Paste,
            Some("ReaderSource > Input"),
        ),
    ]);
    project_terminal::bind_keys(cx);
    reader_text_zoom::bind_keys(cx);
    ui_zoom::init(cx);
    reader_editor::format::bind_keys(cx);
    reader_title_nav::bind_menu_keys(cx);
    quick_open::bind_palette_keys(cx);
    #[cfg(any(unix, windows))]
    reader_move_picker::bind_keys(cx);
    reader_untitled::types::bind_keys(cx);
    reader_log::bind_keys(cx);
    kubernetes_workspace::bind_keys(cx);
    reader_delimited::bind_keys(cx);
    reader_har::bind_keys(cx);
    reader_media::bind_keys(cx);
    reader_code_file::bind_keys(cx);
    #[cfg(any(unix, windows))]
    reader_agent_edit_queue::bind_keys(cx);
    okilum_shell_kit::reader_actions::bind_code_format_keys(cx);
    // App-level, so the key, the View menu and the toolbar all reach it.
    cx.on_action(|_: &ToggleNoteWidth, cx| toggle_note_width(cx));
    cx.on_action(|_: &ToggleFocusMode, cx| reader_editor::toggle_focus_mode(cx));
    cx.on_action(|_: &ToggleTypewriterMode, cx| reader_editor::toggle_typewriter_mode(cx));
    okilum_shell_kit::reader_actions::bind_mode_and_surface_keys(
        gpui::key_binding(
            open_in::OPEN_IN_EDITOR_KEY,
            open_in::OpenInDefaultEditor,
            Some(READER_CONTEXT),
        ),
        cx,
    );
    let editor_source_bindings = vec![
        // #1993: the caret's code block in an external editor.
        gpui::key_binding(
            OPEN_BLOCK_EXTERNALLY_KEY,
            reader_editor::OpenBlockExternally,
            Some("ReaderSource > Input"),
        ),
        // #2340: the code block languages after ```, before anything is typed.
        // macOS usually takes Ctrl+Space for the input source, so Option+Esc
        // (Xcode's completion key) is bound there too.
        gpui::key_binding(
            "ctrl-space",
            reader_editor::ShowCodeLanguages,
            Some("ReaderSource > Input"),
        ),
        #[cfg(target_os = "macos")]
        gpui::key_binding(
            "alt-escape",
            reader_editor::ShowCodeLanguages,
            Some("ReaderSource > Input"),
        ),
        // #1611: Paste as Plain Text / as Titled Link, in the note editor.
        // Plain Text is macOS's own "Paste and Match Style" key, Option+Shift+Cmd+V:
        // Cmd+Shift+V is commonly a global clipboard-history hotkey (Raycast).
        #[cfg(target_os = "macos")]
        gpui::key_binding(
            "cmd-alt-shift-v",
            note_paste::PasteAsPlainText,
            Some("ReaderSource > Input"),
        ),
        #[cfg(not(target_os = "macos"))]
        gpui::key_binding(
            "ctrl-shift-v",
            note_paste::PasteAsPlainText,
            Some("ReaderSource > Input"),
        ),
        gpui::key_binding(
            PASTE_AS_TITLED_LINK_KEY,
            note_paste::PasteAsTitledLink,
            Some("ReaderSource > Input"),
        ),
        gpui::key_binding(
            PASTE_FROM_JIRA_KEY,
            note_paste::PasteFromJira,
            Some("ReaderSource > Input"),
        ),
    ];
    let code_find = vec![
        reader_code_file::find_binding(reader_code_file::KEY_CONTEXT),
        reader_code_file::find_binding("ReaderCode > Input"),
    ];
    #[cfg(not(target_os = "macos"))]
    let (code_find_non_macos, code_find_macos) = (code_find, Vec::new());
    #[cfg(target_os = "macos")]
    let (code_find_non_macos, code_find_macos) = (Vec::new(), code_find);
    okilum_shell_kit::reader_actions::bind_reader_main_keys(
        gpui::key_binding(
            "f2",
            reader_editor::OpenRenderedBlock,
            Some("ReaderSource > Input"),
        ),
        editor_source_bindings,
        code_find_non_macos,
        code_find_macos,
        reader_code_file::KEY_CONTEXT,
        cx,
    );
}
