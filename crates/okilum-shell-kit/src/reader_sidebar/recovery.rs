//! A sidebar state that exists but could not be read when it was loaded
//! (#4245). The session goes on with an empty one, and nothing replaces the
//! file until it has been read again. What this session did is then put into
//! the saved state once; from there on it is saved like any other.
use super::{State, RECENT_KEPT};
use anyhow::{Context as _, Result};
use okilum_core::link_rewrite::moved_path;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// Pauses before each attempt to read the file again. Every later save starts
/// the attempts anew, and the end of the session makes a last one.
pub const ATTEMPTS: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_secs(2),
    Duration::from_secs(10),
    Duration::from_secs(60),
];

/// Kept in recency order, as the project lists are.
const PROJECTS_KEPT: usize = 32;

/// What the fields of an unread [`State`] cannot tell: removals, renames, and
/// whether an unset value was chosen.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Session {
    unpinned: BTreeSet<String>,
    recent_cleared: bool,
    moves: Vec<(String, String)>,
    /// `reader-ui.json` supplied the sections and hidden files, as at any
    /// start; the copies in the sidebar file do not override it.
    layout_restored: bool,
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

    /// Put this session's changes into the `saved` state, now that it is read.
    /// Whatever was not clearly changed keeps its saved value. Returns false,
    /// and changes nothing, unless this state is unread.
    pub fn recover(&mut self, saved: Self) -> bool {
        let Some(session) = self.unread.take() else {
            return false;
        };
        let mine = std::mem::take(self);
        let mut next = saved;

        for (from, to) in &session.moves {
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

        next.now_collapsed.extend(mine.now_collapsed);
        next.now_expanded.extend(mine.now_expanded);
        next.nav_all_vault.extend(mine.nav_all_vault);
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
        next.open_area = mine.open_area.or(next.open_area);
        next.areas = mine.areas.or(next.areas);
        next.now_offer_answered |= mine.now_offer_answered;
        next.agents_offer_answered |= mine.agents_offer_answered;
        next.logs_offer_answered |= mine.logs_offer_answered;
        next.sync_offer_answered |= mine.sync_offer_answered;
        next.stignore_declined |= mine.stignore_declined;
        next.open_drafts_collapsed |= mine.open_drafts_collapsed;
        if session.layout_restored {
            next.collapsed = mine.collapsed;
            next.properties_collapsed = mine.properties_collapsed;
            next.show_hidden = mine.show_hidden;
        } else {
            next.collapsed.extend(mine.collapsed);
            next.properties_collapsed |= mine.properties_collapsed;
            next.show_hidden |= mine.show_hidden;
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
        true
    }

    /// The end of a session that is still unread: a last attempt to add its
    /// changes. A file that cannot be read stays as it is.
    pub fn save_unread(mut self, path: &Path) -> Result<()> {
        let _guard = super::saving();
        let saved = Self::read(path).context("The saved sidebar state is kept")?;
        self.recover(saved.unwrap_or_default());
        self.save(path)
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

/// Read the state again off the UI thread. One read per file at a time: on a
/// network home that does not answer, attempts must not pile up blocked
/// threads. `None` means not now. Damaged contents count as an empty state;
/// the save that follows sets them aside.
pub fn read_again(path: &Path) -> Option<State> {
    static READING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
    let reading = || READING.lock().unwrap_or_else(|error| error.into_inner());
    if !reading().insert(path.to_owned()) {
        return None;
    }
    let read = State::read(path);
    reading().remove(path);
    read.inspect_err(|error| {
        diagnostic_error!("The saved sidebar state is kept, it cannot be read: {error}");
    })
    .ok()
    .map(Option::unwrap_or_default)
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
