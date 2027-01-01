//! Reader startup state and start-screen data shared by the shell crates.
use crate::{
    draft_storage::Listed,
    reader_history::ReadingHistory,
    reader_recent_vaults::{self, Status, Unavailable},
    vault_name,
};
use gpui::{AnyWindowHandle, App, BackgroundExecutor, Global, Task};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct Startup {
    superseded: bool,
    requested: bool,
    entry: Option<AnyWindowHandle>,
    launching: bool,
    fell_back: bool,
}

impl Global for Startup {}

impl Startup {
    /// Explicit delivery wins even before its window comes up.
    pub fn request(&mut self) {
        self.requested = true;
    }

    /// A window has come up. Startup's own window can still allow a fallback.
    pub fn supersede(&mut self) {
        self.superseded = true;
    }

    pub fn superseded(&self) -> bool {
        self.superseded
    }

    pub fn begin_launch(&mut self) {
        self.launching = true;
        self.fell_back = false;
    }

    pub fn finish_launch(&mut self) {
        self.launching = false;
    }

    pub fn launching(&self) -> bool {
        self.launching
    }

    /// Claim the one fallback for this launch. An unsuccessful saved window
    /// does not prevent a fallback while it is the only window left.
    pub fn begin_fallback(
        &mut self,
        all_closed: bool,
        nothing_else: impl FnOnce() -> bool,
    ) -> bool {
        if self.requested || self.fell_back || all_closed || (self.superseded && !nothing_else()) {
            return false;
        }
        self.fell_back = true;
        true
    }

    pub fn entry_window(&self) -> Option<AnyWindowHandle> {
        self.entry
    }

    pub fn set_entry_window(&mut self, window: Option<AnyWindowHandle>) {
        self.entry = window;
    }
}

/// Saved windows that are still waiting for their folders.
#[derive(Default)]
pub struct Unopened {
    windows: Vec<AnyWindowHandle>,
    untold: Vec<PathBuf>,
    again: Vec<AnyWindowHandle>,
    // Retry or a successful load invalidates the pending close request.
    closing: Vec<(AnyWindowHandle, usize)>,
    requests: usize,
}

impl Global for Unopened {}

impl Unopened {
    pub fn asked(&self, window: AnyWindowHandle) -> Option<usize> {
        self.closing
            .iter()
            .find(|(other, _)| *other == window)
            .map(|(_, id)| *id)
    }

    pub fn request_close(&mut self, window: AnyWindowHandle) -> (AnyWindowHandle, usize) {
        self.requests += 1;
        let request = (window, self.requests);
        self.closing.push(request);
        request
    }

    pub fn has_close_requests(&self) -> bool {
        !self.closing.is_empty()
    }

    pub fn loads_again(&mut self, window: AnyWindowHandle) {
        self.closing.retain(|(other, _)| *other != window);
        if !self.again.contains(&window) {
            self.again.push(window);
        }
    }

    pub fn reloading(&self, window: AnyWindowHandle) -> bool {
        self.again.contains(&window) && self.asked(window).is_none()
    }

    pub fn add(&mut self, window: AnyWindowHandle) {
        if !self.windows.contains(&window) {
            self.windows.push(window);
        }
    }

    pub fn contains(&self, window: AnyWindowHandle) -> bool {
        self.windows.contains(&window)
    }

    pub fn tell(&mut self, roots: Vec<PathBuf>) {
        for root in roots {
            if !self.untold.contains(&root) {
                self.untold.push(root);
            }
        }
    }

    pub fn untold(&self) -> &[PathBuf] {
        &self.untold
    }

    pub fn take_for_replacement(&mut self) -> (Vec<AnyWindowHandle>, Vec<PathBuf>) {
        (
            std::mem::take(&mut self.windows),
            std::mem::take(&mut self.untold),
        )
    }
}

/// A notice above the start screen's recents list.
#[derive(Clone, Debug)]
pub struct Notice {
    pub text: String,
    pub root: Option<PathBuf>,
}

impl Notice {
    pub fn unopened(root: &Path, reason: Option<String>, cx: &App) -> Self {
        let name = vault_name::shown(root, cx);
        let reason = reason.unwrap_or_else(|| "it can’t be opened right now".into());
        Self {
            text: format!("Couldn’t reopen “{name}”: {reason}."),
            root: Some(root.to_path_buf()),
        }
    }

    pub fn list_update_failed(root: Option<PathBuf>) -> Self {
        Self {
            text: "The list couldn’t be updated. Try again.".into(),
            root,
        }
    }
}

/// One row of the recents list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Draft(PathBuf),
    Vault(PathBuf),
}

/// What the start screen lists besides the vault roots, read off the UI thread.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub drafts: Vec<Listed>,
    pub archived_drafts: Vec<Listed>,
    /// When each vault was last opened (seconds since the epoch).
    pub last_opened: HashMap<PathBuf, u64>,
    pub default_root: Option<PathBuf>,
    /// Vaults last seen on a network volume.
    pub network: BTreeSet<PathBuf>,
}

