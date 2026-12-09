//! Keyboard shortcut sheet and shortcut hints (#647).
//!
//! The keys shown here are read from the live keymap, never written twice:
//! [`catalog`] only names and groups actions, and every key text comes from the
//! bindings `bind_keys` installed. Tooltips use [`hint`] for the same reason,
//! so a rebound key changes the sheet, the tooltip and the menu together.
use super::*;
use crate::reader_editor::format;
use gpui_base::ElementExt as _;
use platform::labels::Os;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Group {
    Navigation,
    Notes,
    Format,
    Search,
    View,
    /// Keys bound only in the start screen's `ReaderEntry` context (#3208).
    StartScreen,
}

impl Group {
    fn title(self) -> &'static str {
        match self {
            Group::Navigation => "Navigation",
            Group::Notes => "Notes",
            Group::Format => "Format",
            Group::Search => "Search",
            Group::View => "View",
            Group::StartScreen => "Start screen",
        }
    }
}

struct Entry {
    action: &'static str,
    label: &'static str,
    group: Group,
    #[cfg(test)]
    default_binding: bool,
}

fn entry<A: Action>(label: &'static str, group: Group) -> Entry {
    Entry {
        action: A::name_for_type(),
        label,
        group,
        #[cfg(test)]
        default_binding: true,
    }
}

/// Menu actions are catalogued for labels and future user bindings, but must
/// not acquire an unsolicited default shortcut.
fn menu_entry<A: Action>(label: &'static str, group: Group) -> Entry {
    Entry {
        #[cfg(test)]
        default_binding: false,
        ..entry::<A>(label, group)
    }
}

