//! Presentation state only: opening a panel never owns document/navigation state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Panel {
    #[default]
    Closed,
    Notes,
    Backlinks,
}

/// Which workspace edge a dockable tool panel attaches to (#3636).
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum DockEdge {
    Left,
    Right,
}

/// Stable identity of every dockable workspace tool panel (#3636).
/// Future panels registered in `DOCK_PANELS` inherit edge tabs, independent
/// Pin / Auto-hide controls, hover/click reveal, collapse on leave, and persistence.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum DockPanelId {
    Vault,
    OnThisPage,
    NoteHistory,
    Manager,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DockPanelSpec {
    pub id: DockPanelId,
    pub key: &'static str,
    pub label: &'static str,
    pub icon: &'static str,
    pub edge: DockEdge,
    pub side: Panel,
}

pub const DOCK_PANELS: &[DockPanelSpec] = &[
    DockPanelSpec {
        id: DockPanelId::Vault,
        key: "vault",
        label: "Vault",
        icon: "icons/vault.svg",
        edge: DockEdge::Left,
        side: Panel::Notes,
    },
    DockPanelSpec {
        id: DockPanelId::OnThisPage,
        key: "on_this_page",
        label: "On this page",
        icon: "icons/list.svg",
        edge: DockEdge::Right,
        side: Panel::Backlinks,
    },
    DockPanelSpec {
        id: DockPanelId::NoteHistory,
        key: "note_history",
        label: "Note history",
        icon: "icons/clock.svg",
        edge: DockEdge::Right,
        side: Panel::Backlinks,
    },
    DockPanelSpec {
        id: DockPanelId::Manager,
        key: "manager",
        label: "Manager",
        icon: "icons/message-square.svg",
        edge: DockEdge::Right,
        side: Panel::Backlinks,
    },
];

impl DockPanelId {
    pub const fn spec(self) -> &'static DockPanelSpec {
        match self {
            Self::Vault => &DOCK_PANELS[0],
            Self::OnThisPage => &DOCK_PANELS[1],
            Self::NoteHistory => &DOCK_PANELS[2],
            Self::Manager => &DOCK_PANELS[3],
        }
    }

    pub const fn key(self) -> &'static str {
        self.spec().key
    }

    pub const fn label(self) -> &'static str {
        self.spec().label
    }

    pub const fn edge(self) -> DockEdge {
        self.spec().edge
    }

    pub const fn side(self) -> Panel {
        self.spec().side
    }

    pub fn from_key(key: &str) -> Option<Self> {
        DOCK_PANELS
            .iter()
            .find(|spec| spec.key == key)
            .map(|spec| spec.id)
    }
}

/// Which tools can be shown for the current Reader content.
#[derive(Clone, Copy)]
pub struct DockContext {
    pub project: bool,
    pub history: bool,
}

impl DockContext {
    pub fn available(self, id: DockPanelId) -> bool {
        match id {
            DockPanelId::Vault | DockPanelId::OnThisPage => !self.project,
            DockPanelId::NoteHistory => !self.project && self.history,
            DockPanelId::Manager => self.project,
        }
    }

    pub fn selected(self, panels: &Panels) -> DockPanelId {
        let id = panels.selected_right_panel(self.project);
        if self.available(id) {
            id
        } else {
            DockPanelId::OnThisPage
        }
    }

    pub fn visible_right(self, panels: &Panels) -> DockPanelId {
        panels
            .revealed(DockEdge::Right)
            .filter(|&id| self.available(id))
            .unwrap_or_else(|| self.selected(panels))
    }

    pub fn is_open(self, panels: &Panels, id: DockPanelId, width: f32) -> bool {
        panels.visible(id.side(), width)
            && (id.edge() == DockEdge::Left || self.visible_right(panels) == id)
    }

    pub fn sync(self, panels: &mut Panels, auto_hide: impl Fn(DockPanelId) -> bool) {
        panels.set_edge_auto_hide(
            DockEdge::Left,
            !self.project && auto_hide(DockPanelId::Vault),
        );
        panels.set_edge_auto_hide(DockEdge::Right, auto_hide(self.selected(panels)));
        if panels
            .revealed(DockEdge::Right)
            .is_some_and(|id| !self.available(id) || !auto_hide(id))
        {
            panels.collapse_edge_reveal(DockEdge::Right);
        }
    }
}

