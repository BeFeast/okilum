//! Keyboard shortcut sheet and shortcut hints (#647).
//!
//! The keys shown here are read from the live keymap, never written twice:
//! [`catalog`] only names and groups actions, and every key text comes from the
//! bindings `bind_keys` installed. Tooltips use [`hint`] for the same reason,
//! so a rebound key changes the sheet, the tooltip and the menu together.
use super::*;
use crate::reader_editor::format;
use platform::labels::Os;

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

pub(crate) use okilum_shell_text::reader_shortcuts::{
    all_shortcuts, content_shortcuts, hint, shortcut, Group, Row,
};
use okilum_shell_text::reader_shortcuts::{keys_for, matches};

struct Entry {
    action: &'static str,
    label: &'static str,
    group: Group,
    #[cfg(all(feature = "reader-test-support", not(test)))]
    default_binding: bool,
}

fn entry<A: Action>(label: &'static str, group: Group) -> Entry {
    Entry {
        action: A::name_for_type(),
        label,
        group,
        #[cfg(all(feature = "reader-test-support", not(test)))]
        default_binding: true,
    }
}

/// Menu actions are catalogued for labels and future user bindings, but must
/// not acquire an unsolicited default shortcut.
fn menu_entry<A: Action>(label: &'static str, group: Group) -> Entry {
    Entry {
        #[cfg(all(feature = "reader-test-support", not(test)))]
        default_binding: false,
        ..entry::<A>(label, group)
    }
}

