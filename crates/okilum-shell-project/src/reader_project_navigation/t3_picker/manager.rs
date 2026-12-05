//! Manager selection for the active T3 catalog.
use super::*;
use okilum_t3::stream::shell::Thread;

pub(super) type Bindings = BTreeMap<String, Result<catalog::ManagerBinding, String>>;

pub(super) fn uses_native_view(folder: &Path, binding: &catalog::ManagerBinding) -> bool {
    Project::read(folder)
        .and_then(|project| project.native_binding())
        .ok()
        .flatten()
        .is_some_and(|native| native.manager.thread_id.as_deref() == Some(&binding.thread_id))
}

impl Directory {
    pub(super) fn portfolio_manager<'a>(
        &'a self,
        entry: &T3Entry,
    ) -> Result<Option<(&'a str, Option<&'a str>)>, &'static str> {
        if self.portfolio_invalid {
            return Err("The portfolio could not be read. Check goals.yaml.");
        }
        let Some(portfolio) = &self.portfolio else {
            return Ok(None);
        };
        let local = self
            .identity
            .as_ref()
            .map(|identity| identity.environment_id.as_str());
        let goal = portfolio.manager_goal(entry, local)?;
        if let Some((slug, _)) = goal {
            if self.all_entries().any(|other| {
                entry.id != other.id
                    && linked::raw_project_id(entry) == linked::raw_project_id(other)
                    && matches!(portfolio.manager_goal(other, local), Ok(Some((other_slug, _))) if other_slug == slug)
            }) {
                return Err("The same T3 project ID exists on multiple machines. Set the portfolio env.");
            }
        }
        Ok(goal)
    }

    pub(super) fn manager_for<'a>(&'a self, entry: &'a T3Entry) -> ManagerMatch<'a> {
        match self.portfolio_manager(entry) {
            Err(error) => return ManagerMatch::InvalidBinding(error),
            Ok(Some((slug, manager))) => {
                let project = linked::raw_project_id(entry);
                let manifest = self
                    .manager_binding(entry)
                    .or_else(|| self.portfolio.as_ref()?.manager_manifest(slug));
                let manifest = match manifest {
                    Some(Ok(manifest)) => Some(manifest),
                    Some(Err(error)) => return ManagerMatch::InvalidBinding(error),
                    None => None,
                };
                if let Some(manifest) = manifest.filter(|manifest| {
                    Some(manifest.thread_id.as_str()) != manager
                        || manifest
                            .project_id
                            .as_deref()
                            .is_some_and(|id| id != project)
                }) {
                    return ManagerMatch::Conflict {
                        portfolio: manager,
                        manifest: &manifest.thread_id,
                        manifest_project: manifest.project_id.as_deref().unwrap_or(project),
                    };
                }
                let Some(id) = manager else {
                    return ManagerMatch::None;
                };
                return match self.thread_for(entry, id) {
                    Some(thread)
                        if thread.project_id == project
                            && thread.archived_at.is_none()
                            && thread.deleted_at.is_none() =>
                    {
                        ManagerMatch::Found(thread)
                    }
                    _ => ManagerMatch::Unavailable(id),
                };
            }
            Ok(None) => {}
        }
        if let Some(binding) = self.manager_binding(entry) {
            let binding = match binding {
                Ok(binding) => binding,
                Err(error) => return ManagerMatch::InvalidBinding(error),
            };
            let project_id = binding
                .project_id
                .as_deref()
                .unwrap_or_else(|| linked::raw_project_id(entry));
            return match self.thread_for(entry, &binding.thread_id) {
                Some(thread) if thread.project_id == project_id => ManagerMatch::Found(thread),
                _ => ManagerMatch::Unavailable(&binding.thread_id),
            };
        }
        // An available portfolio is authoritative for unbound T3 projects,
        // including linked projects that have yet to get their first row.
        if self.portfolio.is_some() {
            return ManagerMatch::None;
        }
        let threads: Vec<_> = self.threads_for(entry).collect();
        match match_unique_thread(&threads, Thread::is_pinned) {
            ManagerMatch::None => {
                let original = self.all_entries().find(|original| original.id == entry.id);
                find_named_manager(original.unwrap_or(entry), &threads)
            }
            pinned => pinned,
        }
    }
}

impl<'a> ManagerMatch<'a> {
    pub(super) fn thread_id(self) -> Option<&'a str> {
        match self {
            Self::Found(thread) => Some(&thread.id),
            Self::Unavailable(id) => Some(id),
            Self::None | Self::Ambiguous | Self::InvalidBinding(_) | Self::Conflict { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ManagerMatch<'a> {
    Found(&'a Thread),
    None,
    Ambiguous,
    Unavailable(&'a str),
    InvalidBinding(&'a str),
    Conflict {
        portfolio: Option<&'a str>,
        manifest: &'a str,
        manifest_project: &'a str,
    },
}

fn match_unique_thread<'a>(
    threads: &[&'a Thread],
    predicate: impl Fn(&Thread) -> bool,
) -> ManagerMatch<'a> {
    let mut candidates = threads
        .iter()
        .copied()
        .filter(|thread| !thread.is_settled() && predicate(thread));
    let Some(first) = candidates.next() else {
        return ManagerMatch::None;
    };
    if candidates.next().is_some() {
        ManagerMatch::Ambiguous
    } else {
        ManagerMatch::Found(first)
    }
}

pub(super) fn find_named_manager<'a>(entry: &T3Entry, threads: &[&'a Thread]) -> ManagerMatch<'a> {
    let match_name = |name: &str| {
        let owner = format!("{name} — Олег");
        let manager = format!("{name} manager");
        match_unique_thread(threads, |thread| {
            thread.title == owner || thread.title.eq_ignore_ascii_case(&manager)
        })
    };
    match match_name(&entry.project.name) {
        ManagerMatch::None => {}
        found_or_ambiguous => return found_or_ambiguous,
    }
    if let Some((_, leaf)) = entry.project.name.rsplit_once(" · ") {
        let leaf = leaf.trim();
        if !leaf.is_empty() {
            match match_name(leaf) {
                ManagerMatch::None => {}
                found_or_ambiguous => return found_or_ambiguous,
            }
        }
    }
    // T3 can name a project "SAP Work" and its manager "SAP Manager".
    // Prefer a longer matching prefix and preserve ambiguity at each rank.
    let mut prefix = entry.project.name.as_str();
    while let Some((shorter, _)) = prefix.rsplit_once(' ') {
        prefix = shorter.trim_end();
        if prefix.is_empty() {
            break;
        }
        match match_name(prefix) {
            ManagerMatch::None => {}
            found_or_ambiguous => return found_or_ambiguous,
        }
    }
    match_unique_thread(threads, |thread| {
        thread.title.eq_ignore_ascii_case("manager")
    })
}
