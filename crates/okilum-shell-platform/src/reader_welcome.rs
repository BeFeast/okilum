//! The start screen (#3208): a launcher with the actions on the left and a
//! filterable recents list on the right, a first-launch page when there is
//! nothing to list, and a stacked layout for narrow windows.
//!
//! Spec: the «Welcome screen: interaction spec (combined design)» comment on
//! BeFeast/okilum #3208. The data (which vaults, why one is unavailable)
//! lives in `reader_recent_vaults` and `reader_startup`; this module draws it
//! and handles the keyboard.
use crate::hooks::toast_error;
use crate::platform::labels::Os;
use crate::reader_untitled::{self, Listed};
use gpui::{prelude::FluentBuilder, *};
use gpui_component::{
    button::{Button, ButtonVariants},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    notification::Notification,
    v_flex, Icon, IconName, Sizable, TitleBar, WindowExt as _,
};
use okilum_shell_kit::brand;
use okilum_shell_kit::draft_types::DISCARD_LABEL;
use okilum_shell_kit::reader_recent_vaults::{Fix, Status, Unavailable};
use okilum_shell_kit::reader_ui_state;
pub use okilum_shell_kit::reader_welcome::compose;
use okilum_shell_kit::reader_welcome::{
    find_ci, hit, keep_hits, relative_time, text_width, ShownPath,
};
use okilum_shell_kit::vault_name;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The key context of the start screen: ⌘N, ⌘1–9 and the list keys are
/// bound here only, so nothing changes inside a vault window.
pub const CONTEXT: &str = "ReaderEntry";
const FILTER_CONTEXT: &str = "ReaderEntry > Input";

/// Below this window width the panes stack.
const NARROW: f32 = 640.;
/// The left pane of the wide layout.
const LEFT_PANE: f32 = 320.;
/// PageUp / PageDown move this many rows.
const PAGE: usize = 5;

actions!(
    reader_entry,
    [
        EntryNext,
        EntryPrevious,
        EntryFirst,
        EntryLast,
        EntryNewFile,
        EntryPageDown,
        EntryPageUp,
        EntryOpen,
        EntryEscape,
        EntryRemove,
        EntryFocusNext,
        EntryFocusPrevious,
    ]
);

/// ⌘1…⌘9 (Ctrl+1…9): open the nth visible row.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = reader_entry, no_json, no_register)]
pub struct OpenRecent(pub usize);

/// One row of the recents list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    /// An unsaved untitled draft: its file.
    Draft(PathBuf),
    Vault(PathBuf),
}

/// One action of the launcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Launch {
    OpenFolder,
    OpenFile,
    NewFile,
    NewVault,
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    Sync,
}

impl Launch {
    const ALL: &[Launch] = &[
        Launch::OpenFolder,
        Launch::OpenFile,
        Launch::NewFile,
        Launch::NewVault,
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        Launch::Sync,
    ];

    fn label(self) -> &'static str {
        match self {
            Launch::OpenFolder => "Open folder…",
            Launch::OpenFile => "Open file…",
            Launch::NewFile => "New file",
            Launch::NewVault => "New vault…",
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Launch::Sync => "Get notes from another computer",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Launch::OpenFolder => "Open a folder of notes as a vault",
            Launch::OpenFile => "Read or edit one file, without a vault",
            Launch::NewFile => "Start writing now, save it anywhere later",
            Launch::NewVault => "Make a new folder for your notes",
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Launch::Sync => "Pair with Okilum on your other computer",
        }
    }

    fn icon(self) -> Icon {
        match self {
            Launch::OpenFolder => Icon::new(IconName::FolderOpen),
            Launch::OpenFile => Icon::new(IconName::File),
            Launch::NewFile => Icon::default().path("icons/file-plus.svg"),
            Launch::NewVault => Icon::default().path("icons/folder-plus.svg"),
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            Launch::Sync => Icon::new(IconName::Network),
        }
    }
}

/// Host bridge implemented by the app crate's start-screen `Entry` entity.
pub trait WelcomeEntry: Sized + 'static {
    fn view(&self) -> &View;
    fn view_mut(&mut self) -> &mut View;

    fn roots(&self) -> &[PathBuf];
    fn drafts(&self) -> &[Listed];
    fn archived_drafts(&self) -> &[Listed];
    fn last_opened(&self, root: &Path) -> Option<u64>;
    fn default_root(&self) -> Option<&Path>;
    fn status(&self, root: &Path) -> Option<&Status>;
    fn unavailable(&self, root: &Path) -> Option<&Unavailable>;
    fn notice_text(&self) -> Option<&str>;
    fn directory(&self) -> Option<&Path>;
    fn first_launch(&self) -> bool;

    fn entry_window(cx: &App) -> Option<AnyWindowHandle>;
    fn version_line() -> String;
    fn header_height() -> f32;

    fn launch_shortcut(action: Launch, cx: &App) -> Option<String>;
    fn run_launch(action: Launch, window: &mut Window, cx: &mut App);
    fn dispatch_new_untitled(window: &mut Window, cx: &mut App);
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    fn show_sync_pairing(window: &mut Window, cx: &mut App);
    fn push_toast(
        notification: Notification,
        duration: Option<Duration>,
        window: &mut Window,
        cx: &mut App,
    );
    fn reveal_path(path: &Path, window: &mut Window, cx: &mut App);
    fn confirm_discard_from_start_screen(
        session: PathBuf,
        file: PathBuf,
        window: &mut Window,
        cx: &mut App,
    );
    fn archived_drafts_menu(button: Button, session: PathBuf, archived: &[Listed]) -> AnyElement;

    fn rows(&self, cx: &App) -> Vec<Row>;
    fn open_row(&mut self, row: Row, cx: &mut Context<Self>);
    fn try_again(&mut self, root: PathBuf, cx: &mut Context<Self>);
    fn locate(&mut self, root: PathBuf, cx: &mut Context<Self>);
    fn remove(&mut self, root: PathBuf, cx: &mut Context<Self>);
    fn undo_remove(&mut self, root: PathBuf, index: usize, cx: &mut Context<Self>);
    fn clear(&mut self, cx: &mut Context<Self>);
}