/// Wide visibility is independent; compact presentation exposes only the last
/// requested side. Viewport changes never mutate the user's wide choices.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Panels {
    pub notes: bool,
    pub backlinks: bool,
    pub active: Panel,
    /// Selected right-edge tool panel when docked (`None` means `OnThisPage`).
    #[serde(default)]
    pub right_panel: Option<DockPanelId>,
    /// A temporary window-local view; saved preferences retain the original sides.
    #[serde(skip)]
    pub maximized_restore: Option<(bool, bool, Panel)>,
    /// Window-local auto-hide flag for the left edge (synced from persisted prefs).
    #[serde(skip)]
    pub auto_hide_left: bool,
    /// Window-local auto-hide flag for the active docked right panel.
    #[serde(skip)]
    pub auto_hide_right: bool,
    /// Window-local temporary reveal of an unpinned left-edge panel.
    #[serde(skip)]
    pub revealed_left: Option<DockPanelId>,
    /// Window-local temporary reveal of an unpinned right-edge panel.
    #[serde(skip)]
    pub revealed_right: Option<DockPanelId>,
}
impl Panels {
    pub fn open_tool(&mut self, id: DockPanelId, auto_hide: bool) {
        if auto_hide {
            self.restore_maximized();
            self.reveal_panel(id);
        } else {
            self.collapse_edge_reveal(id.edge());
            if matches!(id, DockPanelId::OnThisPage | DockPanelId::NoteHistory) {
                self.right_panel = Some(id);
            }
            self.open(id.side());
        }
    }

    pub fn set_notes_auto_hide(&mut self, enabled: bool) {
        self.set_edge_auto_hide(DockEdge::Left, enabled);
    }

    pub fn set_edge_auto_hide(&mut self, edge: DockEdge, enabled: bool) {
        match edge {
            DockEdge::Left => {
                self.auto_hide_left = enabled;
                if !enabled {
                    self.revealed_left = None;
                }
            }
            DockEdge::Right => {
                self.auto_hide_right = enabled;
            }
        }
    }

    pub fn reveal_notes(&mut self, reveal: bool) -> bool {
        if !self.auto_hide_left {
            return false;
        }
        if reveal {
            self.reveal_panel(DockPanelId::Vault)
        } else {
            self.collapse_edge_reveal(DockEdge::Left)
        }
    }

    pub fn reveal_panel(&mut self, panel: DockPanelId) -> bool {
        if self.maximized_restore.is_some() {
            return false;
        }
        let slot = match panel.edge() {
            DockEdge::Left => &mut self.revealed_left,
            DockEdge::Right => &mut self.revealed_right,
        };
        if *slot == Some(panel) {
            return false;
        }
        *slot = Some(panel);
        true
    }

    pub fn collapse_edge_reveal(&mut self, edge: DockEdge) -> bool {
        let slot = match edge {
            DockEdge::Left => &mut self.revealed_left,
            DockEdge::Right => &mut self.revealed_right,
        };
        slot.take().is_some()
    }

    pub fn revealed(&self, edge: DockEdge) -> Option<DockPanelId> {
        match edge {
            DockEdge::Left => self.revealed_left,
            DockEdge::Right => self.revealed_right,
        }
    }

    pub fn has_any_reveal(&self) -> bool {
        self.revealed_left.is_some() || self.revealed_right.is_some()
    }

    pub fn is_floating(&self, panel: Panel, available: f32) -> bool {
        overlay(available)
            || match panel {
                Panel::Notes => self.revealed_left.is_some(),
                Panel::Backlinks => self.revealed_right.is_some(),
                Panel::Closed => false,
            }
    }

    pub fn selected_right_panel(&self, manager_available: bool) -> DockPanelId {
        if manager_available {
            return DockPanelId::Manager;
        }
        match self.right_panel {
            Some(DockPanelId::NoteHistory) => DockPanelId::NoteHistory,
            _ => DockPanelId::OnThisPage,
        }
    }

    pub fn maximized(&self) -> bool {
        self.maximized_restore.is_some()
    }

