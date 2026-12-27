//! Historical previews are separate from the live document and editor buffer.
use super::*;
use gpui_component::{
    input::{Editor, EditorState},
    notification::Notification,
};
use okilum_core::source_history::{self, Version};

pub(super) struct Timeline {
    pub(super) id: uuid::Uuid,
    root: PathBuf,
    rel: String,
    versions: Vec<Version>,
    pub(super) selected: Option<usize>,
    current: Option<String>,
    current_bytes: Option<Vec<u8>>,
    content: Option<Entity<TextViewState>>,
    source: Option<Entity<EditorState>>,
    states: prepared_links::States,
    source_mode: bool,
    changes: bool,
    loading: bool,
    pub(super) message: Option<String>,
    pub(super) selection: uuid::Uuid,
    _subscription: Option<Subscription>,
}

use okilum_shell_text::reader_timeline::{age, changes, delta};
pub(super) use okilum_shell_text::reader_timeline::{age_at, date, now_secs};

impl Reader {
    pub(super) fn active_timeline(&self) -> Option<&Timeline> {
        self.pane.timeline.as_ref().filter(|t| {
            t.root == self.vault_root
                && t.rel == self.pane.current_rel
                && !self.pane.current_rel.is_empty()
        })
    }

    pub(super) fn open_timeline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane.current_rel.is_empty() || self.pane.file_preview.is_some() {
            return;
        }
        let Some(state) = self.session_directory.clone() else {
            return;
        };
        let root = self.vault_root.clone();
        let rel = self.pane.current_rel.clone();
        let id = uuid::Uuid::new_v4();
        self.pane.timeline = Some(Timeline {
            id,
            root: root.clone(),
            rel: rel.clone(),
            versions: Vec::new(),
            selected: None,
            current: None,
            current_bytes: None,
            content: None,
            source: None,
            states: Arc::default(),
            source_mode: false,
            changes: false,
            loading: true,
            message: None,
            selection: uuid::Uuid::new_v4(),
            _subscription: None,
        });
        let history = reader_layout::DockPanelId::NoteHistory;
        self.panels
            .open_tool(history, reader_ui_state::panel_auto_hide(history, cx));
        self.focus_handle.focus(window, cx);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let drafts = state.join("editor-drafts");
                    let mut listing = source_history::list(&drafts, &root)?;
                    #[cfg(unix)]
                    match source_history::sync::list(&root, Some(Path::new(&rel))) {
                        Ok(sync) => { listing.versions.extend(sync.versions); listing.warnings.extend(sync.warnings); }
                        Err(error) => listing.warnings.push(format!("Cannot read Sync history: {error:#}")),
                    }
                    #[cfg(target_os = "linux")]
                    crate::reader_sync_conflicts::append_history(&state, &root, &mut listing)?;
                    let moves = source_history::move_versions(&state, &root)?;
                    listing.versions.extend(moves.versions);
                    listing.warnings.extend(moves.warnings);
                    for cleanup in [source_history::prune(&drafts), source_history::prune_moves(&state,&root)] {
                        if let Err(error) = cleanup { listing.warnings.push(format!("History cleanup could not finish: {error:#}. Recovery is retained.")); }
                    }
                    let path = root.canonicalize()?.join(&rel);
                    let path = path.canonicalize().unwrap_or(path);
                    listing.versions.retain(|v| v.note == path);
                    listing
                        .versions
                        .sort_by_key(|v| std::cmp::Reverse(v.created));
                    let current_bytes = std::fs::read(path).ok();
                    let current = current_bytes.as_ref().map(|bytes| String::from_utf8_lossy(bytes).into_owned());
                    Ok::<_, anyhow::Error>((listing, current, current_bytes))
                })
                .await;
            let _ = this.update_in_own_window(cx, |r, _, cx| {
                if r.active_timeline().is_none_or(|t| t.id != id) {
                    return;
                }
                let t = r.pane.timeline.as_mut().unwrap();
                t.loading = false;
                match loaded {
                    Ok((listing, current, current_bytes)) => {
                        t.versions = listing.versions;
                        t.current = current;
                        t.current_bytes = current_bytes;
                        if !listing.warnings.is_empty() {
                            t.message = Some(listing.warnings.join("\n"));
                        }
                    }
                    Err(e) => t.message = Some(format!("Cannot open history: {e:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn back_from_timeline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.pane.timeline.as_mut() {
            t.selected = None;
            t.message = None;
            t.content = None;
            t.source = None;
            t.loading = false;
            t.selection = uuid::Uuid::new_v4();
        }
        self.focus_handle.focus(window, cx);
        self.resume_saving(cx);
        cx.notify();
    }

    fn select_timeline_version(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(t) = self.active_timeline() else {
            return;
        };
        let Some(version) = t.versions.get(index).cloned() else {
            return;
        };
        let id = t.id;
        let rel = t.rel.clone();
        let vault = self.vault.clone();
        let selection = uuid::Uuid::new_v4();
        let t = self.pane.timeline.as_mut().unwrap();
        t.selected = Some(index);
        t.selection = selection;
        t.loading = true;
        t.content = None;
        t.source = None;
        t.message = None;
        t.changes = false;
        self.clear_hover(cx);
        self.focus_handle.focus(window, cx);
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let current_bytes = std::fs::read(&version.note).ok();
                    let current = current_bytes.as_ref().map(|b| String::from_utf8_lossy(b).into_owned());
                    let document = okilum_core::render::reader_document_from_source(
                        &vault,
                        &rel,
                        &version.text,
                    );
                    let mut links = okilum_core::document_links::prepared::LinkPreparation::new(
                        &vault,
                        &rel,
                        |path| {
                            let raw = std::fs::read_to_string(vault.root.join(path))
                                .map_err(|e| e.to_string())?;
                            let rendered =
                                okilum_core::render::reader_heading_source(&vault, path, &raw);
                            use sha2::{Digest, Sha256};
                            Ok(okilum_core::document_links::prepared::TargetSnapshot {
                                revision: format!("sha256:{:x}", Sha256::digest(raw.as_bytes())),
                                headings: okilum_core::document_links::HeadingInventory::new(
                                    &rendered,
                                ),
                                supports_setext: true,
                                managed: None,
                            })
                        },
                    );
                    let states = Arc::new(links.identities(&document.links));
                    Ok::<_, anyhow::Error>((version, current, current_bytes, document, states))
                })
                .await;
            let _ = this.update_in_own_window(cx, |r, window, cx| {
                if r.active_timeline()
                    .is_none_or(|t| t.id != id || t.selection != selection)
                {
                    return;
                }
                match loaded {
                    Err(e) => {
                        let t = r.pane.timeline.as_mut().unwrap();
                        t.loading = false;
                        t.message = Some(format!("Cannot preview version: {e:#}"));
                    }
                    Ok((version, current, current_bytes, document, states)) => {
                        let configured = reader_plugins(
                            r.vault_root.clone(),
                            TextView::markdown("history-config", ""),
                            cx.entity().downgrade(),
                            r.sel_format,
                            states.clone(),
                            &r.pane.link_identities,
                        false,
);
                        let content = cx.new(|cx| {
                            let mut text = TextViewState::markdown("", cx)
                                .scrollable(true)
                                .selectable(true);
                            configured.prepare_state(&mut text, cx);
                            text.set_text_with_source(
                                &document.rendered,
                                Some(document.original_body.into()),
                                cx,
                            );
                            text
                        });
                        let source = cx.new(|cx| {
                            let mut source = EditorState::new(window, cx)
                                .language("markdown")
                                .soft_wrap(true);
                            source.set_readonly(true, cx);
                            source.set_value(version.text, window, cx);
                            source
                        });
                        let subscription = cx.observe(&content, |_, _, cx| cx.notify());
                        let t = r.pane.timeline.as_mut().unwrap();
                        t.loading = false;
                        if current.is_none() { t.message = Some("Current file is unavailable. Save as a recovered note to keep this version.".into()); }
                        t.current = current;
                        t.current_bytes = current_bytes;
                        t.content = Some(content);
                        t.source = Some(source);
                        t.states = states;
                        t._subscription = Some(subscription);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn step_timeline(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(t) = self.active_timeline() else {
            return;
        };
        if t.versions.is_empty() {
            return;
        }
        let index = t
            .selected
            .map(|i| {
                if forward {
                    (i + 1).min(t.versions.len() - 1)
                } else {
                    i.saturating_sub(1)
                }
            })
            .unwrap_or(0);
        self.select_timeline_version(index, window, cx);
    }

    pub(super) fn toggle_timeline_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(t) = self.pane.timeline.as_mut() {
            t.source_mode = !t.source_mode;
            if t.changes {
                if let (Some(source), Some(index)) = (&t.source, t.selected) {
                    source.update(cx, |s, cx| {
                        s.set_value(t.versions[index].text.clone(), window, cx)
                    });
                }
            }
            t.changes = false;
        }
        cx.notify();
    }

    fn show_timeline_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = self.active_timeline() else {
            return;
        };
        let Some(index) = t.selected else {
            return;
        };
        if t.loading || t.source.is_none() || t.current.is_none() {
            return;
        }
        let enabled = !t.changes;
        let text = if enabled {
            changes(&t.versions[index].text, t.current.as_deref().unwrap_or(""))
        } else {
            t.versions[index].text.clone()
        };
        if let Some(source) = &t.source {
            source.update(cx, |s, cx| s.set_value(text, window, cx));
        }
        let t = self.pane.timeline.as_mut().unwrap();
        t.changes = enabled;
        t.source_mode = enabled;
        cx.notify();
    }

    fn restore_timeline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(t) = self.active_timeline() else {
            return;
        };
        if t.loading {
            return;
        }
        let Some(index) = t.selected else {
            return;
        };
        let version = t.versions[index].clone();
        let Some(reviewed) = t.current.clone() else {
            let root = t.root.clone();
            self.preview_source_version(version, root, window, cx);
            return;
        };
        if version.link_move {
            return;
        }
        let root = t.root.clone();
        let rel = t.rel.clone();
        let reviewed_bytes = t
            .current_bytes
            .clone()
            .unwrap_or_else(|| reviewed.as_bytes().to_vec());
        let raw_restore = version.raw.is_some() || std::str::from_utf8(&reviewed_bytes).is_err();
        let restored_bytes = version.bytes().to_vec();
        let result = if root.join(&rel).canonicalize().ok().as_ref() == Some(&version.note) {
            if raw_restore {
                self.restore_source_bytes(&reviewed_bytes, &restored_bytes, window, cx)
            } else {
                self.restore_source_version(&reviewed, &version.text, window, cx)
            }
        } else {
            Err(anyhow::anyhow!("The note path changed; open history again"))
        };
        match result {
            Err(e) => {
                if let Some(t) = self.pane.timeline.as_mut() {
                    t.message = Some(format!("Cannot restore: {e:#}"));
                }
                cx.notify();
            }
            Ok(()) => {
                self.pane.timeline = None;
                let reader = cx.weak_entity();
                reader_toast::push(Notification::success("Version restored")
                    .action(move |_,_,cx| {
                        let reader = reader.clone(); let root = root.clone(); let rel = rel.clone();
                        let restored = version.text.clone(); let replaced = reviewed.clone(); let note = version.note.clone();
                        let restored_bytes = restored_bytes.clone(); let replaced_bytes = reviewed_bytes.clone();
                        Button::new("history-undo").small().label("Undo")
                            .debug_selector(|| "history-undo".into())
                            .on_click(cx.listener(move |notice,_,window,cx| {
                                let result = reader.update(cx, |r,cx| {
                                    anyhow::ensure!(r.vault_root == root && r.pane.current_rel == rel,
                                        "Open the restored note before undoing");
                                    anyhow::ensure!(root.join(&rel).canonicalize().ok().as_ref() == Some(&note), "The note path changed; open history again");
                                    if raw_restore { r.restore_source_bytes(&restored_bytes, &replaced_bytes, window, cx) }
                                    else { r.restore_source_version(&restored, &replaced, window, cx) }
                                });
                                match result.and_then(|result| result) {
                                    Ok(()) => { notice.dismiss(window,cx); reader_toast::transient("Restore undone",window,cx); }
                                    Err(error) => {
                                        let _ = reader.update(cx, |r,cx| {
                                            r.link_notice = Some(format!("Cannot undo restore: {error:#}. The previous text remains in Note history.").into());
                                            cx.notify();
                                        });
                                    }
                                }
                            }))
                    }), Some(Duration::from_secs(8)), window, cx);

                cx.notify();
            }
        }
    }

    pub(super) fn render_timeline(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.active_timeline().unwrap();
        let rows = t
            .versions
            .iter()
            .enumerate()
            .map(|(index, v)| {
                let details = format!(
                    "{} · {}{} · {}",
                    date(v.created),
                    v.label,
                    if v.protected { " · Protected" } else { "" },
                    t.current
                        .as_deref()
                        .map(|current| delta(&v.text, current))
                        .unwrap_or_else(|| format!(
                            "{} B · {} L",
                            v.text.len(),
                            v.text.lines().count()
                        ))
                );
                okilum_shell_kit::reader_timeline_ui::TimelineRowItem {
                    age: age(v.created),
                    details,
                    protected: v.protected,
                    selected: t.selected == Some(index),
                }
            })
            .collect();
        let close_reader = cx.entity().downgrade();
        let select_reader = close_reader.clone();
        okilum_shell_kit::reader_timeline_ui::render_timeline_sidebar(
            t.loading,
            t.selected.is_some(),
            t.message.clone(),
            rows,
            Rc::new(move |window, cx| {
                let _ = close_reader.update(cx, |r, cx| {
                    r.pane.timeline = None;
                    r.resume_saving(cx);
                    if r.panels.right_panel == Some(reader_layout::DockPanelId::NoteHistory) {
                        r.panels.right_panel = Some(reader_layout::DockPanelId::OnThisPage);
                    }
                    if r.panels.revealed(reader_layout::DockEdge::Right)
                        == Some(reader_layout::DockPanelId::NoteHistory)
                    {
                        r.panels
                            .collapse_edge_reveal(reader_layout::DockEdge::Right);
                    }
                    r.focus_handle.focus(window, cx);
                    cx.notify();
                });
            }),
            Rc::new(move |index, window, cx| {
                let _ =
                    select_reader.update(cx, |r, cx| r.select_timeline_version(index, window, cx));
            }),
            cx,
        )
    }

    /// `render_timeline_preview` draws a version in place of the document.
    pub(super) fn timeline_preview_shown(&self) -> bool {
        self.active_timeline()
            .is_some_and(|t| t.selected.is_some_and(|ix| ix < t.versions.len()))
    }

    pub(super) fn render_timeline_preview(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let t = self.active_timeline()?;
        let version = t.versions.get(t.selected?)?;
        let mut style = reader_text_style(cx.theme());
        style.bottom_padding = reader_toast::bottom_space(window, cx);
        let timeline_id = t.id;
        let selected = t.selected.unwrap();
        let body = if t.source_mode {
            t.source.clone().map(|source| {
                Editor::new(&source)
                    .readonly(true)
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .into_any_element()
            })
        } else {
            t.content.clone().map(|content| {
                h_flex()
                    .w_full()
                    .flex_1()
                    .min_h_0()
                    .justify_center()
                    .child(reader_plugins(
                        self.vault_root.clone(),
                        TextView::new(&content)
                            .scrollable(true)
                            .selectable(true)
                            .style(style)
                            .text_size(px(BODY_FONT_SIZE))
                            .px(px(READER_SIDE_PADDING))
                            .py_4()
                            .max_w(px(reader_ui_state::unzoomed_note_column_width(cx)))
                            .w_full()
                            .flex_1()
                            .min_h_0(),
                        cx.weak_entity(),
                        self.sel_format,
                        t.states.clone(),
                        &self.pane.link_identities,
                        false,
                    ))
                    .into_any_element()
            })
        };
        let r = cx.entity().downgrade();
        let (r1, r2, r3, r4, r5, r6) = (r.clone(), r.clone(), r.clone(), r.clone(), r.clone(), r);
        Some(
            okilum_shell_kit::reader_timeline_ui::render_timeline_preview_shell(
                body,
                okilum_shell_kit::reader_timeline_ui::TimelineOverlayProps {
                    title_age: format!("{} · {}", self.pane.current_title, age(version.created)),
                    loading: t.loading,
                    changes: t.changes,
                    source_mode: t.source_mode,
                    link_move: version.link_move,
                    has_raw: version.raw.is_some(),
                    can_show_changes: t.source.is_some() && t.current.is_some(),
                },
                okilum_shell_kit::reader_timeline_ui::TimelineOverlayCallbacks {
                    on_restore: Rc::new(move |w, cx| {
                        let _ = r1.update(cx, |r, cx| r.restore_timeline(w, cx));
                    }),
                    on_changes: Rc::new(move |w, cx| {
                        let _ = r2.update(cx, |r, cx| r.show_timeline_changes(w, cx));
                    }),
                    on_toggle_source: Rc::new(move |w, cx| {
                        let _ = r3.update(cx, |r, cx| r.toggle_timeline_source(w, cx));
                    }),
                    on_back: Rc::new(move |w, cx| {
                        let _ = r4.update(cx, |r, cx| r.back_from_timeline(w, cx));
                    }),
                    on_save_copy: Rc::new(move |w, cx| {
                        let _ = r5.update(cx, |r, cx| {
                            let selected = r
                                .active_timeline()
                                .filter(|t| t.id == timeline_id)
                                .and_then(|t| {
                                    t.versions
                                        .get(selected)
                                        .map(|v| (v.clone(), t.root.clone()))
                                });
                            if let Some((version, root)) = selected {
                                r.save_source_copy(version, root, w, cx);
                            }
                        });
                    }),
                    on_recover_move: Rc::new(move |w, cx| {
                        let _ = r6.update(cx, |r, cx| r.recover_link_moves(w, cx));
                    }),
                },
                cx,
            ),
        )
    }
}

#[cfg(all(unix, feature = "reader-test-support", not(test)))]
mod fixture;
