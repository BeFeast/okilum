//! The sidebar's working set. Scratch drafts come from session storage;
//! edited notes stay listed in their window until dismissed.
use super::*;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct OpenDrafts {
    view: Option<Entity<OpenDraftsView>>,
    scratch: Vec<reader_untitled::Listed>,
    scan: Option<Task<()>>,
    notify_task: Option<Task<()>>,
    live_scratch: Option<LiveScratch>,
    vault: Vec<VaultNote>,
    minute: u64,
    /// The open «New draft of type» / «Change type» picker (#3474).
    pub(super) type_picker: Option<Entity<reader_untitled::types::TypePicker>>,
}

/// Own GPUI view for the Open / Drafts sidebar section (#3564).
///
/// Embedded as a sibling above the cached Notes tree [`reader_side_panel::SidePanel`]
/// so throttled typing updates notify only this view without notifying the root
/// `Reader` or invalidating either cached side panel.
///
/// Observes `Reader` through [`OpenDraftsKey`] so unrelated `Reader` notifies
/// (outline updates, focus changes, live preview, status bar) do not invalidate
/// or re-render this view, and tracks [`Self::visible_rows`] so the cached box
/// always reserves the exact intrinsic height of the section.
pub(crate) struct OpenDraftsView {
    reader: WeakEntity<Reader>,
    _reader: Subscription,
    last_key: Option<OpenDraftsKey>,
}

#[derive(Clone, PartialEq, Eq)]
struct OpenDraftKeyRow {
    key: String,
    label: String,
    suffix: Option<String>,
    modified_minute: u64,
    dirty: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct OpenDraftsKey {
    visible: bool,
    collapsed: bool,
    minute: u64,
    vault_root: PathBuf,
    theme_mode: gpui_component::ThemeMode,
    rows: Vec<OpenDraftKeyRow>,
}

impl OpenDraftsKey {
    fn visible_rows(&self) -> Option<usize> {
        if !self.visible || self.rows.is_empty() {
            None
        } else if self.collapsed {
            Some(0)
        } else {
            Some(self.rows.len())
        }
    }
}

impl OpenDraftsView {
    pub(crate) fn new(cx: &mut Context<Reader>) -> Entity<Self> {
        let reader = cx.entity();
        cx.new(|cx| Self {
            reader: reader.downgrade(),
            _reader: cx.observe(&reader, |this: &mut Self, reader, cx| {
                let state = reader.read(cx);
                if state.open_drafts.notify_task.is_some()
                    && this.last_key.as_ref().is_some_and(|last| {
                        last.visible == state.shows_notes_sidebar()
                            && last.collapsed == state.sidebar.open_drafts_collapsed
                            && last.minute == state.open_drafts.minute
                            && last.vault_root == state.vault_root
                            && last.theme_mode == cx.theme().mode
                    })
                {
                    return;
                }
                let key = state.open_drafts_key(reader.entity_id(), cx);
                this.sync_key(key, cx);
            }),
            last_key: None,
        })
    }

    fn visible_rows(&self) -> Option<usize> {
        self.last_key.as_ref().and_then(OpenDraftsKey::visible_rows)
    }

    fn sync_key(&mut self, key: OpenDraftsKey, cx: &mut Context<Self>) {
        if self.last_key.as_ref() != Some(&key) {
            self.last_key = Some(key);
            cx.notify();
        }
    }
}

impl Render for OpenDraftsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rendered = self
            .reader
            .update(cx, |reader, cx| reader.render_open_drafts_with_key(cx))
            .ok();
        match rendered {
            Some((key, Some(element))) => {
                self.last_key = Some(key);
                div()
                    .w_full()
                    .flex_shrink_0()
                    .child(element)
                    .into_any_element()
            }
            Some((key, None)) => {
                self.last_key = Some(key);
                div().into_any_element()
            }
            None => div().into_any_element(),
        }
    }
}

/// Maximum delay before coalesced sidebar Open-drafts repaints flush off the
/// hot typing frame (#3564).
const OPEN_DRAFTS_NOTIFY_THROTTLE: Duration = Duration::from_millis(100);

#[cfg(all(feature = "reader-test-support", not(test)))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedOpenDraftRow {
    pub label: String,
    pub dirty: bool,
}

#[cfg(all(feature = "reader-test-support", not(test)))]
thread_local! {
    static RENDERED_OPEN_DRAFTS: std::cell::RefCell<HashMap<EntityId, Vec<RenderedOpenDraftRow>>> =
        std::cell::RefCell::new(HashMap::new());
}