pub fn install(cx: &mut App) {
    let mut bindings = Vec::new();
    for context in [CONTEXT, FILTER_CONTEXT] {
        let context = Some(context);
        bindings.extend([
            gpui::key_binding("down", EntryNext, context),
            gpui::key_binding("up", EntryPrevious, context),
            gpui::key_binding("pagedown", EntryPageDown, context),
            gpui::key_binding("pageup", EntryPageUp, context),
            gpui::key_binding("enter", EntryOpen, context),
            gpui::key_binding("secondary-down", EntryOpen, context),
            gpui::key_binding("escape", EntryEscape, context),
            gpui::key_binding("tab", EntryFocusNext, context),
            gpui::key_binding("shift-tab", EntryFocusPrevious, context),
            gpui::key_binding("secondary-n", EntryNewFile, context),
        ]);
        for (ix, key) in [
            "secondary-1",
            "secondary-2",
            "secondary-3",
            "secondary-4",
            "secondary-5",
            "secondary-6",
            "secondary-7",
            "secondary-8",
            "secondary-9",
        ]
        .into_iter()
        .enumerate()
        {
            bindings.push(gpui::key_binding(key, OpenRecent(ix + 1), context));
        }
    }
    // Not in the filter field, where these keys edit the text.
    bindings.extend([
        gpui::key_binding("home", EntryFirst, Some(CONTEXT)),
        gpui::key_binding("end", EntryLast, Some(CONTEXT)),
        #[cfg(target_os = "macos")]
        gpui::key_binding("cmd-backspace", EntryRemove, Some(CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        gpui::key_binding("delete", EntryRemove, Some(CONTEXT)),
    ]);
    cx.bind_keys(bindings);
}

/// The start screen's view state: focus, filter, selection.
pub struct View {
    list_focus: FocusHandle,
    actions_focus: FocusHandle,
    filter: Entity<InputState>,
    pub query: String,
    filter_focused: bool,
    /// The selected row among the visible rows.
    pub selected: usize,
    /// The selected action while the action list has focus.
    action: usize,
    pub show_all: bool,
    confirm_clear: bool,
    /// ⌘ (Ctrl) held for 500 ms: rows show their number instead of a time.
    numbers: bool,
    modifier_generation: u64,
    pub opening: Option<Row>,
    opening_spinner: bool,
    /// Try again found the volume still missing: its row says so briefly.
    still: Option<PathBuf>,
    /// The keyboard was used last: focus rings show.
    keyboard: bool,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl View {
    pub fn new<E: WelcomeEntry>(window: &mut Window, cx: &mut Context<E>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter recent vaults"));
        let subscription = cx.subscribe_in(
            &filter,
            window,
            |entry: &mut E, input, event, window, cx| match event {
                InputEvent::Change => {
                    let query = input.read(cx).value().to_string();
                    set_query(entry, query, cx);
                }
                InputEvent::PressEnter { .. } => open_selected(entry, window, cx),
                InputEvent::Focus => {
                    entry.view_mut().filter_focused = true;
                    cx.notify();
                }
                InputEvent::Blur => {
                    entry.view_mut().filter_focused = false;
                    cx.notify();
                }
            },
        );
        Self {
            list_focus: cx.focus_handle(),
            actions_focus: cx.focus_handle(),
            filter,
            query: String::new(),
            filter_focused: false,
            selected: 0,
            action: 0,
            show_all: false,
            confirm_clear: false,
            numbers: false,
            modifier_generation: 0,
            opening: None,
            opening_spinner: false,
            still: None,
            keyboard: false,
            scroll: ScrollHandle::new(),
            _subscriptions: vec![subscription],
        }
    }

    /// The recents list has focus, or the first-launch actions when there is
    /// nothing to list.
    pub fn focus_initial(&self, first_launch: bool, window: &mut Window, cx: &mut App) {
        if first_launch {
            self.actions_focus.focus(window, cx);
        } else {
            self.list_focus.focus(window, cx);
        }
    }

    /// Keep a subscription alive as long as the start screen.
    pub fn keep(&mut self, subscription: Subscription) {
        self._subscriptions.push(subscription);
    }

    pub fn clamp_selection(&mut self, rows: usize) {
        self.selected = self.selected.min(rows.saturating_sub(1));
    }

    pub fn cleared(&mut self) {
        self.confirm_clear = false;
        self.selected = 0;
        self.show_all = false;
    }

    /// Opening runs off the UI thread; after 300 ms the row shows a spinner.
    pub fn start_opening<E: WelcomeEntry>(&mut self, row: Row, cx: &mut Context<E>) {
        self.opening = Some(row.clone());
        self.opening_spinner = false;
        cx.spawn(async move |entry, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let _ = entry.update(cx, |entry, cx| {
                if entry.view().opening.as_ref() == Some(&row) {
                    entry.view_mut().opening_spinner = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn still_unavailable<E: WelcomeEntry>(&mut self, root: PathBuf, cx: &mut Context<E>) {
        self.still = Some(root.clone());
        cx.spawn(async move |entry, cx| {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let _ = entry.update(cx, |entry, cx| {
                if entry.view().still.as_ref() == Some(&root) {
                    entry.view_mut().still = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// A vault left the list: a 6 s toast offers Undo.
    pub fn removed<E: WelcomeEntry>(&mut self, root: PathBuf, index: usize, cx: &mut Context<E>) {
        let name = vault_name::shown(&root, cx);
        let Some(window) = E::entry_window(cx) else {
            return;
        };
        let entry = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, cx| {
                let notification = Notification::new()
                    .message(format!("Removed “{name}” from the list"))
                    .action(move |_, _, _| {
                        let entry = entry.clone();
                        let root = root.clone();
                        Button::new("startup-undo-remove")
                            .small()
                            .label("Undo")
                            .on_click(move |_, _, cx| {
                                let _ = entry.update(cx, |entry, cx| {
                                    entry.undo_remove(root.clone(), index, cx)
                                });
                            })
                    });
                E::push_toast(notification, Some(Duration::from_secs(6)), window, cx);
            });
        });
    }
}

/// Non-publishing visual QA (#3208): `OKILUM_WELCOME_HARNESS` puts the
/// start screen into a state for a screenshot without input automation.
/// Parts separated by `;`: `query=<text>`, `selected=<n>`, `numbers`,
/// `show_all`, `confirm_clear`, `keyboard`.
pub fn apply_harness<E: WelcomeEntry>(entry: &mut E, window: &mut Window, cx: &mut Context<E>) {
    let Ok(spec) = std::env::var("OKILUM_WELCOME_HARNESS") else {
        return;
    };
    for part in spec.split(';').map(str::trim) {
        match part.split_once('=') {
            Some(("query", text)) => {
                entry
                    .view()
                    .filter
                    .update(cx, |input, cx| input.set_value(text.to_owned(), window, cx));
                entry.view_mut().query = text.to_owned();
                entry.view_mut().selected = 0;
            }
            Some(("selected", number)) => {
                if let Ok(number) = number.parse() {
                    entry.view_mut().selected = number;
                }
            }
            None if part == "numbers" => entry.view_mut().numbers = true,
            None if part == "show_all" => entry.view_mut().show_all = true,
            None if part == "confirm_clear" => entry.view_mut().confirm_clear = true,
            None if part == "keyboard" => entry.view_mut().keyboard = true,
            _ => {}
        }
    }
}

/// The rows on screen: drafts first, then vaults; filtered by the query (all
/// matches), else capped unless Show all.
pub fn visible_rows<E: WelcomeEntry>(entry: &E, cx: &App) -> Vec<Row> {
    let drafts = entry.drafts();
    let roots = entry.roots();
    let query = entry.view().query.trim();
    if query.is_empty() {
        let (shown_drafts, shown_vaults, _) =
            compose(drafts.len(), roots.len(), entry.view().show_all);
        return drafts
            .iter()
            .take(shown_drafts)
            .map(|draft| Row::Draft(draft.file.clone()))
            .chain(
                roots
                    .iter()
                    .take(shown_vaults)
                    .map(|root| Row::Vault(root.clone())),
            )
            .collect();
    }
    let home = reader_untitled::home();
    let hits = drafts
        .iter()
        .filter_map(|draft| {
            hit(query, &draft.label, "").map(|hit| (Row::Draft(draft.file.clone()), hit))
        })
        .chain(roots.iter().filter_map(|root| {
            let path = ShownPath::of(root, home.as_deref()).full();
            hit(query, &vault_name::shown(root, cx), &path)
                .map(|hit| (Row::Vault(root.clone()), hit))
        }))
        .collect();
    keep_hits(hits)
}

/// The modifier key as rows and hints spell it.
fn secondary_label() -> &'static str {
    if matches!(Os::CURRENT, Os::Mac) {
        "⌘"
    } else {
        "Ctrl+"
    }
}

/// What a row shows, worked out before its element is built.
struct Shown {
    row: Row,
    name: String,
    name_hit: Option<Range<usize>>,
    second: String,
    second_hit: Option<Range<usize>>,
    tooltip: String,
    time: Option<String>,
    status: Option<Status>,
    color: Option<Hsla>,
    default: bool,
}

pub fn set_query<E: WelcomeEntry>(entry: &mut E, query: String, cx: &mut Context<E>) {
    if query != entry.view().query {
        let view = entry.view_mut();
        view.query = query;
        view.selected = 0;
        view.confirm_clear = false;
        cx.notify();
    }
}

fn clear_query<E: WelcomeEntry>(entry: &mut E, window: &mut Window, cx: &mut Context<E>) {
    entry
        .view()
        .filter
        .update(cx, |input, cx| input.set_value("", window, cx));
    set_query(entry, String::new(), cx);
}

fn open_selected<E: WelcomeEntry>(entry: &mut E, window: &mut Window, cx: &mut Context<E>) {
    if let Some(row) = entry.rows(cx).get(entry.view().selected).cloned() {
        activate(entry, row, window, cx);
    }
}

/// ⌘n: the nth visible row, so it also works on a filtered list.
pub fn open_nth<E: WelcomeEntry>(
    entry: &mut E,
    number: usize,
    window: &mut Window,
    cx: &mut Context<E>,
) {
    let Some(index) = number.checked_sub(1) else {
        return;
    };
    if let Some(row) = entry.rows(cx).get(index).cloned() {
        entry.view_mut().selected = index;
        activate(entry, row, window, cx);
    }
}

/// Click or Enter on a row: open it; an unavailable vault runs its fix
/// (Couldn't open tries again).
fn activate<E: WelcomeEntry>(entry: &mut E, row: Row, window: &mut Window, cx: &mut Context<E>) {
    if let Row::Vault(root) = &row {
        if let Some(reason) = entry.unavailable(root) {
            let fix = match reason.action() {
                Fix::Details => None,
                fix => Some(fix),
            };
            if let Some(fix) = fix {
                run_fix(entry, root.clone(), fix, window, cx);
                return;
            }
        }
    }
    entry.open_row(row, cx);
}

fn run_fix<E: WelcomeEntry>(
    entry: &mut E,
    root: PathBuf,
    fix: Fix,
    window: &mut Window,
    cx: &mut Context<E>,
) {
    match fix {
        Fix::TryAgain => entry.try_again(root, cx),
        Fix::Locate | Fix::AllowAccess => entry.locate(root, cx),
        Fix::Details => {
            if let Some(reason) = entry.status(&root).and_then(Status::reason) {
                toast_error(
                    format!("{}\n{reason}", okilum_core::vault::display_path(&root)),
                    window,
                    cx,
                );
            }
        }
    }
}

fn remove_selected<E: WelcomeEntry>(entry: &mut E, window: &mut Window, cx: &mut Context<E>) {
    if window.has_active_dialog(cx) {
        return;
    }
    match entry.rows(cx).get(entry.view().selected).cloned() {
        Some(Row::Vault(root)) => entry.remove(root, cx),
        Some(Row::Draft(file)) => confirm_discard(entry, file, window, cx),
        None => {}
    }
}

pub fn confirm_discard<E: WelcomeEntry>(
    entry: &mut E,
    file: PathBuf,
    window: &mut Window,
    cx: &mut Context<E>,
) {
    let Some(session) = entry.directory().map(Path::to_path_buf) else {
        toast_error(
            "Cannot discard draft: missing application state folder.".to_owned(),
            window,
            cx,
        );
        return;
    };
    E::confirm_discard_from_start_screen(session, file, window, cx);
}

fn list_focused<E: WelcomeEntry>(entry: &E, window: &Window) -> bool {
    entry.view().list_focus.is_focused(window)
}

fn move_selection<E: WelcomeEntry>(
    entry: &mut E,
    to: impl FnOnce(usize, usize) -> usize,
    window: &mut Window,
    cx: &mut Context<E>,
) {
    entry.view_mut().keyboard = true;
    if entry.view().actions_focus.is_focused(window) {
        let count = Launch::ALL.len();
        let next = to(entry.view().action, count).min(count - 1);
        entry.view_mut().action = next;
    } else {
        let rows = entry.rows(cx);
        let count = rows.len();
        if count == 0 {
            return;
        }
        let next = to(entry.view().selected, count).min(count - 1);
        entry.view_mut().selected = next;
        let has_drafts = rows.iter().any(|row| matches!(row, Row::Draft(_)));
        let in_vaults = matches!(rows.get(next), Some(Row::Vault(_)));
        let heading_offset = usize::from(has_drafts) + usize::from(in_vaults);
        entry.view().scroll.scroll_to_item(next + heading_offset);
    }
    cx.notify();
}

fn focus_step<E: WelcomeEntry>(
    entry: &mut E,
    forward: bool,
    window: &mut Window,
    cx: &mut Context<E>,
) {
    entry.view_mut().keyboard = true;
    let first_launch = entry.first_launch();
    // Action list → filter field → recents list.
    let current = if entry.view().actions_focus.is_focused(window) {
        0
    } else if entry.view().filter_focused {
        1
    } else {
        2
    };
    let next = if first_launch {
        0
    } else if forward {
        (current + 1) % 3
    } else {
        (current + 2) % 3
    };
    match next {
        0 => entry.view().actions_focus.focus(window, cx),
        1 => entry
            .view()
            .filter
            .update(cx, |input, cx| input.focus(window, cx)),
        _ => entry.view().list_focus.focus(window, cx),
    }
    cx.notify();
}

/// A printable key typed in the action or recents list goes into the
/// filter field.
fn type_to_filter<E: WelcomeEntry>(
    entry: &mut E,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<E>,
) {
    if entry.view().filter_focused || entry.first_launch() || window.has_active_dialog(cx) {
        return;
    }
    let keystroke = &event.keystroke;
    let modifiers = keystroke.modifiers;
    if modifiers.control || modifiers.platform || modifiers.alt || modifiers.function {
        return;
    }
    let Some(typed) = keystroke.key_char.as_deref() else {
        return;
    };
    if typed.is_empty() || typed.chars().any(char::is_control) || typed.trim().is_empty() {
        return;
    }
    let query = format!("{}{typed}", entry.view().query);
    entry.view().filter.update(cx, |input, cx| {
        input.set_value(query.clone(), window, cx);
        input.focus(window, cx);
    });
    set_query(entry, query, cx);
    cx.stop_propagation();
}

fn modifiers_changed<E: WelcomeEntry>(
    entry: &mut E,
    event: &ModifiersChangedEvent,
    cx: &mut Context<E>,
) {
    let modifiers = event.modifiers;
    entry.view_mut().modifier_generation += 1;
    let held = modifiers.secondary(cx) && !modifiers.shift && !modifiers.alt;
    if !held {
        if entry.view().numbers {
            entry.view_mut().numbers = false;
            cx.notify();
        }
        return;
    }
    let generation = entry.view().modifier_generation;
    cx.spawn(async move |entry, cx| {
        cx.background_executor()
            .timer(Duration::from_millis(500))
            .await;
        let _ = entry.update(cx, |entry, cx| {
            if entry.view().modifier_generation == generation {
                entry.view_mut().numbers = true;
                cx.notify();
            }
        });
    })
    .detach();
}

fn shown_rows<E: WelcomeEntry>(
    entry: &E,
    rows: &[Row],
    path_width: f32,
    window: &Window,
    cx: &App,
) -> Vec<Shown> {
    let home = reader_untitled::home();
    let now = chrono::Local::now();
    let query = entry.view().query.trim();
    rows.iter()
        .map(|row| match row {
            Row::Draft(file) => {
                let draft = entry.drafts().iter().find(|draft| &draft.file == file);
                let name = draft.map_or_else(
                    || reader_untitled::default_label(file.parent().unwrap_or(file)),
                    |draft| draft.label.clone(),
                );
                Shown {
                    row: row.clone(),
                    name_hit: find_ci(&name, query),
                    name,
                    second: "Unsaved draft · not in a folder yet".into(),
                    second_hit: None,
                    tooltip: "Unsaved draft".into(),
                    time: draft.map(|draft| relative_time(draft.modified, now)),
                    status: None,
                    color: None,
                    default: false,
                }
            }
            Row::Vault(root) => {
                let name = vault_name::shown(root, cx);
                let status = entry.status(root).cloned();
                let path = ShownPath::of(root, home.as_deref());
                let keep = path.segment_with(query);
                let read_only = status.as_ref().is_some_and(Status::read_only);
                let prefix = if read_only { "Read-only · " } else { "" };
                let fits = |text: &str| {
                    text_width(
                        &format!("{prefix}{text}"),
                        px(12.),
                        FontWeight::NORMAL,
                        window,
                    ) <= path_width
                };
                let shortened = path.shortened(keep, fits);
                let second = match status.as_ref().and_then(Status::reason) {
                    Some(_) if entry.view().still.as_ref() == Some(root) => {
                        "Still not connected".to_owned()
                    }
                    Some(reason) => reason,
                    None => format!("{prefix}{shortened}"),
                };
                let second_hit = status
                    .as_ref()
                    .and_then(Status::unavailable)
                    .is_none()
                    .then(|| find_ci(&second, query))
                    .flatten();
                Shown {
                    row: row.clone(),
                    name_hit: find_ci(&name, query),
                    name,
                    second,
                    second_hit,
                    tooltip: vault_name::path_tooltip(root),
                    time: entry.last_opened(root).map(|at| relative_time(at, now)),
                    status,
                    color: reader_ui_state::vault_color(root, cx).map(|color| color.color(cx)),
                    default: entry.default_root() == Some(root.as_path()),
                }
            }
        })
        .collect()
}

pub fn render_entry<E: WelcomeEntry>(
    entry: &mut E,
    window: &mut Window,
    cx: &mut Context<E>,
) -> impl IntoElement {
    let p = brand::palette(cx);
    let viewport = f32::from(window.viewport_size().width);
    let narrow = viewport < NARROW;
    let body = if entry.first_launch() {
        first_launch_page(entry, cx)
    } else if narrow {
        v_flex()
            .id("startup-narrow")
            .size_full()
            .overflow_y_scroll()
            .bg(p.sidebar)
            .child(left_pane(entry, true, window, cx))
            .child(recents_pane(entry, true, viewport, window, cx))
            .into_any_element()
    } else {
        h_flex()
            .size_full()
            .child(left_pane(entry, false, window, cx))
            .child(recents_pane(
                entry,
                false,
                viewport - LEFT_PANE - 1.,
                window,
                cx,
            ))
            .into_any_element()
    };
    div()
        .id("startup-entry")
        .key_context(CONTEXT)
        .relative()
        .size_full()
        .bg(p.canvas)
        .text_color(p.text)
        .on_action(cx.listener(|this, _: &EntryNext, window, cx| {
            move_selection(this, |at, _| at + 1, window, cx)
        }))
        .on_action(cx.listener(|this, _: &EntryPrevious, window, cx| {
            move_selection(this, |at, _| at.saturating_sub(1), window, cx)
        }))
        .on_action(cx.listener(|this, _: &EntryFirst, window, cx| {
            move_selection(this, |_, _| 0, window, cx)
        }))
        .on_action(cx.listener(|this, _: &EntryLast, window, cx| {
            move_selection(this, |_, count| count.saturating_sub(1), window, cx)
        }))
        .on_action(cx.listener(|this, _: &EntryPageDown, window, cx| {
            move_selection(this, |at, _| at + PAGE, window, cx)
        }))
        .on_action(cx.listener(|this, _: &EntryPageUp, window, cx| {
            move_selection(this, |at, _| at.saturating_sub(PAGE), window, cx)
        }))
        .on_action(cx.listener(|this, _: &EntryOpen, window, cx| {
            this.view_mut().keyboard = true;
            if this.view().actions_focus.is_focused(window) || this.first_launch() {
                let action = Launch::ALL[this.view().action.min(Launch::ALL.len() - 1)];
                E::run_launch(action, window, cx);
            } else {
                open_selected(this, window, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &EntryEscape, window, cx| {
            if !this.view().query.is_empty() {
                clear_query(this, window, cx);
            } else if this.view().filter_focused {
                this.view().list_focus.focus(window, cx);
                cx.notify();
            } else if this.view().confirm_clear {
                this.view_mut().confirm_clear = false;
                cx.notify();
            }
        }))
        .on_action(cx.listener(|this, _: &EntryRemove, window, cx| {
            if list_focused(this, window) {
                remove_selected(this, window, cx);
            }
        }))
        .on_action(
            cx.listener(|this, _: &EntryFocusNext, window, cx| focus_step(this, true, window, cx)),
        )
        .on_action(cx.listener(|this, _: &EntryFocusPrevious, window, cx| {
            focus_step(this, false, window, cx)
        }))
        .on_action(
            cx.listener(|this, action: &OpenRecent, window, cx| {
                open_nth(this, action.0, window, cx)
            }),
        )
        .on_action(cx.listener(|_, _: &EntryNewFile, window, cx| {
            E::dispatch_new_untitled(window, cx);
        }))
        .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            type_to_filter(this, event, window, cx)
        }))
        .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
            modifiers_changed(this, event, cx)
        }))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, _| this.view_mut().keyboard = false),
        )
        .child(body)
        // The transparent title strip: traffic lights on macOS, caption
        // buttons on Windows, toolkit controls with Linux CSD.
        .child(
            div().absolute().top_0().left_0().right_0().child(
                TitleBar::new()
                    .h(px(E::header_height()))
                    .bg(transparent_black())
                    .border_color(transparent_black())
                    .when(window.is_fullscreen(), |bar| bar.pl(px(10.))),
            ),
        )
}

fn left_pane<E: WelcomeEntry>(
    entry: &mut E,
    narrow: bool,
    window: &mut Window,
    cx: &mut Context<E>,
) -> AnyElement {
    let p = brand::palette(cx);
    let faint = brand::reader_palette(cx).text_faint;
    let header = if narrow {
        h_flex()
            .gap_2()
            .min_w_0()
            .child(brand::logo(30., cx))
            .child(
                div()
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Okilum"),
            )
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(12.))
                    .text_color(faint)
                    .child(E::version_line()),
            )
            .into_any_element()
    } else {
        v_flex()
            .gap_1()
            .child(brand::logo(46., cx))
            .child(
                div()
                    .pt_2()
                    .text_size(px(22.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Okilum"),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(faint)
                    .child(E::version_line()),
            )
            .into_any_element()
    };
    let actions_focused = entry.view().actions_focus.is_focused(window);
    let mut list = v_flex()
        .id("startup-actions")
        .track_focus(&entry.view().actions_focus)
        .gap_0p5();
    for (index, action) in Launch::ALL.iter().copied().enumerate() {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            if action == Launch::Sync {
                list = list.child(div().my_2().h(px(1.)).bg(p.border_subtle));
            }
        }
        let selected = actions_focused && entry.view().keyboard && entry.view().action == index;
        list = list.child(action_row::<E>(index, action, narrow, selected, cx));
    }
    v_flex()
        .when(!narrow, |pane| pane.w(px(LEFT_PANE)).flex_none().h_full())
        .when(narrow, |pane| pane.w_full())
        .bg(p.canvas)
        .px_4()
        .pt(px(E::header_height() + if narrow { 0. } else { 12. }))
        .pb_4()
        .gap(px(if narrow { 12. } else { 20. }))
        .child(header)
        .child(list)
        .when(!narrow, |pane| {
            pane.child(div().flex_1()).child(
                div()
                    .text_size(px(12.))
                    .text_color(faint)
                    .child("A vault is a folder of Markdown files."),
            )
        })
        .into_any_element()
}

fn action_row<E: WelcomeEntry>(
    index: usize,
    action: Launch,
    compact: bool,
    selected: bool,
    cx: &mut Context<E>,
) -> AnyElement {
    let p = brand::palette(cx);
    let r = brand::reader_palette(cx);
    let primary = action == Launch::OpenFolder;
    let tile = if compact { 28. } else { 34. };
    let shortcut = E::launch_shortcut(action, cx);
    h_flex()
        .id(("startup-action", index))
        .debug_selector(move || format!("startup-action-{index}"))
        .w_full()
        .min_w_0()
        .h(px(if compact { 40. } else { 50. }))
        .px_2()
        .gap_3()
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|row| row.bg(r.hover))
        .when(selected, |row| {
            row.bg(p.selected).border_2().border_color(p.focus)
        })
        .on_click(move |_, window, cx| E::run_launch(action, window, cx))
        .when_some(shortcut.clone(), |row, shortcut| {
            row.tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(shortcut.clone()).build(window, cx)
            })
        })
        .child(
            div()
                .flex_none()
                .size(px(tile))
                .rounded(px(8.))
                .bg(if primary { p.accent } else { p.tile })
                .flex()
                .items_center()
                .justify_center()
                .child(action.icon().size_4().text_color(if primary {
                    p.on_accent
                } else {
                    p.accent
                })),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .child(action.label()),
                )
                .when(!compact, |text| {
                    text.child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.))
                            .text_color(p.text_muted)
                            .child(action.description()),
                    )
                }),
        )
        .children(shortcut.map(|shortcut| {
            div()
                .flex_none()
                .text_size(px(12.))
                .text_color(r.text_faint)
                .child(shortcut)
        }))
        .into_any_element()
}