/// Reader actions with default bindings and explicit menu actions, in sheet order.
/// A binding whose action is missing here fails `every_bound_reader_action_is_listed`.
fn catalog() -> Vec<Entry> {
    use Group::*;
    let mut entries = vec![
        entry::<HistoryBack>("Back (Mouse Back)", Navigation),
        entry::<HistoryForward>("Forward (Mouse Forward)", Navigation),
        entry::<reader_log::SelectPreviousRecord>("Previous log record", Navigation),
        entry::<reader_log::SelectNextRecord>("Next log record", Navigation),
        entry::<reader_log::ExtendPreviousRecord>("Extend log selection up", Navigation),
        entry::<reader_log::ExtendNextRecord>("Extend log selection down", Navigation),
        entry::<kubernetes_workspace::SelectNextResource>("Next Kubernetes resource", Navigation),
        entry::<kubernetes_workspace::SelectPreviousResource>(
            "Previous Kubernetes resource",
            Navigation,
        ),
        entry::<kubernetes_workspace::OpenSelectedLogs>("Open Kubernetes logs", Navigation),
        entry::<kubernetes_workspace::FocusResourceFilter>("Filter Kubernetes resources", Search),
        entry::<ListNext>("Next note in list", Navigation),
        entry::<ListPrev>("Previous note in list", Navigation),
        entry::<FeedUp>("Previous Now feed row", Navigation),
        entry::<FeedDown>("Next Now feed row", Navigation),
        entry::<FeedLeft>("Collapse Now feed section", Navigation),
        entry::<FeedRight>("Expand Now feed section", Navigation),
        entry::<FeedOpenRow>("Open or toggle Now feed row", Navigation),
        entry::<FeedFocusField>("Focus Now feed text field", Navigation),
        entry::<ReaderScrollDown>("Scroll down", Navigation),
        entry::<ReaderScrollUp>("Scroll up", Navigation),
        entry::<ReaderPageDown>("Page down", Navigation),
        entry::<ReaderPageUp>("Page up", Navigation),
        entry::<ScrollTop>("Scroll to top", Navigation),
        entry::<ScrollBottom>("Scroll to bottom", Navigation),
        entry::<TreeDown>("Next row in folders", Navigation),
        entry::<TreeUp>("Previous row in folders", Navigation),
        entry::<TreeRight>("Expand folder", Navigation),
        entry::<TreeLeft>("Collapse folder", Navigation),
        entry::<TreeOpen>("Open selected row", Navigation),
        entry::<TreeReturn>("Open selected file or rename note or folder", Navigation),
        entry::<TreePreview>("Preview selected file", Navigation),
        entry::<TreeExpandSubtree>("Expand folder and subfolders", Navigation),
        entry::<TreeCollapseSubtree>("Collapse folder and subfolders", Navigation),
        entry::<HistoryVersionNext>("Next version in history", Navigation),
        entry::<HistoryVersionPrevious>("Previous version in history", Navigation),
        entry::<NewNote>("New note", Notes),
        entry::<NewUntitled>("New scratch", Notes),
        entry::<reader_untitled::types::NewDraftOfType>("New scratch of type", Notes),
        menu_entry::<reader_untitled::types::ChangeDraftType>("Change scratch type", Notes),
        entry::<SaveSource>("Save", Notes),
        entry::<ToggleTask>("Toggle task", Notes),
        entry::<reader_editor::OpenRenderedBlock>("Edit table, image or callout", Notes),
        entry::<reader_editor::OpenBlockExternally>("Open code block in external editor", Notes),
        entry::<reader_editor::ShowCodeLanguages>("Code block languages", Notes),
        entry::<gpui_component::input::Paste>("Paste", Notes),
        entry::<note_paste::PasteAsPlainText>("Paste as plain text", Notes),
        entry::<note_paste::PasteAsTitledLink>("Paste as titled link", Notes),
        entry::<note_paste::PasteFromJira>("Paste as Markdown from Jira", Notes),
        entry::<format::ToggleBold>("Bold", Format),
        entry::<reader_editor::FormatCode>("Format code", Format),
        entry::<reader_editor::ValidateCode>("Validate code", Format),
        entry::<reader_editor::RepairCode>("Repair code…", Format),
        entry::<format::ToggleItalic>("Italic", Format),
        entry::<format::ToggleStrikethrough>("Strikethrough", Format),
        entry::<format::ToggleInlineCode>("Inline code", Format),
        entry::<format::ToggleQuote>("Quote", Format),
        entry::<format::Heading1>("Heading 1", Format),
        entry::<format::Heading2>("Heading 2", Format),
        entry::<format::Heading3>("Heading 3", Format),
        entry::<format::Heading4>("Heading 4", Format),
        entry::<format::Heading5>("Heading 5", Format),
        entry::<format::Heading6>("Heading 6", Format),
        entry::<format::Paragraph>("Paragraph", Format),
        entry::<CloseNote>("Close note", Notes),
        entry::<RenameTreeNote>("Rename selected item", Notes),
        entry::<RenameNote>("Rename note", Notes),
        entry::<reader_move_picker::FolderAccept>("Choose destination folder", Notes),
        entry::<reader_move_picker::FolderNext>("Next destination folder", Notes),
        entry::<reader_move_picker::FolderPrevious>("Previous destination folder", Notes),
        entry::<reader_move_picker::CloseFolderPicker>("Close destination picker", Notes),
        entry::<reader_untitled::types::TypeAccept>("Choose scratch type", Notes),
        entry::<reader_untitled::types::TypeNext>("Next scratch type", Notes),
        entry::<reader_untitled::types::TypePrevious>("Previous scratch type", Notes),
        entry::<reader_untitled::types::CloseTypePicker>("Close scratch type picker", Notes),
        entry::<reader_title_nav::NavMenuNext>("Next Recent or Pinned item", Navigation),
        entry::<reader_title_nav::NavMenuPrevious>("Previous Recent or Pinned item", Navigation),
        entry::<reader_title_nav::NavMenuCycleNext>("Cycle Recent or Pinned items", Navigation),
        entry::<reader_title_nav::NavMenuCyclePrevious>(
            "Cycle Recent or Pinned items backwards",
            Navigation,
        ),
        entry::<reader_title_nav::NavMenuOpen>("Open Recent or Pinned item", Navigation),
        entry::<DeleteNote>(Os::CURRENT.move_to_trash(), Notes),
        entry::<UndoTrash>(Os::CURRENT.undo_move_to_trash(), Notes),
        entry::<RedoTrash>(Os::CURRENT.redo_move_to_trash(), Notes),
        entry::<RevealFile>(Os::CURRENT.reveal(), Notes),
        entry::<project_terminal::OpenInTerminal>(reader_files::TERMINAL_LABEL, Notes),
        entry::<CopyVaultPath>("Copy vault path", Notes),
        entry::<okilum_shell_kit::vault_switcher::NextVault>(
            "Next vault in All vaults",
            Navigation,
        ),
        entry::<okilum_shell_kit::vault_switcher::PreviousVault>(
            "Previous vault in All vaults",
            Navigation,
        ),
        entry::<okilum_shell_kit::vault_switcher::AcceptVault>(
            "Open selected vault in All vaults",
            Navigation,
        ),
        entry::<okilum_shell_kit::vault_switcher::DismissVaults>("Close All vaults", Navigation),
        menu_entry::<CanvasFit>("Fit Canvas to content", View),
        menu_entry::<CanvasZoomIn>("Zoom Canvas in", View),
        menu_entry::<CanvasZoomOut>("Zoom Canvas out", View),
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        entry::<reader_media::ExitVideoFullscreen>("Exit video fullscreen", View),
        menu_entry::<ArchiveExtractSelected>("Extract selected entries…", Notes),
        menu_entry::<ArchiveExtractAll>("Extract all entries…", Notes),
        menu_entry::<ExpandDrawing>("Expand drawing", View),
        menu_entry::<OpenDrawingExternally>("Edit drawing", View),
        menu_entry::<ShowDrawingDetails>("Drawing details", View),
        menu_entry::<CopyDrawingDetails>("Copy drawing details", Notes),
        menu_entry::<CopyViewerImage>("Copy image", Notes),
        menu_entry::<CopyFileContent>("Copy file content", Notes),
        menu_entry::<CopyFilePath>("Copy path", Notes),
        menu_entry::<CopyFileWikilink>("Copy wikilink", Notes),
        menu_entry::<OpenFileDefault>("Open with default app", Notes),
        entry::<crate::open_in::OpenInDefaultEditor>("Open in default code editor", Notes),
        entry::<reader_read_menu::CopyAsMarkdown>("Copy as Markdown", Notes),
        entry::<reader_read_menu::CopyWithFormatting>("Copy as Rich Text", Notes),
        entry::<reader_read_menu::CopyAsJira>("Copy as Jira", Notes),
        #[cfg(any(unix, windows))]
        entry::<reader_agent_edit_queue::QueueAgentEdit>("Agent: Queue edit", Notes),
        entry::<reader_log::CopyRawLine>("Copy raw log line", Notes),
        entry::<reader_log::ToggleMark>("Mark log row", Notes),
        entry::<reader_log::NextMark>("Next marked log row", Navigation),
        entry::<reader_log::PreviousMark>("Previous marked log row", Navigation),
        entry::<reader_log::InvestigationBack>("Back in log investigation", Navigation),
        entry::<reader_delimited::CopyCells>("Copy selected table cells", Notes),
        entry::<reader_har::CopyHarDetail>("Copy the selected HAR detail value", Notes),
        menu_entry::<reader_delimited::ToggleHeaderRow>("First row is header", View),
        menu_entry::<reader_delimited::ResetTableSort>("Reset table sort", View),
        menu_entry::<reader_delimited::OpenTableDuckDb>("Open in DuckDB", View),
        menu_entry::<reader_delimited::LoadMoreTableRows>("Load more rows", View),
        menu_entry::<reader_delimited::GoToTableError>("Go to table error", Navigation),
        entry::<QuickLookFile>("Quick Look", Notes),
        entry::<reader_open::OpenFile>("Open file", Notes),
        entry::<reader_open::OpenFolder>("Open folder", Notes),
        entry::<QuickOpen>("Quick open", Search),
        entry::<FullTextSearch>("Search note contents", Search),
        entry::<FindInNote>("Find in note", Search),
        entry::<reader_log::FocusLogFilter>("Find in records", Search),
        menu_entry::<reader_log::ToggleLogQuery>("Log query", Search),
        menu_entry::<reader_log::ToggleLogFollow>("Follow log records", View),
        menu_entry::<reader_log::ClearLogFilters>("Clear log filters", Search),
        menu_entry::<reader_log::OpenLogLevels>("Log levels", View),
        menu_entry::<reader_log::OpenLogTimeRange>("Log time range", View),
        menu_entry::<reader_log::OpenLogSavedViews>("Saved log views", View),
        menu_entry::<reader_log::OpenLogColumns>("Log columns", View),
        menu_entry::<reader_log::OpenLogExport>("Export log rows", View),
        menu_entry::<reader_log::OpenLogFiles>("Log files", View),
        menu_entry::<ShowRecentFiles>("Recent (all vaults)", Navigation),
        entry::<RecentOlder>("Previous recent in window", Navigation),
        entry::<RecentNewer>("Next recent in window", Navigation),
        entry::<PaletteNext>("Next result", Search),
        entry::<PalettePrevious>("Previous result", Search),
        entry::<quick_open::PaletteNextSection>("Next palette section", Search),
        entry::<quick_open::PalettePreviousSection>("Previous palette section", Search),
        entry::<quick_open::PalettePinned>("Go to Pinned in quick open", Search),
        entry::<quick_open::PaletteRecent>("Go to Recent in quick open", Search),
        entry::<quick_open::PaletteProjects>("Go to Projects in quick open", Search),
        entry::<quick_open::PaletteFiles>("Go to Files in quick open", Search),
        entry::<ui_zoom::ZoomIn>("Zoom in UI", View),
        entry::<ui_zoom::ZoomOut>("Zoom out UI", View),
        entry::<ui_zoom::Reset>("Actual UI size", View),
        entry::<reader_text_zoom::ZoomIn>("Zoom in note text", View),
        entry::<reader_text_zoom::ZoomOut>("Zoom out note text", View),
        entry::<reader_text_zoom::Reset>("Actual size (reset note text zoom)", View),
        entry::<PdfZoomIn>("Zoom in PDF", View),
        entry::<PdfZoomOut>("Zoom out PDF", View),
        entry::<PdfZoomFit>("Fit PDF to width", View),
        entry::<ToggleSource>("Edit / Read", View),
        entry::<OpenLivePreview>("Live Preview", View),
        entry::<ToggleNotes>("Notes panel", View),
        entry::<ToggleSplit>("Split / unsplit view", View),
        menu_entry::<FocusOtherPane>("Focus other pane", View),
        entry::<FocusLeftPane>("Focus left pane", View),
        entry::<FocusRightPane>("Focus right pane", View),
        menu_entry::<ToggleLeftMode>("Now / Tree", View),
        entry::<FocusCurrentFolder>("Reveal in Tree", Navigation),
        entry::<ToggleProject>("Projects", Navigation),
        entry::<OpenVaultDashboard>("Open vault dashboard", Navigation),
        entry::<project_terminal::OpenTerminal>("Open terminal", Navigation),
        entry::<ToggleBacklinks>("On this page panel", View),
        entry::<MaximizeNote>("Maximize / restore note", View),
        entry::<ToggleHiddenFiles>("Show hidden files", View),
        entry::<reader_code_file::ShowTable>("Table view", View),
        entry::<reader_code_file::ShowTree>("Tree view", View),
        entry::<reader_code_file::ShowFormatted>("Formatted view", View),
        entry::<reader_code_file::ShowRaw>("Raw view", View),
        entry::<reader_code_file::FoldAll>("Fold all", View),
        entry::<reader_code_file::UnfoldAll>("Unfold all", View),
        entry::<reader_code_file::PreviousPart>("Previous part", View),
        entry::<reader_code_file::NextPart>("Next part", View),
        entry::<reader_code_file::ShowNodeRaw>("Show in raw text", Navigation),
        entry::<reader_code_file::TreeUp>("Previous tree row", Navigation),
        entry::<reader_code_file::TreeDown>("Next tree row", Navigation),
        entry::<reader_code_file::TreeLeft>("Collapse tree row / parent", Navigation),
        entry::<reader_code_file::TreeRight>("Expand tree row / child", Navigation),
        entry::<reader_code_file::CopyNode>("Copy node", Notes),
        menu_entry::<reader_code_file::CopySelection>("Copy selection", Notes),
        menu_entry::<reader_code_file::GoToError>("Go to error", Navigation),
        entry::<ToggleSoftWrap>("Wrap long lines", View),
        entry::<ToggleNoteWidth>("Full / normal note width", View),
        entry::<ToggleFocusMode>("Focus mode", View),
        entry::<ToggleTypewriterMode>("Typewriter mode", View),
        entry::<ToggleShortcutSheet>("Keyboard shortcuts", View),
        entry::<reader_open::NewWindow>("New window", View),
        entry::<reader_settings::OpenSettings>("Settings", View),
        entry::<Dismiss>("Close or clear", View),
        entry::<DismissManagerModel>("Close model picker", View),
        entry::<reader_welcome::EntryNext>("Next recent vault or draft", StartScreen),
        entry::<reader_welcome::EntryPrevious>("Previous recent vault or draft", StartScreen),
        entry::<reader_welcome::EntryFirst>("First recent vault or draft", StartScreen),
        entry::<reader_welcome::EntryLast>("Last recent vault or draft", StartScreen),
        entry::<reader_welcome::EntryPageDown>("Recent vaults and drafts page down", StartScreen),
        entry::<reader_welcome::EntryPageUp>("Recent vaults and drafts page up", StartScreen),
        entry::<reader_welcome::EntryOpen>("Open selected recent vault or draft", StartScreen),
        entry::<reader_welcome::OpenRecent>("Open recent vault or draft by number", StartScreen),
        entry::<reader_welcome::EntryRemove>("Remove recent vault or draft from list", StartScreen),
        entry::<reader_welcome::EntryEscape>("Clear filter or cancel", StartScreen),
        entry::<reader_welcome::EntryFocusNext>("Next start screen control", StartScreen),
        entry::<reader_welcome::EntryFocusPrevious>("Previous start screen control", StartScreen),
        entry::<reader_welcome::EntryNewFile>("New file", StartScreen),
    ];
    // The vault actions have defaults only on macOS; elsewhere they are
    // menu-only (see `reader_vaults::bind_keys`).
    if cfg!(target_os = "macos") {
        entries.extend([
            entry::<reader_vaults::ShowAllVaults>("All vaults", Navigation),
            entry::<reader_vaults::ShowVaultSettings>("Vault settings", Notes),
        ]);
    }
    entries
}

