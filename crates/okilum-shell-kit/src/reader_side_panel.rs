//! Pure side-panel state model and invalidation/transition rules, independent of GPUI (#1290, #2932, #3241).
use crate::reader_layout::DockPanelId;

/// Which side-panel slot a cached panel view occupies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelSide {
    Left,
    Right,
}

impl PanelSide {
    pub const PAIR: [Self; 2] = [Self::Left, Self::Right];

    pub const fn from_left(left: bool) -> Self {
        if left {
            Self::Left
        } else {
            Self::Right
        }
    }

    pub const fn is_left(self) -> bool {
        matches!(self, Self::Left)
    }

    pub const fn is_right(self) -> bool {
        matches!(self, Self::Right)
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Right => 1,
        }
    }
}

/// Which body a cached side panel renders for the current Reader state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelBody {
    Sidebar,
    FileOutline,
    RightPanel,
}

/// How the Reader wraps a cached side-panel view in its outer container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelWrapper {
    RightWithOutlineViewport,
    LeftWithOpenDrafts,
    Plain,
}

/// Whether the right panel's file outline should be cleared on a Reader change.
pub const fn should_clear_file_outline(has_file_preview: bool, backlinks_open: bool) -> bool {
    !has_file_preview || !backlinks_open
}

/// Selects which body the cached side panel should render.
pub const fn panel_body(
    side: PanelSide,
    has_file_preview: bool,
    has_file_outline: bool,
    visible_right_panel: DockPanelId,
) -> PanelBody {
    match side {
        PanelSide::Left => PanelBody::Sidebar,
        PanelSide::Right => {
            if has_file_outline
                && has_file_preview
                && !matches!(visible_right_panel, DockPanelId::NoteHistory)
            {
                PanelBody::FileOutline
            } else {
                PanelBody::RightPanel
            }
        }
    }
}

/// Selects the container wrapper for a side panel.
pub const fn panel_wrapper(side: PanelSide, shows_notes_sidebar: bool) -> PanelWrapper {
    match side {
        PanelSide::Right => PanelWrapper::RightWithOutlineViewport,
        PanelSide::Left if shows_notes_sidebar => PanelWrapper::LeftWithOpenDrafts,
        PanelSide::Left => PanelWrapper::Plain,
    }
}

/// Tracks the currently observed HAR view identity and its last rendered
/// overview key (#2932), so the right panel redraws only when the overview
/// actually changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarWatchState<Id, Key> {
    target: Option<Id>,
    key: Option<Key>,
}

impl<Id, Key> Default for HarWatchState<Id, Key> {
    fn default() -> Self {
        Self {
            target: None,
            key: None,
        }
    }
}

impl<Id: PartialEq, Key: PartialEq> HarWatchState<Id, Key> {
    /// Updates the observed target identity. Returns `true` when the target
    /// changed (and the cached overview key was cleared).
    pub fn sync_target(&mut self, next: Option<Id>) -> bool {
        if self.target == next {
            return false;
        }
        self.target = next;
        self.key = None;
        true
    }

    /// Records the latest overview key. Returns `true` when the key changed
    /// and the panel should redraw.
    pub fn observe_key(&mut self, next: Key) -> bool {
        if self.key.as_ref() == Some(&next) {
            return false;
        }
        self.key = Some(next);
        true
    }

    pub fn target(&self) -> Option<&Id> {
        self.target.as_ref()
    }

    pub fn key(&self) -> Option<&Key> {
        self.key.as_ref()
    }
}

/// Keeps the last highlighted outline section while the background draft
/// outline or editor layout is updating instead of flickering
/// `Some(s) -> None -> Some(s)` and redrawing the right panel twice on every
/// keystroke (#2803).
pub const fn should_hold_outline_section(
    editing: bool,
    draft_outline_pending: bool,
    has_top_visible_line: bool,
) -> bool {
    editing && (draft_outline_pending || !has_top_visible_line)
}

/// Updates the highlighted outline section. Returns `true` when it changed and
/// the right panel needs a deferred redraw.
pub fn update_outline_section(current: &mut Option<usize>, next: Option<usize>) -> bool {
    if *current == next {
        return false;
    }
    *current = next;
    true
}

/// Side effects requested by a document preparation status transition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContentChange {
    pub clear_loading_indicator: bool,
    pub land_pending: bool,
    pub notify: bool,
}

/// Applies the latest document preparation status to the cached `content_status`
/// and reports which side effects the Reader should perform.
pub fn apply_content_status(
    current: &mut Option<bool>,
    preparing: bool,
    preparation_ok: Option<bool>,
    has_pending_landing: bool,
) -> ContentChange {
    let status = (!preparing).then_some(preparation_ok).flatten();
    let notify = status != *current;
    if notify {
        *current = status;
    }
    ContentChange {
        clear_loading_indicator: status.is_some(),
        land_pending: status == Some(true) && has_pending_landing,
        notify,
    }
}

// Tests draw the panels uncached unless they ask for the cache
// (`CachedPanels`): gpui records `debug_selector` bounds only for subtrees it
// draws, not for a cached one it reuses, so a test looking up a panel row
// after a reused frame would find nothing, and an `is_none()` check would pass
// for the wrong reason.
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static CACHE_IN_TESTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(any(test, feature = "test-support"))]
pub fn cache_panels() -> bool {
    CACHE_IN_TESTS.with(std::cell::Cell::get)
}

