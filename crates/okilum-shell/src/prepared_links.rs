//! Source-bound link presentation (`impl Reader` glue; non-Reader types and
//! helpers live in `okilum_shell_text::prepared_links`, #3235).
use super::*;
use okilum_core::document_links::{
    self,
    prepared::{LinkPreparation, TargetSnapshot},
};
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

#[allow(unused_imports)]
pub(crate) use okilum_shell_text::prepared_links::{
    decorate_snippet, external_tooltip, presentation, snippet_links, PreparedDocument, States,
};

/// Where to land once the document is rendered.
pub(crate) enum Landing {
    /// An explicit bare document link opens at the top, without a flash.
    Top,
    Task(Box<okilum_core::tasks::Task>),
    /// A file line from an external link (#1049), 1-based.
    Line(u32),
    /// The file line the editor showed at its top when it was left (#1296),
    /// 1-based: the Reader opens there quietly, without a flash or notice.
    Place(u32),
}

pub(crate) struct DocumentRequest {
    pub rel: String,
    pub jump: Option<String>,
    pub heading: Option<String>,
    pub history_index: Option<usize>,
    pub restore_position: Option<reader_ui_state::Position>,
}

enum LinkSource {
    Displayed(Arc<str>, Arc<str>),
    Editing(
        okilum_core::source_projection::revision::Text,
        okilum_shell_editor::projection::SourceStamp,
    ),
}

impl Reader {
    pub(crate) fn prepare_document(
        &mut self,
        rel: &str,
        jump: Option<&str>,
        heading: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prepare_document_target(rel, (jump, heading), None, false, window, cx);
    }

