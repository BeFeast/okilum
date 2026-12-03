//! A frozen MRU gesture: highlight is not navigation; Control release commits once.
use super::*;

pub(super) mod gallery;
mod thumb_code;
mod thumb_markdown;

const MRU_LIMIT: usize = 100;
const HOLD_DELAY: Duration = Duration::from_millis(200);

#[derive(Clone)]
pub(super) struct RecentDocument {
    root: PathBuf,
    path: String,
    title: String,
    draft_name: Option<String>,
    single_file: bool,
}

impl RecentDocument {
    fn same_file(&self, other: &Self) -> bool {
        self.root == other.root && self.path == other.path
    }

    fn location(&self, active_root: &Path) -> String {
        let folder = Path::new(&self.path).parent().unwrap_or(Path::new(""));
        if self.single_file || self.root != active_root {
            return self.root.join(folder).display().to_string();
        }
        if folder.as_os_str().is_empty() {
            return vault_name::folder_name(&self.root);
        }
        folder.display().to_string()
    }
}

#[derive(Default)]
pub(super) struct Switcher {
    history: Vec<RecentDocument>,
    candidates: Vec<RecentDocument>,
    selected: usize,
    scroll: ScrollHandle,
    visible: bool,
    show_task: Option<Task<()>>,
    release_generation: u64,
    gallery_open: bool,
    gallery_vault_only: bool,
    gallery: Option<GallerySession>,
    /// Recent entries outside the vault inventory (#1528, #3434): unsaved
    /// drafts, files opened in other vaults, and files opened on their own.
    /// Absolute paths; read off the UI thread whenever the gallery opens.
    external: Vec<reader_title_nav::Entry>,
    archived_drafts: Vec<reader_untitled::Listed>,
    /// Maps an external vault note's absolute path to its `(vault_root, relative_path)`
    /// so clicking it opens in its owning vault (#3434).
    external_vault_targets: std::collections::HashMap<String, (PathBuf, String)>,
    external_generation: u64,
}
impl Switcher {
    fn remember(&mut self, document: RecentDocument) {
        self.history.retain(|entry| !entry.same_file(&document));
        self.history.insert(0, document);
        self.history.truncate(MRU_LIMIT);
    }

    pub(super) fn has_history(&self, root: &Path) -> bool {
        self.history.iter().any(|entry| entry.root == root)
    }

    pub(super) fn clear_history(&mut self, root: &Path) -> Vec<RecentDocument> {
        let (removed, kept) = std::mem::take(&mut self.history)
            .into_iter()
            .partition(|entry| entry.root == root);
        self.history = kept;
        removed
    }

    pub(super) fn restore_history(&mut self, mut cleared: Vec<RecentDocument>) {
        cleared.retain(|entry| !self.history.iter().any(|newer| newer.same_file(entry)));
        self.history.extend(cleared);
        self.history.truncate(MRU_LIMIT);
    }

    pub(super) fn remap(&mut self, root: &Path, plan: &reader_path_moves::Plan) {
        for entry in self.history.iter_mut().filter(|entry| entry.root == root) {
            if let Some(target) = plan.target(&entry.path) {
                entry.path = target.to_owned();
                entry.title = Vault::title_of(&entry.path);
            }
        }
    }

    fn begin(
        &mut self,
        candidates: Vec<RecentDocument>,
        current: Option<(&Path, &str)>,
        delta: isize,
    ) {
        self.cancel();
        self.candidates = candidates;
        self.selected = current
            .and_then(|(root, path)| {
                self.candidates
                    .iter()
                    .position(|entry| entry.root == root && entry.path == path)
            })
            .unwrap_or(if delta > 0 {
                self.candidates.len() - 1
            } else {
                0
            });
    }

    pub fn open(&self) -> bool {
        self.gallery_open || !self.candidates.is_empty()
    }

    pub(super) fn visible(&self) -> bool {
        self.gallery_open || self.visible
    }

    #[cfg(test)]
    pub(super) fn gallery_selection(&self, cx: &App) -> Option<String> {
        self.gallery
            .as_ref()?
            .view
            .read(cx)
            .selected_path()
            .map(str::to_owned)
    }

    #[cfg(test)]
    pub(super) fn gallery_paths(&self) -> Vec<&str> {
        self.gallery.as_ref().map_or_else(Vec::new, |session| {
            session
                .entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect()
        })
    }

    fn step(&mut self, delta: isize) {
        self.invalidate_release();
        if !self.candidates.is_empty() && !self.gallery_open {
            self.selected = (self.selected as isize + delta)
                .rem_euclid(self.candidates.len() as isize) as usize;
            self.scroll.scroll_to_item(self.selected);
        }
    }
    fn take(&mut self) -> Option<RecentDocument> {
        if self.gallery_open {
            return None;
        }
        let result = self.candidates.get(self.selected).cloned();
        self.cancel();
        result
    }
    pub fn cancel(&mut self) {
        self.invalidate_release();
        self.candidates.clear();
        self.visible = false;
        self.show_task = None;
        self.gallery_open = false;
    }
    pub fn invalidate_release(&mut self) {
        self.release_generation = self.release_generation.wrapping_add(1);
    }
}

/// Window-owned UI/cache only; inventory and files remain owned by Reader.
struct GallerySession {
    root: PathBuf,
    view: Entity<gallery::Gallery>,
    input: Entity<InputState>,
    inventory: Option<Arc<Vec<okilum_core::vault::Note>>>,
    entries: Vec<reader_title_nav::Entry>,
    appearance: String,
    focused: bool,
    navigation: u64,
    _subscriptions: Vec<Subscription>,
}