    pub fn toggle_maximized(&mut self) {
        if self.restore_maximized() {
            return;
        }
        self.maximized_restore = Some((self.notes, self.backlinks, self.active));
        self.revealed_left = None;
        self.revealed_right = None;
        self.notes = false;
        self.backlinks = false;
        self.active = Panel::Closed;
    }

    pub fn restore_maximized(&mut self) -> bool {
        let Some((notes, backlinks, active)) = self.maximized_restore.take() else {
            return false;
        };
        self.notes = notes;
        self.backlinks = backlinks;
        self.active = active;
        true
    }

    pub fn preferences(&self) -> Self {
        let mut saved = self.clone();
        saved.restore_maximized();
        saved.auto_hide_left = false;
        saved.auto_hide_right = false;
        saved.revealed_left = None;
        saved.revealed_right = None;
        saved
    }

    /// Automatic tiling must not turn a docked panel into an obstruction.
    /// Keep the wide choices; only explicit opens activate a compact overlay.
    pub fn viewport_changed(&mut self, previous: f32, current: f32) {
        if !overlay(previous) && overlay(current) {
            self.revealed_left = None;
            self.revealed_right = None;
            self.active = Panel::Closed;
            if let Some((_, _, active)) = &mut self.maximized_restore {
                *active = Panel::Closed;
            }
        }
    }

    pub fn visible(&self, panel: Panel, available: f32) -> bool {
        match panel {
            Panel::Notes => {
                if self.revealed_left.is_some() {
                    return self.maximized_restore.is_none();
                }
                if self.auto_hide_left {
                    return false;
                }
                self.notes
                    && (!overlay(available)
                        || (self.revealed_right.is_none() && self.active == Panel::Notes))
            }
            Panel::Backlinks => {
                if self.revealed_right.is_some() {
                    return self.maximized_restore.is_none();
                }
                if self.auto_hide_right {
                    return false;
                }
                self.backlinks
                    && (!overlay(available)
                        || (self.revealed_left.is_none() && self.active == Panel::Backlinks))
            }
            Panel::Closed => false,
        }
    }

    pub fn workspace(&self, project: bool) -> Self {
        let mut panels = self.clone();
        if project {
            panels.notes = false;
            panels.auto_hide_left = false;
            panels.revealed_left = None;
            if panels.active == Panel::Notes {
                panels.active = Panel::Closed;
            }
        }
        panels
    }

    pub fn close_from_ui(&mut self, panel: Panel) {
        match panel {
            Panel::Notes if self.revealed_left.is_some() || self.auto_hide_left => {
                self.collapse_edge_reveal(DockEdge::Left);
            }
            Panel::Backlinks if self.revealed_right.is_some() || self.auto_hide_right => {
                self.collapse_edge_reveal(DockEdge::Right);
            }
            _ => self.close(panel),
        }
    }

    pub fn dismiss_notes_overlay(&mut self) {
        if self.revealed_left.is_some() || self.auto_hide_left {
            self.collapse_edge_reveal(DockEdge::Left);
        } else {
            self.active = Panel::Closed;
        }
    }

