//! The sidebar's working set. Scratch drafts come from session storage;
//! edited notes stay listed in their window until dismissed.
use super::*;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct OpenDrafts {
    scratch: Vec<reader_untitled::Listed>,
    scan: Option<Task<()>>,
    live_scratch: Option<LiveScratch>,
    vault: Vec<VaultNote>,
    minute: u64,
    /// The open «New draft of type» / «Change type» picker (#3474).
    pub(super) type_picker: Option<Entity<reader_untitled::types::TypePicker>>,
}

struct LiveScratch {
    editor: EntityId,
    file: PathBuf,
    label: Option<String>,
    modified: u64,
}

struct VaultNote {
    path: String,
    label: String,
    modified: u64,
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

    pub(super) fn remap_open_vault_notes(&mut self, plan: &reader_path_moves::Plan) {
        for note in &mut self.open_drafts.vault {
            plan.remap(&mut note.path);
        }
        let mut paths = HashSet::new();
        self.open_drafts
            .vault
            .retain(|note| paths.insert(note.path.clone()));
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
                cx.notify();
            }
        }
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
                cx.notify();
                cx.defer(move |cx| {
                    for reader in reader_open::readers(cx) {
                        if reader.entity_id() != source
                            && reader.read(cx).session_directory == session
                        {
                            reader.update(cx, |_, cx| cx.notify());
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
                    cx.notify();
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
            cx.notify();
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

    fn open_draft_rows(&self, cx: &Context<Self>) -> Vec<Row> {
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
                .filter(|reader| reader.entity_id() != cx.entity_id())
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

    fn dismiss_open_note(&mut self, path: &str, cx: &mut Context<Self>) {
        self.open_drafts.vault.retain(|note| note.path != path);
        cx.notify();
    }

    pub(super) fn render_open_drafts(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let rows = self.open_draft_rows(cx);
        if rows.is_empty() {
            return None;
        }
        let collapsed = self.sidebar.open_drafts_collapsed;
        let now = reader_sidebar::now();
        let muted = cx.theme().muted_foreground;
        let accent = cx.theme().accent;
        Some(
            v_flex()
                .flex_shrink_0()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(
                    Button::new("open-drafts-collapse")
                        .small()
                        .ghost()
                        .w_full()
                        .icon(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .label("Open / Drafts")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sidebar.open_drafts_collapsed =
                                !this.sidebar.open_drafts_collapsed;
                            this.save_sidebar(cx);
                            cx.notify();
                        })),
                )
                .when(!collapsed, |section| {
                    section.child(
                        v_flex()
                            .id("open-drafts-rows")
                            .max_h(px(192.))
                            .overflow_y_scroll()
                            .children(rows.into_iter().map(|row| {
                                let open = row.item.clone();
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
                                    Item::Note(path) => {
                                        self.list_preview_entry(path, row.label.clone())
                                    }
                                };
                                let close_label = row.label.clone();
                                h_flex()
                                    .id(key)
                                    .w_full()
                                    .px_1()
                                    .child(reader_recent::list_hover(
                                        div()
                                            .id("open")
                                            .flex_1()
                                            .min_w_0()
                                            .h(px(24.))
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .pl_1()
                                            .rounded_sm()
                                            .cursor_pointer()
                                            .hover(move |style| style.bg(accent))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.open_draft_item(&open, window, cx);
                                            }))
                                            .child(div().w(px(8.)).flex_shrink_0().when(
                                                row.dirty,
                                                |marker| {
                                                    marker.child(
                                                        div()
                                                            .size(px(5.))
                                                            .rounded_full()
                                                            .bg(cx.theme().primary),
                                                    )
                                                },
                                            ))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_sm()
                                                    .truncate()
                                                    .child(row.label),
                                            )
                                            .children(row.suffix.map(|suffix| {
                                                div().flex_shrink_0().text_sm().child(suffix)
                                            }))
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child(reader_sidebar::age_label(
                                                        row.modified,
                                                        now,
                                                    )),
                                            ),
                                        &self.vault_root,
                                        entry,
                                    ))
                                    .child(
                                        reader_icon_button("close", IconName::Close, "Close", cx)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.close_draft_item(
                                                    &row.item,
                                                    &close_label,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                            })),
                    )
                })
                .into_any_element(),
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