mod lifecycle {
    use std::sync::Arc;
    pub(super) fn same_inventory<T>(left: Option<&Arc<T>>, right: Option<&Arc<T>>) -> bool {
        match (left, right) {
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            (None, None) => true,
            _ => false,
        }
    }
    pub(super) fn columns(viewport: f32) -> usize {
        (((viewport.min(800.) - 32. + 12.) / 252.).floor() as usize).max(1)
    }
    pub(super) fn step(key: &str, columns: usize) -> Option<isize> {
        match key {
            "left" => Some(-1),
            "right" => Some(1),
            "up" => Some(-(columns.max(1) as isize)),
            "down" => Some(columns.max(1) as isize),
            _ => None,
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn accepted_inventory_identity_includes_same_path_source_updates() {
            let first = Arc::new(vec!["a.md"]);
            let retained = first.clone();
            let accepted = Arc::new(vec!["a.md"]);
            assert!(same_inventory(Some(&first), Some(&retained)));
            assert!(!same_inventory(Some(&first), Some(&accepted)));
            assert!(!same_inventory(Some(&first), None));
            assert!(same_inventory::<Vec<&str>>(None, None));
        }
        #[test]
        fn arrows_follow_actual_gallery_columns_without_capturing_text() {
            assert_eq!((columns(1600.), columns(600.), columns(300.)), (3, 2, 1));
            assert_eq!(step("down", columns(600.)), Some(2));
            assert_eq!(step("up", columns(300.)), Some(-1));
            assert_eq!(step("left", 3), Some(-1));
            assert_eq!(step("a", 3), None);
        }
    }
}

/// A Recent card for a file outside the vault inventory, by absolute path.
fn external_entry(
    path: &str,
    age: Option<String>,
    unsaved: bool,
    label: Option<String>,
    location: Option<String>,
) -> reader_title_nav::Entry {
    let file = Path::new(path);
    let name = |path: Option<&Path>| {
        path.and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
    };
    reader_title_nav::Entry {
        path: path.to_owned(),
        label: label
            .or_else(|| name(Some(file)))
            .unwrap_or_else(|| path.to_owned()),
        location: location.or_else(|| (!unsaved).then(|| name(file.parent())).flatten()),
        age,
        folder: false,
        unsaved,
    }
}

/// Bounded first-heading title for a cross-vault Markdown note; falls back to stem.
fn external_note_title(file: &Path) -> Option<String> {
    let ext = file.extension().and_then(|e| e.to_str())?;
    if !ext.eq_ignore_ascii_case("md") {
        return None;
    }
    if let Ok(mut fh) = std::fs::File::open(file) {
        use std::io::Read as _;
        let mut buf = [0u8; 4096];
        if let Ok(n) = fh.read(&mut buf) {
            if let Ok(text) = std::str::from_utf8(&buf[..n]) {
                for line in text.lines() {
                    let trimmed = line.trim();
                    if let Some(rest) = trimmed.strip_prefix('#') {
                        let heading = rest.trim_start_matches('#').trim();
                        if !heading.is_empty() {
                            return Some(heading.to_owned());
                        }
                    }
                }
            }
        }
    }
    file.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
}

fn external_vault_location(root: &Path, relative: &str) -> String {
    let vault = okilum_core::vault_descriptor::read(root)
        .and_then(|value| {
            value
                .get("name")
                .and_then(serde_json::Value::as_str)
                .and_then(vault_name::clean)
        })
        .unwrap_or_else(|| vault_name::folder_name(root));
    match relative.rsplit_once('/') {
        Some((parent, _)) if !parent.is_empty() => format!("{vault} · {parent}"),
        _ => vault,
    }
}

impl Reader {
    pub(super) fn toggle_recent_gallery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.recent_switcher.gallery_open && !self.recent_switcher.gallery_vault_only {
            self.close_recent_gallery(window, cx);
        } else {
            self.show_recent_gallery(false, window, cx);
        }
    }

    pub(super) fn open_vault_recent_gallery(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_recent_gallery(true, window, cx);
    }