fn recents_pane<E: WelcomeEntry>(
    entry: &mut E,
    narrow: bool,
    width: f32,
    window: &mut Window,
    cx: &mut Context<E>,
) -> AnyElement {
    let p = brand::palette(cx);
    let faint = brand::reader_palette(cx).text_faint;
    let rows = entry.rows(cx);
    entry.view_mut().clamp_selection(rows.len());
    let show_time = width >= 300.;
    // List and row padding, icon, gaps and the trailing slot.
    let path_width = (width - 16. - 24. - 16. - 24. - if show_time { 84. } else { 8. }).max(60.);
    let shown = shown_rows(entry, &rows, path_width, window, cx);
    let list_focused = list_focused(entry, window);
    let mut list = div()
        .id("startup-recents")
        .track_focus(&entry.view().list_focus)
        .w_full()
        .px_2()
        .when(!narrow, |list| {
            list.flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&entry.view().scroll)
        });
    let entity = cx.entity().downgrade();
    let mut saw_draft_heading = false;
    let mut saw_vault_heading = false;
    let section_heading = |selector: &'static str, label: &'static str, top_pad: bool| {
        div()
            .debug_selector(move || selector.into())
            .px_3()
            .when(top_pad, |el| el.pt_2())
            .pb_1()
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(p.text_muted)
            .child(label)
    };
    for (index, item) in shown.into_iter().enumerate() {
        match &item.row {
            Row::Draft(_) if !saw_draft_heading => {
                saw_draft_heading = true;
                list = list.child(section_heading("startup-section-drafts", "Drafts", false));
            }
            Row::Vault(_) if !saw_vault_heading => {
                saw_vault_heading = true;
                list = list.child(section_heading(
                    "startup-section-vaults",
                    "Recent vaults",
                    saw_draft_heading,
                ));
            }
            _ => {}
        }
        let selected = index == entry.view().selected;
        list = list.child(recent_row(
            entry,
            index,
            item,
            selected,
            selected && list_focused && entry.view().keyboard,
            show_time,
            entity.clone(),
            cx,
        ));
    }
    let query = entry.view().query.trim().to_owned();
    let (_, _, waiting) = compose(
        entry.drafts().len(),
        entry.roots().len(),
        entry.view().show_all,
    );
    if query.is_empty() && waiting > 0 {
        let total = entry.drafts().len() + entry.roots().len();
        list = list.child(
            div().px_3().py_2().child(
                Button::new("startup-show-all")
                    .ghost()
                    .xsmall()
                    .label(format!("Show all ({total})"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.view_mut().show_all = true;
                        cx.notify();
                    })),
            ),
        );
    }
    if !query.is_empty() && rows.is_empty() {
        list = list.child(
            div()
                .px_3()
                .py_4()
                .text_size(px(13.))
                .text_color(p.text_muted)
                .child(format!("No recent vault matches “{query}”")),
        );
    }
    let filter = div().px_3().pb_2().child(
        Input::new(&entry.view().filter)
            .small()
            .prefix(Icon::new(IconName::Search).size_3p5().text_color(faint))
            .when(
                entry.view().query.is_empty() && !entry.view().filter_focused,
                |input| {
                    input.suffix(
                        div()
                            .text_size(px(11.))
                            .text_color(faint)
                            .child("type to filter"),
                    )
                },
            ),
    );
    let archived_session = entry
        .directory()
        .filter(|_| !entry.archived_drafts().is_empty())
        .map(Path::to_path_buf);
    v_flex()
        .when(!narrow, |pane| {
            pane.flex_1()
                .min_w_0()
                .h_full()
                .border_l_1()
                .border_color(p.border_subtle)
                .pt(px(E::header_height()))
        })
        .when(narrow, |pane| {
            pane.w_full()
                .pt_2()
                .border_t_1()
                .border_color(p.border_subtle)
        })
        .bg(p.sidebar)
        .child(filter)
        .when_some(archived_session, |pane, session| {
            pane.child(div().px_3().pb_2().child(E::archived_drafts_menu(
                Button::new("startup-archived-drafts").small().ghost(),
                session,
                entry.archived_drafts(),
            )))
        })
        .children(entry.notice_text().map(|text| {
            div()
                .px_4()
                .pb_2()
                .text_size(px(12.))
                .text_color(p.text_muted)
                .child(text.to_owned())
        }))
        .child(list)
        .child(footer(
            entry,
            width,
            rows.iter()
                .filter(|row| matches!(row, Row::Vault(_)))
                .count(),
            cx,
        ))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn recent_row<E: WelcomeEntry>(
    entry: &E,
    index: usize,
    item: Shown,
    selected: bool,
    ring: bool,
    show_time: bool,
    entity: WeakEntity<E>,
    cx: &mut Context<E>,
) -> AnyElement {
    let p = brand::palette(cx);
    let r = brand::reader_palette(cx);
    let unavailable = item.status.as_ref().and_then(Status::unavailable).cloned();
    let read_only = item.status.as_ref().is_some_and(Status::read_only);
    let on = |color: Hsla| if selected { p.on_accent } else { color };
    let group: SharedString = format!("startup-row-{index}").into();
    let icon = match (&item.row, &unavailable) {
        (Row::Draft(_), _) => Icon::new(IconName::FileText),
        (_, Some(Unavailable::VolumeMissing { .. } | Unavailable::NotResponding)) => {
            Icon::new(IconName::HardDrive)
        }
        (_, Some(Unavailable::NoAccess { .. })) => Icon::default().path("icons/lock.svg"),
        (_, Some(Unavailable::Missing | Unavailable::NotAFolder)) => {
            Icon::new(IconName::FolderClosed)
        }
        (_, Some(Unavailable::CantOpen(_))) => Icon::new(IconName::TriangleAlert),
        (_, None) => Icon::new(IconName::Folder),
    };
    let icon_color = if unavailable.is_some() {
        on(p.text_muted)
    } else {
        on(item.color.unwrap_or(p.text_muted))
    };
    let highlight = |text: String, hit: Option<Range<usize>>| {
        let mut styled = StyledText::new(text);
        if let Some(range) = hit {
            styled = styled.with_highlights([(
                range,
                HighlightStyle {
                    color: Some(if selected { p.on_accent } else { p.link }),
                    font_weight: Some(FontWeight::SEMIBOLD),
                    underline: selected.then(|| UnderlineStyle {
                        thickness: px(1.),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )]);
        }
        styled
    };
    let tag = |text: &'static str| {
        div()
            .flex_none()
            .px_1p5()
            .rounded(px(4.))
            .bg(if selected {
                p.on_accent.opacity(0.22)
            } else {
                p.tile
            })
            .text_size(px(11.))
            .text_color(on(p.text_muted))
            .child(text)
    };
    let name_line = h_flex()
        .gap_1p5()
        .min_w_0()
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(13.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if unavailable.is_some() {
                    on(p.text_muted)
                } else {
                    on(p.text)
                })
                .child(highlight(item.name.clone(), item.name_hit.clone())),
        )
        .when(read_only, |line| {
            line.child(
                Icon::default()
                    .path("icons/lock.svg")
                    .size_3()
                    .text_color(on(p.text_muted)),
            )
        })
        .when(matches!(item.row, Row::Draft(_)), |line| {
            line.child(tag("Unsaved"))
        })
        .when(item.default, |line| line.child(tag("Default")));
    let second = div()
        .min_w_0()
        .overflow_hidden()
        .text_size(px(12.))
        .text_color(if unavailable.is_some() {
            on(p.warning)
        } else {
            on(p.text_muted)
        })
        .when(unavailable.is_none(), |line| {
            line.whitespace_nowrap().text_ellipsis_middle()
        })
        .child(highlight(item.second.clone(), item.second_hit.clone()));
    let row_for_menu = item.row.clone();
    let menu_entity = entity.clone();
    let available = unavailable.is_none();
    let menu_button = Button::new(("startup-row-menu", index))
        .ghost()
        .xsmall()
        .icon(IconName::Ellipsis)
        .tooltip("More")
        .dropdown_menu(move |menu, _, _| {
            row_menu(menu, menu_entity.clone(), row_for_menu.clone(), available)
        });
    let trailing = if let Some(reason) = &unavailable {
        let fix = reason.action();
        let root = match &item.row {
            Row::Vault(root) => Some(root.clone()),
            Row::Draft(_) => None,
        };
        let fix_entity = entity.clone();
        h_flex()
            .flex_none()
            .gap_1()
            .child(
                Button::new(("startup-fix", index))
                    .xsmall()
                    .label(fix.label())
                    .on_click(move |_, window, cx| {
                        if let Some(root) = root.clone() {
                            let _ = fix_entity
                                .update(cx, |entry, cx| run_fix(entry, root, fix, window, cx));
                        }
                    }),
            )
            .child(
                div()
                    .invisible()
                    .group_hover(group.clone(), |slot| slot.visible())
                    .child(menu_button),
            )
            .into_any_element()
    } else {
        let label = if entry.view().numbers && index < 9 {
            Some(format!("{}{}", secondary_label(), index + 1))
        } else {
            item.time.clone().filter(|_| show_time)
        };
        let opening =
            entry.view().opening.as_ref() == Some(&item.row) && entry.view().opening_spinner;
        div()
            .flex_none()
            .relative()
            .min_w(px(28.))
            .h_full()
            .flex()
            .items_center()
            .justify_end()
            .child(
                div()
                    .group_hover(group.clone(), |slot| slot.invisible())
                    .text_size(px(11.5))
                    .text_color(on(r.text_faint))
                    .whitespace_nowrap()
                    .map(|slot| {
                        if opening {
                            slot.child(
                                h_flex()
                                    .gap_1()
                                    .child(Icon::new(IconName::LoaderCircle).size_3())
                                    .child("Opening…"),
                            )
                        } else {
                            slot.children(label)
                        }
                    }),
            )
            .child(
                div()
                    .absolute()
                    .right_0()
                    .invisible()
                    .group_hover(group.clone(), |slot| slot.visible())
                    .child(menu_button),
            )
            .into_any_element()
    };
    let open_row = item.row.clone();
    let menu_row = item.row.clone();
    let menu_entity = entity.clone();
    let tooltip = item.tooltip.clone();
    h_flex()
        .id(("startup-recent", index))
        .debug_selector(move || format!("startup-recent-{index}"))
        .group(group)
        .w_full()
        .min_w_0()
        .min_h(px(48.))
        .px_3()
        .py_1()
        .gap_3()
        .rounded(px(8.))
        .cursor_pointer()
        .when(selected, |row| row.bg(p.accent))
        .when(!selected, |row| row.hover(|row| row.bg(r.hover)))
        .when(ring, |row| row.border_2().border_color(p.focus))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.view_mut().selected = index;
            activate(this, open_row.clone(), window, cx);
        }))
        .tooltip(move |window, cx| {
            gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
        })
        .context_menu(move |menu, _, _| {
            row_menu(menu, menu_entity.clone(), menu_row.clone(), available)
        })
        .child(icon.size_4().flex_none().text_color(icon_color))
        .child(v_flex().flex_1().min_w_0().child(name_line).child(second))
        .child(trailing)
        .into_any_element()
}