    pub fn open(&mut self, panel: Panel) {
        if panel == Panel::Closed {
            return;
        }
        self.restore_maximized();
        match panel {
            Panel::Notes => self.notes = true,
            Panel::Backlinks => {
                self.revealed_left = None;
                self.backlinks = true;
            }
            Panel::Closed => return,
        }
        self.active = panel;
    }
    pub fn close(&mut self, panel: Panel) {
        if panel == Panel::Closed {
            return;
        }
        self.restore_maximized();
        match panel {
            Panel::Notes => self.notes = false,
            Panel::Backlinks => self.backlinks = false,
            Panel::Closed => return,
        }
        if self.active == panel {
            self.active = Panel::Closed;
        }
    }
    pub fn dismiss_target(&self, available: f32) -> Panel {
        if self.revealed_left.is_some() {
            Panel::Notes
        } else if self.revealed_right.is_some() {
            Panel::Backlinks
        } else if self.visible(self.active, available) {
            self.active
        } else if self.visible(Panel::Notes, available) {
            Panel::Notes
        } else if self.visible(Panel::Backlinks, available) {
            Panel::Backlinks
        } else {
            Panel::Closed
        }
    }
    /// Document margins consumed by docked (pinned, non-floating) panels only.
    pub fn docked_widths(&self, preferred: &Widths, available: f32) -> Widths {
        let mut widths = self.widths(preferred, available);
        if self.is_floating(Panel::Notes, available) {
            widths.notes = 0.;
        }
        if self.is_floating(Panel::Backlinks, available) {
            widths.backlinks = 0.;
        }
        widths
    }
    pub fn widths(&self, preferred: &Widths, available: f32) -> Widths {
        let mut result = Widths {
            notes: 0.,
            backlinks: 0.,
        };
        if self.visible(Panel::Notes, available) {
            result.notes = displayed_width(preferred.notes, available);
        }
        if self.visible(Panel::Backlinks, available) {
            result.backlinks = displayed_width(preferred.backlinks, available);
        }
        let budget = (available - DOCUMENT_MIN_WIDTH).max(0.);
        if !overlay(available)
            && result.notes > 0.
            && result.backlinks > 0.
            && result.notes + result.backlinks > budget
        {
            let extra = result.notes + result.backlinks - 2. * PANEL_MIN_WIDTH;
            let room = (budget - 2. * PANEL_MIN_WIDTH).max(0.);
            let left_share = if extra > 0. {
                (result.notes - PANEL_MIN_WIDTH) / extra
            } else {
                0.5
            };
            result.notes = PANEL_MIN_WIDTH + room * left_share;
            result.backlinks = PANEL_MIN_WIDTH + room * (1. - left_share);
        }
        result
    }
    pub fn resize_width(
        &self,
        panel: Panel,
        requested: f32,
        preferred: &Widths,
        available: f32,
    ) -> f32 {
        let displayed = self.widths(preferred, available);
        let sibling = if panel == Panel::Notes {
            displayed.backlinks
        } else {
            displayed.notes
        };
        let maximum = if overlay(available) {
            available - 48.
        } else {
            available - DOCUMENT_MIN_WIDTH - sibling
        };
        requested.max(PANEL_MIN_WIDTH).min(maximum.max(0.))
    }
}

pub const DEFAULT_PANEL_WIDTH: f32 = 280.;

/// A view's preferred presentation, independent of viewport clamps or maximize.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ViewLayout {
    pub panels: Panels,
    pub widths: Widths,
}
impl ViewLayout {
    pub fn capture(panels: &Panels, widths: &Widths) -> Self {
        Self {
            panels: panels.preferences(),
            widths: widths.clone(),
        }
    }

    pub fn restore(&self) -> (Panels, Widths) {
        let mut widths = Widths::default();
        widths.set(Panel::Notes, self.widths.notes);
        widths.set(Panel::Backlinks, self.widths.backlinks);
        (self.panels.preferences(), widths)
    }
}
pub const PANEL_MIN_WIDTH: f32 = 200.;
pub const DOCUMENT_MIN_WIDTH: f32 = 480.;
pub const DOCK_MIN_WIDTH: f32 = 1000.;

pub fn overlay(width: f32) -> bool {
    width < DOCK_MIN_WIDTH
}

/// Preferred sizes are independent of transient viewport clamps.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Widths {
    pub notes: f32,
    pub backlinks: f32,
}
impl Default for Widths {
    fn default() -> Self {
        Self {
            notes: DEFAULT_PANEL_WIDTH,
            backlinks: DEFAULT_PANEL_WIDTH,
        }
    }
}
impl Widths {
    pub fn get(&self, panel: Panel) -> f32 {
        match panel {
            Panel::Backlinks => self.backlinks,
            _ => self.notes,
        }
    }
    pub fn set(&mut self, panel: Panel, width: f32) {
        if !width.is_finite() {
            return;
        }
        let width = width.clamp(PANEL_MIN_WIDTH, 1200.);
        match panel {
            Panel::Notes => self.notes = width,
            Panel::Backlinks => self.backlinks = width,
            Panel::Closed => {}
        }
    }
    pub fn load(path: &std::path::Path) -> Self {
        Self::read(path).unwrap_or_default()
    }
    /// Missing or invalid contents are the defaults; an error means that the
    /// saved widths are not known.
    fn read(path: &std::path::Path) -> std::io::Result<Self> {
        let mut result: Self = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(error) => return Err(error),
        };
        result.set(Panel::Notes, result.notes);
        result.set(Panel::Backlinks, result.backlinks);
        Ok(result)
    }
    pub fn save_panel(&self, panel: Panel, path: &std::path::Path) -> std::io::Result<()> {
        // Multiple Reader windows share settings; never write a stale sibling width.
        let mut latest = Self::read(path)?;
        latest.set(panel, self.get(panel));
        latest.save(path)
    }
    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        let parent = path
            .parent()
            .ok_or_else(|| std::io::Error::other("missing settings directory"))?;
        std::fs::create_dir_all(parent)?;
        let temporary = parent.join(format!(".reader-layout-{}.json", uuid::Uuid::new_v4()));
        let result = (|| {
            std::fs::write(&temporary, serde_json::to_vec(self)?)?;
            std::fs::rename(&temporary, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(temporary);
        }
        result
    }
}

