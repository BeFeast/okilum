//! A frozen MRU gesture: highlight is not navigation; Control release commits once.
use super::*;

pub(super) mod gallery;

pub(super) use okilum_shell_kit::reader_recent::RecentDocument;
use okilum_shell_kit::{
    reader_recent::{self as recent, SwitcherState},
    recent_gallery_ui,
};
use okilum_shell_platform::reader_recent::{load_external, External};

const HOLD_DELAY: Duration = Duration::from_millis(200);

#[track_caller]
pub(super) fn list_hover(
    row: Stateful<Div>,
    root: &Path,
    entry: reader_title_nav::Entry,
) -> okilum_shell_kit::recent_hover::FileRow<gallery::Preview> {
    okilum_shell_kit::recent_hover::FileRow::new(
        row,
        entry,
        root,
        vault_name::shown,
        hover_load,
        gallery::hover_preview,
    )
}

pub(super) fn hover_load(root: &Path, path: &str) -> Result<gallery::Preview, SharedString> {
    gallery::load(root, path).map_err(|error| format!("Preview unavailable: {error}").into())
}

impl Reader {
    pub(super) fn list_preview_entry(&self, path: &str, label: String) -> reader_title_nav::Entry {
        okilum_shell_kit::recent_hover::file_entry(path, label, &self.sidebar.recent)
    }
}

#[derive(Default)]
pub(super) struct Switcher {
    state: SwitcherState,
    scroll: ScrollHandle,
    visible: bool,
    show_task: Option<Task<()>>,
    release_generation: u64,
    gallery_open: bool,
    gallery_vault_only: bool,
    gallery: Option<GallerySession>,
    external: External,
    external_generation: u64,
}
impl Switcher {
    pub(super) fn has_history(&self, root: &Path) -> bool {
        self.state.has_history(root)
    }

    pub(super) fn clear_history(&mut self, root: &Path) -> Vec<RecentDocument> {
        self.state.clear_history(root)
    }

    pub(super) fn restore_history(&mut self, cleared: Vec<RecentDocument>) {
        self.state.restore_history(cleared);
    }

    pub(super) fn remap(&mut self, root: &Path, plan: &reader_path_moves::Plan) {
        self.state
            .remap(root, |path| plan.target(path).map(str::to_owned));
    }

    fn begin(
        &mut self,
        candidates: Vec<RecentDocument>,
        current: Option<(&Path, &str)>,
        delta: isize,
    ) -> bool {
        if !self.state.begin(candidates, current, delta) {
            return false;
        }
        self.reset_presentation();
        true
    }

    pub fn open(&self) -> bool {
        self.gallery_open || !self.state.candidates().is_empty()
    }

    pub(super) fn visible(&self) -> bool {
        self.gallery_open || self.visible
    }

    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(super) fn gallery_selection(&self, cx: &App) -> Option<String> {
        self.gallery
            .as_ref()?
            .view
            .read(cx)
            .selected_path()
            .map(str::to_owned)
    }