fn footer<E: WelcomeEntry>(
    entry: &E,
    width: f32,
    matched: usize,
    cx: &mut Context<E>,
) -> AnyElement {
    let p = brand::palette(cx);
    let faint = brand::reader_palette(cx).text_faint;
    let vaults = entry.roots().len();
    if entry.view().confirm_clear {
        return h_flex()
            .flex_none()
            .flex_wrap()
            .px_3()
            .py_2()
            .gap_2()
            .border_t_1()
            .border_color(p.border_subtle)
            .child(
                div()
                    .flex_1()
                    .min_w(px(160.))
                    .text_size(px(12.))
                    .text_color(p.text)
                    .child(format!(
                        "Remove all {vaults} vaults from this list? Folders on disk are not touched."
                    )),
            )
            .child(
                Button::new("startup-clear-confirm")
                    .danger()
                    .xsmall()
                    .label("Clear list")
                    .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
            )
            .child(
                Button::new("startup-clear-cancel")
                    .ghost()
                    .xsmall()
                    .label("Cancel")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.view_mut().confirm_clear = false;
                        cx.notify();
                    })),
            )
            .into_any_element();
    }
    let key = secondary_label();
    let hint = if !entry.view().query.trim().is_empty() {
        format!("{matched} of {vaults} vaults")
    } else if width < 420. {
        "↵ open".into()
    } else {
        format!("↑↓ select · ↵ open · {key}1–9")
    };
    h_flex()
        .flex_none()
        .h(px(36.))
        .px_3()
        .gap_2()
        .border_t_1()
        .border_color(p.border_subtle)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(11.5))
                .text_color(faint)
                .child(hint),
        )
        .when(vaults > 0, |footer| {
            footer.child(
                Button::new("startup-clear-list")
                    .ghost()
                    .xsmall()
                    .label("Clear list")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.view_mut().confirm_clear = true;
                        cx.notify();
                    })),
            )
        })
        .into_any_element()
}

