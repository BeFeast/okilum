//! A sidebar state that exists but could not be read when it was loaded
//! (#4245). The session goes on with an empty one, and nothing replaces the
//! file until it has been read again. What this session did is then put into
//! the latest saved state in one transaction. The session stays unread until
//! that is committed; from there on it is saved like any other.
use super::{Section, State, RECENT_KEPT};
use anyhow::{Context as _, Result};
use okilum_core::link_rewrite::moved_path;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::Duration;

/// Pauses before each attempt to read the file again. Every later save starts
/// the attempts anew, and the end of the session makes a last one.
pub const ATTEMPTS: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_secs(2),
    Duration::from_secs(10),
    Duration::from_secs(60),
];

/// How often a commit starts again because another process saved meanwhile.
const COMMIT_ATTEMPTS: usize = 5;

/// Kept in recency order, as the project lists are.
const PROJECTS_KEPT: usize = 32;

/// Something the user can turn on and off again. Once touched, the session's
/// value wins over the saved one, also when it is back at its default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Choice {
    Area,
    Drafts,
    Hidden,
    NavVault,
    NowCollapsed,
    NowExpanded,
    Section,
    Stignore,
}

/// What the fields of an unread [`State`] cannot tell: removals, renames, and
/// whether an unset value was chosen.
#[derive(Clone, Debug, Default)]
pub(super) struct Session {
    /// One per load, shared by its snapshots: a later load of the same file is
    /// another session.
    shared: Arc<Mutex<Shared>>,
    chosen: BTreeSet<(Choice, String)>,
    unpinned: BTreeSet<String>,
    recent_cleared: bool,
    moves: Vec<(String, String)>,
    /// `reader-ui.json` supplied the sections and hidden files, as at any
    /// start; the copies in the sidebar file do not override it.
    layout_restored: bool,
}

#[derive(Debug, Default)]
struct Shared {
    /// How many of `moves` the file already has.
    moves_saved: usize,
    /// The final save has taken over; older snapshots must not follow it.
    closed: bool,
}

impl Session {
    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn chose(&self, choice: Choice, key: &str) -> bool {
        self.chosen.contains(&(choice, key.to_owned()))
    }
}

/// The recorded changes; `shared` tells sessions apart, not contents.
impl PartialEq for Session {
    fn eq(&self, other: &Self) -> bool {
        self.chosen == other.chosen
            && self.unpinned == other.unpinned
            && self.recent_cleared == other.recent_cleared
            && self.moves == other.moves
            && self.layout_restored == other.layout_restored
    }
}

/// The saves one load of a sidebar asked for. Only the latest counts, and it
/// is pending until it has reached the file.
#[derive(Debug, Default)]
pub struct Saves {
    latest: AtomicU64,
    saved: AtomicU64,
}

impl Saves {
    /// Number the next save among those of all windows on `path`; older ones
    /// of this load are void.
    pub fn next(&self, path: &Path) -> u64 {
        let sequence = super::saving(path).ask();
        self.latest.store(sequence, SeqCst);
        sequence
    }

    pub fn is_latest(&self, sequence: u64) -> bool {
        self.latest.load(SeqCst) == sequence
    }

    pub fn saved(&self, sequence: u64) {
        self.saved.fetch_max(sequence, SeqCst);
    }

    /// Everything asked for so far is in the file.
    pub fn settled(&self) {
        self.saved(self.latest.load(SeqCst));
    }

    fn pending(&self) -> bool {
        self.saved.load(SeqCst) < self.latest.load(SeqCst)
    }
}

/// The last attempt of a session to save its changes.
#[derive(Clone)]
struct Final {
    state: State,
    saves: Arc<Saves>,
    /// The save it takes over, which may have finished meanwhile.
    sequence: u64,
}

impl Final {
    fn save(mut self, path: &Path) -> Result<()> {
        if self.state.is_unread() {
            return self.state.commit(path, self.sequence, || {}).map(drop);
        }
        let file = super::saving(path);
        if self.saves.saved.load(SeqCst) >= self.sequence || file.superseded(self.sequence) {
            return Ok(());
        }
        // The vault may be gone by now: its next save identifies new entries.
        let previous = State::read(path).context("The saved sidebar state is kept")?;
        self.state.path_identities = previous.unwrap_or_default().path_identities;
        self.state.save(path)?;
        file.saved(self.sequence);
        Ok(())
    }
}