    #[cfg(all(feature = "reader-test-support", not(test)))]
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
        if !self.gallery_open {
            if let Some(selected) = self.state.step(delta) {
                self.scroll.scroll_to_item(selected);
            }
        }
    }

    fn take(&mut self) -> Option<RecentDocument> {
        if self.gallery_open {
            return None;
        }
        let result = self.state.take();
        self.reset_presentation();
        result
    }

    pub fn cancel(&mut self) {
        self.state.cancel();
        self.reset_presentation();
    }

    fn reset_presentation(&mut self) {
        self.invalidate_release();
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
                        let entries = this.recent_gallery_entries();
                        let listed = entries.iter().find(|entry| entry.path == target.relative);
                        this.close_recent_gallery(window, cx);
                        if let Some(entry) =
                            listed.filter(|entry| !this.open_archive_shortcut(&entry.path, cx))
                        {
                            if let Some((root, relative)) = entry.external_vault_target() {
                                let opts = Opts {
                                    vault: Some(root.to_owned()),
                                    note: Some(relative.to_owned()),
                                    session_directory: this.session_directory.clone(),
                                    ..Default::default()
                                };
                                // Opening a window reads the registered Readers, including this one (#3466).
                                cx.defer(move |cx| {
                                    if let Err(error) = reader_open::open_window(opts, cx) {
                                        reader_open::show_error(error, cx);
                                    }
                                });
                            } else if entry.vault_root.is_none() {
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

    pub(super) fn recent_gallery_entries(&self) -> Vec<reader_title_nav::Entry> {
        let vault_only = self.recent_switcher.gallery_vault_only;
        self.recent_switcher.external.files.gallery_entries(
            &self.vault_root,
            &self.pane.current_rel,
            self.single_file,
            vault_only,
            || self.recent_vault_entries(vault_only),
        )
    }

    pub(super) fn recent_vault_entries(&self, vault_only: bool) -> Vec<reader_title_nav::Entry> {
        let Some(inventory) = &self.quick_open.inventory else {
            return Vec::new();
        };
        let entries = self.nav_entries_in_scope(
            reader_title_nav::Menu::Recent,
            reader_sidebar::now(),
            false,
            Some(reader_title_nav::Scope::Vault),
        );
        recent::vault_entries(
            entries,
            inventory,
            &self.sidebar.moved_uncertain,
            vault_only,
        )
    }

    pub(super) fn refresh_recent_drafts(
        &mut self,
        discarded: Option<&Path>,
        cx: &mut Context<Self>,
    ) {
        if let Some(file) = discarded {
            self.recent_switcher.external.files.discard(file);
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
        let current = self.current_draft();
        self.recent_switcher.external_generation =
            self.recent_switcher.external_generation.wrapping_add(1);
        let generation = self.recent_switcher.external_generation;
        let read = cx.background_executor().spawn(async move {
            load_external(&session, single_file, &current_vault_root, current)
        });
        cx.spawn(async move |this, cx| {
            let external = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.recent_switcher.external_generation == generation
                    && this.recent_switcher.external != external
                {
                    this.recent_switcher.external = external;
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
        let Some(session) = self.recent_switcher.gallery.as_mut() else {
            return;
        };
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
        if !recent::same_inventory(session.inventory.as_ref(), inventory.as_ref())
            || session.entries != entries
            || session.view.read(cx).needs_preview_refresh(cx)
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
    #[cfg(any(test, feature = "reader-test-support"))]
    #[cfg_attr(test, allow(dead_code))]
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
        let vault_only = self.recent_switcher.gallery_vault_only;
        recent_gallery_ui::gallery(
            recent_gallery_ui::Gallery {
                title: if vault_only {
                    format!(
                        "Opened files in {}",
                        vault_name::shown(&self.vault_root, cx)
                    )
                } else {
                    "Recent (all vaults)".to_owned()
                },
                on_all_vaults: vault_only.then(|| {
                    Rc::new(cx.listener(|this, _, window, cx| {
                        this.show_recent_gallery(false, window, cx);
                    })) as recent_gallery_ui::Click
                }),
                archived: self
                    .session_directory
                    .clone()
                    .filter(|_| !self.recent_switcher.external.archived.is_empty())
                    .map(|session| {
                        reader_untitled::archive::menu(
                            Button::new("recent-archived-drafts").small().ghost(),
                            session,
                            &self.recent_switcher.external.archived,
                        )
                        .into_any_element()
                    }),
                mode: self.render_recent_gallery_mode(cx).into_any_element(),
                on_new_untitled: Rc::new(
                    cx.listener(|this, _, window, cx| this.new_untitled(window, cx)),
                ),
                input: &session.input,
                loading: self.quick_open.inventory.is_none() && !self.single_file,
                view: (self.quick_open.inventory.is_some() || self.single_file)
                    .then(|| session.view.clone().into_any_element()),
            },
            |overlay| {
                overlay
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
                        let columns = if reader_ui_state::recent_previews(cx) {
                            gallery::columns(f32::from(window.viewport_size().width))
                        } else {
                            1
                        };
                        if let Some(delta) = gallery::arrow_delta(key, columns) {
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
            },
            cx,
        )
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
                            session
                                .input
                                .update(cx, |input, cx| input.focus(window, cx));
                        }
                        cx.notify();
                    }))
            }),
        )
    }

    fn recent_document(&self, cx: &App) -> Option<RecentDocument> {
        let path = &self.pane.current_rel;
        if !recent::is_recent_document(path, self.pane.built_in_document) {
            return None;
        }
        let draft_name = self
            .current_draft()
            .as_deref()
            .map(reader_untitled::default_label);
        let title = if let Some(name) = &draft_name {
            recent::recent_draft_title(
                name,
                self.source_text(cx).as_deref(),
                self.pane.note_canonical_source.as_deref(),
            )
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
            self.recent_switcher.state.remember(document);
        }
    }

    pub(super) fn refresh_recent_draft_label(&mut self, cx: &App) {
        if self.current_draft().is_none() {
            return;
        }
        if let Some(document) = self
            .recent_document(cx)
            .filter(|entry| entry.draft_name.is_some())
        {
            self.recent_switcher.state.refresh_existing(document);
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
            let candidates = self.recent_switcher.state.candidates_for(
                &self.vault_root,
                self.single_file,
                self.split.is_some(),
                self.quick_open.inventory.as_deref().map(Vec::as_slice),
                |root| {
                    self.session_directory
                        .as_deref()
                        .is_some_and(|session| reader_untitled::switchable(session, root, cx))
                },
            );
            if !self.recent_switcher.begin(candidates, current, delta) {
                return;
            }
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
        let state = &self.recent_switcher.state;
        let rows = state.candidates().iter().enumerate().map(|(index, entry)| {
            let location = state.location(entry, &self.vault_root);
            let row = okilum_shell_kit::recent_switcher_ui::row(
                index,
                index == state.selected(),
                entry.title.clone(),
                location,
                cx,
            );
            let preview = self.list_preview_entry(&entry.path, entry.title.clone());
            reader_recent::list_hover(row, &entry.root, preview)
        });
        okilum_shell_kit::recent_switcher_ui::panel(&self.recent_switcher.scroll, rows, cx)
    }
}

#[cfg(any(test, feature = "reader-test-support"))]
#[cfg_attr(test, allow(dead_code))]
pub(crate) mod fixture;
