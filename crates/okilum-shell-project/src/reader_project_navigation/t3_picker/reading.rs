//! What the T3 part of a dashboard knows about its threads, by one rule for
//! the vault's Пульт and for a project's own (#4233, #4266, #4267, #4268):
//!
//! - `None`, loading: a source has not finished its read on this connection.
//!   Rows known from before stay visible meanwhile.
//! - `Some(false)`, failed: all sources finished, at least one with an error.
//!   [`Directory::thread_failures`] names each one; the other rows stay.
//! - `Some(true)`, complete: only now may a card without rows say «nothing».
//!
//! The sources of the vault are the connected T3, each of its projects and
//! every linked computer; those of a project are its own computer and itself.
//! No chosen T3 connection, and a T3 without environment links, have nothing
//! to read.
use super::*;

impl Directory {
    pub(super) fn threads_complete(&self) -> Option<bool> {
        let primary = self.primary_threads_complete()?;
        Some(primary && self.thread_errors.is_empty() && self.linked_complete()?)
    }

    pub(super) fn project_threads_complete(&self, entry: &T3Entry) -> Option<bool> {
        if portfolio::is_folder_entry(&entry.id)
            && entry.project.appearance.executor_project.is_none()
        {
            // A vault folder without a T3 project has no threads to read.
            return Some(true);
        }
        match &entry.peer {
            Some(peer) => self.peer_threads_complete(&peer.environment_id, entry),
            None => Some(self.primary_threads_complete()? && self.thread_error(entry).is_none()),
        }
    }

    pub(super) fn primary_threads_complete(&self) -> Option<bool> {
        if self.threads_failed {
            // Settings that could not be read may still name a T3.
            let unreadable = |error: &str| error != NO_CONNECTION;
            return Some(self.origin.is_none() && !self.error.as_deref().is_some_and(unreadable));
        }
        if self.threads_read || self.worker.is_none() {
            return Some(true);
        }
        // A worker that ended without a read has nothing to say about threads.
        self.finished.then_some(self.origin.is_none())
    }

    /// Why the threads of `entry` could not be read, when only its project or
    /// its computer failed.
    pub(super) fn thread_error(&self, entry: &T3Entry) -> Option<&str> {
        match &entry.peer {
            Some(peer) => self.linked_error(&peer.environment_id),
            None => self
                .thread_errors
                .get(linked::raw_project_id(entry))
                .map(String::as_str),
        }
    }

    /// Every failed source by name, for the vault's Пульт.
    pub(super) fn thread_failures(&self) -> Vec<String> {
        let connection = self.error.clone().filter(|_| self.threads_failed);
        let projects = self.thread_errors.iter().map(|(id, error)| {
            let name = self.projects.get(id).map_or(id, |project| &project.title);
            format!("{name}: {error}")
        });
        let computers = self
            .linked_groups()
            .into_iter()
            .filter_map(|group| Some(format!("{}: {}", group.identity.label, group.error?)));
        connection
            .into_iter()
            .chain(projects)
            .chain(computers)
            .collect()
    }
}