fn first_launch_page<E: WelcomeEntry>(entry: &mut E, cx: &mut Context<E>) -> AnyElement {
    let p = brand::palette(cx);
    let faint = brand::reader_palette(cx).text_faint;
    let new_file_key = E::launch_shortcut(Launch::NewFile, cx)
        .unwrap_or_else(|| Os::CURRENT.shortcut("secondary-n"));
    div()
        .id("startup-first-launch")
        .track_focus(&entry.view().actions_focus)
        .size_full()
        .overflow_y_scroll()
        .bg(p.canvas)
        .child(
            v_flex()
                .w_full()
                .max_w(px(520.))
                .mx_auto()
                .px_4()
                .pt(px(E::header_height() + 40.))
                .pb_8()
                .gap_4()
                .items_center()
                .child(brand::logo(44., cx))
                .child(
                    div()
                        .text_size(px(24.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Welcome to Okilum"),
                )
                .child(div().text_center().text_color(p.text_muted).child(
                    "Okilum reads and edits the Markdown files you already have, \
                             right where they are. Nothing is imported or converted.",
                ))
                .child(
                    h_flex()
                        .flex_wrap()
                        .justify_center()
                        .gap_2()
                        .child(
                            Button::new("startup-open-folder")
                                .primary()
                                .label("Open folder…")
                                .on_click(|_, window, cx| {
                                    E::run_launch(Launch::OpenFolder, window, cx)
                                }),
                        )
                        .child(
                            Button::new("startup-new-vault")
                                .label("Create a new vault…")
                                .on_click(|_, window, cx| {
                                    E::run_launch(Launch::NewVault, window, cx)
                                }),
                        )
                        .child(
                            Button::new("startup-open-file")
                                .label("Open file…")
                                .on_click(|_, window, cx| {
                                    E::run_launch(Launch::OpenFile, window, cx)
                                }),
                        ),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .justify_center()
                        .gap_1()
                        .text_size(px(13.))
                        .text_color(p.text_muted)
                        .child("Or start writing right away:")
                        .child(
                            Button::new("startup-new-file")
                                .link()
                                .label("New file")
                                .on_click(|_, window, cx| {
                                    E::run_launch(Launch::NewFile, window, cx)
                                }),
                        )
                        .child(div().text_color(faint).child(new_file_key))
                        .child(", and save it anywhere later."),
                )
                .child(
                    v_flex()
                        .w_full()
                        .p_4()
                        .gap_1()
                        .rounded(px(10.))
                        .bg(p.tile)
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("What’s a vault?"),
                        )
                        .child(div().text_size(px(13.)).text_color(p.text_muted).child(
                            "Any folder of .md files: your notes folder, an Obsidian \
                                 vault, or an empty folder to start fresh.",
                        )),
                )
                .when(
                    cfg!(any(target_os = "linux", target_os = "macos", windows)),
                    |page| {
                        page.child(
                            h_flex()
                                .w_full()
                                .flex_wrap()
                                .p_3()
                                .gap_1()
                                .rounded(px(10.))
                                .border_1()
                                .border_color(p.border_subtle)
                                .text_size(px(13.))
                                .text_color(p.text_muted)
                                .child("Already use Okilum on another computer?")
                                .child(
                                    Button::new("startup-sync-pairing")
                                        .debug_selector(|| "startup-sync-pairing".into())
                                        .link()
                                        .label("Get your notes from it →")
                                        .on_click(|_, window, cx| {
                                            #[cfg(any(
                                                target_os = "linux",
                                                target_os = "macos",
                                                windows
                                            ))]
                                            E::show_sync_pairing(window, cx);
                                            #[cfg(not(any(
                                                target_os = "linux",
                                                target_os = "macos",
                                                windows
                                            )))]
                                            let _ = (window, cx);
                                        }),
                                ),
                        )
                    },
                )
                .children(entry.notice_text().map(|text| {
                    div()
                        .text_center()
                        .text_size(px(12.))
                        .text_color(p.text_muted)
                        .child(text.to_owned())
                })),
        )
        .into_any_element()
}