pub(crate) fn action_label(action: &str) -> String {
    catalog()
        .into_iter()
        .find(|entry| entry.action == action)
        .map(|entry| entry.label.to_string())
        .unwrap_or_else(|| action.rsplit("::").next().unwrap_or(action).to_string())
}

/// Sheet rows for the current keymap. Actions with no binding on this
/// platform are left out rather than shown without a key.
pub(crate) fn rows(keymap: &gpui::Keymap, os: Os) -> Vec<Row> {
    let mut rows: Vec<Row> = catalog()
        .into_iter()
        .filter_map(|entry| {
            let keys = keys_for(keymap, entry.action, os);
            (!keys.is_empty()).then_some(Row {
                group: entry.group,
                label: entry.label,
                keys,
            })
        })
        .collect();
    // Stable: catalog order within each group.
    rows.sort_by_key(|row| row.group);
    rows
}

pub(crate) struct Sheet {
    pub open: bool,
    pub input: Entity<InputState>,
    _subscription: Subscription,
}

impl Sheet {
    pub fn new(window: &mut Window, cx: &mut Context<Reader>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search shortcuts…"));
        let subscription = cx.subscribe(&input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            open: false,
            input,
            _subscription: subscription,
        }
    }
}

impl Reader {
    pub(super) fn toggle_shortcut_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shortcut_sheet.open {
            self.close_shortcut_sheet(window, cx);
            return;
        }
        if self.quick_open.open {
            self.close_quick_open(window, cx);
        }
        self.clear_hover(cx);
        self.shortcut_sheet.open = true;
        self.shortcut_sheet.input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn close_shortcut_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcut_sheet.open = false;
        self.restore_document_focus(window, cx);
        cx.notify();
    }

    /// Escape: a non-empty filter is cleared first, then the sheet closes (#483).
    pub(super) fn dismiss_shortcut_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shortcut_sheet.input.read(cx).value().is_empty() {
            self.close_shortcut_sheet(window, cx);
        } else {
            self.shortcut_sheet.input.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
            cx.notify();
        }
    }

    pub(super) fn render_shortcut_sheet(&self, cx: &mut Context<Self>) -> AnyElement {
        let query = self.shortcut_sheet.input.read(cx).value().to_string();
        let rows: Vec<Row> = rows(&cx.key_bindings().borrow(), Os::CURRENT)
            .into_iter()
            .filter(|row| matches(row, &query))
            .collect();
        let reader = cx.entity().downgrade();
        okilum_shell_text::reader_shortcuts::sheet(
            &self.shortcut_sheet.input,
            &rows,
            move |window, cx| {
                let _ = reader.update(cx, |this, cx| this.close_shortcut_sheet(window, cx));
            },
            cx,
        )
    }
}