/// Draws the panels through the cache in tests (`CachedPanels`, and the
/// `reader-test-support` harnesses).
#[cfg(any(test, feature = "test-support"))]
pub fn set_cache_in_tests(cached: bool) {
    CACHE_IN_TESTS.with(|cache| cache.set(cached));
}

#[cfg(not(any(test, feature = "test-support")))]
pub fn cache_panels() -> bool {
    true
}

/// Panels drawn through the cache, as in the app, for one test.
#[cfg(any(test, feature = "test-support"))]
pub struct CachedPanels(());

#[cfg(any(test, feature = "test-support"))]
impl CachedPanels {
    pub fn on() -> Self {
        set_cache_in_tests(true);
        Self(())
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for CachedPanels {
    fn drop(&mut self) {
        set_cache_in_tests(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_side_maps_slots_and_predicates() {
        assert_eq!(PanelSide::PAIR, [PanelSide::Left, PanelSide::Right]);
        assert_eq!(PanelSide::from_left(true), PanelSide::Left);
        assert_eq!(PanelSide::from_left(false), PanelSide::Right);
        assert_eq!(PanelSide::Left.index(), 0);
        assert_eq!(PanelSide::Right.index(), 1);
        assert!(PanelSide::Left.is_left());
        assert!(!PanelSide::Left.is_right());
        assert!(PanelSide::Right.is_right());
        assert!(!PanelSide::Right.is_left());
    }

    #[test]
    fn panel_body_selects_sidebar_outline_or_right_panel() {
        assert_eq!(
            panel_body(PanelSide::Left, true, true, DockPanelId::OnThisPage),
            PanelBody::Sidebar
        );
        assert_eq!(
            panel_body(PanelSide::Right, true, true, DockPanelId::OnThisPage),
            PanelBody::FileOutline
        );
        assert_eq!(
            panel_body(PanelSide::Right, true, true, DockPanelId::NoteHistory),
            PanelBody::RightPanel
        );
        assert_eq!(
            panel_body(PanelSide::Right, false, true, DockPanelId::OnThisPage),
            PanelBody::RightPanel
        );
        assert_eq!(
            panel_body(PanelSide::Right, true, false, DockPanelId::OnThisPage),
            PanelBody::RightPanel
        );
    }

    #[test]
    fn panel_wrapper_and_outline_clear_rules() {
        assert_eq!(
            panel_wrapper(PanelSide::Right, false),
            PanelWrapper::RightWithOutlineViewport
        );
        assert_eq!(
            panel_wrapper(PanelSide::Left, true),
            PanelWrapper::LeftWithOpenDrafts
        );
        assert_eq!(panel_wrapper(PanelSide::Left, false), PanelWrapper::Plain);

        assert!(should_clear_file_outline(false, true));
        assert!(should_clear_file_outline(true, false));
        assert!(!should_clear_file_outline(true, true));
    }

    #[test]
    fn har_watch_state_rebinds_and_deduplicates_keys() {
        let mut watch = HarWatchState::<u64, &str>::default();
        assert!(!watch.sync_target(None));
        assert!(watch.sync_target(Some(10)));
        assert!(!watch.sync_target(Some(10)));
        assert!(watch.observe_key("a"));
        assert!(!watch.observe_key("a"));
        assert!(watch.observe_key("b"));

        // Switching targets resets the cached key so the next observation notifies.
        assert!(watch.sync_target(Some(20)));
        assert_eq!(watch.key(), None);
        assert!(watch.observe_key("b"));
    }

    #[test]
    fn outline_section_hold_and_update() {
        assert!(!should_hold_outline_section(false, true, false));
        assert!(should_hold_outline_section(true, true, true));
        assert!(should_hold_outline_section(true, false, false));
        assert!(!should_hold_outline_section(true, false, true));

        let mut section = Some(1);
        assert!(!update_outline_section(&mut section, Some(1)));
        assert!(update_outline_section(&mut section, Some(2)));
        assert_eq!(section, Some(2));
    }

    #[test]
    fn content_status_transitions() {
        let mut current = None;
        // Still preparing: no change, no landing.
        assert_eq!(
            apply_content_status(&mut current, true, Some(true), true),
            ContentChange::default()
        );
        assert_eq!(current, None);

        // Finished ok with pending landing: clear indicator, land, notify.
        assert_eq!(
            apply_content_status(&mut current, false, Some(true), true),
            ContentChange {
                clear_loading_indicator: true,
                land_pending: true,
                notify: true,
            }
        );
        assert_eq!(current, Some(true));

        // Same status again: still clears indicator, no notify.
        assert_eq!(
            apply_content_status(&mut current, false, Some(true), false),
            ContentChange {
                clear_loading_indicator: true,
                land_pending: false,
                notify: false,
            }
        );

        // Failed parse: notifies, clears indicator, does not land.
        assert_eq!(
            apply_content_status(&mut current, false, Some(false), true),
            ContentChange {
                clear_loading_indicator: true,
                land_pending: false,
                notify: true,
            }
        );
        assert_eq!(current, Some(false));
    }

    #[test]
    fn cached_panels_guard_toggles_and_restores() {
        assert!(!cache_panels());
        {
            let _guard = CachedPanels::on();
            assert!(cache_panels());
        }
        assert!(!cache_panels());
    }
}