    fn show_recent_gallery(
        &mut self,
        vault_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_quick_open(window, cx);
        self.close_nav_menu(window, cx);
        self.close_project_switcher(window, cx);
        self.recent_switcher.cancel();
        self.recent_switcher.gallery_vault_only = vault_only;
        if self
            .recent_switcher
            .gallery
            .as_ref()
            .is_some_and(|session| session.root != self.vault_root)
        {
            self.recent_switcher.gallery = None;
        }
        if self.recent_switcher.gallery.is_none() {
            let entries = self.recent_gallery_entries();
            let root = self.vault_root.clone();
            let view = cx.new(|cx| gallery::Gallery::new(root.clone(), entries.clone(), cx));
            let input =
                cx.new(|cx| InputState::new(window, cx).placeholder("Search recent files…"));
            let input_events = cx.subscribe_in(&input, window, |this, input, event, _, cx| {
                let Some(view) = this
                    .recent_switcher
                    .gallery
                    .as_ref()
                    .map(|session| session.view.clone())
                else {
                    return;
                };
                if !this.recent_switcher.gallery_open {
                    return;
                }
                if matches!(event, InputEvent::Change) {
                    let query = input.read(cx).value().to_string();
                    view.update(cx, |view, cx| view.set_query(query, cx));
                } else if matches!(event, InputEvent::PressEnter { .. }) {
                    view.update(cx, |view, cx| view.accept(cx));
                }
            });
            let opened = cx.subscribe_in(
                &view,
                window,
                |this, _, target: &gallery::OpenFile, window, cx| {
                    if !this.recent_switcher.gallery_open || target.root != this.vault_root {
                        return;
                    }
                    // A draft, a note from another vault, or a file opened on its own (#1528, #3434).
                    if Path::new(&target.relative).is_absolute() {
                        let listed = this
                            .recent_gallery_entries()
                            .iter()
                            .any(|entry| entry.path == target.relative);
                        let vault_target = this
                            .recent_switcher
                            .external_vault_targets
                            .get(&target.relative)
                            .cloned();
                        this.close_recent_gallery(window, cx);
                        if listed && !this.open_archive_shortcut(&target.relative, cx) {
                            if let Some((other_root, other_rel)) = vault_target {
                                let opts = Opts {
                                    vault: Some(other_root),
                                    note: Some(other_rel),
                                    session_directory: this.session_directory.clone(),
                                    ..Default::default()
                                };
                                // Opening a window reads the registered Readers, including this one (#3466).
                                cx.defer(move |cx| {
                                    if let Err(error) = reader_open::open_window(opts, cx) {
                                        reader_open::show_error(error, cx);
                                    }
                                });
                            } else {
                                this.open_recent_file(PathBuf::from(&target.relative), window, cx);
                            }
                        }
                        return;
                    }
                    // Revalidate against the accepted current scope, not a stale card index.
                    if !this
                        .recent_gallery_entries()
                        .iter()
                        .any(|entry| entry.path == target.relative)
                    {
                        this.link_notice =
                            Some("This recent file is no longer in the current inventory.".into());
                        this.refresh_recent_gallery(cx);
                        cx.notify();
                        return;
                    }
                    this.close_recent_gallery(window, cx);
                    if this.selected_file() != target.relative {
                        this.open_note(&target.relative, None, window, cx);
                    }
                },
            );
            let discard = cx.subscribe_in(
                &view,
                window,
                |this, _, draft: &gallery::DiscardDraft, window, cx| {
                    if this.recent_switcher.gallery_open {
                        this.confirm_discard_draft(draft.0.clone(), window, cx);
                    }
                },
            );
            let observed = cx.entity();
            let lifecycle = cx.observe_in(&observed, window, |this, _, window, cx| {
                if !this.recent_switcher.gallery_open {
                    this.finish_recent_gallery_close(window, cx);
                } else {
                    this.refresh_recent_gallery(cx);
                }
            });
            let appearance = cx.observe_global_in::<Theme>(window, |this, _, cx| {
                let appearance = this.recent_gallery_appearance(cx);
                if let Some(session) = &mut this.recent_switcher.gallery {
                    session.appearance = appearance;
                    session
                        .view
                        .update(cx, |view, cx| view.appearance_changed(cx));
                }
                cx.notify();
            });
            self.recent_switcher.gallery = Some(GallerySession {
                root,
                view,
                input,
                entries,
                inventory: self.quick_open.inventory.clone(),
                appearance: self.recent_gallery_appearance(cx),
                focused: false,
                navigation: self.pane.navigation.generation,
                _subscriptions: vec![input_events, opened, discard, lifecycle, appearance],
            });
        }
        self.recent_switcher.gallery_open = true;
        if let Some(session) = &mut self.recent_switcher.gallery {
            session.navigation = self.pane.navigation.generation;
        }
        self.load_recent_external(cx);
        self.refresh_recent_gallery(cx);
        if let Some(session) = &mut self.recent_switcher.gallery {
            session.focused = true;
            let view = session.view.clone();
            view.update(cx, |view, cx| view.set_query(String::new(), cx));
            // Reopening validates every retained source revision in the same worker.
            if session.inventory.is_some() || self.single_file {
                view.update(cx, |view, cx| {
                    view.refresh(session.entries.clone(), &[], cx)
                });
            }
            session.input.update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.focus(window, cx);
            });
        }
        cx.notify();
    }

    /// Unsaved drafts first, then files from the selected history scope.
    pub(super) fn recent_gallery_entries(&self) -> Vec<reader_title_nav::Entry> {
        let vault_only = self.recent_switcher.gallery_vault_only;
        let mut entries: Vec<_> = self
            .recent_switcher
            .external
            .iter()
            .filter(|entry| !vault_only || entry.unsaved)
            .cloned()
            .collect();
        if self.single_file {
            // The file on screen leads even before history records it; a
            // draft on screen is already listed with the drafts.
            let current = self.vault_root.join(&self.pane.current_rel);
            let current = current.to_string_lossy().into_owned();
            if !self.pane.current_rel.is_empty()
                && !entries.iter().any(|entry| entry.path == current)
            {
                let position = entries.iter().take_while(|entry| entry.unsaved).count();
                entries.insert(
                    position,
                    external_entry(&current, Some("now".into()), false, None, None),
                );
            }
            entries.truncate(40);
            return entries;
        }
        let Some(inventory) = &self.quick_open.inventory else {
            return entries;
        };
        let scope = if vault_only {
            Some(reader_title_nav::Scope::Vault)
        } else {
            self.nav_scope()
        };
        entries.extend(
            self.nav_entries_in_scope(
                reader_title_nav::Menu::Recent,
                reader_sidebar::now(),
                false,
                scope,
            )
            .into_iter()
            .filter(|entry| {
                let absolute = Path::new(&entry.path).is_absolute();
                !entry.folder
                    && !(vault_only && absolute)
                    && (self.sidebar.moved_uncertain.contains(&entry.path)
                        || absolute
                        || inventory.iter().any(|file| file.path == entry.path))
            })
            .take(40),
        );
        entries.truncate(40);
        entries
    }

    pub(super) fn refresh_recent_drafts(
        &mut self,
        discarded: Option<&Path>,
        cx: &mut Context<Self>,
    ) {
        if let Some(file) = discarded {
            self.recent_switcher
                .external
                .retain(|entry| Path::new(&entry.path) != file);
        }
        if self.recent_switcher.gallery_open {
            self.load_recent_external(cx);
        } else {
            self.recent_switcher.external_generation =
                self.recent_switcher.external_generation.wrapping_add(1);
        }
        cx.notify();
    }

    /// Read drafts, cross-vault recent documents, and standalone files off the
    /// UI thread; the gallery refreshes when they arrive (#1528, #3434).
    fn load_recent_external(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session_directory.clone() else {
            return;
        };
        let single_file = self.single_file;
        let current_vault_root = self.vault_root.clone();
        let current = (single_file && reader_untitled::is_document_name(self.selected_file()))
            .then(|| self.vault_root.clone());
        self.recent_switcher.external_generation =
            self.recent_switcher.external_generation.wrapping_add(1);
        let generation = self.recent_switcher.external_generation;
        let read = cx.background_executor().spawn(async move {
            let now = reader_sidebar::now();
            let drafts = reader_untitled::list(&session);
            let mut entries: Vec<_> = drafts
                .iter()
                .map(|draft| {
                    external_entry(
                        &draft.file.to_string_lossy(),
                        Some(reader_sidebar::age_label(draft.modified, now)),
                        true,
                        Some(draft.label.clone()),
                        None,
                    )
                })
                .collect();
            let mut vault_targets = std::collections::HashMap::new();
            // Keep the current draft accessible even when the bounded listing omits it.
            if let Some(root) =
                current.filter(|root| reader_untitled::draft_folder(&session, root).is_some())
            {
                let path = reader_untitled::document(&root)
                    .to_string_lossy()
                    .into_owned();
                if !entries.iter().any(|entry| entry.path == path) {
                    entries.insert(
                        0,
                        external_entry(
                            &path,
                            Some("now".into()),
                            true,
                            Some(reader_untitled::default_label(&root)),
                            None,
                        ),
                    );
                }
            }
            let docs =
                reader_history::ReadingHistory::recent_documents(&session).unwrap_or_default();
            for doc in docs {
                if !single_file && !doc.single_file && doc.root == current_vault_root {
                    continue;
                }
                let file = doc.root.join(&doc.path);
                if reader_untitled::draft_folder(&session, file.parent().unwrap_or(&file)).is_some()
                {
                    continue;
                }
                if !file.is_file() {
                    continue;
                }
                let path = file.to_string_lossy().into_owned();
                if entries.iter().any(|entry| entry.path == path) {
                    continue;
                }
                let label = external_note_title(&file);
                let location = if doc.single_file {
                    None
                } else {
                    vault_targets.insert(path.clone(), (doc.root.clone(), doc.path.clone()));
                    Some(external_vault_location(&doc.root, &doc.path))
                };
                entries.push(external_entry(
                    &path,
                    (doc.at > 0).then(|| reader_sidebar::age_label(doc.at, now)),
                    false,
                    label,
                    location,
                ));
            }
            if single_file {
                let files =
                    reader_history::ReadingHistory::quick_files(&session).unwrap_or_default();
                for (file, at) in files {
                    // Drafts are listed above, saved or not.
                    if !file.is_file()
                        || reader_untitled::draft_folder(&session, file.parent().unwrap_or(&file))
                            .is_some()
                    {
                        continue;
                    }
                    let path = file.to_string_lossy().into_owned();
                    if !entries.iter().any(|entry| entry.path == path) {
                        entries.push(external_entry(
                            &path,
                            Some(reader_sidebar::age_label(at, now)),
                            false,
                            external_note_title(&file),
                            None,
                        ));
                    }
                }
            }
            entries.truncate(40);
            (
                entries,
                vault_targets,
                reader_untitled::archive::list_archived(&session),
            )
        });
        cx.spawn(async move |this, cx| {
            let (entries, vault_targets, archived_drafts) = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.recent_switcher.external_generation == generation
                    && (this.recent_switcher.external != entries
                        || this.recent_switcher.external_vault_targets != vault_targets
                        || this.recent_switcher.archived_drafts != archived_drafts)
                {
                    this.recent_switcher.external = entries;
                    this.recent_switcher.archived_drafts = archived_drafts;
                    this.recent_switcher.external_vault_targets = vault_targets;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn recent_gallery_appearance(&self, cx: &App) -> String {
        let palette = brand::palette(cx);
        format!(
            "{:?}:{:?}:{:?}:{:?}:{}:{:p}:{}:{}:{}",
            palette.surface,
            palette.text,
            palette.selected,
            palette.border,
            cx.theme().is_dark(),
            Arc::as_ptr(&cx.theme().highlight_theme),
            reader_fonts::note(cx),
            reader_fonts::code(cx),
            reader_ui_state::font_size(cx).to_bits()
        )
    }

    /// Refresh only accepted inventory publications; no watcher polling or disk I/O.
    fn refresh_recent_gallery(&mut self, cx: &mut Context<Self>) {
        if !self.recent_switcher.gallery_open {
            return;
        }
        if self
            .recent_switcher
            .gallery
            .as_ref()
            .is_some_and(|session| {
                session.root != self.vault_root
                    || session.navigation != self.pane.navigation.generation
            })
        {
            self.recent_switcher.cancel();
            cx.notify();
            return;
        }
        let entries = self.recent_gallery_entries();
        let inventory = self.quick_open.inventory.clone();
        let appearance = self.recent_gallery_appearance(cx);
        let show_previews = reader_ui_state::recent_previews(cx);
        let Some(session) = self.recent_switcher.gallery.as_mut() else {
            return;
        };
        if session.view.read(cx).shows_previews() != show_previews {
            session
                .view
                .update(cx, |view, cx| view.set_show_previews(show_previews, cx));
        }
        if session.appearance != appearance {
            session.appearance = appearance;
            session
                .view
                .update(cx, |view, cx| view.appearance_changed(cx));
        }
        // Missing inventory is a preparation state, not evidence of deletion.
        // A single-file window lists files by absolute path, not inventory.
        if inventory.is_none() && !self.single_file {
            if session.inventory.take().is_some() {
                session.view.update(cx, |view, cx| view.suspend(cx));
            }
            return;
        }
        if !lifecycle::same_inventory(session.inventory.as_ref(), inventory.as_ref())
            || session.entries != entries
        {
            session.inventory = inventory;
            session.entries = entries.clone();
            session
                .view
                .update(cx, |view, cx| view.refresh(entries, &[], cx));
        }
    }

    /// An accepted rename publication may supply verified final old/new mappings.
    /// External renames without such evidence remain deletion/addition, never guesses.
    #[cfg_attr(not(test), allow(dead_code, reason = "exercised only by tests"))]
    pub(super) fn refresh_recent_gallery_renames(
        &mut self,
        renames: &[(String, String)],
        cx: &mut Context<Self>,
    ) {
        if !self.recent_switcher.gallery_open || self.quick_open.inventory.is_none() {
            return;
        }
        let entries = self.recent_gallery_entries();
        let inventory = self.quick_open.inventory.clone();
        if let Some(session) = &mut self.recent_switcher.gallery {
            if session.root != self.vault_root {
                return;
            }
            session.inventory = inventory;
            session.entries = entries.clone();
            session
                .view
                .update(cx, |view, cx| view.refresh(entries, renames, cx));
        }
    }

    fn finish_recent_gallery_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut restore_focus = false;
        if let Some(session) = &mut self.recent_switcher.gallery {
            if session.focused {
                session.focused = false;
                restore_focus = session.input.read(cx).focus_handle(cx).is_focused(window);
                session.view.update(cx, |view, cx| view.suspend(cx));
            }
        }
        if self
            .recent_switcher
            .gallery
            .as_ref()
            .is_some_and(|session| session.root != self.vault_root)
        {
            self.recent_switcher.gallery = None;
        }
        if restore_focus {
            self.restore_document_focus(window, cx);
        }
    }
    pub(super) fn close_recent_gallery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recent_switcher.cancel();
        self.finish_recent_gallery_close(window, cx);
        cx.notify();
    }

    fn render_recent_gallery(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(session) = &self.recent_switcher.gallery else {
            return div().into_any_element();
        };
        let palette = brand::palette(cx);
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(64.))
            .child(
                v_flex()
                    .id("recent-gallery-overlay")
                    .debug_selector(|| "recent-gallery-overlay".into())
                    .occlude()
                    .w(px(800.))
                    .max_w_full()
                    .rounded(px(12.))
                    .shadow_lg()
                    .bg(palette.surface)
                    .on_mouse_down_out(
                        cx.listener(|this, _, window, cx| this.close_recent_gallery(window, cx)),
                    )
                    .capture_action(gallery::capture_arrow::<gpui_component::input::MoveLeft>(
                        session.view.clone(),
                        "left",
                    ))
                    .capture_action(gallery::capture_arrow::<gpui_component::input::MoveRight>(
                        session.view.clone(),
                        "right",
                    ))
                    .capture_action(gallery::capture_arrow::<gpui_component::input::MoveUp>(
                        session.view.clone(),
                        "up",
                    ))
                    .capture_action(gallery::capture_arrow::<gpui_component::input::MoveDown>(
                        session.view.clone(),
                        "down",
                    ))
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let key = event.keystroke.key.as_str();
                        let modifiers = event.keystroke.modifiers;
                        if modifiers.control || modifiers.alt || modifiers.platform {
                            return;
                        }
                        let Some(view) = this
                            .recent_switcher
                            .gallery
                            .as_ref()
                            .map(|session| session.view.clone())
                        else {
                            return;
                        };
                        let columns = if view.read(cx).shows_previews() {
                            lifecycle::columns(f32::from(window.viewport_size().width))
                        } else {
                            1
                        };
                        if let Some(delta) = lifecycle::step(key, columns) {
                            view.update(cx, |view, cx| view.step(delta, cx));
                            cx.stop_propagation();
                        } else if key == "enter" {
                            view.update(cx, |view, cx| view.accept(cx));
                            cx.stop_propagation();
                        } else if key == "escape" {
                            this.close_recent_gallery(window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(
                        h_flex()
                            .p_4()
                            .pb_0()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .debug_selector(|| "recent-gallery-title".into())
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(if self.recent_switcher.gallery_vault_only {
                                        format!(
                                            "Opened files in {}",
                                            vault_name::shown(&self.vault_root, cx)
                                        )
                                    } else {
                                        "Recent (all vaults)".to_owned()
                                    }),
                            )
                            .when(self.recent_switcher.gallery_vault_only, |row| {
                                row.child(
                                    Button::new("recent-gallery-all-vaults")
                                        .small()
                                        .ghost()
                                        .label("All vaults")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.show_recent_gallery(false, window, cx);
                                        })),
                                )
                            })
                            .when_some(
                                self.nav_scope()
                                    .filter(|_| !self.recent_switcher.gallery_vault_only),
                                |row, scope| row.child(self.render_recent_gallery_scope(scope, cx)),
                            )
                            .when_some(
                                self.session_directory
                                    .clone()
                                    .filter(|_| !self.recent_switcher.archived_drafts.is_empty()),
                                |row, session| {
                                    row.child(reader_untitled::archive::menu(
                                        Button::new("recent-archived-drafts").small().ghost(),
                                        session,
                                        &self.recent_switcher.archived_drafts,
                                    ))
                                },
                            )
                            .child(div().flex_1())
                            .child(self.render_recent_gallery_mode(cx))
                            .child(
                                Button::new("recent-gallery-new-untitled")
                                    .small()
                                    .ghost()
                                    .icon(IconName::Plus)
                                    .label("New scratch")
                                    .tooltip_with_action("New scratch", &NewUntitled, None)
                                    .debug_selector(|| "recent-gallery-new-untitled".into())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.new_untitled(window, cx)
                                    })),
                            ),
                    )
                    .child(div().p_4().child(
                        Input::new(&session.input).prefix(Icon::new(IconName::Search).small()),
                    ))
                    .when(
                        self.quick_open.inventory.is_none() && !self.single_file,
                        |view| view.child(div().p_4().child("Recent files are loading…")),
                    )
                    .when(
                        self.quick_open.inventory.is_some() || self.single_file,
                        |view| view.child(session.view.clone()),
                    ),
            )
            .into_any_element()
    }

    /// Persisted toggle between scaled-down preview cards and a compact list (#3434).
    fn render_recent_gallery_mode(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let show_previews = reader_ui_state::recent_previews(cx);
        gpui_component::button::ButtonGroup::new("recent-gallery-view-mode").children(
            [
                (true, "recent-gallery-mode-previews", "Previews"),
                (false, "recent-gallery-mode-compact", "Compact"),
            ]
            .into_iter()
            .map(|(choice, id, label)| {
                Button::new(id)
                    .small()
                    .ghost()
                    .label(label)
                    .selected(show_previews == choice)
                    .debug_selector(move || id.into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        reader_ui_state::set_recent_previews(choice, cx);
                        if let Some(session) = &this.recent_switcher.gallery {
                            let view = session.view.clone();
                            let input = session.input.clone();
                            view.update(cx, |view, cx| view.set_show_previews(choice, cx));
                            input.update(cx, |input, cx| input.focus(window, cx));
                        }
                        cx.notify();
                    }))
            }),
        )
    }

    /// The This project / All vault switch of #1517, inside the gallery.
    fn render_recent_gallery_scope(
        &self,
        scope: reader_title_nav::Scope,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        use reader_title_nav::Scope;
        gpui_component::button::ButtonGroup::new("recent-gallery-scope").children(
            [
                (Scope::Project, "This project"),
                (Scope::Vault, "All vault"),
            ]
            .into_iter()
            .map(|(choice, label)| {
                let id = match choice {
                    Scope::Project => "recent-gallery-scope-project",
                    Scope::Vault => "recent-gallery-scope-vault",
                };
                Button::new(id)
                    .small()
                    .ghost()
                    .label(label)
                    .selected(scope == choice)
                    .debug_selector(move || id.into())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_nav_scope(choice, cx);
                        this.refresh_recent_gallery(cx);
                        if let Some(session) = &this.recent_switcher.gallery {
                            let input = session.input.clone();
                            input.update(cx, |input, cx| input.focus(window, cx));
                        }
                        cx.notify();
                    }))
            }),
        )
    }

    fn recent_document(&self, cx: &App) -> Option<RecentDocument> {
        let path = &self.pane.current_rel;
        if self.pane.built_in_document
            || !path.to_ascii_lowercase().ends_with(".md")
            || okilum_core::excalidraw::is_drawing(path)
        {
            return None;
        }
        let draft_name = self
            .current_draft()
            .as_deref()
            .map(reader_untitled::default_label);
        let title = if let Some(name) = &draft_name {
            self.source_text(cx)
                .as_deref()
                .or(self.pane.note_canonical_source.as_deref())
                .and_then(reader_untitled::first_text_line)
                .map_or_else(|| name.clone(), str::to_owned)
        } else {
            self.note_label(path)
        };
        Some(RecentDocument {
            root: self.vault_root.clone(),
            path: path.clone(),
            title,
            draft_name,
            single_file: self.single_file,
        })
    }

    pub(super) fn remember_recent_document(&mut self, cx: &App) {
        if let Some(document) = self.recent_document(cx) {
            self.recent_switcher.remember(document);
        }
    }

    pub(super) fn refresh_recent_draft_label(&mut self, cx: &App) {
        if !self.single_file || !reader_untitled::is_document_name(&self.pane.current_rel) {
            return;
        }
        if let Some(document) = self
            .recent_document(cx)
            .filter(|entry| entry.draft_name.is_some())
        {
            if let Some(entry) = self
                .recent_switcher
                .history
                .iter_mut()
                .find(|entry| entry.same_file(&document))
            {
                *entry = document;
            }
        }
    }

    pub(super) fn cycle_recent(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.quick_open.open || self.shortcut_sheet.open || self.recent_switcher.gallery_open {
            return;
        }
        if !self.recent_switcher.open() {
            self.refresh_recent_draft_label(cx);
            let current = (self.pane.file_preview.is_none() && self.document_ready())
                .then_some((self.vault_root.as_path(), self.pane.current_rel.as_str()));
            let candidates: Vec<_> = self
                .recent_switcher
                .history
                .iter()
                .filter(|entry| {
                    if self.split.is_some()
                        && (entry.root != self.vault_root || entry.single_file != self.single_file)
                    {
                        return false;
                    }
                    if entry.draft_name.is_some() {
                        return self.session_directory.as_deref().is_some_and(|session| {
                            reader_untitled::switchable(session, &entry.root, cx)
                        });
                    }
                    entry.root != self.vault_root
                        || entry.single_file
                        || self.quick_open.inventory.as_ref().is_none_or(|inventory| {
                            inventory.iter().any(|note| note.path == entry.path)
                        })
                })
                .cloned()
                .collect();
            if candidates.is_empty()
                || (candidates.len() == 1
                    && current.is_some_and(|(root, path)| {
                        candidates[0].root == root && candidates[0].path == path
                    }))
            {
                return;
            }
            self.recent_switcher.begin(candidates, current, delta);
            self.recent_switcher.show_task = Some(cx.spawn_in(window, async move |reader, cx| {
                cx.background_executor().timer(HOLD_DELAY).await;
                let _ = reader.update_in_own_window(cx, |reader, window, cx| {
                    if window.modifiers().control && window.is_window_active() {
                        reader.recent_switcher.visible = true;
                        cx.notify();
                    }
                });
            }));
        }
        self.recent_switcher.step(delta);
        cx.notify();
    }
    /// A compositor can clear modifiers before reporting keyboard focus loss.
    /// Do not navigate inside that event: allow activation cancellation to win.
    pub(super) fn queue_recent_release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.recent_switcher.open() || self.recent_switcher.gallery_open {
            return;
        }
        self.recent_switcher.show_task = None;
        self.recent_switcher.invalidate_release();
        let generation = self.recent_switcher.release_generation;
        let navigation = self.pane.navigation.generation;
        cx.spawn_in(window, async move |reader, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            let _ = reader.update_in_own_window(cx, |reader, window, cx| {
                if reader.recent_switcher.release_generation != generation {
                    return;
                }
                if reader.pane.navigation.generation != navigation {
                    reader.recent_switcher.cancel();
                    cx.notify();
                    return;
                }
                if window.modifiers().control {
                    return;
                }
                reader.release_recent(window, cx);
            });
        })
        .detach();
    }

    pub(super) fn release_recent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.recent_switcher.gallery_open {
            return;
        }
        if !window.is_window_active() {
            self.recent_switcher.cancel();
            cx.notify();
            return;
        }
        let Some(entry) = self.recent_switcher.take() else {
            return;
        };
        if entry.root == self.vault_root && entry.single_file == self.single_file {
            if entry.path != self.pane.current_rel || self.pane.file_preview.is_some() {
                let other = self
                    .split
                    .as_ref()
                    .map(|split| &split.other)
                    .filter(|pane| pane.current_rel == entry.path && pane.file_preview.is_none());
                if let Some(pane) = other {
                    self.focus_pane(pane.id(), window, cx);
                } else {
                    self.open_note(&entry.path, None, window, cx);
                }
            }
        } else if self.split.is_none()
            && (entry.draft_name.is_none()
                || self
                    .session_directory
                    .as_deref()
                    .is_some_and(|session| reader_untitled::switchable(session, &entry.root, cx)))
        {
            let epoch = self.incremental_epoch;
            self.start_loading(
                Opts {
                    vault: Some(entry.root),
                    note: Some(entry.path),
                    single_file: entry.single_file,
                    ..Default::default()
                },
                window,
                cx,
            );
            if self.incremental_epoch != epoch {
                // The previous editor owned keyboard focus. Keep the Reader
                // key context live as the old surface leaves the window.
                self.focus_handle.focus(window, cx);
            }
        }
        cx.notify();
    }
    pub(super) fn render_recent(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.recent_switcher.gallery_open {
            self.refresh_recent_gallery(cx);
            return if self.recent_switcher.gallery_open {
                self.render_recent_gallery(cx)
            } else {
                div().into_any_element()
            };
        }
        let palette = brand::palette(cx);
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(72.))
            .child(
                v_flex()
                    .id("recent-switcher")
                    .debug_selector(|| "recent-switcher".into())
                    .w(px(560.))
                    .max_w_full()
                    .max_h(px(360.))
                    .p_2()
                    .rounded(px(12.))
                    .bg(palette.surface)
                    .text_color(palette.text)
                    .shadow_lg()
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child("Recent in this window"),
                    )
                    .child(
                        v_flex()
                            .id("recent-switcher-list")
                            .max_h(px(280.))
                            .overflow_y_scroll()
                            .track_scroll(&self.recent_switcher.scroll)
                            .children(self.recent_switcher.candidates.iter().enumerate().map(
                                |(index, entry)| {
                                    let location = if let Some(draft_name) = &entry.draft_name {
                                        self.recent_switcher
                                            .candidates
                                            .iter()
                                            .any(|other| {
                                                !entry.same_file(other)
                                                    && entry.title == other.title
                                            })
                                            .then(|| draft_name.clone())
                                    } else {
                                        Some(entry.location(&self.vault_root))
                                    };
                                    v_flex()
                                        .id(("recent-switcher-row", index))
                                        .px_2()
                                        .py_1()
                                        .rounded(px(6.))
                                        .when(index == self.recent_switcher.selected, |row| {
                                            row.bg(palette.selected)
                                        })
                                        .child(
                                            div()
                                                .text_sm()
                                                .whitespace_normal()
                                                .child(entry.title.clone()),
                                        )
                                        .when_some(location, |row, location| {
                                            row.child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(palette.text_muted)
                                                    .whitespace_normal()
                                                    .child(location),
                                            )
                                        })
                                },
                            )),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    fn notes(paths: &[&str]) -> Vec<okilum_core::vault::Note> {
        paths
            .iter()
            .map(|path| okilum_core::vault::Note {
                path: (*path).into(),
                title: (*path).into(),
            })
            .collect()
    }

    fn document(path: &str) -> RecentDocument {
        RecentDocument {
            root: "/vault".into(),
            path: path.into(),
            title: Vault::title_of(path),
            draft_name: None,
            single_file: false,
        }
    }

    #[test]
    fn frozen_mru_wraps_both_ways_and_commits_once() {
        let mut s = Switcher::default();
        for path in ["B.md", "A.md", "B.md", "C.md"] {
            s.remember(document(path));
        }
        s.begin(s.history.clone(), Some((Path::new("/vault"), "C.md")), 1);
        s.step(1);
        assert_eq!(s.candidates[s.selected].path, "B.md");
        s.step(1);
        assert_eq!(s.candidates[s.selected].path, "A.md");
        s.step(1);
        assert_eq!(s.candidates[s.selected].path, "C.md");
        s.step(-1);
        assert_eq!(s.take().unwrap().path, "A.md");
        assert!(s.take().is_none());
    }

    #[test]
    fn cancellation_never_navigates() {
        let mut s = Switcher::default();
        s.begin(
            vec![document("A.md"), document("B.md")],
            Some((Path::new("/vault"), "A.md")),
            1,
        );
        s.step(1);
        s.cancel();
        assert!(s.take().is_none());
    }

    #[test]
    fn gallery_never_commits_through_mru_control_release() {
        let mut switcher = Switcher {
            gallery_open: true,
            ..Default::default()
        };
        assert!(switcher.open());
        switcher.step(1);
        assert!(switcher.take().is_none());
        switcher.cancel();
        assert!(!switcher.open());
    }

    #[gpui::test]
    fn gallery_search_inventory_rename_accept_and_reopen_use_one_cached_view(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir_all(root.join("nested")).unwrap();
        std::fs::write(root.join("A.md"), "# Root").unwrap();
        std::fs::write(root.join("nested/A.md"), "# Nested").unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("A.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        panel_settings_override: Some(fixture.path().join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        let cached = reader.update_in(visual, |reader, window, cx| {
            reader.sidebar.recent = vec![("A.md".into(), 0), ("nested/A.md".into(), 0)];
            reader.quick_open.inventory = Some(Arc::new(notes(&["A.md", "nested/A.md"])));
            reader.toggle_recent_gallery(window, cx);
            reader
                .recent_switcher
                .gallery
                .as_ref()
                .unwrap()
                .view
                .clone()
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("recent-gallery-overlay").is_some(),
            "positive control: real overlay is mounted"
        );
        visual.simulate_input("A");
        visual.simulate_keystrokes("right");
        visual.run_until_parked();
        cached.read_with(visual, |gallery, _| {
            assert_eq!(gallery.selected_path(), Some("nested/A.md"))
        });
        // Control release belongs to MRU only, never to this focused overlay.
        visual.simulate_event(gpui::ModifiersChangedEvent::default());
        visual.executor().advance_clock(Duration::from_millis(100));
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(reader.recent_switcher.gallery_open);
            assert_eq!(reader.pane.current_rel, "A.md");
        });
        // Publish an accepted inventory with a deleted neighbour. The Reader's
        // own notification observer must preserve the selected exact path.
        reader.update(visual, |reader, cx| {
            reader.quick_open.inventory = Some(Arc::new(notes(&["nested/A.md"])));
            cx.notify();
        });
        visual.run_until_parked();
        cached.read_with(visual, |gallery, _| {
            assert_eq!(gallery.selected_path(), Some("nested/A.md"))
        });
        std::fs::rename(root.join("nested/A.md"), root.join("nested/renamed.md")).unwrap();
        reader.update_in(visual, |reader, window, cx| {
            // Clearing search permits the renamed filename to remain visible.
            let input = reader
                .recent_switcher
                .gallery
                .as_ref()
                .unwrap()
                .input
                .clone();
            input.update(cx, |input, cx| input.set_value("", window, cx));
            cached.update(cx, |gallery, cx| gallery.set_query(String::new(), cx));
            reader.sidebar.recent = vec![("nested/renamed.md".into(), 0)];
            reader.quick_open.inventory = Some(Arc::new(notes(&["nested/renamed.md"])));
            reader.refresh_recent_gallery_renames(
                &[("nested/A.md".into(), "nested/renamed.md".into())],
                cx,
            );
            cx.notify();
        });
        visual.run_until_parked();
        cached.read_with(visual, |gallery, _| {
            assert_eq!(gallery.selected_path(), Some("nested/renamed.md"))
        });
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert_eq!(reader.pane.current_rel, "nested/renamed.md");
            assert!(!reader.recent_switcher.gallery_open);
        });
        reader.update_in(visual, |reader, window, cx| {
            reader.toggle_recent_gallery(window, cx);
            assert_eq!(
                reader.recent_switcher.gallery.as_ref().unwrap().view,
                cached
            );
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| assert!(!reader.recent_switcher.open()));
        assert!(visual.debug_bounds("recent-gallery-overlay").is_none());
    }

    #[gpui::test]
    fn native_release_and_escape_route_from_reader_and_editor(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("A.md"), "Alpha").unwrap();
        std::fs::write(root.join("B.md"), "Beta").unwrap();
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        note: Some("A.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        session_directory: Some(fixture.path().join("state")),
                        panel_settings_override: Some(fixture.path().join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            entity = Some(reader.clone());
            Root::new(reader, window, cx)
        });
        let reader = entity.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            r.open_note("B.md", None, window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            r.open_note("A.md", None, window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            r.focus_handle.focus(window, cx);
            window.activate_window();
        });
        visual.run_until_parked();
        // Escape must work with the physical Control/Shift modifiers held.
        for escape in ["ctrl-escape", "ctrl-shift-escape"] {
            visual.simulate_keystrokes("ctrl-tab");
            visual.run_until_parked();
            reader.read_with(visual, |r, _| assert!(r.recent_switcher.open()));
            visual.simulate_keystrokes(escape);
            visual.run_until_parked();
            assert!(visual.debug_bounds("recent-switcher").is_none());
            visual.simulate_event(gpui::ModifiersChangedEvent::default());
            visual.run_until_parked();
            reader.read_with(visual, |r, _| assert_eq!(r.pane.current_rel, "A.md"));
        }
        visual.simulate_event(gpui::ModifiersChangedEvent {
            modifiers: gpui::Modifiers {
                control: true,
                ..Default::default()
            },
            ..Default::default()
        });
        visual.simulate_keystrokes("ctrl-tab");
        visual.run_until_parked();
        assert!(visual.debug_bounds("recent-switcher").is_none());
        visual.executor().advance_clock(HOLD_DELAY);
        visual.run_until_parked();
        assert!(visual.debug_bounds("recent-switcher").is_some());
        reader.read_with(visual, |r, _| assert_eq!(r.pane.current_rel, "A.md"));
        visual.simulate_event(gpui::ModifiersChangedEvent::default());
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(100));
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert_eq!(r.pane.current_rel, "B.md"));
        let previous_input = reader.update_in(visual, |r, window, cx| {
            r.toggle_source(window, cx);
            r.pane.editing.as_ref().unwrap().test_input()
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("ctrl-tab");
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert!(r.recent_switcher.open()));
        visual.simulate_keystrokes("ctrl-escape");
        visual.simulate_event(gpui::ModifiersChangedEvent::default());
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(100));
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert_eq!(r.pane.current_rel, "B.md");
            assert!(r.pane.editing.is_some());
        });
        // Wayland can clear Control while the window still reports active,
        // then deliver deactivation. No navigation may happen in between.
        visual.simulate_keystrokes("ctrl-tab");
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert!(r.recent_switcher.open()));
        visual.simulate_event(gpui::ModifiersChangedEvent::default());
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert_eq!(r.pane.current_rel, "B.md"));
        visual.deactivate_window();
        visual.run_until_parked();
        reader.update_in(visual, |_, window, _| window.activate_window());
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(100));
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert_eq!(
                r.pane.current_rel, "B.md",
                "focus loss cancels the queued release"
            );
            assert!(!r.recent_switcher.open());
        });
        // A compositor may deliver the release only after the window returns.
        reader.update_in(visual, |_, window, _| window.activate_window());
        visual.run_until_parked();
        visual.simulate_keystrokes("ctrl-tab");
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert!(r.recent_switcher.open()));
        visual.deactivate_window();
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert!(!r.recent_switcher.open()));
        reader.update_in(visual, |_, window, _| window.activate_window());
        visual.run_until_parked();
        visual.simulate_event(gpui::ModifiersChangedEvent::default());
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(100));
        visual.run_until_parked();
        reader.read_with(visual, |r, _| assert_eq!(r.pane.current_rel, "B.md"));
        visual.simulate_keystrokes("ctrl-tab");
        visual.simulate_event(gpui::ModifiersChangedEvent::default());
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(100));
        visual.run_until_parked();
        let current_input = reader.read_with(visual, |r, cx| {
            assert_eq!(
                r.pane.current_rel, "A.md",
                "real release accepted the target"
            );
            let editing = r
                .pane
                .editing
                .as_ref()
                .expect("file selection restored the chosen editor");
            assert_ne!(
                editing.test_input(),
                previous_input,
                "the target owns a new editor"
            );
            assert_eq!(r.selected_file(), "A.md", "actual selected editor path");
            assert!(
                !r.source_live_preview(),
                "the chosen Source mode was retained"
            );
            assert_eq!(editing.test_input().read(cx).value().as_ref(), "Alpha");
            editing.test_input()
        });
        visual.simulate_input("mine");
        visual.run_until_parked();
        let dirty_source = reader.read_with(visual, |r, cx| {
            let editing = r.pane.editing.as_ref().unwrap();
            assert_eq!(editing.test_input(), current_input);
            let source = editing.test_input().read(cx).value().to_string();
            assert!(
                source.contains("mine") && source != "Alpha",
                "real keystrokes reached the editor"
            );
            assert!(
                r.source_is_dirty(cx),
                "real edited buffer is dirty before external change"
            );
            source
        });
        std::fs::write(root.join("A.md"), "external").unwrap();
        visual.simulate_keystrokes("ctrl-tab");
        visual.simulate_event(gpui::ModifiersChangedEvent::default());
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(100));
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            assert_eq!(
                r.pane.current_rel, "A.md",
                "external conflict refuses real navigation"
            );
            let editing = r.pane.editing.as_ref().unwrap();
            assert_eq!(
                editing.test_input(),
                current_input,
                "refusal keeps the owned editor"
            );
            assert!(
                r.link_notice
                    .as_deref()
                    .is_some_and(|notice| notice.starts_with("This file changed outside Okilum.")),
                "actual save reports the external conflict"
            );
            assert_eq!(editing.test_input().read(cx).value().as_ref(), dirty_source);
        });
        assert_eq!(
            std::fs::read_to_string(root.join("A.md")).unwrap(),
            "external"
        );
    }
}
