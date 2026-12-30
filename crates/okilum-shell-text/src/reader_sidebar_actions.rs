//! Sidebar header actions, tree keyboard navigation keys, and name menu items
//! below the app crate (#1512, epic #3241).
use crate::prelude::*;
use okilum_shell_kit::reader_tree;
use okilum_shell_platform::platform::labels::Os;

/// One row of the browsing sidebar (#369).
#[derive(Clone)]
pub enum SideItem {
    Empty(&'static str),
    Tree(reader_tree::Row),
    /// The name gets its own full-width row; options cannot shrink its input.
    #[cfg(any(unix, windows))]
    Create(Entity<InputState>, usize, bool),
    #[cfg(any(unix, windows))]
    CreateOptions(
        usize,
        bool,
        Vec<String>,
        Option<String>,
        (SharedString, SharedString),
    ),
    #[cfg(any(unix, windows))]
    CreateError(String, usize),
    #[cfg(any(unix, windows))]
    Rename(Entity<InputState>, usize, bool),
}

#[derive(Clone, Copy, PartialEq)]
pub enum TreeKey {
    Down,
    Up,
    Right,
    Left,
    Open,
    ExpandSubtree,
    CollapseSubtree,
}

/// #774: the vault accent line height.
pub const VAULT_ACCENT_LINE: f32 = 2.;
/// The project's avatar in the sidebar header (#1627).
pub const SIDEBAR_AVATAR: f32 = 18.;
pub const HIDDEN_FILES_MENU: &str = "Show hidden files";
/// One sidebar header action (#1512): a 28 px button and its 2 px gap.
pub const SIDEBAR_ACTION_SLOT: f32 = 30.;
/// Gap between the name, the spacer and the action group.
pub const SIDEBAR_NAME_GAP: f32 = 4.;
/// The name button's padding and its ▾ caret around the text.
pub const SIDEBAR_NAME_CHROME: f32 = 30.;
/// The name keeps at least this much, caret included, before an action
/// moves into ⋯; a longer name is cut with an ellipsis first (#1512).
pub const SIDEBAR_NAME_MIN: f32 = 80.;

/// The sidebar header's actions, in their fixed order (#1512). The order is
/// also their priority: a narrow sidebar sends the trailing ones into ⋯.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarAction {
    NewNote,
    /// Today's daily note (#3182).
    DailyNote,
    NewFolder,
    CollapseAll,
    ShowHidden,
}

impl SidebarAction {
    pub const ALL: [Self; 5] = [
        Self::NewNote,
        Self::DailyNote,
        Self::NewFolder,
        Self::CollapseAll,
        Self::ShowHidden,
    ];

    /// Only these leave the row for ⋯ on a narrow sidebar; they trail the
    /// fixed ones, so the spilled tail is always a run of them.
    pub fn spills(self) -> bool {
        matches!(self, Self::ShowHidden)
    }

    /// Creating files needs the platform file layer.
    pub fn available() -> &'static [Self] {
        const WITHOUT_FILES: [SidebarAction; 2] =
            [SidebarAction::CollapseAll, SidebarAction::ShowHidden];
        if cfg!(any(unix, windows)) {
            &Self::ALL
        } else {
            &WITHOUT_FILES
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::NewNote => "sidebar-new-note",
            Self::DailyNote => "sidebar-daily-note",
            Self::NewFolder => "sidebar-new-folder",
            Self::CollapseAll => "sidebar-collapse-all",
            Self::ShowHidden => "sidebar-show-hidden",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NewNote => "New note",
            Self::DailyNote => "Today's note",
            Self::NewFolder => "New folder",
            Self::CollapseAll => "Collapse all folders",
            Self::ShowHidden => HIDDEN_FILES_MENU,
        }
    }

    /// Show hidden is a toggle: its icon says whether hidden files show.
    pub fn icon(self, show_hidden: bool) -> Icon {
        match self {
            Self::NewNote => Icon::default().path("icons/square-pen.svg"),
            Self::DailyNote => Icon::new(IconName::Calendar),
            Self::NewFolder => Icon::default().path("icons/folder-plus.svg"),
            Self::CollapseAll => Icon::default().path(brand::READER_COLLAPSE_ICON),
            Self::ShowHidden if show_hidden => Icon::new(IconName::Eye),
            Self::ShowHidden => Icon::new(IconName::EyeOff),
        }
    }
}

/// How many header actions fit beside the name (#1512). New note, New
/// folder and Collapse all always stay; only Show hidden
/// move into ⋯, which then takes a slot of its own. The name gives way
/// first, down to its minimum; below that it is cut with an ellipsis.
pub fn sidebar_visible_actions(available: f32, name: f32, actions: &[SidebarAction]) -> usize {
    let total = actions.len();
    let fixed = actions.iter().filter(|action| !action.spills()).count();
    let name = name.min(SIDEBAR_NAME_MIN);
    (fixed..=total)
        .rev()
        .find(|&visible| {
            name + (visible + usize::from(visible < total)) as f32 * SIDEBAR_ACTION_SLOT
                <= available
        })
        .unwrap_or(fixed)
}

/// The sidebar name's menu (#1512).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarNameItem {
    SwitchVault,
    RevealVault,
    VaultSettings,
    SwitchProject,
    ChangeProjectIcon,
    RevealProject,
    LeaveProject,
}

impl SidebarNameItem {
    pub fn label(self) -> SharedString {
        match self {
            Self::SwitchVault => "Open folder…".into(),
            Self::RevealVault => Os::CURRENT.reveal_named("vault").into(),
            Self::VaultSettings => "Vault settings".into(),
            Self::SwitchProject => "Switch project…".into(),
            Self::ChangeProjectIcon => "Change icon…".into(),
            Self::RevealProject => Os::CURRENT.reveal_named("project").into(),
            Self::LeaveProject => "Leave project".into(),
        }
    }
}