#[cfg(all(feature = "reader-test-support", not(test)))]
fn record_rendered_open_drafts(reader: EntityId, rows: &[Row]) {
    let snapshot = rows
        .iter()
        .map(|row| RenderedOpenDraftRow {
            label: row.label.clone(),
            dirty: row.dirty,
        })
        .collect();
    RENDERED_OPEN_DRAFTS.with(|rendered| {
        rendered.borrow_mut().insert(reader, snapshot);
    });
}

/// The Open drafts rows last drawn for `reader` (#3564).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub fn rendered_open_drafts(reader: EntityId) -> Vec<RenderedOpenDraftRow> {
    RENDERED_OPEN_DRAFTS
        .with(|rendered| rendered.borrow().get(&reader).cloned().unwrap_or_default())
}

struct LiveScratch {
    editor: EntityId,
    file: PathBuf,
    label: Option<String>,
    modified: u64,
}

pub(super) struct VaultNote {
    path: String,
    label: String,
    modified: u64,
}

pub(crate) struct TrashedListedWindow {
    pub(crate) reader: WeakEntity<Reader>,
    pub(crate) notes: Vec<(usize, VaultNote)>,
}

#[derive(Clone)]
enum Item {
    Scratch(PathBuf),
    Note(String),
}

struct Row {
    item: Item,
    label: String,
    suffix: Option<String>,
    modified: u64,
    dirty: bool,
}

impl Reader {
    pub(super) fn init_open_drafts_view(&mut self, cx: &mut Context<Self>) {
        self.open_drafts.view = Some(OpenDraftsView::new(cx));
    }

    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(super) fn open_drafts_view(&self) -> Option<Entity<OpenDraftsView>> {
        self.open_drafts.view.clone()
    }

    pub(super) fn open_drafts_panel(&self, window: &Window, cx: &App) -> AnyElement {
        let Some(view) = &self.open_drafts.view else {
            return div().into_any_element();
        };
        let height = okilum_shell_kit::reader_open_drafts_ui::open_drafts_height(
            view.read(cx).visible_rows(),
            window.rem_size(),
        );
        let view = AnyView::from(view.clone());
        if reader_side_panel::cache_panels() {
            view.cached(
                StyleRefinement::default()
                    .w_full()
                    .h(height)
                    .flex_shrink_0(),
            )
            .into_any_element()
        } else {
            view.into_any_element()
        }
    }

    fn open_drafts_key_from_rows(&self, visible: bool, rows: &[Row], cx: &App) -> OpenDraftsKey {
        let key_rows = if visible {
            rows.iter()
                .map(|row| OpenDraftKeyRow {
                    key: match &row.item {
                        Item::Scratch(file) => file.to_string_lossy().into_owned(),
                        Item::Note(path) => path.clone(),
                    },
                    label: row.label.clone(),
                    suffix: row.suffix.clone(),
                    modified_minute: row.modified / 60,
                    dirty: row.dirty,
                })
                .collect()
        } else {
            Vec::new()
        };
        OpenDraftsKey {
            visible,
            collapsed: self.sidebar.open_drafts_collapsed,
            minute: self.open_drafts.minute,
            vault_root: self.vault_root.clone(),
            theme_mode: cx.theme().mode,
            rows: key_rows,
        }
    }

    fn open_drafts_key(&self, reader_id: EntityId, cx: &App) -> OpenDraftsKey {
        let visible = self.shows_notes_sidebar();
        let rows = if visible {
            self.open_draft_rows(reader_id, cx)
        } else {
            Vec::new()
        };
        self.open_drafts_key_from_rows(visible, &rows, cx)
    }

    fn notify_open_drafts(&self, cx: &mut Context<Self>) {
        if let Some(view) = self.open_drafts.view.clone() {
            let key = self.open_drafts_key(cx.entity_id(), cx);
            view.update(cx, move |view, cx| {
                view.last_key = Some(key);
                cx.notify();
            });
        }
    }

