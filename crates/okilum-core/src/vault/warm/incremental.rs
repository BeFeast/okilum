//! A worker-owned reconciled baseline. Canonical I/O is limited to batch paths;
//! inventory-dependent referrers are reparsed from cached bytes.
use super::*;
use std::collections::BTreeSet;

pub struct State {
    pub snapshot: Snapshot,
    pub vault: Vault,
    pub candidates: std::sync::Arc<crate::link_candidates::CandidateIndex>,
    delta: Delta,
}

pub struct Batch {
    /// Includes changed paths and cached referrers whose resolution changed.
    pub affected: BTreeSet<String>,
    pub changed: BTreeSet<String>,
    pub removed: BTreeSet<String>,
    pub read: usize,
    pub topology_changed: bool,
}

impl State {
    /// Build after Reader Ready on the background worker, never a publication gate.
    pub fn new(vault: Vault, mut snapshot: Snapshot) -> Self {
        // Batches mutate this baseline; it no longer describes the source bank file.
        snapshot.persisted = None;
        let delta = Delta {
            schema: SCHEMA,
            root: snapshot.root.clone(),
            source_id: snapshot.id.clone(),
            entries: BTreeMap::new(),
            sources: BTreeMap::new(),
            aliases: BTreeMap::new(),
            links: BTreeMap::new(),
            graph_sources: BTreeSet::new(),
            unreadable: snapshot.unreadable.clone(),
            search_generation: snapshot.search_generation.clone(),
        };
        let candidates = std::sync::Arc::new(
            crate::link_candidates::CandidateIndex::from_snapshot(&snapshot),
        );
        Self {
            vault,
            snapshot,
            candidates,
            delta,
        }
    }

    pub fn set_search_generation(&mut self, generation: Option<String>) {
        self.delta.search_generation = generation.clone();
        self.snapshot.search_generation = generation;
    }

    /// Write only cumulative changed sources/graph rows, never the full source bank.
    pub fn persist_delta(&self, base: &Path) -> Result<()> {
        let ancestor = base
            .ancestors()
            .find(|path| path.exists())
            .context("Cache has no ancestor")?;
        let resolved = ancestor.canonicalize()?.join(base.strip_prefix(ancestor)?);
        ensure!(
            !resolved.starts_with(&self.snapshot.root),
            "Derived cache must be outside vault"
        );
        std::fs::create_dir_all(base)?;
        let mut file = tempfile::NamedTempFile::new_in(base)?;
        write_json(file.as_file_mut(), &self.delta)?;
        ensure!(
            file.as_file().metadata()?.len() <= MAX_BYTES,
            "Incremental snapshot exceeds size limit"
        );
        file.flush()?;
        file.persist(base.join("reader-delta.json"))?;
        Ok(())
    }

