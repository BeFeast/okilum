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
    pub(super) fn manager_for<'a>(&'a self, entry: &'a T3Entry) -> ManagerMatch<'a> {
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
            Self::None | Self::Ambiguous | Self::InvalidBinding(_) => None,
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