pub fn displayed_width(preferred: f32, available: f32) -> f32 {
    let reserve = if overlay(available) {
        48.
    } else {
        DOCUMENT_MIN_WIDTH
    };
    preferred
        .max(PANEL_MIN_WIDTH)
        .min((available - reserve).max(0.))
}

/// Never put presentation preferences into the selected canonical tree, even
/// when a custom XDG location points there or through an existing symlink.
pub fn settings_path(vault: &std::path::Path) -> Option<std::path::PathBuf> {
    settings_path_at(vault, config_base()?.join("okilum/reader-layout.json"))
}

/// Per-user application config directory; `None` when it cannot be absolute.
pub fn config_base() -> Option<std::path::PathBuf> {
    if let Some(state) = crate::reader_history::isolated_state_directory() {
        return Some(state.join("config"));
    }
    #[cfg(unix)]
    use std::path::PathBuf;
    #[cfg(unix)]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
            home.join(if cfg!(target_os = "macos") {
                "Library/Application Support"
            } else {
                ".config"
            })
        });
    #[cfg(windows)]
    let base = dirs::config_dir()?;
    base.is_absolute().then_some(base)
}

/// Validate an exact preference destination off the UI executor.
pub fn settings_path_at(
    vault: &std::path::Path,
    path: std::path::PathBuf,
) -> Option<std::path::PathBuf> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return None;
    }
    let ancestor = path.ancestors().find(|p| p.exists())?.canonicalize().ok()?;
    let vault = vault.canonicalize().ok()?;
    if ancestor.starts_with(&vault) || path.starts_with(&vault) {
        return None;
    }
    Some(path)
}