/// Final saves not finished yet, by file, in the order the sessions ended.
/// While there are any, a new session of the file starts unread.
static CLOSING: Mutex<BTreeMap<PathBuf, VecDeque<Final>>> = Mutex::new(BTreeMap::new());

fn closing() -> MutexGuard<'static, BTreeMap<PathBuf, VecDeque<Final>>> {
    CLOSING.lock().unwrap_or_else(|error| error.into_inner())
}

/// Run the final saves of `path`, oldest first, whichever task got here. The
/// caller holds the lock of the file.
fn finish(path: &Path) {
    loop {
        let next = closing().get(path).and_then(|queue| queue.front().cloned());
        let Some(next) = next else {
            return;
        };
        if let Err(error) = next.save(path) {
            diagnostic_error!("Could not save sidebar state: {error:#}");
        }
        let mut closing = closing();
        if let Some(queue) = closing.get_mut(path) {
            queue.pop_front();
            if queue.is_empty() {
                closing.remove(path);
            }
        }
    }
}

/// A registered final save, to be run off the UI thread.
pub struct FinalSave(PathBuf);

impl FinalSave {
    /// Returns once this save and those registered before it are done.
    pub fn commit(self) {
        let file = super::saving(&self.0);
        let _guard = file.lock.lock().unwrap_or_else(|error| error.into_inner());
        finish(&self.0);
    }
}

/// `saved` with the entries of `mine`, minus those switched off on purpose.
fn chosen_set<T: Ord>(saved: &mut BTreeSet<T>, mine: BTreeSet<T>, chosen: impl Fn(&T) -> bool) {
    saved.retain(|key| mine.contains(key) || !chosen(key));
    saved.extend(mine);
}