/// Reader actions with default bindings and explicit menu actions, in sheet order.
/// A binding whose action is missing here fails `every_bound_reader_action_is_listed`.
fn catalog() -> Vec<Entry> {
    use Group::*;
    let mut entries = vec![
        entry::<HistoryBack>("Back", Navigation),
        entry::<HistoryForward>("Forward", Navigation),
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

/// Display text of every distinct key bound to `action`, highest precedence
/// first (the one GPUI and the toolkit menus pick). On macOS a `ctrl` alias of
/// a `cmd` binding exists for muscle memory and is not shown.
///
/// An action with a payload, such as the start screen's ⌘1–⌘9 opening row
/// 1–9, has one bound value per key. Each value is listed in binding order,
/// so that row shows ⌘1 … ⌘9 rather than only the first value's key.
fn keys_for(keymap: &gpui::Keymap, action: &str, os: Os) -> Vec<String> {
    let mut payloads: Vec<&dyn Action> = Vec::new();
    for binding in keymap.bindings() {
        let bound = binding.action();
        if bound.name() == action && !payloads.iter().any(|seen| seen.partial_eq(bound)) {
            payloads.push(bound);
        }
    }
    display_keys(
        payloads
            .into_iter()
            .flat_map(|payload| keymap.bindings_for_action(payload).rev()),
        os,
    )
}

/// The keys of exactly this `action` value, highest precedence first.
fn formatted_keys(keymap: &gpui::Keymap, action: &dyn Action, os: Os) -> Vec<String> {
    display_keys(keymap.bindings_for_action(action).rev(), os)
}

fn display_keys<'a>(bindings: impl Iterator<Item = &'a gpui::KeyBinding>, os: Os) -> Vec<String> {
    let mut keys = Vec::new();
    for binding in bindings {
        let text = binding
            .keystrokes()
            .iter()
            .map(|key| os.shortcut(&key.unparse()))
            .collect::<Vec<_>>()
            .join(" ");
        if !keys.contains(&text) {
            keys.push(text);
        }
    }
    if os == Os::Mac {
        let all = keys.clone();
        keys.retain(|key| mac_native(key).is_none_or(|cmd| !all.contains(&cmd)));
    }
    keys
}

/// The ⌘ form of a macOS ⌃ shortcut without ⌘: "⌃⇧." → "⇧⌘.".
fn mac_native(key: &str) -> Option<String> {
    const GLYPHS: [char; 4] = ['⌃', '⌥', '⇧', '⌘'];
    let modifiers: String = key.chars().take_while(|c| GLYPHS.contains(c)).collect();
    if !modifiers.contains('⌃') || modifiers.contains('⌘') {
        return None;
    }
    let rest = &key[modifiers.len()..];
    Some(format!("{}⌘{rest}", modifiers.replace('⌃', "")))
}

/// The key shown next to `action` in a tooltip or a hint, if it is bound.
pub(crate) fn shortcut(action: &dyn Action, cx: &App) -> Option<String> {
    formatted_keys(&cx.key_bindings().borrow(), action, Os::CURRENT)
        .into_iter()
        .next()
}

/// The bound key of `action` as key caps (#1517): «Ctrl» «Tab», the key the
/// tooltip [`shortcut`] names, split into its keys.
pub(crate) fn shortcut_caps(action: &dyn Action, cx: &App) -> Option<Vec<String>> {
    let bindings = cx.key_bindings();
    let keymap = bindings.borrow();
    let shown = keys_for(&keymap, action.name(), Os::CURRENT)
        .into_iter()
        .next()?;
    let caps = keymap
        .bindings()
        .rev()
        .filter(|binding| binding.action().name() == action.name())
        .map(|binding| {
            binding
                .keystrokes()
                .iter()
                .map(|key| key.unparse())
                .collect::<Vec<_>>()
        })
        .find(|keys| {
            keys.iter()
                .map(|key| Os::CURRENT.shortcut(key))
                .collect::<Vec<_>>()
                .join(" ")
                == shown
        })
        .map(|keys| {
            keys.iter()
                .flat_map(|key| Os::CURRENT.key_caps(key))
                .collect()
        });
    caps
}

/// One key as a small muted cap, the shortcut sheet's style; hints that name
/// a key (the Recent menu footer, #1517) use the same cap.
pub(crate) fn key_cap(
    key: impl Into<SharedString>,
    palette: brand::Palette,
    tokens: brand::ReaderPalette,
) -> Div {
    div()
        .h(px(20.))
        .px(px(6.))
        .flex()
        .flex_none()
        .items_center()
        .rounded(px(4.))
        .bg(tokens.hover)
        .text_size(px(12.))
        .text_color(palette.text_muted)
        .child(key.into())
}

/// `label` followed by the bound key of `action`, e.g. "Back ⌥←" — the same
/// shape as [`platform::labels::with_shortcut`] for keys the keymap cannot
/// describe (keys an input handles itself).
pub(crate) fn all_shortcuts(action: &dyn Action, cx: &App) -> String {
    let bindings = cx.key_bindings();
    let map = bindings.borrow();
    keys_for(&map, action.name(), Os::CURRENT).join(" · ")
}

/// Contextual menu hints must omit bindings shadowed in that content mode.
pub(crate) fn content_shortcuts(action: &dyn Action, editing: bool, cx: &App) -> String {
    let contexts = if editing {
        ["Reader", "ReaderSource", "Input"]
    } else {
        ["Reader", "ReaderRead", "TextView"]
    };
    let contexts: Vec<_> = contexts
        .iter()
        .filter_map(|s| gpui::KeyContext::parse(s).ok())
        .collect();
    let map = cx.key_bindings();
    let map = map.borrow();
    let mut shown = Vec::new();
    for binding in map.bindings_for_action(action).rev() {
        let (effective, _) = map.bindings_for_input(binding.keystrokes(), &contexts);
        if !effective
            .first()
            .is_some_and(|candidate| candidate.action().partial_eq(action))
        {
            continue;
        }
        let key = binding
            .keystrokes()
            .iter()
            .map(|key| Os::CURRENT.shortcut(&key.unparse()))
            .collect::<Vec<_>>()
            .join(" ");
        if !shown.contains(&key) {
            shown.push(key);
        }
    }
    shown.join(" · ")
}

pub(crate) fn hint(label: &str, action: &dyn Action, cx: &App) -> SharedString {
    match shortcut(action, cx) {
        Some(key) => format!("{label} {key}").into(),
        None => SharedString::from(label.to_owned()),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub group: Group,
    pub label: &'static str,
    pub keys: Vec<String>,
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

/// Case-insensitive match on the label, the group or the key text, so both
/// "trash" and "⌘N" (or "ctrl+n") find a row.
fn matches(row: &Row, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty()
        || row.label.to_lowercase().contains(&query)
        || row.group.title().to_lowercase().contains(&query)
        || row
            .keys
            .iter()
            .any(|key| key.to_lowercase().contains(&query))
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
        let palette = brand::palette(cx);
        let tokens = brand::reader_palette(cx);
        let query = self.shortcut_sheet.input.read(cx).value().to_string();
        let rows: Vec<Row> = rows(&cx.key_bindings().borrow(), Os::CURRENT)
            .into_iter()
            .filter(|row| matches(row, &query))
            .collect();
        let mut list = v_flex()
            .id("shortcut-sheet-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_2()
            .pb_2();
        let mut group = None;
        for (ix, row) in rows.iter().enumerate() {
            if group != Some(row.group) {
                group = Some(row.group);
                list = list.child(
                    div()
                        .px_2()
                        .pt_3()
                        .pb_1()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text_muted)
                        .child(row.group.title()),
                );
            }
            list = list.child(
                h_flex()
                    .id(("shortcut-sheet-row", ix))
                    .h(px(30.))
                    .flex_none()
                    .px_2()
                    .gap_3()
                    .rounded(px(6.))
                    .hover(|s| s.bg(tokens.hover))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(row.label),
                    )
                    .child(
                        h_flex().flex_none().gap_1().children(
                            row.keys
                                .iter()
                                .take(2)
                                .map(|key| key_cap(key.clone(), palette, tokens)),
                        ),
                    ),
            );
        }
        if rows.is_empty() {
            list = list.child(
                div()
                    .px_2()
                    .py_3()
                    .text_sm()
                    .text_color(palette.text_muted)
                    .child("No matching shortcuts"),
            );
        }
        div()
            .id("shortcut-sheet-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_prepaint(gpui_base::GlobalState::record_native_overlay)
            .flex()
            .justify_center()
            .pt(px(56.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.close_shortcut_sheet(window, cx)),
            )
            .child(
                v_flex()
                    .id("shortcut-sheet")
                    .debug_selector(|| "shortcut-sheet".into())
                    .key_context("ShortcutSheet")
                    .occlude()
                    .on_prepaint(gpui_base::GlobalState::record_native_overlay)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .w(px(520.))
                    .max_w_full()
                    .h(px(456.))
                    .rounded(px(12.))
                    .bg(palette.surface)
                    .text_color(palette.text)
                    .shadow_lg()
                    .child(
                        div()
                            .p_2()
                            .child(Input::new(&self.shortcut_sheet.input).cleanable(true)),
                    )
                    .child(list),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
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
    fn markdown_copy_shortcut_has_no_reader_or_toolkit_collision(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let keymap = reader_keymap(cx);
        let expected = KeyBinding::new(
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
        let node_key = KeyBinding::new("ctrl-shift-c", reader_code_file::CopyNode, None);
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
            let key = KeyBinding::new(chord, note_paste::PasteAsPlainText, None);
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
        const NOT_IN_READER: [&str; 1] = ["okilum_settings::CloseSettings"];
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

    /// The chord a default may not use, spelled out, or `None` when it is
    /// allowed. On Windows (Oleg, 2026-11-14) Ctrl+Alt is AltGr, which types
    /// characters with any key and with or without Shift, and Alt+Shift
    /// switches the input language. Elsewhere only Ctrl+Alt+letter is refused
    /// (#2813). `windows` is a parameter so both rules are tested on every OS.
    fn altgr_conflict(windows: bool, m: &gpui::Modifiers, key: &str) -> Option<String> {
        if windows {
            let ctrl_alt = m.control && m.alt;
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
            let stroke = gpui::Keystroke::parse(source).unwrap();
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
            "alt-shift-f",
            "alt-shift-1",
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
        // default may contain Ctrl+Alt, nor be Alt+Shift+key (Oleg,
        // 2026-11-14). macOS (⌥⌘) and Linux keep these six Ctrl+Alt+letter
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
            crate::ToggleBacklinks::name_for_type(),
            crate::reader_editor::format::Paragraph::name_for_type(),
            crate::reader_editor::FormatCode::name_for_type(),
            crate::reader_editor::ValidateCode::name_for_type(),
            crate::reader_editor::RepairCode::name_for_type(),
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
            assert_eq!(strokes, ["ctrl-shift-a"]);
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
            [Os::CURRENT.shortcut(crate::COPY_WITH_FORMATTING_KEY)]
        );
        assert_eq!(
            row("Copy as Jira").keys,
            [Os::CURRENT.shortcut(crate::COPY_AS_JIRA_KEY)]
        );
        assert_eq!(
            row("Paste as Markdown from Jira").keys,
            [Os::CURRENT.shortcut(crate::PASTE_FROM_JIRA_KEY)]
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
            assert_eq!(row("Back").keys, ["Alt+←", "Ctrl+["]);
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
                        .map(|binding| Os::CURRENT.shortcut(&binding.keystrokes()[0].unparse()));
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

    #[test]
    fn macos_hides_ctrl_aliases_of_cmd_shortcuts() {
        // Parsed on any host: `cmd` is the platform modifier everywhere.
        let keymap = gpui::Keymap::new(vec![
            KeyBinding::new("ctrl-shift-.", ToggleHiddenFiles, None),
            KeyBinding::new("cmd->", ToggleHiddenFiles, None),
            KeyBinding::new("cmd-k", QuickOpen, None),
            KeyBinding::new("ctrl-k", QuickOpen, None),
            KeyBinding::new("ctrl-down", ListNext, None),
            KeyBinding::new("j", ListNext, None),
        ]);
        let name = |action: &dyn Action| action.name();
        let mac = |action| keys_for(&keymap, name(action), Os::Mac);
        assert_eq!(mac(&ToggleHiddenFiles), ["⇧⌘."]);
        assert_eq!(mac(&QuickOpen), ["⌘K"]);
        // No ⌘ form exists, so ⌃↓ is the real shortcut and stays.
        assert_eq!(mac(&ListNext), ["J", "⌃↓"]);
        assert_eq!(
            keys_for(&keymap, name(&QuickOpen), Os::Linux),
            ["Ctrl+K", "Super+K"]
        );
        assert_eq!(mac_native("⌃⇧."), Some("⇧⌘.".into()));
        assert_eq!(mac_native("⌥⌘\\\\"), None);
        assert_eq!(mac_native("J"), None);
    }

    #[test]
    fn filter_matches_label_group_and_key() {
        let row = Row {
            group: Group::Notes,
            label: "Move to Trash",
            keys: vec!["Ctrl+Backspace".into()],
        };
        assert!(matches(&row, ""));
        assert!(matches(&row, "  trash "));
        assert!(matches(&row, "NOTES"));
        assert!(matches(&row, "ctrl+back"));
        assert!(!matches(&row, "search"));
    }

    #[gpui::test]
    fn shortcut_opens_filters_and_escape_closes_the_sheet(cx: &mut TestAppContext) {
        let fixture =
            std::env::temp_dir().join(format!("okilum-shortcuts-{}", uuid::Uuid::new_v4()));
        let root = fixture.join("vault");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("One.md"), "# One\n\nBody\n").unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            cx.set_global(reader_history::TestSessionDirectory(fixture.join("state")));
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("One.md".into()),
                        index_dir: Some(fixture.join("index")),
                        panel_settings_override: Some(fixture.join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |this, window, cx| {
            assert_eq!(
                this.pane.current_rel, "One.md",
                "loaded-note positive control"
            );
            this.focus_handle.focus(window, cx);
        });
        assert!(visual.debug_bounds("shortcut-sheet").is_none());
        let toggle = "secondary-/";
        visual.simulate_keystrokes(toggle);
        visual.run_until_parked();
        assert!(visual.debug_bounds("shortcut-sheet").is_some());
        reader.update_in(visual, |this, window, cx| {
            assert!(this.shortcut_sheet.open);
            assert!(this
                .shortcut_sheet
                .input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window));
        });
        visual.simulate_input("trash");
        visual.run_until_parked();
        reader.read_with(visual, |this, cx| {
            assert_eq!(this.shortcut_sheet.input.read(cx).value(), "trash");
        });
        // Escape clears a non-empty filter first, then closes (#483).
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        reader.read_with(visual, |this, cx| {
            assert!(this.shortcut_sheet.open);
            assert!(this.shortcut_sheet.input.read(cx).value().is_empty());
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        reader.read_with(visual, |this, _| assert!(!this.shortcut_sheet.open));
        assert!(visual.debug_bounds("shortcut-sheet").is_none());
        // The same chord closes the sheet from inside its filter field.
        visual.simulate_keystrokes(toggle);
        visual.run_until_parked();
        visual.simulate_keystrokes(toggle);
        visual.run_until_parked();
        reader.read_with(visual, |this, _| assert!(!this.shortcut_sheet.open));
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

        let copy_expected =
            KeyBinding::new(crate::COPY_AS_JIRA_KEY, reader_read_menu::CopyAsJira, None);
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

        let paste_expected =
            KeyBinding::new(crate::PASTE_FROM_JIRA_KEY, note_paste::PasteFromJira, None);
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
            let stroke = gpui::Keystroke::parse(chord).unwrap();
            assert!(
                altgr_conflict(false, &stroke.modifiers, &stroke.key).is_none(),
                "macOS/Linux must allow {chord}"
            );
        }
        for chord in ["alt-j", "alt-k"] {
            let stroke = gpui::Keystroke::parse(chord).unwrap();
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
}