    /// A directory notification is a hint about its immediate children, not a
    /// dropped-event signal. Existing subtrees remain untouched; only new trees
    /// are enumerated recursively. MustScan/overflow still requires reconcile.
    /// Regular non-note files found or missing there are attachment identities
    /// (#8): the tree lists them, so their creation and removal is topology.
    fn expand_topology(
        &self,
        input: &crate::Changes,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    ) -> Result<Topology> {
        let mut changes = input.clone();
        changes
            .changed
            .retain(|path| self.vault.nested_boundary(path).is_none());
        changes
            .removed
            .retain(|path| self.vault.nested_boundary(path).is_none());
        changes.directories.retain(|path| {
            self.vault
                .nested_boundary(path)
                .is_none_or(|(root, _)| root == path)
        });
        let mut directories = BTreeMap::new();
        let mut attachments = BTreeMap::new();
        // Existing save batches need no cloned inventory lookup or directory I/O.
        if changes.directories.is_empty()
            && changes.changed.iter().all(|path| {
                Path::new(path)
                    .ancestors()
                    .skip(1)
                    .filter(|p| !p.as_os_str().is_empty())
                    .all(|p| {
                        self.vault.entries.iter().any(|entry| {
                            entry.path == note_path(p) && entry.kind == EntryKind::Directory
                        })
                    })
            })
        {
            return Ok((changes, directories, attachments));
        }

        let known: BTreeMap<_, _> = self
            .vault
            .entries
            .iter()
            .map(|e| (e.path.clone(), e.kind))
            .collect();
        let mut children: BTreeMap<PathBuf, Vec<(&String, &EntryKind)>> = BTreeMap::new();
        for (name, kind) in &known {
            children
                .entry(Path::new(name).parent().unwrap_or(Path::new("")).to_owned())
                .or_default()
                .push((name, kind));
        }
        let mut pending = changes.directories.clone();
        // A known mutation may create validated ancestors without a watcher.
        for path in changes.changed.iter().chain(&changes.directories) {
            ensure!(
                path.is_empty() || relative(path),
                "Invalid topology identity"
            );
            let mut parent = Path::new(path).parent();
            while let Some(p) = parent.filter(|p| !p.as_os_str().is_empty()) {
                let name = note_path(p);
                if !known.contains_key(&name) {
                    pending.insert(name);
                }
                parent = p.parent();
            }
        }
        let mut visited = BTreeSet::new();
        while let Some(path) = pending.pop_first() {
            ensure!(path.is_empty() || relative(&path), "Invalid directory hint");
            if !visited.insert(path.clone()) {
                continue;
            }
            ensure!(
                changes.changed.len()
                    + changes.removed.len()
                    + directories.len()
                    + attachments.len()
                    < crate::watch::BULK_THRESHOLD,
                "Bulk topology requires reconciliation"
            );
            checkpoint("Checking changed folders", visited.len())?;
            let absolute = self.vault.root.join(&path);
            if self.vault.nested_boundary(&path).is_some() {
                ensure!(
                    absolute.is_dir() == known.contains_key(&path),
                    "Changed nested root requires reconciliation"
                );
                continue;
            }
            ensure!(
                path.is_empty() || !crate::vault_descriptor::boundary_marker(&absolute),
                "New nested root requires reconciliation"
            );
            ensure!(
                path.is_empty()
                    || known.contains_key(&path)
                    || !known.keys().any(|name| name.link_key() == path.link_key()),
                "Case-only directory identity requires reconciliation"
            );
            // A renamed file is reported under its own name, because a moved
            // tree looks the same. A regular file is a hint about its parent.
            if !path.is_empty()
                && known
                    .get(&path)
                    .is_none_or(|kind| *kind != EntryKind::Directory)
            {
                match std::fs::symlink_metadata(&absolute) {
                    Ok(meta)
                        if (meta.is_file() && !meta.file_type().is_symlink())
                            || (meta.file_type().is_symlink()
                                && crate::note_symlink::lists_as_file(
                                    &self.vault.root,
                                    &absolute,
                                )) =>
                    {
                        if !known.contains_key(&path) {
                            pending.insert(note_path(
                                Path::new(&path).parent().unwrap_or(Path::new("")),
                            ));
                        }
                        continue;
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            // Validate every ancestor, including an existing directory swapped
            // for a symlink. No filesystem probe may escape the vault boundary.
            let mut ancestor = Some(Path::new(&path));
            let mut missing = false;
            while let Some(p) = ancestor.filter(|p| !p.as_os_str().is_empty()) {
                match std::fs::symlink_metadata(self.vault.root.join(p)) {
                    Ok(meta) => ensure!(
                        crate::note_symlink::is_real_dir(&self.vault.root.join(p), &meta),
                        "Unsafe directory hint requires reconciliation"
                    ),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => missing = true,
                    Err(e) => return Err(e.into()),
                }
                ancestor = p.parent();
            }
            if missing {
                for (name, kind) in &known {
                    if Path::new(name).starts_with(&path) {
                        match kind {
                            EntryKind::Markdown => {
                                changes.removed.insert(name.clone());
                            }
                            EntryKind::Directory => {
                                directories.insert(name.clone(), false);
                            }
                            EntryKind::Attachment => {
                                if self.vault.folders().markdown_asset(name) {
                                    changes.removed.insert(name.clone());
                                } else {
                                    attachments.insert(name.clone(), false);
                                }
                            }
                        }
                    }
                }
                continue;
            }
            if !path.is_empty() && !known.contains_key(&path) {
                directories.insert(path.clone(), true);
            }
            let mut found = BTreeSet::new();
            for entry in std::fs::read_dir(&absolute)? {
                checkpoint("Checking changed folders", visited.len())?;
                ensure!(
                    changes.changed.len()
                        + changes.removed.len()
                        + directories.len()
                        + attachments.len()
                        < crate::watch::BULK_THRESHOLD,
                    "Bulk topology requires reconciliation"
                );
                let entry = entry?;
                let child = note_path(entry.path().strip_prefix(&self.vault.root)?);
                if super::super::service_path(Path::new(&child))
                    || entry
                        .file_name()
                        .as_encoded_bytes()
                        .starts_with(b".okilum-save-")
                {
                    continue;
                }
                found.insert(child.clone());
                let kind = entry.file_type()?;
                // A file symlink is the note. A directory symlink or junction
                // is not walked. A dangling link is reconciled in full so the
                // inventory can show it as unavailable.
                let mut as_file = kind.is_file();
                if kind.is_symlink() {
                    match std::fs::metadata(entry.path()) {
                        Ok(meta) if meta.is_file() => as_file = true,
                        Ok(meta) if meta.is_dir() => {
                            bail!("Directory symlink requires reconciliation");
                        }
                        Ok(_) => bail!("Symlink topology requires reconciliation"),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            bail!("Dangling symlink requires reconciliation");
                        }
                        Err(error) => return Err(error.into()),
                    }
                } else if kind.is_dir() && crate::note_symlink::unfollowed_directory(&entry.path())
                {
                    bail!("Directory symlink requires reconciliation");
                }
                // Scanned placeholders have no inventory identity or cached bytes.
                // Preserve their warning without turning every parent event into
                // another full reconcile or admitting a dataless note.
                if !known.contains_key(&child)
                    && self
                        .vault
                        .cloud_placeholders
                        .iter()
                        .any(|path| *path == entry.path())
                    && super::super::cloud_placeholder(&entry.path())
                {
                    continue;
                }
                if kind.is_dir() {
                    if self.vault.nested_boundary(&child).is_some() {
                        ensure!(
                            known.contains_key(&child),
                            "New nested root requires reconciliation"
                        );
                        continue;
                    }
                    ensure!(
                        known
                            .get(&child)
                            .is_none_or(|kind| *kind == EntryKind::Directory),
                        "Changed entry kind requires reconciliation"
                    );
                    if !known.contains_key(&child) {
                        pending.insert(child);
                    }
                } else if as_file
                    && entry
                        .path()
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                {
                    let revision = SourceRevision::read(&entry.path()).ok();
                    if ReuseDiagnostics::default().needs_read(
                        revision.as_ref(),
                        self.snapshot.sources.get(&child),
                        false,
                    ) {
                        ensure!(
                            known.contains_key(&child)
                                || !super::super::cloud_placeholder(&entry.path()),
                            "New placeholder requires reconciliation"
                        );
                        changes.changed.insert(child);
                    }
                } else if as_file {
                    match known.get(&child) {
                        Some(EntryKind::Attachment) => {}
                        None => {
                            ensure!(
                                !super::super::cloud_placeholder(&entry.path()),
                                "New placeholder requires reconciliation"
                            );
                            attachments.insert(child, true);
                        }
                        Some(_) => bail!("Changed entry kind requires reconciliation"),
                    }
                }
            }
            for (name, kind) in children
                .get(Path::new(&path))
                .into_iter()
                .flatten()
                .copied()
            {
                if !found.contains(name) {
                    match kind {
                        EntryKind::Markdown => {
                            changes.removed.insert(name.clone());
                        }
                        EntryKind::Directory => {
                            pending.insert(name.clone());
                        }
                        EntryKind::Attachment => {
                            if self.vault.folders().markdown_asset(name) {
                                changes.removed.insert(name.clone());
                            } else {
                                attachments.insert(name.clone(), false);
                            }
                        }
                    }
                }
            }
        }
        ensure!(
            changes.changed.len() + changes.removed.len() + directories.len() + attachments.len()
                < crate::watch::BULK_THRESHOLD,
            "Bulk topology requires reconciliation"
        );
        Ok((changes, directories, attachments))
    }

    pub fn apply(
        &mut self,
        changes: &crate::Changes,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
    ) -> Result<Batch> {
        self.apply_with_reader(changes, checkpoint, &mut |path| std::fs::read(path))
    }

    pub fn apply_with_reader(
        &mut self,
        changes: &crate::Changes,
        checkpoint: &mut impl FnMut(&str, usize) -> Result<()>,
        read: &mut impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
    ) -> Result<Batch> {
        ensure!(
            self.candidates.root() == self.vault.root && self.snapshot.root == self.vault.root,
            "Foreign incremental baseline"
        );
        ensure!(
            !changes.rescan,
            "Dropped events require full reconciliation"
        );
        let (changes, directories, attachments) = self.expand_topology(changes, checkpoint)?;
        ensure!(
            !changes.removed.iter().any(|removed| changes
                .changed
                .iter()
                .any(|changed| removed != changed && removed.link_key() == changed.link_key())),
            "Case-only rename requires reconciliation"
        );
        let touched: BTreeSet<_> = changes.changed.union(&changes.removed).cloned().collect();
        let old_aliases = self.vault.aliases.clone();
        let mut affected = touched.clone();
        for path in directories.keys().chain(attachments.keys()) {
            affected.extend(self.candidates.referrers_for(path));
        }
        let mut removed = BTreeSet::new();
        let mut changed = BTreeSet::new();
        let mut reads = 0;
        let mut topology_changed = !directories.is_empty() || !attachments.is_empty();
        // Validate the entire batch before mutating: never follow a newly-created
        // symlink, service entry, non-note, or unobserved ancestor directory.
        let mut identities = Vec::new();
        for (count, path) in touched.iter().enumerate() {
            checkpoint("Checking changed notes", count)?;
            ensure!(
                relative(path)
                    && Path::new(path)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("md")),
                "Invalid incremental note identity"
            );
            ensure!(
                self.vault.link_target_available(path),
                "Previously unavailable link requires full reconciliation"
            );
            let absolute = self.vault.root.join(path);
            let mut parent = Path::new(path).parent();
            while let Some(p) = parent.filter(|p| !p.as_os_str().is_empty()) {
                ensure!(
                    self.vault
                        .entries
                        .iter()
                        .any(|entry| entry.path == note_path(p)
                            && entry.kind == EntryKind::Directory)
                        || directories.get(&note_path(p)) == Some(&true),
                    "Unobserved parent requires full reconciliation"
                );
                match std::fs::symlink_metadata(self.vault.root.join(p)) {
                    Ok(meta) => ensure!(
                        meta.is_dir() && !meta.file_type().is_symlink(),
                        "Changed parent requires full reconciliation"
                    ),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
                parent = p.parent();
            }
            let mut placeholder = false;
            let present = match std::fs::symlink_metadata(&absolute) {
                Ok(meta) => {
                    ensure!(
                        meta.is_file() && !meta.file_type().is_symlink(),
                        "Changed file type requires full reconciliation"
                    );
                    placeholder = super::super::cloud_placeholder(&absolute);
                    !placeholder
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    ensure!(
                        self.vault.notes.iter().any(|note| note.path == *path),
                        "Unreadable new identity requires full reconciliation"
                    );
                    true
                }
                Err(error) => return Err(error.into()),
            };
            let was_present = self.vault.notes.iter().any(|note| note.path == *path);
            if was_present != present {
                topology_changed = true;
                affected.extend(self.candidates.referrers_for(path));
            }
            identities.push((path.clone(), present, placeholder));
        }
        if !directories.is_empty() {
            self.vault.invalidate_attachment_index();
        }
        for (path, present) in &directories {
            self.vault.entries.retain(|entry| entry.path != *path);
            if *present {
                self.vault.entries.push(VaultEntry {
                    path: path.clone(),
                    kind: EntryKind::Directory,
                });
                self.vault.occupied_paths.insert(path.link_key());
            } else {
                self.vault.occupied_paths.remove(&path.link_key());
            }
        }
        self.vault.entries.sort_by(|a, b| a.path.cmp(&b.path));
        for (path, present) in &attachments {
            self.vault.set_attachment_identity(path, *present);
        }
        let mut targets: BTreeSet<_> = self
            .vault
            .backlink_map
            .iter()
            .filter(|(target, incoming)| {
                touched.contains(*target)
                    || incoming.iter().any(|link| affected.contains(&link.path))
            })
            .map(|(target, _)| target.clone())
            .collect();
        // Materialized/deleted placeholder warnings do not survive a scoped
        // directory discovery. An unchanged/denied warning remains visible.
        let before_unreadable = self.vault.unreadable.len();
        self.vault.unreadable.retain(|item| {
            let Ok(relative) = item.path.strip_prefix(&self.vault.root) else {
                return true;
            };
            let scoped = input_directory_scope(relative, &changes.directories, &directories);
            !scoped
                || !std::fs::symlink_metadata(&item.path)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        });
        topology_changed |= before_unreadable != self.vault.unreadable.len();
        let before_pending = self.vault.cloud_placeholders.len();
        self.vault.cloud_placeholders.retain(|path| {
            let Ok(relative) = path.strip_prefix(&self.vault.root) else {
                return true;
            };
            // Legacy stubs can vanish with only the materialized document's
            // event. Match that explicit filename convention without opening
            // either source, and keep parent-directory hints working as before.
            let logical = super::super::cloud_document_path(relative);
            let scoped = input_directory_scope(relative, &changes.directories, &directories)
                || touched.contains(&note_path(&logical));
            !scoped
                || !std::fs::symlink_metadata(path)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        });
        topology_changed |= before_pending != self.vault.cloud_placeholders.len();
        for (path, present, placeholder) in identities {
            checkpoint("Reading changed notes", reads)?;
            let available_before = !self
                .vault
                .unreadable
                .iter()
                .any(|entry| entry.path == self.vault.root.join(&path))
                && !self
                    .vault
                    .cloud_placeholders
                    .iter()
                    .any(|pending| *pending == self.vault.root.join(&path));
            self.vault
                .unreadable
                .retain(|entry| entry.path != self.vault.root.join(&path));
            self.vault
                .cloud_placeholders
                .retain(|pending| *pending != self.vault.root.join(&path));
            if placeholder {
                self.vault
                    .cloud_placeholders
                    .push(self.vault.root.join(&path));
            }
            if self.vault.markdown_entries().any(|note| note.path == path) != present {
                self.vault.set_note_identity(&path, present);
            }
            if present {
                let aliases = crate::note_symlink::link_notes_for_target(
                    &self.vault.root,
                    self.vault.notes.iter().map(|note| note.path.as_str()),
                    &self.vault.root.join(&path),
                );
                // An explicit filesystem/save event is stronger than equal stamps.
                let checked = check_source(&self.vault.root, &path, None, true, read);
                reads += checked.stats.read;
                self.vault.unreadable.extend(checked.unreadable);
                self.vault
                    .cloud_placeholders
                    .extend(checked.cloud_placeholder);
                // A note that is on disk but whose read fails now (an IO
                // error, a placeholder found by the read) keeps its last good
                // source, and with it its search document and links; it is
                // reported above. In an incremental update only a deletion
                // drops a source (#1933). A full reconcile reads the note
                // again and leaves it out while it still cannot be read.
                if let Some(source) = checked.source {
                    let raw = source.bytes.decoded_text().unwrap_or_default();
                    self.vault
                        .record_note_encoding(&path, source.bytes.as_slice());
                    for alias in &aliases {
                        self.vault
                            .record_note_encoding(alias, source.bytes.as_slice());
                    }
                    let unchanged = self
                        .snapshot
                        .sources
                        .get(&path)
                        .is_some_and(|previous| previous.bytes == source.bytes);
                    let stamp_changed = self
                        .snapshot
                        .sources
                        .get(&path)
                        .is_none_or(|previous| previous.stamp != source.stamp);
                    self.snapshot.sources.insert(path.clone(), source.clone());
                    for alias in &aliases {
                        self.snapshot.sources.insert(alias.clone(), source.clone());
                    }
                    if unchanged && !topology_changed && available_before {
                        // Read and verify the bytes, never trust watcher timing or
                        // a timestamp. Own-save echoes need no search/graph work.
                        affected.remove(&path);
                        if stamp_changed {
                            changed.insert(path);
                        }
                        continue;
                    }
                    std::sync::Arc::make_mut(&mut self.candidates).update(
                        &path,
                        &raw,
                        source.stamp.clone(),
                    );
                    for alias in &aliases {
                        std::sync::Arc::make_mut(&mut self.candidates).update(
                            alias,
                            &raw,
                            source.stamp.clone(),
                        );
                    }
                }
                changed.insert(path.clone());
                for alias in aliases {
                    affected.insert(alias.clone());
                    changed.insert(alias);
                }
            } else {
                std::sync::Arc::make_mut(&mut self.candidates).remove(&path);
                self.snapshot.sources.remove(&path);
                self.vault.utf16_notes.remove(&path);
                removed.insert(path);
            }
        }
        if affected.is_empty() && !topology_changed {
            return Ok(Batch {
                affected,
                changed,
                removed,
                read: reads,
                topology_changed,
            });
        }
        // Alias edits change the destinations of otherwise unchanged referrers.
        // Reparse those sources from the source bank; never reread the vault.
        for path in &touched {
            let before = old_aliases.get(path).cloned().unwrap_or_default();
            let raw = self.snapshot.source_cow(path);
            if self.vault.update_aliases(path, raw.as_deref()) {
                for name in before
                    .iter()
                    .chain(self.vault.aliases.get(path).into_iter().flatten())
                {
                    affected.extend(self.candidates.referrers_for(name));
                }
            }
            self.delta
                .aliases
                .insert(path.clone(), self.vault.aliases.get(path).cloned());
        }
        self.vault.rebuild_alias_map();
        self.snapshot.aliases = self.vault.aliases.clone();
        // Expanded alias referrers may previously have pointed at another note.
        targets.extend(
            self.vault
                .backlink_map
                .iter()
                .filter(|(_, incoming)| incoming.iter().any(|link| affected.contains(&link.path)))
                .map(|(target, _)| target.clone()),
        );
        let snapshot = &self.snapshot;
        self.vault
            .refresh_backlinks_from(&affected, checkpoint, |path| {
                snapshot.source_cow(path).map(Cow::into_owned)
            })?;
        self.vault.inventory_complete =
            self.vault.unreadable.is_empty() && self.vault.cloud_placeholders.is_empty();
        self.snapshot.entries = self.vault.entries.clone();
        targets.extend(
            self.vault
                .backlink_map
                .iter()
                .filter(|(target, incoming)| {
                    touched.contains(*target)
                        || incoming.iter().any(|link| affected.contains(&link.path))
                })
                .map(|(target, _)| target.clone()),
        );
        let links = Arc::make_mut(&mut self.snapshot.links);
        for target in &targets {
            links.remove(target);
            if let Some(incoming) = self.vault.backlink_map.get(target) {
                links.insert(target.clone(), incoming.clone());
            }
        }
        self.snapshot.unreadable = cached_availability(&self.vault);
        // Session search is mutable, and must never be advertised as the old
        // content-addressed, completed disk generation.
        if !affected.is_empty() {
            self.set_search_generation(None);
        }
        for path in &touched {
            self.delta.entries.insert(
                path.clone(),
                self.vault
                    .entries
                    .iter()
                    .find(|entry| entry.path == *path)
                    .cloned(),
            );
            self.delta
                .sources
                .insert(path.clone(), self.snapshot.sources.get(path).cloned());
        }
        for path in directories.keys().chain(attachments.keys()) {
            self.delta.entries.insert(
                path.clone(),
                self.vault.entries.iter().find(|e| e.path == *path).cloned(),
            );
        }
        // The durable delta stores changed-source edges only. A popular target
        // must not serialize thousands of unrelated backlinks on every save.
        self.delta.graph_sources.extend(affected.iter().cloned());
        for target in targets {
            let incoming: Vec<_> = self
                .vault
                .backlink_map
                .get(&target)
                .into_iter()
                .flatten()
                .filter(|link| self.delta.graph_sources.contains(&link.path))
                .cloned()
                .collect();
            self.delta.links.insert(target, Some(incoming));
        }
        self.delta.unreadable = self.snapshot.unreadable.clone();
        Ok(Batch {
            affected,
            changed,
            removed,
            read: reads,
            topology_changed,
        })
    }
}

/// Expanded note changes, discovered/removed directories and attachments.
type Topology = (
    crate::Changes,
    BTreeMap<String, bool>,
    BTreeMap<String, bool>,
);

fn input_directory_scope(
    path: &Path,
    hints: &BTreeSet<String>,
    directories: &BTreeMap<String, bool>,
) -> bool {
    hints
        .iter()
        .any(|hint| path.parent() == Some(Path::new(hint)))
        || directories
            .iter()
            .any(|(directory, present)| !present && path.starts_with(directory))
}

#[derive(Serialize, Deserialize)]
pub(super) struct Delta {
    schema: u32,
    root: PathBuf,
    source_id: String,
    entries: BTreeMap<String, Option<VaultEntry>>,
    sources: BTreeMap<String, Option<Source>>,
    aliases: BTreeMap<String, Option<Vec<String>>>,
    links: BTreeMap<String, Option<Vec<Backlink>>>,
    graph_sources: BTreeSet<String>,
    unreadable: Vec<CachedUnreadable>,
    search_generation: Option<String>,
}

impl Delta {
    pub(super) fn load(base: &Path, root: &Path, id: Option<&str>) -> Result<Option<Self>> {
        let Some(id) = id else { return Ok(None) };
        let path = base.join("reader-delta.json");
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        ensure!(
            metadata.is_file() && metadata.len() <= MAX_BYTES,
            "Invalid incremental snapshot size/type"
        );
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_BYTES,
            "Incremental snapshot exceeds size limit"
        );
        // Verify delta identity BEFORE deserializing `Source`/`SharedBytes` so an
        // obsolete (e.g. v6) or foreign delta with damaged Base64 is rejected as
        // a miss rather than failing cache load.
        #[derive(Deserialize)]
        struct DeltaIdentity {
            schema: u32,
            root: PathBuf,
            source_id: String,
        }
        let identity: DeltaIdentity = serde_json::from_slice(&bytes)?;
        if identity.schema != SCHEMA || identity.root != root || identity.source_id != id {
            return Ok(None);
        }
        let delta: Self = serde_json::from_slice(&bytes)?;
        for (path, entry) in &delta.entries {
            ensure!(
                relative(path)
                    && entry.as_ref().is_none_or(|entry| entry.path == *path
                        && matches!(
                            entry.kind,
                            EntryKind::Markdown | EntryKind::Directory | EntryKind::Attachment
                        )),
                "Invalid incremental inventory identity"
            );
        }
        for path in delta.sources.keys() {
            ensure!(relative(path), "Invalid incremental source identity");
        }
        ensure!(
            delta.aliases.keys().all(|path| relative(path)),
            "Invalid incremental alias identity"
        );
        ensure!(
            delta.search_generation.as_ref().is_none_or(
                |name| name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
            ),
            "Invalid incremental search generation"
        );
        ensure!(
            delta.links.keys().all(|path| relative(path))
                && delta.graph_sources.iter().all(|path| relative(path)),
            "Invalid incremental graph identity"
        );
        Ok(Some(delta))
    }

    fn apply_inventory(
        &self,
        entries: &mut Vec<VaultEntry>,
        links: &mut HashMap<String, Vec<Backlink>>,
        unreadable: &mut Vec<CachedUnreadable>,
    ) {
        entries.retain(|entry| !self.entries.contains_key(&entry.path));
        entries.extend(self.entries.values().filter_map(Clone::clone));
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        let notes: std::collections::HashSet<_> = entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::Markdown)
            .map(|entry| &entry.path)
            .collect();
        links.retain(|target, incoming| {
            incoming.retain(|link| !self.graph_sources.contains(&link.path));
            notes.contains(target) && !incoming.is_empty()
        });
        for (path, incoming) in &self.links {
            if notes.contains(path) {
                if let Some(incoming) = incoming {
                    let selected = links.entry(path.clone()).or_default();
                    selected.extend(incoming.iter().cloned());
                    selected.sort_by(|a, b| a.path.cmp(&b.path));
                }
            }
        }
        links.retain(|_, incoming| !incoming.is_empty());
        *unreadable = self.unreadable.clone();
    }