    pub(super) fn load_open_drafts(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session_directory.clone() else {
            return;
        };
        let read = cx
            .background_executor()
            .spawn(async move { reader_untitled::list(&session) });
        self.open_drafts.scan = Some(cx.spawn(async move |this, cx| {
            let drafts = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.open_drafts.scratch != drafts {
                    this.open_drafts.scratch = drafts;
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn refresh_open_drafts(&mut self, discarded: Option<&Path>, cx: &mut Context<Self>) {
        if let Some(file) = discarded {
            self.open_drafts.scratch.retain(|entry| entry.file != file);
            cx.notify();
        }
        self.load_open_drafts(cx);
    }

    pub(super) fn has_open_vault_notes(&self) -> bool {
        !self.open_drafts.vault.is_empty()
    }

    pub(super) fn clear_open_vault_notes(&mut self) {
        self.open_drafts.vault.clear();
    }

    pub(super) fn remap_open_vault_notes(&mut self, remap: impl Fn(&mut String)) {
        for note in &mut self.open_drafts.vault {
            remap(&mut note.path);
        }
        let mut paths = HashSet::new();
        self.open_drafts
            .vault
            .retain(|note| paths.insert(note.path.clone()));
    }

    pub(super) fn take_open_vault_notes(
        &mut self,
        mut remove: impl FnMut(&str) -> bool,
    ) -> Vec<(usize, VaultNote)> {
        let mut taken = Vec::new();
        let mut kept = Vec::with_capacity(self.open_drafts.vault.len());
        for (index, note) in self.open_drafts.vault.drain(..).enumerate() {
            if remove(&note.path) {
                taken.push((index, note));
            } else {
                kept.push(note);
            }
        }
        self.open_drafts.vault = kept;
        taken
    }

    pub(super) fn restore_open_vault_notes(&mut self, notes: Vec<(usize, VaultNote)>) {
        for (index, note) in notes {
            if !self.open_drafts.vault.iter().any(|n| n.path == note.path) {
                let at = index.min(self.open_drafts.vault.len());
                self.open_drafts.vault.insert(at, note);
            }
        }
    }

    pub(super) fn refresh_open_drafts_clock(&mut self, cx: &mut Context<Self>) {
        let minute = reader_sidebar::now() / 60;
        if self.open_drafts.minute != minute {
            self.open_drafts.minute = minute;
            if !self.open_drafts.scratch.is_empty() {
                self.load_open_drafts(cx);
            }
            if self.panels.notes
                && (!self.open_drafts.scratch.is_empty() || !self.open_drafts.vault.is_empty())
            {
                self.notify_open_drafts(cx);
            }
        }
    }

    pub(super) fn schedule_open_drafts_notify(&mut self, cx: &mut Context<Self>) {
        if !self.panels.notes || self.open_drafts.notify_task.is_some() {
            return;
        }
        self.open_drafts.notify_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(OPEN_DRAFTS_NOTIFY_THROTTLE)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.open_drafts.notify_task = None;
                if this.panels.notes {
                    this.notify_open_drafts(cx);
                }
            });
        }));
    }

    pub(super) fn record_open_draft_edit(
        &mut self,
        text: &okilum_core::source_projection::revision::Text,
        dirty: bool,
        cx: &mut Context<Self>,
    ) {
        let path = &self.pane.current_rel;
        if path.is_empty() || !path.to_ascii_lowercase().ends_with(".md") {
            return;
        }
        let mut at = 0;
        let label = loop {
            let line = text.rope().chars_at(at).take_while(|&c| c != '\n');
            if let Some(label) = reader_untitled::label_from_line(line) {
                break Some(label);
            }
            let end = text.line_bounds(at).end;
            if end == text.len() {
                break None;
            }
            at = end;
        };
        if self.current_draft().is_some() {
            let Some(editor) = self.source_input().map(|input| input.entity_id()) else {
                return;
            };
            let file = self.vault_root.join(path);
            let modified = reader_sidebar::now();
            let changed = self
                .open_drafts
                .live_scratch
                .as_ref()
                .is_none_or(|previous| {
                    previous.editor != editor
                        || previous.file != file
                        || previous.label != label
                        || previous.modified / 60 != modified / 60
                });
            self.open_drafts.live_scratch = Some(LiveScratch {
                editor,
                file,
                label,
                modified,
            });
            if changed {
                let source = cx.entity_id();
                let session = self.session_directory.clone();
                self.schedule_open_drafts_notify(cx);
                cx.defer(move |cx| {
                    for reader in reader_open::readers(cx) {
                        if reader.entity_id() != source
                            && reader.read(cx).session_directory == session
                            && reader.read(cx).panels.notes
                        {
                            reader.update(cx, |reader, cx| reader.schedule_open_drafts_notify(cx));
                        }
                    }
                });
            }
        } else if !self.single_file
            && (dirty || self.open_drafts.vault.iter().any(|n| n.path == *path))
        {
            let label = label.unwrap_or_else(|| self.note_label(path));
            let modified = reader_sidebar::now();
            if let Some(first) = self
                .open_drafts
                .vault
                .first_mut()
                .filter(|note| note.path == *path)
            {
                let changed = first.label != label || first.modified / 60 != modified / 60;
                first.label = label;
                first.modified = modified;
                if changed {
                    self.schedule_open_drafts_notify(cx);
                }
                return;
            }
            self.open_drafts.vault.retain(|note| note.path != *path);
            self.open_drafts.vault.insert(
                0,
                VaultNote {
                    path: path.clone(),
                    label,
                    modified,
                },
            );
            self.schedule_open_drafts_notify(cx);
        }
    }