/// Reader measure (docs/design/reader.md): a 740px column with 40px side
/// padding keeps lines near 75 characters. It is a maximum: narrower panes
/// still use their full width.
pub const READER_MAX_WIDTH: f32 = 740.;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maximize_round_trip_restores_every_panel_combination() {
        for notes in [false, true] {
            for backlinks in [false, true] {
                let original = Panels {
                    notes,
                    backlinks,
                    active: if backlinks {
                        Panel::Backlinks
                    } else if notes {
                        Panel::Notes
                    } else {
                        Panel::Closed
                    },
                    ..Default::default()
                };
                let mut panels = original.clone();
                panels.toggle_maximized();
                assert!(panels.maximized());
                for width in [700., 1366.] {
                    assert!(!panels.visible(Panel::Notes, width));
                    assert!(!panels.visible(Panel::Backlinks, width));
                }
                assert_eq!(panels.preferences(), original);
                panels.close(Panel::Closed);
                assert!(
                    panels.maximized(),
                    "no panel to dismiss must not exit focus mode"
                );
                panels.toggle_maximized();
                assert_eq!(panels, original);
            }
        }
    }

    #[test]
    fn explicit_panel_open_exits_maximize_and_tiling_does_not_restore_an_overlay() {
        let mut panels = Panels::default();
        panels.open(Panel::Notes);
        panels.open(Panel::Backlinks);
        panels.toggle_maximized();
        panels.viewport_changed(1366., 700.);
        panels.toggle_maximized();
        assert!(panels.notes && panels.backlinks);
        assert!(!panels.visible(Panel::Notes, 700.));
        assert!(!panels.visible(Panel::Backlinks, 700.));
        panels.toggle_maximized();
        panels.open(Panel::Notes);
        assert!(!panels.maximized());
        assert!(panels.visible(Panel::Notes, 700.));
        assert!(panels.visible(Panel::Backlinks, 1366.));
    }

    #[test]
    fn tiling_hides_panels_without_losing_wide_choices() {
        let mut panels = Panels::default();
        panels.open(Panel::Notes);
        panels.open(Panel::Backlinks);
        panels.viewport_changed(1366., 666.);
        assert!(!panels.visible(Panel::Notes, 666.));
        assert!(!panels.visible(Panel::Backlinks, 666.));
        assert!(panels.visible(Panel::Notes, 1366.));
        assert!(panels.visible(Panel::Backlinks, 1366.));
        panels.open(Panel::Notes);
        panels.viewport_changed(666., 640.);
        assert!(panels.visible(Panel::Notes, 640.));
        assert!(!panels.visible(Panel::Backlinks, 640.));
    }

    #[test]
    fn sides_are_independent_and_compact_visibility_restores_wide_choices() {
        let mut panels = Panels::default();
        panels.open(Panel::Notes);
        panels.open(Panel::Backlinks);
        assert!(panels.visible(Panel::Notes, 1366.));
        assert!(panels.visible(Panel::Backlinks, 1366.));
        assert!(!panels.visible(Panel::Notes, 640.));
        assert!(panels.visible(Panel::Backlinks, 640.));
        panels.open(Panel::Notes);
        assert!(panels.visible(Panel::Notes, 640.));
        assert!(!panels.visible(Panel::Backlinks, 640.));
        panels.close(Panel::Notes);
        assert_eq!(panels.dismiss_target(640.), Panel::Closed);
        assert!(panels.visible(Panel::Backlinks, 1366.));
    }

    #[test]
    fn simultaneous_panels_reserve_document_and_keep_preferences() {
        let mut panels = Panels::default();
        panels.open(Panel::Notes);
        panels.open(Panel::Backlinks);
        let preferred = Widths {
            notes: 650.,
            backlinks: 350.,
        };
        for available in [1000., 1100., 1366., 1600.] {
            let displayed = panels.widths(&preferred, available);
            assert!(displayed.notes >= PANEL_MIN_WIDTH);
            assert!(displayed.backlinks >= PANEL_MIN_WIDTH);
            assert!(available - displayed.notes - displayed.backlinks >= DOCUMENT_MIN_WIDTH - 0.01);
            assert!(
                panels.resize_width(Panel::Notes, 1200., &preferred, available)
                    + displayed.backlinks
                    + DOCUMENT_MIN_WIDTH
                    <= available + 0.01
            );
        }
        let narrow = panels.widths(&preferred, 640.);
        assert_eq!(narrow.notes, 0.);
        assert_eq!(narrow.backlinks, 350.);
        let restored = panels.widths(&preferred, 1600.);
        assert_eq!(restored.notes, 650.);
        assert_eq!(restored.backlinks, 350.);
    }

    #[test]
    fn preferred_widths_survive_clamps_and_persist_independently() {
        let root = std::env::temp_dir().join(format!("reader-widths-{}", uuid::Uuid::new_v4()));
        let path = root.join("reader-layout.json");
        let mut widths = Widths::default();
        widths.set(Panel::Notes, 650.);
        widths.set(Panel::Backlinks, 350.);
        assert_eq!(displayed_width(widths.notes, 640.), 592.);
        assert_eq!(displayed_width(widths.notes, 1000.), 520.);
        assert_eq!(displayed_width(widths.notes, 1366.), 650.);
        assert_eq!(widths.notes, 650.);
        widths.save(&path).unwrap();
        let loaded = Widths::load(&path);
        assert_eq!(loaded.notes, 650.);
        assert_eq!(loaded.backlinks, 350.);
        let mut stale_second_window = Widths::default();
        stale_second_window.set(Panel::Backlinks, 410.);
        stale_second_window
            .save_panel(Panel::Backlinks, &path)
            .unwrap();
        let merged = Widths::load(&path);
        assert_eq!(merged.notes, 650.);
        assert_eq!(merged.backlinks, 410.);
        #[cfg(unix)]
        {
            // #4245: a link to itself fails for every user, yet a rename
            // replaces it.
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(&path, &path).unwrap();
            assert!(merged.save_panel(Panel::Notes, &path).is_err());
            assert!(std::fs::symlink_metadata(&path).unwrap().is_symlink());
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod ui_zoom_layout_tests {
    use super::*;

    #[test]
    fn zoom_to_150_percent_uses_exclusive_overlays_and_preserves_dock_choices() {
        let mut panels = Panels::default();
        panels.open(Panel::Notes);
        panels.open(Panel::Backlinks);
        let compact = 1440. / 1.5;
        panels.viewport_changed(1440., compact);
        assert!(overlay(compact));
        assert!(!panels.visible(Panel::Notes, compact));
        assert!(!panels.visible(Panel::Backlinks, compact));
        panels.open(Panel::Notes);
        assert!(panels.visible(Panel::Notes, compact));
        assert!(!panels.visible(Panel::Backlinks, compact));
        panels.open(Panel::Backlinks);
        assert!(!panels.visible(Panel::Notes, compact));
        assert!(panels.visible(Panel::Backlinks, compact));
        assert!(panels.visible(Panel::Notes, 1440.));
        assert!(panels.visible(Panel::Backlinks, 1440.));
    }

    #[test]
    fn dock_panel_mixed_pin_and_auto_hide_states_are_independent() {
        let mut panels = Panels {
            notes: true,
            backlinks: true,
            active: Panel::Notes,
            ..Default::default()
        };
        let preferred = Widths::default();
        // Vault auto-hide, On this page pinned.
        panels.set_edge_auto_hide(DockEdge::Left, true);
        panels.set_edge_auto_hide(DockEdge::Right, false);
        assert!(!panels.visible(Panel::Notes, 1366.));
        assert!(panels.visible(Panel::Backlinks, 1366.));
        let docked = panels.docked_widths(&preferred, 1366.);
        assert_eq!(docked.notes, 0.);
        assert_eq!(docked.backlinks, DEFAULT_PANEL_WIDTH);

        // Revealing Vault floats on the left without disturbing pinned right panel.
        assert!(panels.reveal_panel(DockPanelId::Vault));
        assert!(panels.visible(Panel::Notes, 1366.));
        assert!(panels.is_floating(Panel::Notes, 1366.));
        assert!(!panels.is_floating(Panel::Backlinks, 1366.));
        let docked = panels.docked_widths(&preferred, 1366.);
        assert_eq!(docked.notes, 0.);
        assert_eq!(docked.backlinks, DEFAULT_PANEL_WIDTH);

        // Collapsing left reveal keeps right pinned panel open.
        assert!(panels.collapse_edge_reveal(DockEdge::Left));
        assert!(!panels.visible(Panel::Notes, 1366.));
        assert!(panels.visible(Panel::Backlinks, 1366.));

        // Revealing unpinned Note history on the right floats over pinned On this page;
        // collapsing right reveal restores pinned On this page.
        assert!(panels.reveal_panel(DockPanelId::NoteHistory));
        assert_eq!(
            panels.revealed(DockEdge::Right),
            Some(DockPanelId::NoteHistory)
        );
        assert!(panels.visible(Panel::Backlinks, 1366.));
        assert!(panels.is_floating(Panel::Backlinks, 1366.));
        assert!(panels.collapse_edge_reveal(DockEdge::Right));
        assert_eq!(panels.revealed(DockEdge::Right), None);
        assert!(panels.visible(Panel::Backlinks, 1366.));
        assert!(!panels.is_floating(Panel::Backlinks, 1366.));
    }

    #[test]
    fn manager_reveal_never_replaces_the_selected_note_tool() {
        use DockPanelId::*;
        let note = DockContext {
            project: false,
            history: true,
        };
        let project = DockContext {
            project: true,
            history: false,
        };
        let mut panels = Panels::default();
        panels.open_tool(NoteHistory, false);
        let auto = |id| id == Manager;
        project.sync(&mut panels, auto);
        assert_eq!(project.selected(&panels), Manager);
        assert!(!project.is_open(&panels, Manager, 1366.));
        panels.open_tool(Manager, true);
        assert!(project.is_open(&panels, Manager, 1366.));
        note.sync(&mut panels, auto);
        assert_eq!(panels.revealed(DockEdge::Right), None);
        assert!(note.is_open(&panels, NoteHistory, 1366.));
        assert_eq!(
            DockContext {
                history: false,
                ..note
            }
            .selected(&panels),
            OnThisPage
        );
    }
}