/// The row menu (⋯ and right-click): Open, reveal, Copy path, Remove; on a
/// draft Open, Save as…, Discard draft….
fn row_menu<E: WelcomeEntry>(
    menu: PopupMenu,
    entry: WeakEntity<E>,
    row: Row,
    available: bool,
) -> PopupMenu {
    let open_entry = entry.clone();
    let open_row = row.clone();
    let menu = menu.item(PopupMenuItem::new("Open").on_click(move |_, window, cx| {
        let _ = open_entry.update(cx, |entry, cx| {
            activate(entry, open_row.clone(), window, cx)
        });
    }));
    match row {
        Row::Vault(root) => {
            let reveal = root.clone();
            let copy = okilum_core::vault::display_path(&root);
            menu.item(
                PopupMenuItem::new(Os::CURRENT.reveal())
                    .disabled(!available)
                    .on_click(move |_, window, cx| E::reveal_path(&reveal, window, cx)),
            )
            .item(PopupMenuItem::new("Copy path").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
            }))
            .separator()
            .item(
                PopupMenuItem::new("Remove from list").on_click(move |_, _, cx| {
                    let _ = entry.update(cx, |entry, cx| entry.remove(root.clone(), cx));
                }),
            )
        }
        Row::Draft(file) => {
            let save_entry = entry.clone();
            let save_file = file.clone();
            menu.item(
                // Save happens in the draft's window: it opens there.
                PopupMenuItem::new("Save as…").on_click(move |_, _, cx| {
                    let _ = save_entry.update(cx, |entry, cx| {
                        entry.open_row(Row::Draft(save_file.clone()), cx)
                    });
                }),
            )
            .separator()
            .item(
                PopupMenuItem::new(DISCARD_LABEL).on_click(move |_, window, cx| {
                    let _ = entry.update(cx, |entry, cx| {
                        confirm_discard(entry, file.clone(), window, cx)
                    });
                }),
            )
        }
    }
}