    fn edited_scratch(&self) -> Option<&LiveScratch> {
        let draft = self.open_drafts.live_scratch.as_ref()?;
        (self.single_file
            && draft.file.parent() == Some(self.vault_root.as_path())
            && self.surfaces().any(|pane| {
                pane.editing.as_ref().is_some_and(|editing| {
                    editing.input().entity_id() == draft.editor
                        && editing.path() == draft.file.as_path()
                })
            }))
        .then_some(draft)
    }

    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(super) fn listed_notes(&self, cx: &Context<Self>) -> Vec<String> {
        self.open_draft_rows(cx.entity_id(), cx)
            .into_iter()
            .filter_map(|row| match row.item {
                Item::Note(path) => Some(path),
                Item::Scratch(_) => None,
            })
            .collect()
    }

    fn open_draft_rows(&self, reader_id: EntityId, cx: &App) -> Vec<Row> {
        let mut rows: Vec<_> = self
            .open_drafts
            .vault
            .iter()
            .map(|note| Row {
                item: Item::Note(note.path.clone()),
                label: note.label.clone(),
                suffix: None,
                modified: note.modified,
                dirty: self.vault_note_is_dirty(&note.path, cx),
            })
            .collect();
        if !self.open_drafts.scratch.is_empty() {
            let others: Vec<_> = reader_open::readers(cx)
                .into_iter()
                .filter(|reader| reader.entity_id() != reader_id)
                .collect();
            let live: HashMap<_, _> = others
                .iter()
                .map(|reader| reader.read(cx))
                .filter(|reader| reader.session_directory == self.session_directory)
                .filter_map(Self::edited_scratch)
                .chain(self.edited_scratch())
                .map(|draft| (draft.file.as_path(), draft))
                .collect();
            rows.extend(
                self.open_drafts
                    .scratch
                    .iter()
                    .filter(|draft| !reader_untitled::discard::pending(&draft.file, cx))
                    .map(|draft| {
                        let (label, modified) = live.get(draft.file.as_path()).map_or(
                            (&draft.label, draft.modified),
                            |live| {
                                (
                                    live.label.as_ref().unwrap_or(&draft.default_label),
                                    live.modified,
                                )
                            },
                        );
                        Row {
                            item: Item::Scratch(draft.file.clone()),
                            label: label.clone(),
                            suffix: None,
                            modified,
                            dirty: true,
                        }
                    }),
            );
        }
        // Keep labels distinct even if two buffers start with the same line.
        let mut used = HashSet::new();
        for row in &mut rows {
            if !used.insert(row.label.clone()) {
                for number in 2.. {
                    let candidate = format!("{} ({number})", row.label);
                    if used.insert(candidate.clone()) {
                        row.suffix = Some(format!("({number})"));
                        break;
                    }
                }
            }
        }
        rows
    }

    fn vault_note_is_dirty(&self, path: &str, cx: &App) -> bool {
        self.surfaces().any(|pane| {
            pane.current_rel == path && pane.editing.as_ref().is_some_and(|edit| edit.is_dirty(cx))
        })
    }

    fn open_draft_item(&mut self, item: &Item, window: &mut Window, cx: &mut Context<Self>) {
        match item {
            Item::Scratch(file) => {
                self.dismiss_sidebar_after_selection(window, cx);
                self.open_recent_file(file.clone(), window, cx);
            }
            Item::Note(path) => {
                let pane = self
                    .surfaces()
                    .find(|pane| pane.current_rel == *path)
                    .map(|pane| pane.id());
                if let Some(pane) = pane {
                    self.focus_pane(pane, window, cx);
                    self.dismiss_sidebar_after_selection(window, cx);
                    self.focus_document(window, cx);
                } else {
                    self.select_panel_note(reader_layout::Panel::Notes, path, None, window, cx);
                }
            }
        }
    }

