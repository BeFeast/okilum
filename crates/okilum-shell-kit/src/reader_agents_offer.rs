//! Folder-scoped state for the contextual Agents offer.

use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct OfferState {
    root: Option<PathBuf>,
    relevant: bool,
    checking: bool,
    generation: u64,
}

pub struct RelevanceCheck {
    root: PathBuf,
    generation: u64,
}

impl RelevanceCheck {
    pub fn root(&self) -> &Path {
        &self.root
    }
}

pub fn accepts_offer(single_file: bool, agents_enabled: bool) -> bool {
    !single_file && !agents_enabled
}

impl OfferState {
    pub fn refresh(
        &mut self,
        root: &Path,
        eligible: bool,
        answered: bool,
    ) -> Option<RelevanceCheck> {
        if !eligible || answered || self.root.as_deref() == Some(root) {
            return None;
        }
        self.root = Some(root.to_owned());
        self.relevant = false;
        Some(self.start_check(root))
    }

    /// An activation may retry a settled negative result, but never overlap a check.
    pub fn recheck(
        &mut self,
        root: &Path,
        eligible: bool,
        answered: bool,
    ) -> Option<RelevanceCheck> {
        if !eligible
            || answered
            || self.root.as_deref() != Some(root)
            || self.relevant
            || self.checking
        {
            return None;
        }
        Some(self.start_check(root))
    }

    fn start_check(&mut self, root: &Path) -> RelevanceCheck {
        self.generation = self.generation.wrapping_add(1);
        self.checking = true;
        RelevanceCheck {
            root: root.to_owned(),
            generation: self.generation,
        }
    }

    /// Reports whether applying the result changed relevance and needs a redraw.
    pub fn complete(&mut self, root: &Path, check: RelevanceCheck, relevant: bool) -> bool {
        if root != check.root
            || self.root.as_deref() != Some(root)
            || self.generation != check.generation
        {
            return false;
        }
        self.checking = false;
        let changed = self.relevant != relevant;
        self.relevant = relevant;
        changed
    }

    pub fn is_visible(&self, root: &Path, eligible: bool, answered: bool) -> bool {
        eligible && !answered && self.root.as_deref() == Some(root) && self.relevant
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positive_result_is_visible_only_in_an_eligible_unanswered_folder() {
        let root = Path::new("notes");
        let mut state = OfferState::default();
        for (single_file, enabled) in [(true, false), (false, true), (true, true)] {
            assert!(state
                .refresh(root, accepts_offer(single_file, enabled), false)
                .is_none());
        }
        let eligible = accepts_offer(false, false);
        assert!(state.refresh(root, eligible, true).is_none());
        assert!(!state.is_visible(root, eligible, false));
        let check = state.refresh(root, eligible, false).unwrap();
        assert!(!state.is_visible(root, eligible, false));
        assert!(state.complete(root, check, true));
        assert!(state.is_visible(root, eligible, false));
        assert!(!state.is_visible(root, false, false));
        assert!(!state.is_visible(root, eligible, true));
        assert!(!state.is_visible(Path::new("other"), eligible, false));
    }

    #[test]
    fn activation_retries_only_a_settled_negative_for_the_same_root() {
        let root = Path::new("notes");
        let mut state = OfferState::default();
        assert!(state.recheck(root, true, false).is_none());
        let check = state.refresh(root, true, false).unwrap();
        assert!(state.recheck(root, true, false).is_none());
        assert!(!state.complete(root, check, false));
        assert!(state.refresh(root, true, false).is_none());
        assert!(state.recheck(root, true, true).is_none());
        assert!(state.recheck(root, false, false).is_none());
        assert!(state.recheck(Path::new("other"), true, false).is_none());
        let retry = state.recheck(root, true, false).unwrap();
        assert!(state.recheck(root, true, false).is_none());
        assert!(state.complete(root, retry, true));
        assert!(state.recheck(root, true, false).is_none());
    }

    #[test]
    fn stale_results_cannot_update_a_different_or_reopened_folder() {
        let root = Path::new("notes");
        let other = Path::new("other");
        let mut state = OfferState::default();
        let earlier = state.refresh(root, true, false).unwrap();
        let other_check = state.refresh(other, true, false).unwrap();
        let current = state.refresh(root, true, false).unwrap();
        assert!(!state.complete(root, other_check, true));
        assert!(!state.complete(root, earlier, true));
        assert!(!state.is_visible(root, true, false));
        assert!(state.recheck(root, true, false).is_none());
        assert!(state.complete(root, current, true));
        assert!(state.is_visible(root, true, false));
    }

    #[test]
    fn result_requires_the_current_folder_even_when_no_new_check_was_started() {
        let root = Path::new("notes");
        let mut state = OfferState::default();
        let check = state.refresh(root, true, false).unwrap();
        assert!(!state.complete(Path::new("other"), check, true));
        assert!(!state.is_visible(root, true, false));
    }
}