    fn apply_aliases(&self, aliases: &mut BTreeMap<String, Vec<String>>) {
        for (path, names) in &self.aliases {
            aliases.remove(path);
            if let Some(names) = names {
                aliases.insert(path.clone(), names.clone());
            }
        }
    }

    pub(super) fn apply_snapshot(&self, snapshot: &mut Snapshot) {
        self.apply_inventory(
            &mut snapshot.entries,
            Arc::make_mut(&mut snapshot.links),
            &mut snapshot.unreadable,
        );
        for (path, source) in &self.sources {
            snapshot.sources.remove(path);
            if let Some(source) = source {
                snapshot.sources.insert(path.clone(), source.clone());
            }
        }
        self.apply_aliases(&mut snapshot.aliases);
        snapshot.search_generation = self.search_generation.clone();
    }

    pub(super) fn apply_startup(&self, snapshot: &mut StartupSnapshot) {
        self.apply_inventory(
            &mut snapshot.entries,
            &mut snapshot.links,
            &mut snapshot.unreadable,
        );
        for selected in [&mut snapshot.primary, &mut snapshot.latest] {
            if let Some((path, _)) = selected {
                if let Some(source) = self.sources.get(path) {
                    *selected = source.clone().map(|source| (path.clone(), source));
                }
            }
        }
        self.apply_aliases(&mut snapshot.aliases);
        snapshot.search_generation = self.search_generation.clone();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, State) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("dir")).unwrap();
        std::fs::write(
            root.join("A.md"),
            "# A\n\n[[Target]]\n\n[Relative](dir/Target.md)\n\n[[Missing]]\n\n![[Missing]]\n",
        )
        .unwrap();
        std::fs::write(
            root.join("B.md"),
            "---\nrelated: '[[Target]]'\n---\n# B\n\n[Ref][x]\n\n[x]: dir/Target.md\n",
        )
        .unwrap();
        std::fs::write(root.join("Target.md"), "# Root target").unwrap();
        std::fs::write(root.join("dir/Target.md"), "# Directory target").unwrap();
        let (vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        (temp, State::new(vault, snapshot))
    }

    fn compare(state: &State) {
        let (full, snapshot, _) =
            reconcile(&state.vault.root, None, false, &mut |_, _| Ok(())).unwrap();
        assert_eq!(
            state.snapshot.sources().unwrap(),
            snapshot.sources().unwrap()
        );
        assert_eq!(state.vault.entries, full.entries);
        assert_eq!(
            serde_json::to_value(&state.vault.backlink_map).unwrap(),
            serde_json::to_value(full.backlink_map).unwrap()
        );
    }

    #[test]
    fn edit2803_saves_and_verified_echoes_never_rewrite_the_source_bank() {
        let (temp, mut state) = fixture();
        let cache = temp.path().join("cache");
        save_provisional(&state.snapshot, &state.vault, &cache, Some("A.md")).unwrap();
        let bank = cache.join(SNAPSHOT_FILE);
        let original = std::fs::read(&bank).unwrap();
        let revision = SourceRevision::read(&bank).unwrap();
        let changes = crate::Changes {
            changed: BTreeSet::from(["A.md".into()]),
            ..Default::default()
        };
        for n in 0..8 {
            std::fs::write(
                state.vault.root.join("A.md"),
                format!("# Edit {n}\n[[Target]]\n"),
            )
            .unwrap();
            let batch = state.apply(&changes, &mut |_, _| Ok(())).unwrap();
            assert_eq!(batch.read, 1);
            assert_eq!(
                batch.changed.len(),
                1,
                "real edits must still update search"
            );
            state.persist_delta(&cache).unwrap();
            let delta = std::fs::read(cache.join("reader-delta.json")).unwrap();
            // Native watcher can report the same atomic save again. Verify bytes
            // once, but never commit/search/checkpoint the same source again.
            let echo = state.apply(&changes, &mut |_, _| Ok(())).unwrap();
            assert_eq!(echo.read, 1, "do not suppress hints using timestamps alone");
            assert!(echo.affected.is_empty() && echo.changed.is_empty());
            assert_eq!(std::fs::read(&bank).unwrap(), original);
            assert!(SourceRevision::read(&bank)
                .unwrap()
                .same_metadata(&revision));
            assert!(delta.len() < 16 * 1024);
        }
        let path = state.vault.root.join("A.md");
        let previous = std::fs::metadata(&path).unwrap().modified().unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_times(
            std::fs::FileTimes::new().set_modified(previous + std::time::Duration::from_secs(2)),
        )
        .unwrap();
        let touched = state.apply(&changes, &mut |_, _| Ok(())).unwrap();
        assert!(touched.affected.is_empty(), "identical bytes never reindex");
        assert!(
            touched.changed.contains("A.md"),
            "mtime refreshes Now/project recency"
        );
        let echo = state.apply(&changes, &mut |_, _| Ok(())).unwrap();
        assert!(echo.changed.is_empty() && echo.affected.is_empty());
        compare(&state);
    }

    #[test]
    fn directory_hints_discover_only_new_subtrees_and_persist_create_move_delete_undo() {
        let (temp, mut state) = fixture();
        let cache = temp.path().join("cache");
        save_provisional(&state.snapshot, &state.vault, &cache, Some("A.md")).unwrap();
        std::fs::create_dir_all(state.vault.root.join("new/child")).unwrap();
        std::fs::write(
            state.vault.root.join("new/child/Missing.md"),
            "# Born\nuniquecreatedword",
        )
        .unwrap();
        let mut reads = Vec::new();
        let batch = state
            .apply_with_reader(
                &crate::Changes {
                    directories: BTreeSet::from(["".into()]),
                    ..Default::default()
                },
                &mut |phase, _| {
                    assert_ne!(phase, "Discovering notes");
                    Ok(())
                },
                &mut |path| {
                    reads.push(path.to_owned());
                    std::fs::read(path)
                },
            )
            .unwrap();
        assert_eq!(reads, [state.vault.root.join("new/child/Missing.md")]);
        assert_eq!(batch.read, 1);
        assert!(batch.affected.contains("A.md"));
        assert_eq!(state.vault.backlinks("new/child/Missing.md").len(), 2);
        compare(&state);
        std::fs::write(
            state.vault.root.join("dir/Target.md"),
            "# Changed by an unreported sibling edit",
        )
        .unwrap();
        let sibling = state
            .apply(
                &crate::Changes {
                    directories: BTreeSet::from(["dir".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        assert_eq!(
            sibling.read, 1,
            "directory-only hint detects precise revision changes"
        );
        compare(&state);
        let echo = state
            .apply_with_reader(
                &crate::Changes {
                    directories: BTreeSet::from(["".into(), "new/child".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
                &mut |_| panic!("precise directory echo must not open canonical sources"),
            )
            .unwrap();
        assert!(!echo.topology_changed && echo.affected.is_empty());
        // A directory move may report no individual Markdown endpoints.
        std::fs::rename(state.vault.root.join("new"), state.vault.root.join("moved")).unwrap();
        let batch = state
            .apply(
                &crate::Changes {
                    directories: BTreeSet::from(["new".into(), "moved".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        assert_eq!(batch.read, 1);
        assert!(batch.removed.contains("new/child/Missing.md"));
        compare(&state);
        let retained = temp.path().join("retained");
        std::fs::rename(state.vault.root.join("moved"), &retained).unwrap();
        let deleted = state
            .apply(
                &crate::Changes {
                    directories: BTreeSet::from(["moved".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        assert_eq!(deleted.read, 0);
        assert!(state.vault.backlinks("moved/child/Missing.md").is_empty());
        compare(&state);
        std::fs::rename(retained, state.vault.root.join("moved")).unwrap();
        state
            .apply(
                &crate::Changes {
                    directories: BTreeSet::from(["moved".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        compare(&state);
        state.persist_delta(&cache).unwrap();
        let loaded = Snapshot::load_checked(&cache, &state.vault.root).unwrap();
        assert_eq!(loaded.entries, state.vault.entries);
        assert_eq!(loaded.sources().unwrap(), state.snapshot.sources().unwrap());
        assert_eq!(
            serde_json::to_value(loaded.links.as_ref()).unwrap(),
            serde_json::to_value(state.snapshot.links.as_ref()).unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn target_only_change_refreshes_symlink_alias_source() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let real = root.join("Real.md");
        std::fs::write(&real, "version one\n").unwrap();
        std::os::unix::fs::symlink(&real, root.join("Linked.md")).unwrap();
        let (vault, snapshot, _) = reconcile(&root, None, true, &mut |_, _| Ok(())).unwrap();
        let mut state = State::new(vault, snapshot);
        assert_eq!(state.snapshot.source("Linked.md").unwrap(), "version one\n");
        std::fs::write(&real, "version two\n").unwrap();
        let batch = state
            .apply(
                &crate::Changes {
                    changed: BTreeSet::from(["Real.md".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        assert!(batch.changed.contains("Linked.md"));
        assert_eq!(state.snapshot.source("Linked.md").unwrap(), "version two\n");
    }

    #[cfg(unix)]
    #[test]
    fn directory_hint_rejects_symlink_ancestors_before_any_source_read_or_mutation() {
        let (temp, mut state) = fixture();
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(outside.join("child")).unwrap();
        std::fs::write(outside.join("child/Secret.md"), "private").unwrap();
        std::os::unix::fs::symlink(&outside, state.vault.root.join("linked")).unwrap();
        let before = state.snapshot.sources().unwrap();
        assert!(state
            .apply_with_reader(
                &crate::Changes {
                    directories: BTreeSet::from(["linked/child".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
                &mut |_| panic!("never follow a link")
            )
            .is_err());
        assert_eq!(before, state.snapshot.sources().unwrap());
    }

    #[test]
    fn cloud_materialization_metadata_batch_reads_the_source_without_reopening() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let canonical = root.canonicalize().unwrap();
        let path = canonical.join("Pending.md");
        std::fs::write(&path, "# Materialized").unwrap();
        // Simulate a metadata-admitted note becoming dataless immediately before
        // the guarded source read. No bytes are opened or downloaded yet.
        let (vault, snapshot, _) =
            reconcile_with_reader(&root, None, true, &mut |_, _| Ok(()), &mut |requested| {
                assert_eq!(requested, path);
                Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    super::super::super::CloudPlaceholder,
                ))
            })
            .unwrap();
        assert!(vault.unreadable.is_empty());
        assert_eq!(
            vault.cloud_placeholders.as_slice(),
            std::slice::from_ref(&path)
        );
        assert!(snapshot.source("Pending.md").is_none());
        let mut state = State::new(vault, snapshot);
        let mut reads = Vec::new();
        let batch = state
            .apply_with_reader(
                &crate::Changes {
                    changed: BTreeSet::from(["Pending.md".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
                &mut |requested| {
                    reads.push(requested.to_owned());
                    std::fs::read(requested)
                },
            )
            .unwrap();
        assert_eq!(reads, [path]);
        assert_eq!(batch.read, 1);
        assert!(state.vault.unreadable.is_empty() && state.vault.cloud_placeholders.is_empty());
        assert_eq!(
            state.snapshot.source("Pending.md").as_deref(),
            Some("# Materialized")
        );
        compare(&state);
    }

    #[test]
    fn legacy_cloud_stub_retires_on_logical_path_event_only() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        let canonical = root.canonicalize().unwrap();
        let stub = canonical.join(".Pending.md.icloud");
        std::fs::write(&stub, "synthetic unavailable source").unwrap();
        let (vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        assert!(vault.unreadable.is_empty());
        assert_eq!(
            vault.cloud_placeholders.as_slice(),
            std::slice::from_ref(&stub)
        );
        let cache = temp.path().join("cache");
        save_provisional(&snapshot, &vault, &cache, None).unwrap();
        let mut state = State::new(vault, snapshot);
        std::fs::remove_file(stub).unwrap();
        let logical = canonical.join("Pending.md");
        std::fs::write(&logical, "# Materialized from legacy stub").unwrap();
        let mut reads = Vec::new();
        let changes = crate::Changes {
            changed: BTreeSet::from(["Pending.md".into()]),
            ..Default::default()
        };
        assert!(
            changes.directories.is_empty(),
            "no parent-directory hint or Retry"
        );
        let batch = state
            .apply_with_reader(&changes, &mut |_, _| Ok(()), &mut |path| {
                reads.push(path.to_owned());
                std::fs::read(path)
            })
            .unwrap();
        assert_eq!(reads, [logical]);
        assert_eq!(batch.read, 1);
        assert!(state.vault.cloud_placeholders.is_empty() && state.vault.unreadable.is_empty());
        assert!(state
            .vault
            .notes
            .iter()
            .any(|note| note.path == "Pending.md"));
        assert_eq!(
            state.snapshot.source("Pending.md").as_deref(),
            Some("# Materialized from legacy stub")
        );
        state.persist_delta(&cache).unwrap();
        let saved = Snapshot::load(&cache, &root).unwrap();
        assert!(saved.vault().cloud_placeholders.is_empty());
        assert_eq!(
            saved.source("Pending.md"),
            state.snapshot.source("Pending.md")
        );
        assert!(StartupSnapshot::load(&cache, &root)
            .unwrap()
            .vault()
            .cloud_placeholders
            .is_empty());
        compare(&state);
    }

    #[test]
    fn known_cloud_placeholders_and_attachment_hints_do_not_reconcile_or_admit_notes() {
        let (temp, state) = fixture();
        let root = state.vault.root.clone();
        std::fs::write(root.join(".Note.md.icloud"), "evicted stub").unwrap();
        std::fs::write(root.join(".DS_Store"), "metadata").unwrap();
        let (vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        let mut state = State::new(vault, snapshot);
        assert!(state.vault.unreadable.is_empty());
        assert_eq!(state.vault.cloud_placeholders.len(), 1);
        let batch = state
            .apply_with_reader(
                &crate::Changes {
                    directories: BTreeSet::from(["".into(), ".DS_Store".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
                &mut |_| {
                    panic!("known placeholder must never open or re-admit canonical note bytes")
                },
            )
            .unwrap();
        assert!(batch.affected.is_empty());
        assert!(state.vault.unreadable.is_empty());
        assert_eq!(state.vault.cloud_placeholders.len(), 1);
        assert!(!state
            .vault
            .entries
            .iter()
            .any(|entry| entry.path.contains("icloud")));
        std::fs::remove_file(root.join(".Note.md.icloud")).unwrap();
        std::fs::write(root.join("Note.md"), "# Downloaded").unwrap();
        let batch = state
            .apply(
                &crate::Changes {
                    directories: BTreeSet::from(["".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        assert_eq!(batch.read, 1);
        assert!(state.vault.unreadable.is_empty());
        assert!(state.vault.cloud_placeholders.is_empty());
        assert_eq!(
            state.snapshot.source("Note.md").as_deref(),
            Some("# Downloaded")
        );
        compare(&state);
        let cache = temp.path().join("cache");
        save_provisional(&state.snapshot, &state.vault, &cache, None).unwrap();
        std::fs::write(root.join(".New.md.icloud"), "new stub").unwrap();
        assert!(state
            .apply(
                &crate::Changes {
                    directories: BTreeSet::from(["".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(())
            )
            .err()
            .unwrap()
            .to_string()
            .contains("New placeholder requires reconciliation"));
    }

    /// #8: files created or deleted by another application are listed without
    /// a full reconcile, and match what a fresh scan would list.
    #[test]
    fn issue3198_new_attachment_in_known_folder_gains_its_file_link_referrer() {
        // The core half of reader_incremental/attachment_index_tests: a warm
        // attachment index, then a file appears in an existing folder. Markdown
        // file links are graph edges (#2905); image embeds are not.
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::create_dir_all(root.join("integrations/module3/src")).unwrap();
        std::fs::write(root.join("integrations/module3/src/file3_4.json"), "{}\n").unwrap();
        std::fs::write(root.join("assets/diagram.png"), b"png").unwrap();
        std::fs::write(
            root.join("message.md"),
            "# Message\n\n![](diagram.png)\n\n[spec](file3_4.json)\n",
        )
        .unwrap();
        std::fs::write(root.join("refs.md"), "Later: [new](new.png)\n").unwrap();
        let (vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        let mut state = State::new(vault, snapshot);
        state.vault.warm_attachment_index();
        assert_eq!(
            state
                .vault
                .backlinks("integrations/module3/src/file3_4.json")
                .len(),
            1,
            "positive control: a bare-name file link is a graph edge"
        );
        assert!(
            state.vault.backlinks("assets/diagram.png").is_empty(),
            "an image embed is not a graph edge"
        );
        assert!(state.vault.backlinks("assets/new.png").is_empty());
        std::fs::write(root.join("assets/new.png"), b"png").unwrap();
        let batch = state
            .apply(
                &crate::Changes {
                    directories: BTreeSet::from(["assets".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        assert!(batch.affected.contains("refs.md"), "{:?}", batch.affected);
        assert_eq!(
            state.vault.backlinks("assets/new.png").len(),
            1,
            "the unresolved referrer resolves to the new attachment"
        );
        compare(&state);
    }

    #[test]
    fn attachment_hints_add_and_remove_listed_files_without_reconcile() {
        let (temp, mut state) = fixture();
        let root = state.vault.root.clone();
        let cache = temp.path().join("cache");
        save_provisional(&state.snapshot, &state.vault, &cache, None).unwrap();
        let listed = |state: &State, path: &str| {
            state
                .vault
                .entries
                .iter()
                .any(|entry| entry.path == path && entry.kind == EntryKind::Attachment)
        };
        std::fs::write(root.join("report.pdf"), b"pdf").unwrap();
        std::fs::write(root.join("dir/notes.txt"), b"text").unwrap();
        std::fs::write(root.join("dir/Missing"), b"embedded by A").unwrap();
        let batch = state
            .apply_with_reader(
                &crate::Changes {
                    directories: BTreeSet::from(["".into(), "dir".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
                &mut |path| panic!("attachment discovery must not read {}", path.display()),
            )
            .unwrap();
        assert!(batch.topology_changed && batch.changed.is_empty() && batch.read == 0);
        assert!(
            batch.affected.contains("A.md"),
            "a referrer of a new attachment name is re-resolved"
        );
        assert!(listed(&state, "report.pdf") && listed(&state, "dir/notes.txt"));
        assert_eq!(
            state.vault.resolve_asset("Missing", "A.md"),
            Some(root.join("dir/Missing"))
        );
        compare(&state);
        // A renamed attachment is reported under its new and old names.
        std::fs::rename(root.join("report.pdf"), root.join("dir/report.pdf")).unwrap();
        std::fs::remove_file(root.join("dir/notes.txt")).unwrap();
        state
            .apply(
                &crate::Changes {
                    directories: BTreeSet::from([
                        "report.pdf".into(),
                        "dir/report.pdf".into(),
                        "dir".into(),
                    ]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        assert!(!listed(&state, "report.pdf") && !listed(&state, "dir/notes.txt"));
        assert!(listed(&state, "dir/report.pdf"));
        compare(&state);
        // A removed folder takes its attachments with it.
        std::fs::remove_dir_all(root.join("dir")).unwrap();
        state
            .apply(
                &crate::Changes {
                    directories: BTreeSet::from(["dir".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        assert!(!listed(&state, "dir/report.pdf") && !listed(&state, "dir/Missing"));
        assert_eq!(state.vault.resolve_asset("Missing", "A.md"), None);
        compare(&state);
        // The persisted delta carries the attachment rows across a warm restart.
        std::fs::write(root.join("late.png"), b"png").unwrap();
        state
            .apply(
                &crate::Changes {
                    directories: BTreeSet::from(["".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        assert!(listed(&state, "late.png"));
        compare(&state);
        state.persist_delta(&cache).unwrap();
        let loaded = Snapshot::load_checked(&cache, &root).unwrap();
        assert_eq!(loaded.entries, state.vault.entries);
    }

    #[test]
    fn case_only_endpoints_and_bulk_topology_fall_back_before_mutation_or_reads() {
        let (_temp, mut state) = fixture();
        let before = state.snapshot.sources().unwrap();
        let entries = state.vault.entries.clone();
        let error = state
            .apply_with_reader(
                &crate::Changes {
                    changed: BTreeSet::from(["target.md".into()]),
                    removed: BTreeSet::from(["Target.md".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
                &mut |_| panic!("case-only rename needs an unambiguous inventory"),
            )
            .err()
            .unwrap();
        assert!(error.to_string().contains("Case-only"));
        let before_rename = state.vault.root.join("dir");
        let intermediate = state.vault.root.join("dir-staging");
        std::fs::rename(before_rename, &intermediate).unwrap();
        std::fs::rename(intermediate, state.vault.root.join("DIR")).unwrap();
        let error = state
            .apply_with_reader(
                &crate::Changes {
                    directories: BTreeSet::from(["DIR".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
                &mut |_| panic!("directory aliases require inventory truth"),
            )
            .err()
            .unwrap();
        assert!(error.to_string().contains("Case-only directory"));
        std::fs::create_dir(state.vault.root.join("incoming")).unwrap();
        for n in 0..crate::watch::BULK_THRESHOLD {
            std::fs::write(
                state.vault.root.join(format!("incoming/note-{n}.md")),
                "incoming",
            )
            .unwrap();
        }
        let error = state
            .apply_with_reader(
                &crate::Changes {
                    directories: BTreeSet::from(["incoming".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
                &mut |_| panic!("large incoming topology uses parallel reconciliation"),
            )
            .err()
            .unwrap();
        assert!(error.to_string().contains("Bulk topology"));
        assert_eq!(state.snapshot.sources().unwrap(), before);
        assert_eq!(state.vault.entries, entries);
    }

    #[test]
    fn existing_save_reads_only_its_source_and_matches_full_graph_and_search() {
        let (temp, mut state) = fixture();
        let documents: Vec<_> = state
            .vault
            .notes
            .iter()
            .map(|note| crate::search::SearchDocument {
                path: note.path.clone(),
                title: note.title.clone(),
                text: state.snapshot.source(&note.path).unwrap(),
            })
            .collect();
        let base = temp.path().join("search");
        crate::Searcher::build_snapshot(&state.vault, &documents, &base, &mut |_, _| Ok(()))
            .unwrap()
            .finish_build()
            .unwrap();
        let immutable = crate::Searcher::open(&base).unwrap();
        let private = immutable.fork_session().unwrap();
        std::fs::write(
            state.vault.root.join("A.md"),
            "# Updated\n\nnewword [[dir/Target]]",
        )
        .unwrap();
        let mut reads = Vec::new();
        let batch = state
            .apply_with_reader(
                &crate::Changes {
                    changed: BTreeSet::from(["A.md".into()]),
                    ..Default::default()
                },
                &mut |phase, _| {
                    assert_ne!(phase, "Discovering notes", "no inventory enumeration");
                    Ok(())
                },
                &mut |path| {
                    reads.push(path.to_path_buf());
                    std::fs::read(path)
                },
            )
            .unwrap();
        assert_eq!(reads, [state.vault.root.join("A.md")]);
        assert_eq!(batch.read, 1);
        assert_eq!(batch.affected, BTreeSet::from(["A.md".into()]));
        let docs = [crate::search::SearchDocument {
            path: "A.md".into(),
            title: "A".into(),
            text: state.snapshot.source("A.md").unwrap(),
        }];
        private
            .update_snapshot_batch(&state.vault, &docs, &[])
            .unwrap();
        assert_eq!(private.search("newword", 10).unwrap().len(), 1);
        assert!(
            immutable.search("newword", 10).unwrap().is_empty(),
            "completed generation was never mutated"
        );
        assert_eq!(
            crate::Searcher::open(&base)
                .unwrap()
                .search("newword", 10)
                .unwrap()
                .len(),
            0
        );
        compare(&state);
    }

    #[test]
    fn create_delete_and_rename_update_cached_unresolved_ambiguous_and_markdown_referrers() {
        let (_temp, mut state) = fixture();
        std::fs::write(state.vault.root.join("Missing.md"), "# Materialized").unwrap();
        let batch = state
            .apply(
                &crate::Changes {
                    changed: BTreeSet::from(["Missing.md".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        assert_eq!(batch.read, 1);
        assert!(batch.affected.contains("A.md"));
        assert_eq!(state.vault.backlinks("Missing.md").len(), 2);
        compare(&state);
        std::fs::remove_file(state.vault.root.join("Target.md")).unwrap();
        let batch = state
            .apply(
                &crate::Changes {
                    removed: BTreeSet::from(["Target.md".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        assert_eq!(batch.read, 0);
        assert!(batch.affected.contains("A.md") && batch.affected.contains("B.md"));
        compare(&state);
        std::fs::rename(
            state.vault.root.join("dir/Target.md"),
            state.vault.root.join("dir/Moved.md"),
        )
        .unwrap();
        let batch = state
            .apply(
                &crate::Changes {
                    changed: BTreeSet::from(["dir/Moved.md".into()]),
                    removed: BTreeSet::from(["dir/Target.md".into()]),
                    rescan: false,
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        assert_eq!(batch.read, 1);
        assert!(batch.affected.contains("A.md") && batch.affected.contains("B.md"));
        compare(&state);
    }

    #[test]
    fn persisted_delta_overlays_sources_graph_and_primary_and_rejects_a_foreign_base() {
        let (temp, mut state) = fixture();
        let cache = temp.path().join("cache");
        save_provisional(&state.snapshot, &state.vault, &cache, Some("A.md")).unwrap();
        // Navigation's small primary cache is older than the latest source delta.
        remember_primary(&cache, &state.vault.root, "A.md").unwrap();
        let original_bank = std::fs::read(cache.join(SNAPSHOT_FILE)).unwrap();
        for source in ["# Changed\n[[Target]]", "# Changed again\n[[Missing]]"] {
            std::fs::write(state.vault.root.join("A.md"), source).unwrap();
            state
                .apply(
                    &crate::Changes {
                        changed: BTreeSet::from(["A.md".into()]),
                        ..Default::default()
                    },
                    &mut |_, _| Ok(()),
                )
                .unwrap();
            state.persist_delta(&cache).unwrap();
        }
        assert_eq!(
            original_bank,
            std::fs::read(cache.join(SNAPSHOT_FILE)).unwrap(),
            "full source bank remains untouched"
        );
        let loaded = Snapshot::load_checked(&cache, &state.vault.root).unwrap();
        assert_eq!(loaded.sources().unwrap(), state.snapshot.sources().unwrap());
        assert!(loaded.search_generation.is_none());
        let startup = StartupSnapshot::load(&cache, &state.vault.root).unwrap();
        assert_eq!(
            startup.source("A.md").as_deref(),
            Some("# Changed again\n[[Missing]]")
        );
        assert_eq!(
            serde_json::to_value(loaded.links.as_ref()).unwrap(),
            serde_json::to_value(state.snapshot.links.as_ref()).unwrap()
        );
        let (vault, new_base, stats) =
            reconcile(&state.vault.root, Some(&loaded), false, &mut |_, _| Ok(())).unwrap();
        assert_eq!(stats.read, 0, "delta retains exact reusable revisions");
        save_provisional(&new_base, &vault, &cache, Some("A.md")).unwrap();
        // Stale journal belongs to the previous base and cannot overwrite a new full reconcile.
        assert!(Delta::load(&cache, &state.vault.root, Some(&new_base.id))
            .unwrap()
            .is_none());
    }

    #[test]
    fn source_denial_keeps_the_last_source_and_reports_the_note_unreadable() {
        let (_temp, mut state) = fixture();
        let before = state.snapshot.source("A.md");
        assert!(before.is_some());
        let batch = state
            .apply_with_reader(
                &crate::Changes {
                    changed: BTreeSet::from(["A.md".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
                &mut |_| {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "denied positive control",
                    ))
                },
            )
            .unwrap();
        assert_eq!(batch.read, 1);
        // A denied read is not a deletion (#1933): through incremental
        // updates the last good source, and the graph built from it, stay
        // until the note reads again or is gone.
        assert!(batch.removed.is_empty());
        assert_eq!(state.snapshot.source("A.md"), before);
        assert_eq!(state.vault.unreadable.len(), 1);
        assert!(!state.vault.inventory_complete);
        assert!(state.snapshot.source("B.md").is_some());
        assert!(state
            .vault
            .backlinks("dir/Target.md")
            .iter()
            .any(|link| link.path == "A.md"));
    }

    #[test]
    fn a_present_note_that_cannot_be_read_keeps_its_source_and_search_document() {
        // #1933. The cached source used to be dropped before the read, and the
        // shell takes an affected path without a source for a deletion: the
        // note stayed in the vault and the tree but vanished from search.
        let (_temp, mut state) = fixture();
        let documents: Vec<_> = state
            .vault
            .notes
            .iter()
            .map(|note| crate::search::SearchDocument {
                path: note.path.clone(),
                title: note.title.clone(),
                text: state.snapshot.source(&note.path).unwrap(),
            })
            .collect();
        let search =
            crate::Searcher::build_snapshot_in_memory(&state.vault, &documents, &mut |_, _| Ok(()))
                .unwrap();
        // A copy of what the shell does with a batch: the loop over
        // `batch.affected` in crates/okilum-shell/src/reader_incremental.rs
        // (the `documents`/`removed` lists handed to `update_snapshot_batch`).
        // An affected path with a source is indexed again, one without it is
        // removed. Keep the two in step.
        let publish = |state: &State, batch: &Batch| {
            let mut documents = Vec::new();
            let mut removed: Vec<_> = batch.removed.iter().cloned().collect();
            for path in &batch.affected {
                match state.snapshot.source(path) {
                    Some(text) => documents.push(crate::search::SearchDocument {
                        path: path.clone(),
                        title: state.vault.note_title(path),
                        text,
                    }),
                    None => removed.push(path.clone()),
                }
            }
            search
                .update_snapshot_batch(&state.vault, &documents, &removed)
                .unwrap();
        };
        let hits = |query: &str| -> Vec<String> {
            let found = search.search(query, 10).unwrap();
            found.into_iter().map(|hit| hit.path).collect()
        };
        let original = state.snapshot.source("A.md");
        assert_eq!(hits("missing"), ["A.md"], "positive control: indexed");

        // The note is saved, and reading it back fails with an IO error.
        std::fs::write(state.vault.root.join("A.md"), "# A\n\nnew text\n").unwrap();
        let changed = crate::Changes {
            changed: BTreeSet::from(["A.md".into()]),
            ..Default::default()
        };
        let mut attempts = 0;
        let batch = state
            .apply_with_reader(&changed, &mut |_, _| Ok(()), &mut |_| {
                attempts += 1;
                Err(std::io::Error::other("injected read failure"))
            })
            .unwrap();
        publish(&state, &batch);
        assert_eq!(attempts, 1, "the failing read actually happened");
        assert_eq!(batch.read, 1);
        assert!(batch.affected.contains("A.md") && batch.removed.is_empty());
        assert_eq!(state.vault.unreadable.len(), 1);
        assert_eq!(state.vault.unreadable[0].operation, "read note");
        assert!(!state.vault.inventory_complete);
        assert_eq!(
            state.snapshot.source("A.md"),
            original,
            "the last good source stays"
        );
        assert_eq!(hits("missing"), ["A.md"], "and so does its search document");

        // Only a real deletion removes it, through the same consumer.
        std::fs::remove_file(state.vault.root.join("A.md")).unwrap();
        let removed = crate::Changes {
            removed: BTreeSet::from(["A.md".into()]),
            ..Default::default()
        };
        let batch = state.apply(&removed, &mut |_, _| Ok(())).unwrap();
        publish(&state, &batch);
        assert!(batch.removed.contains("A.md"));
        assert!(state.snapshot.source("A.md").is_none());
        assert!(state.vault.unreadable.is_empty());
        assert!(hits("missing").is_empty());
    }

    #[test]
    fn overflow_requires_reconcile_but_valid_new_ancestors_are_incremental() {
        let (_temp, mut state) = fixture();
        let before = state.snapshot.sources().unwrap();
        assert!(state
            .apply(
                &crate::Changes {
                    rescan: true,
                    ..Default::default()
                },
                &mut |_, _| Ok(())
            )
            .is_err());
        std::fs::create_dir(state.vault.root.join("new")).unwrap();
        std::fs::write(state.vault.root.join("new/note.md"), "new").unwrap();
        assert_eq!(before, state.snapshot.sources().unwrap());
        let batch = state
            .apply(
                &crate::Changes {
                    changed: BTreeSet::from(["new/note.md".into()]),
                    ..Default::default()
                },
                &mut |_, _| Ok(()),
            )
            .unwrap();
        assert!(batch.topology_changed);
        assert_eq!(batch.read, 1);
        compare(&state);
    }

    #[test]
    fn explicit_event_rereads_same_size_preserved_mtime_and_persists_sparse_graph() {
        let (temp, mut state) = fixture();
        let cache = temp.path().join("cache");
        save_provisional(&state.snapshot, &state.vault, &cache, Some("A.md")).unwrap();
        for path in ["A.md", "B.md"] {
            let file = state.vault.root.join(path);
            let old = std::fs::metadata(&file).unwrap().modified().unwrap();
            let source = state.snapshot.source(path).unwrap();
            let replacement = source.replace("Target", "Absent");
            assert_eq!(source.len(), replacement.len());
            std::fs::write(&file, &replacement).unwrap();
            std::fs::File::options()
                .write(true)
                .open(file)
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(old))
                .unwrap();
            let batch = state
                .apply(
                    &crate::Changes {
                        changed: BTreeSet::from([path.into()]),
                        ..Default::default()
                    },
                    &mut |_, _| Ok(()),
                )
                .unwrap();
            assert_eq!(batch.read, 1);
            state.persist_delta(&cache).unwrap();
            let loaded = Snapshot::load_checked(&cache, &state.vault.root).unwrap();
            assert_eq!(loaded.sources().unwrap(), state.snapshot.sources().unwrap());
            assert_eq!(
                serde_json::to_value(loaded.links.as_ref()).unwrap(),
                serde_json::to_value(state.snapshot.links.as_ref()).unwrap()
            );
        }
        compare(&state);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "manual paired 5001-note save/index filesystem-latency profile"]
    fn incremental_save_latency_profile() {
        use crate::{
            file_editor::{FileEditor, Save},
            search::SearchDocument,
            Searcher,
        };
        #[link(name = "dl")]
        unsafe extern "C" {
            fn dlsym(
                handle: *mut std::ffi::c_void,
                name: *const std::ffi::c_char,
            ) -> *mut std::ffi::c_void;
        }
        let (phase, count): (
            unsafe extern "C" fn(*const std::ffi::c_char),
            unsafe extern "C" fn(i32) -> std::ffi::c_ulong,
        ) = unsafe {
            let phase = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_phase".as_ptr());
            let count = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_count".as_ptr());
            assert!(
                !phase.is_null() && !count.is_null(),
                "use slow-vault-fs preload"
            );
            (
                std::mem::transmute::<
                    *mut std::ffi::c_void,
                    unsafe extern "C" fn(*const std::ffi::c_char),
                >(phase),
                std::mem::transmute::<
                    *mut std::ffi::c_void,
                    unsafe extern "C" fn(i32) -> std::ffi::c_ulong,
                >(count),
            )
        };
        let set = |name: &'static std::ffi::CStr| unsafe { phase(name.as_ptr()) };
        let counters = || (0..4).map(|op| unsafe { count(op) }).collect::<Vec<_>>();
        let ms = |start: std::time::Instant| start.elapsed().as_secs_f64() * 1000.;
        let temp = tempfile::Builder::new()
            .prefix("okilum-incremental-profile-")
            .tempdir()
            .unwrap();
        let root = temp.path().join("vault");
        let cache = temp.path().join("cache");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::create_dir(&cache).unwrap();
        std::fs::write(root.join("target.md"), "# Target").unwrap();
        for n in 0..5000 {
            std::fs::write(
                root.join(format!("notes/note-{n}.md")),
                format!(
                    "# Note {n}\n\n[[target]]\n\n[Target](../target.md)\n\n{}",
                    "Source paragraph.\n\n".repeat(60)
                ),
            )
            .unwrap();
        }
        set(c"positive_control");
        let before = counters();
        SourceRevision::read(&root.join("target.md")).unwrap();
        std::fs::read(root.join("target.md")).unwrap();
        let positive = counters();
        assert!(positive[0] > before[0] && positive[1] > before[1] && positive[2] > before[2]);
        set(c"setup");
        let (vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        save_provisional(&snapshot, &vault, &cache, Some("notes/note-0.md")).unwrap();
        let documents = |vault: &Vault, snapshot: &Snapshot| {
            vault
                .notes
                .iter()
                .map(|note| SearchDocument {
                    path: note.path.clone(),
                    title: note.title.clone(),
                    text: snapshot.source(&note.path).unwrap(),
                })
                .collect::<Vec<_>>()
        };
        Searcher::build_snapshot(
            &vault,
            &documents(&vault, &snapshot),
            &temp.path().join("base-search"),
            &mut |_, _| Ok(()),
        )
        .unwrap()
        .finish_build()
        .unwrap();
        let immutable = Searcher::open(&temp.path().join("base-search")).unwrap();
        let mut state = State::new(vault, snapshot);
        let mut session = None;
        let mut published_candidates = state.candidates.clone();
        let mut editor =
            FileEditor::open(&root.join("notes/note-0.md"), &temp.path().join("editor")).unwrap();
        let samples: usize = std::env::var("OKILUM_CLOUD_PROFILE_SAMPLES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3);
        for sample in 0..samples {
            assert_eq!(published_candidates.root(), state.vault.root);
            editor
                .set_text(format!("# Edited {sample}\n\nuniquesaveword [[target]]"))
                .unwrap();
            set(c"serial_sources");
            let before = counters();
            let start = std::time::Instant::now();
            assert_eq!(editor.save().unwrap(), Save::Saved);
            let save_ms = ms(start);
            let baseline_start = std::time::Instant::now();
            let (full, full_snapshot, stats) =
                reconcile_parallel(&root, Some(&state.snapshot), false, &mut |_, _| Ok(()))
                    .unwrap();
            let reconcile_ms = ms(baseline_start);
            let full_search = Searcher::build_snapshot(
                &full,
                &documents(&full, &full_snapshot),
                &temp.path().join(format!("baseline-{sample}")),
                &mut |_, _| Ok(()),
            )
            .unwrap();
            full_search.finish_build().unwrap();
            let full_ms = ms(start);
            let baseline_calls = counters()
                .iter()
                .zip(&before)
                .map(|(a, b)| a - b)
                .collect::<Vec<_>>();
            set(c"setup");
            assert_eq!(
                Searcher::open(&temp.path().join(format!("baseline-{sample}")))
                    .unwrap()
                    .search("uniquesaveword", 10)
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!((stats.read, stats.reused), (1, 5000));
            set(c"parallel_sources");
            let before = counters();
            let start = std::time::Instant::now();
            let batch = state
                .apply(
                    &crate::Changes {
                        changed: BTreeSet::from(["notes/note-0.md".into()]),
                        ..Default::default()
                    },
                    &mut |_, _| Ok(()),
                )
                .unwrap();
            let graph_ms = ms(start);
            let fork_start = std::time::Instant::now();
            if session.is_none() {
                session = Some(immutable.fork_session().unwrap());
            }
            let fork_ms = ms(fork_start);
            let search = session.as_ref().unwrap();
            let commit_start = std::time::Instant::now();
            search
                .update_snapshot_batch(
                    &state.vault,
                    &[SearchDocument {
                        path: "notes/note-0.md".into(),
                        title: "Edited".into(),
                        text: state.snapshot.source("notes/note-0.md").unwrap(),
                    }],
                    &[],
                )
                .unwrap();
            let commit_ms = ms(commit_start);
            let _published_vault = state.vault.clone();
            let _published_inventory = state.vault.notes.clone();
            published_candidates = state.candidates.clone();
            assert_eq!(published_candidates.root(), state.vault.root);
            let publication_ms = ms(start) + save_ms;
            let persist_start = std::time::Instant::now();
            let generation = format!("{:064x}", sample + 1);
            let repairs = cache
                .join("generations")
                .join(format!("{generation}.repairs"));
            std::fs::create_dir_all(&repairs).unwrap();
            let owned = tempfile::Builder::new()
                .prefix("session-")
                .tempdir_in(&repairs)
                .unwrap();
            search.copy_committed_to(owned.path()).unwrap();
            std::fs::write(owned.path().join("complete"), b"1").unwrap();
            let _ = owned.keep();
            state.set_search_generation(Some(generation));
            state.persist_delta(&cache).unwrap();
            let persist_ms = ms(persist_start);
            let total_ms = ms(start) + save_ms;
            let calls = counters()
                .iter()
                .zip(&before)
                .map(|(a, b)| a - b)
                .collect::<Vec<_>>();
            set(c"setup");
            assert_eq!(batch.read, 1);
            assert_eq!(batch.affected.len(), 1);
            assert_eq!(search.search("uniquesaveword", 10).unwrap().len(), 1);
            assert_eq!(state.vault.backlinks("target.md").len(), 9999);
            assert_eq!(
                serde_json::to_value(&state.vault.backlink_map).unwrap(),
                serde_json::to_value(&full.backlink_map).unwrap()
            );
            assert_eq!(
                calls[0], 1,
                "one canonical source open; positive control proved detector"
            );
            diagnostic_error!("INCREMENTAL_SAVE_PROFILE sample={sample} notes=5001 baseline_ms={full_ms:.2} baseline_reconcile_ms={reconcile_ms:.2} baseline_read={} baseline_reused={} baseline_calls={baseline_calls:?} save_ms={save_ms:.2} source_graph_ms={graph_ms:.2} fork_ms={fork_ms:.2} commit_ms={commit_ms:.2} save_to_committed_ms={publication_ms:.2} persist_ms={persist_ms:.2} total_ms={total_ms:.2} read={} affected={} calls={calls:?}; same host/session; watcher debounce/UI scheduling/native save excluded",stats.read,stats.reused,batch.read,batch.affected.len());
        }
    }
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "manual paired 5001-note topology filesystem-latency profile"]
    fn incremental_topology_latency_profile() {
        use crate::{search::SearchDocument, Searcher};
        #[link(name = "dl")]
        unsafe extern "C" {
            fn dlsym(
                handle: *mut std::ffi::c_void,
                name: *const std::ffi::c_char,
            ) -> *mut std::ffi::c_void;
        }
        let (phase, count): (
            unsafe extern "C" fn(*const std::ffi::c_char),
            unsafe extern "C" fn(i32) -> std::ffi::c_ulong,
        ) = unsafe {
            let phase = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_phase".as_ptr());
            let count = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_count".as_ptr());
            assert!(
                !phase.is_null() && !count.is_null(),
                "use slow-vault-fs preload"
            );
            (
                std::mem::transmute::<
                    *mut std::ffi::c_void,
                    unsafe extern "C" fn(*const std::ffi::c_char),
                >(phase),
                std::mem::transmute::<
                    *mut std::ffi::c_void,
                    unsafe extern "C" fn(i32) -> std::ffi::c_ulong,
                >(count),
            )
        };
        let set = |name: &'static std::ffi::CStr| unsafe { phase(name.as_ptr()) };
        let counters = || (0..4).map(|op| unsafe { count(op) }).collect::<Vec<_>>();
        let ms = |start: std::time::Instant| start.elapsed().as_secs_f64() * 1000.;

        let temp = tempfile::Builder::new()
            .prefix("okilum-topology-profile-")
            .tempdir()
            .unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(root.join("target.md"), "# Target").unwrap();
        for n in 0..5000 {
            let references = if n < 5 {
                "[[New]] [New](../New.md) ![[New]] [[Moved]]"
            } else {
                ""
            };
            std::fs::write(
                root.join(format!("notes/note-{n}.md")),
                format!(
                    "# Note {n}\n\n[[target]] [Target](../target.md)\n\n{references}\n\n{}",
                    "Source paragraph.\n\n".repeat(60)
                ),
            )
            .unwrap();
        }
        set(c"positive_control");
        let before = counters();
        SourceRevision::read(&root.join("target.md")).unwrap();
        std::fs::read(root.join("target.md")).unwrap();
        let positive = counters();
        assert!(positive[0] > before[0] && positive[1] > before[1] && positive[2] > before[2]);
        set(c"setup");
        let (vault, snapshot, _) = reconcile(&root, None, false, &mut |_, _| Ok(())).unwrap();
        let docs = |vault: &Vault, snapshot: &Snapshot| {
            vault
                .notes
                .iter()
                .map(|note| SearchDocument {
                    path: note.path.clone(),
                    title: note.title.clone(),
                    text: snapshot.source(&note.path).unwrap(),
                })
                .collect::<Vec<_>>()
        };
        let base = temp.path().join("base-search");
        Searcher::build_snapshot(&vault, &docs(&vault, &snapshot), &base, &mut |_, _| Ok(()))
            .unwrap()
            .finish_build()
            .unwrap();
        let immutable = Searcher::open(&base).unwrap();
        let mut state = State::new(vault, snapshot);
        let mut session = None;
        let samples: usize = std::env::var("OKILUM_CLOUD_PROFILE_SAMPLES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3);
        for sample in 0..samples {
            for operation in [
                "create",
                "delete",
                "undo",
                "rename",
                "rename_undo",
                "directory_echo",
                "large_directory_echo",
            ] {
                let mut changes = crate::Changes::default();
                let expected = match operation {
                    "create" | "undo" => {
                        std::fs::write(root.join("New.md"), "# New\nuniquetopologyword").unwrap();
                        changes.changed.insert("New.md".into());
                        Some("New.md")
                    }
                    "delete" => {
                        std::fs::remove_file(root.join("New.md")).unwrap();
                        changes.removed.insert("New.md".into());
                        None
                    }
                    "rename" => {
                        std::fs::rename(root.join("New.md"), root.join("Moved.md")).unwrap();
                        changes.changed.insert("Moved.md".into());
                        changes.removed.insert("New.md".into());
                        Some("Moved.md")
                    }
                    "rename_undo" => {
                        std::fs::rename(root.join("Moved.md"), root.join("New.md")).unwrap();
                        changes.changed.insert("New.md".into());
                        changes.removed.insert("Moved.md".into());
                        Some("New.md")
                    }
                    _ => Some("New.md"),
                };
                // Real parent-directory notifications must not force full prepare.
                changes.directories.insert(String::new());
                if operation == "large_directory_echo" {
                    changes.directories.insert("notes".into());
                }
                set(c"serial_sources");
                let before = counters();
                let start = std::time::Instant::now();
                let (full, snapshot, stats) =
                    reconcile_parallel(&root, Some(&state.snapshot), false, &mut |_, _| Ok(()))
                        .unwrap();
                let reconcile_ms = ms(start);
                let full_base = temp.path().join(format!("baseline-{sample}-{operation}"));
                Searcher::build_snapshot(
                    &full,
                    &docs(&full, &snapshot),
                    &full_base,
                    &mut |_, _| Ok(()),
                )
                .unwrap()
                .finish_build()
                .unwrap();
                let baseline_ms = ms(start);
                let baseline_calls = counters()
                    .iter()
                    .zip(&before)
                    .map(|(a, b)| a - b)
                    .collect::<Vec<_>>();
                set(c"parallel_sources");
                let before = counters();
                let start = std::time::Instant::now();
                let batch = state
                    .apply(&changes, &mut |phase, _| {
                        assert_ne!(phase, "Discovering notes");
                        Ok(())
                    })
                    .unwrap();
                let graph_ms = ms(start);
                if !batch.affected.is_empty() {
                    if session.is_none() {
                        session = Some(immutable.fork_session().unwrap());
                    }
                    let documents = batch
                        .affected
                        .iter()
                        .filter_map(|path| {
                            state.snapshot.source(path).map(|text| SearchDocument {
                                path: path.clone(),
                                title: state.vault.note_title(path),
                                text,
                            })
                        })
                        .collect::<Vec<_>>();
                    session
                        .as_ref()
                        .unwrap()
                        .update_snapshot_batch(
                            &state.vault,
                            &documents,
                            &batch.removed.iter().cloned().collect::<Vec<_>>(),
                        )
                        .unwrap();
                }
                let _published_vault = state.vault.clone();
                let _published_inventory = state.vault.notes.clone();
                let publication_ms = ms(start);
                let calls = counters()
                    .iter()
                    .zip(&before)
                    .map(|(a, b)| a - b)
                    .collect::<Vec<_>>();
                set(c"setup");
                let found = session
                    .as_ref()
                    .unwrap()
                    .search("uniquetopologyword", 10)
                    .unwrap();
                assert_eq!(found.len(), usize::from(expected.is_some()));
                if let Some(expected) = expected {
                    assert_eq!(found[0].path, expected);
                }
                assert_eq!(state.vault.entries, full.entries);
                assert_eq!(
                    serde_json::to_value(&state.vault.backlink_map).unwrap(),
                    serde_json::to_value(&full.backlink_map).unwrap()
                );
                assert_eq!(
                    batch.read,
                    usize::from(!matches!(
                        operation,
                        "delete" | "directory_echo" | "large_directory_echo"
                    ))
                );
                assert_eq!(calls[0], batch.read as u64);
                if operation == "large_directory_echo" {
                    assert!(
                        calls[2] >= 5000 && calls[2] < 5020,
                        "hinted children checked precisely once: {calls:?}"
                    );
                    assert!(
                        batch.affected.is_empty(),
                        "precise unchanged siblings never enter search/graph"
                    );
                } else {
                    assert!(
                        calls[2] < 20,
                        "root hint must not walk unchanged subtree: {calls:?}"
                    );
                }
                diagnostic_error!("INCREMENTAL_TOPOLOGY_PROFILE sample={sample} operation={operation} notes=5001 baseline_ms={baseline_ms:.2} baseline_reconcile_ms={reconcile_ms:.2} baseline_read={} baseline_reused={} baseline_calls={baseline_calls:?} source_graph_ms={graph_ms:.2} to_committed_ms={publication_ms:.2} read={} affected={} calls={calls:?}; same host/session; 2ms canonical open/read,100us metadata; native UI scheduling, mutation syscall and watcher debounce excluded",stats.read,stats.reused,batch.read,batch.affected.len());
            }
            std::fs::remove_file(root.join("New.md")).unwrap();
            state
                .apply(
                    &crate::Changes {
                        removed: BTreeSet::from(["New.md".into()]),
                        ..Default::default()
                    },
                    &mut |_, _| Ok(()),
                )
                .unwrap();
            session
                .as_ref()
                .unwrap()
                .update_snapshot_batch(&state.vault, &[], &["New.md".into()])
                .unwrap();
        }
    }
}