    fn close_draft_item(
        &mut self,
        item: &Item,
        label: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match item {
            Item::Scratch(file) => self.confirm_close_scratch(file.clone(), window, cx),
            Item::Note(path) if !self.vault_note_is_dirty(path, cx) => {
                self.dismiss_open_note(path, cx);
            }
            Item::Note(path) => {
                let path = path.clone();
                let root = self.vault_root.clone();
                let owner = self.editor_owner(&root.join(&path));
                let answer = reader_confirm::confirm(
                    window,
                    cx,
                    "Save changes before closing?",
                    reader_confirm::Body {
                        intro: vec![label.to_owned()],
                        items: Vec::new(),
                        outro: Vec::new(),
                    },
                    "Save",
                );
                cx.spawn(async move |this, cx| {
                    if answer.recv().await != Ok(true) {
                        return;
                    }
                    let _ = this.update(cx, |this, cx| {
                        if this.vault_root != root {
                            return;
                        }
                        let can_dismiss = this.for_each_pane(cx, |this, cx| {
                            this.pane.current_rel != path
                                || !this.source_is_dirty(cx)
                                || (Some(this.pane.id()) == owner && this.save_source(cx))
                        });
                        if can_dismiss.into_iter().all(std::convert::identity) {
                            this.dismiss_open_note(&path, cx);
                        }
                    });
                })
                .detach();
            }
        }
    }

    pub(super) fn dismiss_open_note(&mut self, path: &str, cx: &mut Context<Self>) {
        self.open_drafts.vault.retain(|note| note.path != path);
        cx.notify();
    }

    fn render_open_drafts_with_key(
        &self,
        cx: &mut Context<Self>,
    ) -> (OpenDraftsKey, Option<AnyElement>) {
        let visible = self.shows_notes_sidebar();
        if !visible {
            let key = self.open_drafts_key_from_rows(false, &[], cx);
            return (key, None);
        }
        let rows = self.open_draft_rows(cx.entity_id(), cx);
        let key = self.open_drafts_key_from_rows(true, &rows, cx);
        #[cfg(all(feature = "reader-test-support", not(test)))]
        record_rendered_open_drafts(cx.entity_id(), &rows);
        if rows.is_empty() {
            return (key, None);
        }
        let reader = cx.entity().downgrade();
        let view_rows = (!self.sidebar.open_drafts_collapsed).then(|| {
            let now = reader_sidebar::now();
            let vault_root = self.vault_root.clone();
            rows.into_iter()
                .map(|row| {
                    let open = row.item.clone();
                    let close_item = row.item.clone();
                    let key = SharedString::from(match &row.item {
                        Item::Scratch(file) => file.to_string_lossy().into_owned(),
                        Item::Note(path) => path.clone(),
                    });
                    let entry = match &row.item {
                        Item::Scratch(file) => reader_title_nav::Entry {
                            path: file.to_string_lossy().into_owned(),
                            label: row.label.clone(),
                            vault_root: file.parent().map(Path::to_path_buf),
                            unsaved: true,
                            ..Default::default()
                        },
                        Item::Note(path) => self.list_preview_entry(path, row.label.clone()),
                    };
                    let close_label = row.label.clone();
                    let open_reader = reader.clone();
                    let close_reader = reader.clone();
                    let root = vault_root.clone();
                    okilum_shell_kit::reader_open_drafts_ui::OpenDraftRowView {
                        glyph: okilum_shell_kit::file_glyph::for_path(&key),
                        key,
                        label: row.label,
                        suffix: row.suffix,
                        dirty: row.dirty,
                        age: reader_sidebar::age_label(row.modified, now),
                        wrap_hover: Box::new(move |el| {
                            reader_recent::list_hover(el, &root, entry).into_any_element()
                        }),
                        on_open: Rc::new(move |window, cx| {
                            let _ = open_reader.update(cx, |this, cx| {
                                this.open_draft_item(&open, window, cx);
                            });
                        }),
                        on_close: Rc::new(move |window, cx| {
                            let _ = close_reader.update(cx, |this, cx| {
                                this.close_draft_item(&close_item, &close_label, window, cx);
                            });
                        }),
                    }
                })
                .collect()
        });
        let toggle_reader = reader;
        (
            key,
            Some(okilum_shell_kit::reader_open_drafts_ui::render_open_drafts(
                view_rows,
                Rc::new(move |cx| {
                    let _ = toggle_reader.update(cx, |this, cx| {
                        this.sidebar.open_drafts_collapsed = !this.sidebar.open_drafts_collapsed;
                        this.sidebar
                            .chose(reader_sidebar::recovery::Choice::Drafts, "");
                        this.save_sidebar(cx);
                        cx.notify();
                    });
                }),
                cx,
            )),
        )
    }
}

pub(super) fn refresh_scratch_windows(except: EntityId, cx: &mut App) {
    for reader in reader_open::readers(cx)
        .into_iter()
        .filter(|reader| reader.entity_id() != except)
    {
        reader.update(cx, |reader, cx| reader.load_open_drafts(cx));
    }
}