    pub(super) fn prepare_selected_document(
        &mut self,
        rel: &str,
        location: (Option<&str>, Option<&str>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prepare_document_target(rel, location, None, true, window, cx);
    }

    pub(crate) fn prepare_task_document(
        &mut self,
        task: &okilum_core::tasks::Task,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prepare_document_target(
            &task.path,
            (None, None),
            Some(Landing::Task(Box::new(task.clone()))),
            false,
            window,
            cx,
        );
    }

    /// An external link's note, with its explicit landing (#1049).
    pub(crate) fn prepare_link_document(
        &mut self,
        rel: &str,
        landing: Landing,
        heading: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prepare_document_target(rel, (None, heading), Some(landing), false, window, cx);
    }

    /// The note back in the Reader at the editor's place (#1296).
    pub(crate) fn prepare_document_at_place(
        &mut self,
        rel: &str,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prepare_document_target(
            rel,
            (None, None),
            line.map(Landing::Place),
            false,
            window,
            cx,
        );
    }

    fn prepare_document_target(
        &mut self,
        rel: &str,
        location: (Option<&str>, Option<&str>),
        landing: Option<Landing>,
        explicit_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A deleted note asks before its contents are left behind (#1986).
        if self.leaving_deleted_note(Some(rel), cx) {
            let retry = rel.to_owned();
            let jump = location.0.map(str::to_owned);
            let heading = location.1.map(str::to_owned);
            let history = self.pane.navigation.history_nav;
            self.ask_leaving_deleted_note_for(
                rel,
                Box::new(move |this, window, cx| {
                    let outer = std::mem::replace(&mut this.pane.navigation.history_nav, history);
                    this.prepare_document_target(
                        &retry,
                        (jump.as_deref(), heading.as_deref()),
                        landing,
                        explicit_selection,
                        window,
                        cx,
                    );
                    this.pane.navigation.history_nav = outer;
                }),
                window,
                cx,
            );
            return;
        }
        if self.deleted_current().is_some() && rel == self.pane.current_rel {
            self.reshow_deleted_notice(cx);
            return;
        }
        let rel = rel.to_owned();
        let jump = location.0.map(str::to_owned);
        let heading = location.1.map(str::to_owned);
        let history = self.pane.navigation.history_nav;
        self.cancel_pending_landing();
        self.pane.navigation.preparation_generation =
            self.pane.navigation.preparation_generation.wrapping_add(1);
        let generation = self.pane.navigation.preparation_generation;
        let (flag, guard) = crate::reader_instance::pending_flag();
        self.pane.navigation.preparing_note = Some((generation, rel.clone(), flag, None));
        let ticket = self.pane.preparation_ticket();
        let source = self.pane.current_rel.clone();
        let retained = self.pane.deleted_note.is_some();
        let pane = self.pane.id();
        self.request_pane_exit(pane, window, cx, move |this, window, cx| {
            this.run_for_pane(pane, window, cx, move |this, window, cx| {
                if !this.pane.holds_preparation(ticket)
                    || this.pane.current_rel != source
                    || this.pane.deleted_note.is_some() != retained
                    || this.pane.editing.is_some()
                    || history
                        .is_some_and(|i| this.pane.navigation.history.paths().get(i) != Some(&rel))
                {
                    return;
                }
                let outer = std::mem::replace(&mut this.pane.navigation.history_nav, history);
                this.prepare_after_exit(
                    &rel,
                    (jump.as_deref(), heading.as_deref()),
                    landing,
                    explicit_selection,
                    guard,
                    window,
                    cx,
                );
                this.pane.navigation.history_nav = outer;
            });
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_after_exit(
        &mut self,
        rel: &str,
        location: (Option<&str>, Option<&str>),
        landing: Option<Landing>,
        explicit_selection: bool,
        guard: crate::reader_instance::PendingGuard,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ticket = self.pane.preparation_ticket();
        let generation = self.pane.navigation.preparation_generation;
        #[cfg(any(test, feature = "reader-test-support"))]
        let hold = self.pane.preparation_hold.take();
        let request = DocumentRequest {
            rel: rel.to_owned(),
            jump: location.0.map(str::to_owned),
            heading: location.1.map(str::to_owned),
            history_index: self.pane.navigation.history_nav,
            restore_position: self
                .pane
                .navigation
                .history_nav
                .and_then(|index| self.pane.navigation.history.position(index))
                .or_else(|| {
                    // Plain file-list/Quick Open returns restore the last reading
                    // place. Explicit search, heading, line and task landings win.
                    if location.0.is_some() || location.1.is_some() || landing.is_some() {
                        return None;
                    }
                    if rel == self.pane.current_rel {
                        return Some(self.pane.place(cx));
                    }
                    self.pane.navigation.history.place(&self.vault_root, rel)
                }),
        };
        let vault = self.vault.clone();
        let outside_notes = explicit_selection
            .then(|| self.outside_notes.clone())
            .flatten();
        let rel = rel.to_owned();
        let fallback_rel = rel.clone();
        let html = self.pane.use_html;
        let source_only = self.ui_state.source_mode
            && !self.read_only
            && !html
            && location.0.is_none()
            && location.1.is_none()
            && landing.is_none()
            && !Path::new(&rel).is_absolute()
            && rel.to_ascii_lowercase().ends_with(".md")
            && !okilum_core::excalidraw::is_drawing(&rel)
            && rel != okilum_core::ai_digest::VIEW_PATH;
        let landing_line = match &landing {
            Some(Landing::Line(line)) => Some(*line),
            _ => None,
        };
        let quiet = matches!(landing, Some(Landing::Top | Landing::Place(_)));
        let started = std::time::Instant::now();
        self.open_started = Some(started);
        let preparation_trace = reader_diagnostics::trace(cx);
        let platform_probe = preparation_trace
            .as_ref()
            .map(|_| platform::text_diagnostics::Probe::start());
        #[cfg(target_os = "macos")]
        let (cloud_send, cloud_receive) = async_channel::unbounded::<()>();
        #[cfg(target_os = "macos")]
        let cloud_done = Arc::new(AtomicBool::new(false));
        #[cfg(target_os = "macos")]
        let cloud_progress_done = cloud_done.clone();
        #[cfg(target_os = "macos")]
        cx.spawn_in(window, async move |this, cx| {
            while cloud_receive.recv().await.is_ok() {
                if cloud_progress_done.load(Ordering::Acquire) {
                    break;
                }
                let current = this
                    .update_in_own_window(cx, |this, _, cx| {
                        if !this.pane.holds_preparation(ticket) {
                            return false;
                        }
                        if this.link_notice.as_deref() != Some(reader_icloud::DOWNLOADING) {
                            this.link_notice = Some(reader_icloud::DOWNLOADING.into());
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !current {
                    break;
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            let document = cx
                .background_executor()
                .spawn(async move {
                    let worker_started = std::time::Instant::now();
                    let prepare = || {
                        if let Some(snapshot) = outside_notes.as_ref().and_then(|snapshot| snapshot.get())
                            .filter(|snapshot| snapshot.contains(&vault.root, &rel))
                        {
                            let display = snapshot.read_explicitly_opened(&vault.root, &rel)?;
                            let document = PreparedDocument::outside(&vault, &rel, display, html)?;
                            return Ok((document, None));
                        }
                        // Generated from @views/out/digests.json unless the vault
                        // has its own note at this path (#3354).
                        if rel == okilum_core::ai_digest::VIEW_PATH {
                            if let Some(source) = okilum_core::ai_digest::view_source(&vault.root) {
                                let mut document = PreparedDocument::from(
                                    okilum_core::render::reader_document_from_source(
                                        &vault, &rel, &source,
                                    ),
                                );
                                document.built_in = true;
                                return Ok((document, None));
                            }
                        }
                        #[cfg(target_os = "macos")]
                        if okilum_core::note_symlink::classify(&vault.root, &vault.root.join(&rel))
                            == okilum_core::note_symlink::LinkKind::Outside
                        {
                            return Ok((PreparedDocument::unavailable(okilum_core::note_symlink::UnavailableNoteLink::OutsideVault), None));
                        }
                        #[cfg(target_os = "macos")]
                        reader_icloud::materialize(&vault.root.join(&rel), || {
                            cloud_send.send_blocking(()).map_err(|_| anyhow::anyhow!("Opening cancelled"))
                        })?;
                        let document = if html && !Path::new(&rel).is_absolute() {
                            PreparedDocument::html(&vault, &rel, None)
                        } else if source_only {
                            okilum_core::render::source_only_document(&vault, &rel)
                                .map(|document| document.into())
                        } else {
                            okilum_core::render::reader_document(&vault, &rel).map(|document| {
                                document.into()
                            })
                        };
                        document.and_then(|document| {
                            let _phase = okilum_core::open_diagnostics::phase("target_landing");
                            let target = match landing {
                                // Acceptance already starts a replacement at the
                                // top; an empty document needs no pending landing.
                                Some(Landing::Top) => None,
                                Some(Landing::Task(task)) => {
                                    let original = document.original.as_deref().ok_or_else(|| {
                                        anyhow::anyhow!("Task navigation is unavailable in HTML mode")
                                    })?;
                                    let target =
                                        okilum_core::tasks::target(&task, original, &document.source)?;
                                    Some(Ok((target.block, Some(target.text.unwrap_or_default()))))
                                }
                                // A line that cannot be placed opens the note at the
                                // top and says so; it never lands on a guess.
                                Some(Landing::Line(line) | Landing::Place(line)) => Some(
                                    document
                                        .canonical_source
                                        .as_deref()
                                        .and_then(|source| {
                                            okilum_core::deep_link::reader_block(
                                                source,
                                                &document.source,
                                                line,
                                            )
                                        })
                                        .map(|block| (block, None))
                                        .ok_or(line),
                                ),
                                None => None,
                            };
                            Ok((document, target))
                        })
                    };
                    let result = if let Some(trace) = preparation_trace {
                        let (document, report) = okilum_core::open_diagnostics::capture(prepare);
                        trace.event(
                            "note_open_core_preparation",
                            serde_json::json!({
                                "generation": generation,
                                "since_open_ms": started.elapsed().as_secs_f64() * 1000.,
                                "worker_ms": worker_started.elapsed().as_secs_f64() * 1000.,
                                "worker_start_ms": worker_started.duration_since(started).as_secs_f64() * 1000.,
                                "note_count": vault.notes.len(),
                                "html": html,
                                "success": document.is_ok(),
                                "report": report,
                            }),
                        );
                        document
                    } else {
                        prepare()
                    };
                    #[cfg(target_os = "macos")]
                    cloud_done.store(true, Ordering::Release);
                    result
                })
                .await;
            let mut request = request;
            let mut task_text = None;
            // A place the Reader cannot show opens at the top, as before.
            let mut unplaced_line = None;
            let mut flash_block = None;
            let document = document.map(|(document, target)| {
                match target {
                    Some(Ok((block, text))) => {
                        // A task carries its text; a link's line does not.
                        if text.is_none() && !quiet {
                            flash_block = Some(block);
                        }
                        task_text = text;
                        request.restore_position = Some(reader_ui_state::Position {
                            item: block,
                            ..Default::default()
                        });
                    }
                    Some(Err(line)) => unplaced_line = (!quiet).then_some(line),
                    None => {}
                }
                document
            });
            #[cfg(any(test, feature = "reader-test-support"))]
            if let Some(hold) = hold {
                let _ = hold.recv().await;
            }
            let _ = this.update_in_own_window(cx, move |this, window, cx| {
                let _guard = guard;
                this.run_for_pane(ticket.pane(), window, cx, move |this, window, cx| {
                if !this.pane.holds_preparation(ticket) {
                    return;
                }
                if let Some(trace) = reader_diagnostics::trace(cx) {
                    trace.event(
                        "note_open_rendered",
                        serde_json::json!({ "since_open_ms": started.elapsed().as_secs_f64() * 1000., "generation": generation, "platform": platform_probe.as_ref().map(|probe| probe.report()) }),
                    );
                }
                drop(platform_probe);
                let task_landing = document.is_ok().then_some(task_text).flatten();
                let unplaced_line = document.is_ok().then_some(unplaced_line).flatten();
                let _phase = reader_diagnostics::phase(cx, "note_open_accept");
                let navigation = this.pane.navigation.generation;
                let now = cx.background_executor().now();
                this.pane.navigation.scrolling.arrive(now);
                this.accept_prepared_document(request, document, window, cx);
                this.pane.navigation.flash_pending = flash_block;
                if let Some(line) = landing_line {
                    this.trace_link_landing(line, flash_block, window, cx);
                }
                if let Some(text) = task_landing {
                    this.land_task_text(text, cx);
                }
                this.finish_link_edit(generation, window, cx);
                // Only a successfully accepted current request may reopen the
                // chosen editor. Explicit link landings above keep ownership.
                if this.pane.navigation.generation != navigation
                    && this.pane.editing.is_none()
                    && !reader_typed_view::is_area_home(this)
                {
                    let tree_had_focus = this.tree_focus.contains_focused(window, cx);
                    if this.ui_state.source_mode {
                        this.toggle_source(window, cx);
                        // Keep navigation and rename keys in the navigator.
                        if tree_had_focus {
                            this.tree_focus.focus(window, cx);
                        }
                        if source_only && this.pane.editing.is_none() {
                            this.prepare_link_document(
                                &fallback_rel,
                                Landing::Top,
                                None,
                                window,
                                cx,
                            );
                        }
                    } else {
                        // #2817: the Settings default opens a note in Edit.
                        this.open_note_by_default(tree_had_focus, window, cx);
                    }
                }
                if let Some(line) = unplaced_line {
                    this.set_link_click_notice(format!(
                        "Line {line} can\u{2019}t be shown in the reading view. Edit the note to go to it."
                    ));
                    cx.notify();
                }
                });
            });
        })
        .detach();
    }

    /// #1269: where a link's line went. The block it resolved to, then the
    /// Reader's top block once painted and again two seconds later, so a
    /// later reset (window frame, restore) shows up in the diagnostic log.
    fn trace_link_landing(
        &mut self,
        line: u32,
        block: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(trace) = reader_diagnostics::trace(cx) else {
            return;
        };
        let top = |reader: &Self, cx: &App| {
            reader
                .pane
                .content
                .read(cx)
                .list_state()
                .logical_scroll_top()
                .item_ix
        };
        trace.event(
            "link_landing",
            serde_json::json!({ "line": line, "block": block, "top": top(self, cx) }),
        );
        cx.spawn_in(window, async move |this, cx| {
            for (phase, delay) in [("link_landing_painted", 100), ("link_landing_later", 2000)] {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(delay))
                    .await;
                let Ok(top) = this.update(cx, |this, cx| top(this, cx)) else {
                    return;
                };
                trace.event(
                    phase,
                    serde_json::json!({ "line": line, "block": block, "top": top }),
                );
            }
        })
        .detach();
    }

    pub(crate) fn invalidate_links(&mut self) {
        self.pane.link_preparation_generation =
            self.pane.link_preparation_generation.wrapping_add(1);
        // Action evidence is pending, but the displayed source has not changed.
        // Keep its verified appearance until a newer result replaces it.
        self.pane.prepared_links = Arc::default();
    }

    fn prepare_links(&mut self, source: LinkSource, cx: &mut Context<Self>) {
        self.invalidate_links();
        let generation = self.pane.link_preparation_generation;
        let ticket = self.pane.navigation_ticket();
        let from = self.pane.current_rel.clone();
        let vault = self.vault.clone();
        let outside_notes = self.outside_notes.clone();
        let source_stamp = match &source {
            LinkSource::Editing(_, stamp) => Some(*stamp),
            _ => None,
        };
        let identities = self.pane.link_identities.clone();
        cx.spawn(async move |this, cx| {
            let (states, identities) = cx
                .background_executor()
                .spawn(async move {
                    let (original, rendered, identities) = match source {
                        LinkSource::Displayed(original, rendered) => {
                            (original.to_string(), rendered.to_string(), identities)
                        }
                        LinkSource::Editing(text, _) => {
                            let raw = text.to_string();
                            let document = okilum_core::render::reader_document_from_source(
                                &vault, &from, &raw,
                            );
                            (raw, document.rendered, Arc::new(document.links))
                        }
                    };
                    let mut preparation = LinkPreparation::new(&vault, &from, |target| {
                        let (raw, heading_source) = if target == from {
                            (original.clone(), rendered.clone())
                        } else if !vault.paths_complete() && !vault.single_file {
                            return Err("Link unavailable while the vault is loading.".into());
                        } else {
                            let raw = okilum_shell_text::prepared_links::read_heading_source(
                                &vault, target,
                            )
                            .map_err(|_| "Document source is unavailable.".to_owned())?;
                            let heading_source =
                                okilum_core::render::reader_heading_source(&vault, target, &raw);
                            (raw, heading_source)
                        };
                        use sha2::{Digest, Sha256};
                        Ok(TargetSnapshot {
                            revision: format!("sha256:{:x}", Sha256::digest(raw.as_bytes())),
                            headings: document_links::HeadingInventory::new(&heading_source),
                            supports_setext: true,
                            managed: None,
                        })
                    })
                    .with_local_files();
                    let mut states = preparation.identities(&identities);
                    if let Some(snapshot) = outside_notes.as_ref().and_then(|notes| notes.get()) {
                        okilum_shell_text::prepared_links::offer_outside_note_actions(
                            &mut states,
                            &vault,
                            snapshot,
                            &identities,
                        );
                    }
                    (Arc::new(states), identities)
                })
                .await;
            let _ = this.update(cx, move |this, cx| {
                this.run_for_pane_without_window(ticket.pane(), cx, move |this, cx| {
                    if this.pane.link_preparation_generation != generation
                        || !this.pane.holds_navigation(ticket)
                        || source_stamp.is_some_and(|stamp| {
                            this.pane.editing.as_ref().is_none_or(|editing| {
                                editing.input().read(cx).source_stamp() != stamp
                            })
                        })
                    {
                        return;
                    }
                    let links_changed = *this.pane.link_presentations != *states;
                    let retired_states =
                        std::mem::replace(&mut this.pane.link_presentations, states.clone());
                    let retired_identities =
                        std::mem::replace(&mut this.pane.link_identities, identities);
                    this.pane.prepared_links = states;
                    cx.background_executor()
                        .spawn(async move {
                            drop((retired_states, retired_identities));
                        })
                        .detach();
                    if !links_changed && this.pane.editing.is_some() {
                        return;
                    }
                    // TextView caches its entity render independently of Reader.
                    // Refresh paint without replacing the parse, scroll or selection.
                    this.pane.content.update(cx, |_, cx| cx.notify());
                    let query_text = this
                        .pane
                        .query_navigation
                        .active
                        .borrow()
                        .as_ref()
                        .map(|content| content.text.clone());
                    if let Some(text) = query_text {
                        text.update(cx, |_, cx| cx.notify());
                    }
                    if let Some(overlay) = &this.pane.table_overlay {
                        overlay.update(cx, |_, cx| cx.notify());
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(crate) fn refresh_link_preparation(&mut self, cx: &mut Context<Self>) {
        if let Some(editing) = &self.pane.editing {
            let snapshot = editing.input().read(cx).source_snapshot();
            let text = okilum_core::source_projection::revision::Text::from_identified_rope(
                snapshot.text.rope().clone(),
                snapshot.text.id(),
            );
            self.prepare_links(LinkSource::Editing(text, snapshot.stamp), cx);
        } else if let Some(original) = self.pane.link_original_source.clone() {
            let rendered = self
                .pane
                .link_rendered_source
                .clone()
                .unwrap_or_else(|| original.clone());
            self.prepare_links(LinkSource::Displayed(original, rendered), cx);
        } else {
            self.invalidate_links();
        }
    }
}