/// The bytes of a file, or `None` for a missing one.
pub(super) fn contents(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// `first` followed by the entries of `then` it does not have.
fn joined<T>(first: Vec<T>, then: Vec<T>, key: impl Fn(&T) -> &str) -> Vec<T> {
    let mut seen = BTreeSet::new();
    first
        .into_iter()
        .chain(then)
        .filter(|entry| seen.insert(key(entry).to_owned()))
        .collect()
}

impl State {
    /// The saved state exists, but this one was started without it.
    pub fn is_unread(&self) -> bool {
        self.unread.is_some()
    }

    pub(super) fn unread() -> Self {
        Self {
            unread: Some(Box::default()),
            ..Self::default()
        }
    }

    /// [`Self::load`] for a new session. A final save of the same file that
    /// is still under way counts as an unread state: it must come first.
    pub fn open(path: &Path) -> Self {
        if closing().contains_key(path) {
            return Self::unread();
        }
        Self::load(path)
    }

    /// Whether `other` is a snapshot of this load that can still be recovered.
    pub fn same_unread(&self, other: &Self) -> bool {
        matches!((&self.unread, &other.unread), (Some(a), Some(b)) if Arc::ptr_eq(&a.shared, &b.shared))
    }

    /// Commit this snapshot off the UI thread. `None` means not now: the file
    /// cannot be read or written, or another save of it is under way.
    /// `sequence` is the number of the save it serves.
    pub fn try_commit(&self, path: &Path, sequence: u64) -> Option<Self> {
        let file = super::saving(path);
        // On a network home that does not answer, attempts must not pile up.
        let _guard = match file.lock.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        // Earlier sessions first; this one need not wait for their tasks.
        finish(path);
        if self.unread.as_ref().is_none_or(|s| s.shared().closed) {
            return None;
        }
        self.commit(path, sequence, || {})
            .inspect_err(|error| diagnostic_error!("{error:#}"))
            .ok()
    }

    /// One transaction, under the lock of the file: read the latest contents,
    /// put this session's changes into them and replace the file. If another
    /// process changed it since, start again from what that one saved.
    fn commit(&self, path: &Path, sequence: u64, mut after_read: impl FnMut()) -> Result<Self> {
        let session = self
            .unread
            .as_ref()
            .context("This state is saved as usual")?;
        for _ in 0..COMMIT_ATTEMPTS {
            let read = contents(path).context("The saved sidebar state is kept")?;
            let saved = match &read {
                Some(bytes) => Self::parse(bytes),
                None => Some(Self::default()),
            };
            after_read();
            let invalid = saved.is_none();
            let mut next = self.clone();
            next.merge(saved.unwrap_or_default());
            if contents(path).context("The saved sidebar state is kept")? != read {
                continue;
            }
            if invalid {
                set_aside(path)?;
            }
            next.replace(path)?;
            super::saving(path).saved(sequence);
            session.shared().moves_saved = session.moves.len();
            return Ok(next);
        }
        anyhow::bail!("The saved sidebar state keeps changing; it is kept")
    }

    /// Take over what [`Self::try_commit`] saved of `snapshot`, with anything
    /// changed since; then this state is saved as usual. Returns whether there
    /// are such changes, or `None` if the snapshot is of another load.
    pub fn settle(&mut self, snapshot: &Self, committed: Self) -> Option<bool> {
        if !self.same_unread(snapshot) {
            return None;
        }
        let changed = *self != *snapshot;
        if changed {
            self.merge(committed);
        } else {
            *self = committed;
        }
        Some(changed)
    }

    /// End the session. If it is unread or has a pending save, register its
    /// final save; otherwise the file is left as it is, since another window
    /// may have saved it. Older snapshots and saves are void from here on.
    pub fn close(&self, path: &Path, saves: &Arc<Saves>) -> Option<FinalSave> {
        match &self.unread {
            Some(session) => session.shared().closed = true,
            None if saves.pending() => {}
            None => return None,
        }
        let last = Final {
            state: self.clone(),
            saves: saves.clone(),
            sequence: saves.latest.swap(u64::MAX, SeqCst),
        };
        let mut closing = closing();
        closing.entry(path.to_owned()).or_default().push_back(last);
        Some(FinalSave(path.to_owned()))
    }

    /// Put this session's changes into the `saved` state. Whatever was not
    /// clearly changed keeps its saved value.
    fn merge(&mut self, saved: Self) {
        let Some(session) = self.unread.take() else {
            return;
        };
        let mine = std::mem::take(self);
        let mut next = saved;

        for (from, to) in session.moves.iter().skip(session.shared().moves_saved) {
            let recent = next.recent.iter_mut().map(|(path, _)| path);
            for path in next.pinned.iter_mut().chain(recent) {
                *path = moved_path(path, from, to);
            }
        }
        next.pinned.retain(|path| !session.unpinned.contains(path));
        next.pinned = joined(next.pinned, mine.pinned, |path| path);
        if session.recent_cleared {
            next.recent.clear();
            if let Some(archive) = &mut next.archive_shortcuts {
                archive.recent.clear();
            }
        }
        next.recent = joined(mine.recent, next.recent, |(path, _)| path);
        next.recent.truncate(RECENT_KEPT);
        next.recent_projects = joined(mine.recent_projects, next.recent_projects, |path| path);
        next.recent_projects.truncate(PROJECTS_KEPT);
        next.recent_t3_projects = joined(mine.recent_t3_projects, next.recent_t3_projects, |id| id);
        next.recent_t3_projects.truncate(PROJECTS_KEPT);

        chosen_set(&mut next.now_collapsed, mine.now_collapsed, |key| {
            session.chose(Choice::NowCollapsed, key)
        });
        chosen_set(&mut next.now_expanded, mine.now_expanded, |key| {
            session.chose(Choice::NowExpanded, key)
        });
        chosen_set(&mut next.nav_all_vault, mine.nav_all_vault, |key| {
            session.chose(Choice::NavVault, key)
        });
        next.moved_uncertain.extend(mine.moved_uncertain);

        if mine.saved_left_mode.is_some() {
            next.saved_left_mode = mine.saved_left_mode;
            next.left_mode = mine.left_mode;
        }
        next.now_enabled = mine.now_enabled.or(next.now_enabled);
        if mine.all_files_at > next.all_files_at {
            next.all_files = mine.all_files;
            next.all_files_at = mine.all_files_at;
        }
        if mine.open_area.is_some() || session.chose(Choice::Area, "") {
            next.open_area = mine.open_area;
        }
        next.areas = mine.areas.or(next.areas);
        next.now_offer_answered |= mine.now_offer_answered;
        next.agents_offer_answered |= mine.agents_offer_answered;
        next.logs_offer_answered |= mine.logs_offer_answered;
        next.sync_offer_answered |= mine.sync_offer_answered;
        if mine.stignore_declined || session.chose(Choice::Stignore, "") {
            next.stignore_declined = mine.stignore_declined;
        }
        if mine.open_drafts_collapsed || session.chose(Choice::Drafts, "") {
            next.open_drafts_collapsed = mine.open_drafts_collapsed;
        }
        if session.layout_restored {
            next.collapsed = mine.collapsed;
            next.properties_collapsed = mine.properties_collapsed;
            next.show_hidden = mine.show_hidden;
        } else {
            let chosen = |section: &Section| session.chose(Choice::Section, section.label());
            chosen_set(&mut next.collapsed, mine.collapsed, chosen);
            if mine.properties_collapsed || chosen(&Section::Properties) {
                next.properties_collapsed = mine.properties_collapsed;
            }
            if mine.show_hidden || session.chose(Choice::Hidden, "") {
                next.show_hidden = mine.show_hidden;
            }
        }
        // A baseline taken without the saved one dates every note as old.
        if !next.baseline_taken {
            next.first_seen = mine.first_seen;
            next.baseline_taken = mine.baseline_taken;
        }

        next.files_revealed = mine.files_revealed;
        next.all_topics = mine.all_topics;
        next.area_followed = mine.area_followed;
        *self = next;
    }

    /// The user set `key` of `choice`, whatever its value is now.
    pub fn chose(&mut self, choice: Choice, key: &str) {
        if let Some(session) = &mut self.unread {
            session.chosen.insert((choice, key.to_owned()));
        }
    }

    /// Empty the Recent list, returning what it held.
    pub fn clear_recent(&mut self) -> Vec<(String, u64)> {
        if let Some(session) = &mut self.unread {
            session.recent_cleared = true;
        }
        std::mem::take(&mut self.recent)
    }

    /// Undo [`Self::clear_recent`] with the list to show again.
    pub fn restore_recent(&mut self, recent: Vec<(String, u64)>) {
        if let Some(session) = &mut self.unread {
            session.recent_cleared = false;
        }
        self.recent = recent;
    }

    /// Follow a rename or move of a file or folder made in Okilum.
    pub fn follow_move(&mut self, from: &str, to: &str) {
        let recent = self.recent.iter_mut().map(|(path, _)| path);
        for path in self.pinned.iter_mut().chain(recent) {
            *path = moved_path(path, from, to);
        }
        if let Some(session) = &mut self.unread {
            session.unpinned = std::mem::take(&mut session.unpinned)
                .iter()
                .map(|path| moved_path(path, from, to))
                .collect();
            session.moves.push((from.to_owned(), to.to_owned()));
        }
    }

    /// Apply the sections and hidden files saved with the window layout.
    pub fn restore_layout(&mut self, layout: &crate::reader_ui_state::Layout) {
        self.collapsed = layout.collapsed.clone();
        self.properties_collapsed = layout.properties_collapsed;
        self.show_hidden = layout.show_hidden;
        if let Some(session) = &mut self.unread {
            session.layout_restored = true;
        }
    }

    pub(super) fn note_pin(&mut self, path: &str, pinned: bool) {
        if let Some(session) = &mut self.unread {
            if pinned {
                session.unpinned.remove(path);
            } else {
                session.unpinned.insert(path.to_owned());
            }
        }
    }
}

/// Move contents this build cannot use out of the way of the next save, so a
/// newer build or a person can still use them.
pub(super) fn set_aside(path: &Path) -> Result<()> {
    let aside = path.with_extension(format!("invalid-{}.json", uuid::Uuid::new_v4()));
    std::fs::rename(path, &aside).context("Cannot set aside the invalid sidebar state")?;
    diagnostic_error!("The sidebar state was invalid and was set aside");
    Ok(())
}

#[cfg(test)]
mod tests;