#[derive(Default)]
pub struct EntryState {
    pub directory: Option<PathBuf>,
    pub status: HashMap<PathBuf, Status>,
    pub notice: Option<Notice>,
    pub listing: Listing,
}

impl EntryState {
    pub fn unavailable(&self, root: &Path) -> Option<&Unavailable> {
        self.status.get(root).and_then(Status::unavailable)
    }

    pub fn first_launch(&self, roots: &[PathBuf]) -> bool {
        roots.is_empty()
            && self.listing.drafts.is_empty()
            && self.listing.archived_drafts.is_empty()
    }

    pub fn first_available(&self, rows: &[Row]) -> usize {
        rows.iter()
            .position(|row| matches!(row, Row::Vault(root) if self.unavailable(root).is_none()))
            .unwrap_or(0)
    }

    pub fn check(
        &self,
        roots: Vec<PathBuf>,
        executor: &BackgroundExecutor,
    ) -> Task<Vec<(PathBuf, Status)>> {
        let network = self.listing.network.clone();
        executor.spawn(async move {
            reader_recent_vaults::check_all(&roots, &network, reader_recent_vaults::CHECK_PATIENCE)
        })
    }

    /// Update the statuses and report whether any of the checked roots are unavailable.
    pub fn apply_checks(&mut self, checked: Vec<(PathBuf, Status)>) -> bool {
        let unavailable = checked
            .iter()
            .any(|(_, status)| status.unavailable().is_some());
        self.status.extend(checked);
        unavailable
    }

    pub fn remove_vault(&mut self, root: &Path) {
        self.status.remove(root);
        if self
            .notice
            .as_ref()
            .and_then(|notice| notice.root.as_deref())
            == Some(root)
        {
            self.notice = None;
        }
    }

    pub fn set_hidden(
        &self,
        roots: Vec<PathBuf>,
        hidden: bool,
        executor: &BackgroundExecutor,
    ) -> Task<anyhow::Result<()>> {
        let directory = self.directory.clone();
        executor.spawn(async move {
            let Some(directory) = directory else {
                return Ok(());
            };
            if hidden {
                ReadingHistory::hide_roots(&directory, &roots)
            } else {
                ReadingHistory::unhide_roots(&directory, &roots)
            }
        })
    }

    pub fn discard_draft(&mut self, file: &Path) {
        self.listing.drafts.retain(|draft| {
            draft.file != file && draft.file.canonicalize().ok().as_deref() != Some(file)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_delivery_blocks_fallback_even_before_a_window_opens() {
        let mut startup = Startup::default();
        startup.request();
        startup.supersede();
        assert!(!startup.begin_fallback(false, || true));
    }

    #[test]
    fn fallback_waits_for_other_windows_and_is_claimed_once_per_launch() {
        let mut startup = Startup::default();
        startup.begin_launch();
        startup.supersede();
        assert!(!startup.begin_fallback(false, || false));
        assert!(!startup.begin_fallback(true, || true));
        assert!(startup.begin_fallback(false, || true));
        assert!(!startup.begin_fallback(false, || true));
        startup.finish_launch();
        assert!(!startup.launching());
        startup.begin_launch();
        assert!(startup.launching());
        assert!(startup.begin_fallback(false, || true));
    }

    #[test]
    fn replacement_consumes_each_unopened_root_once_in_order() {
        let mut state = Unopened::default();
        let first = PathBuf::from("first");
        let second = PathBuf::from("second");
        state.tell(vec![first.clone(), second.clone()]);
        state.tell(vec![first.clone()]);
        assert_eq!(state.untold(), &[first.clone(), second.clone()]);
        assert_eq!(state.take_for_replacement().1, vec![first, second]);
        assert!(state.untold().is_empty());
    }

    #[test]
    fn selects_the_first_available_vault_and_clears_only_its_own_notice() {
        let missing = PathBuf::from("missing");
        let ready = PathBuf::from("ready");
        let mut state = EntryState {
            notice: Some(Notice::list_update_failed(Some(missing.clone()))),
            ..Default::default()
        };
        assert!(state.apply_checks(vec![
            (
                missing.clone(),
                Status::Unavailable(Unavailable::CantOpen("missing".into()))
            ),
            (ready.clone(), Status::Ready),
        ]));
        assert_eq!(
            state.first_available(&[
                Row::Draft(PathBuf::from("untitled")),
                Row::Vault(missing.clone()),
                Row::Vault(ready.clone()),
            ]),
            2
        );
        state.remove_vault(&ready);
        assert!(state.notice.is_some());
        state.remove_vault(&missing);
        assert!(state.notice.is_none());
        assert!(state.unavailable(&missing).is_none());
    }
}
