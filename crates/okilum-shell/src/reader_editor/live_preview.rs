//! Opt-in presentation over the existing exact Reader editor and FileEditor.
use super::*;
use crate::source_presentation::{navigation_inventory as nav, CachedProvider, ProjectionColors};
use std::cell::Cell;

#[derive(Clone, PartialEq)]
struct Origin {
    reader: EntityId,
    root: PathBuf,
    reader_path: String,
    selected: String,
    file: PathBuf,
    input: EntityId,
    markdown: bool,
}
impl Origin {
    fn matches(&self, reader: &Reader, editing: &Editing, entity: EntityId) -> bool {
        self.reader == entity
            && self.root == reader.vault_root
            && self.reader_path == reader.pane.current_rel
            && self.selected == reader.selected_file()
            && self.file == editing.store.path()
            && self.input == editing.input.entity_id()
            && self.markdown == editing.markdown
    }
}
struct Job {
    input: nav::Input,
    request: nav::Request,
}
struct Flight {
    key: nav::RequestKey,
    busy: Rc<Cell<bool>>,
}
/// Constructed before first poll; cancellation settles only this physical job.
struct FlightGuard(Rc<Flight>);
impl FlightGuard {
    fn finish(&self) {
        self.0.busy.set(false);
    }
}
impl Drop for FlightGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

pub(super) struct LivePreview {
    pub enabled: bool,
    pub(super) restore_after_find: bool,
    origin: Origin,
    owner: nav::Owner,
    session: nav::Session,
    in_flight: Rc<Cell<bool>>,
    running: Option<Rc<Flight>>,
    task: Option<Task<()>>,
    queued: Option<Job>,
    // An interrupted request requires honest cold work after resume/refusal.
    needs_compute: bool,
    pub(super) accepted: Option<Arc<CachedProvider>>,
    /// The rendered block Esc returned to (#1642).
    pub(super) block_focus: Option<super::block_entry::BlockFocus>,
    /// The block F2 or Enter opened, and where the caret was (#1642).
    pub(super) opened_block: Option<super::block_entry::OpenedBlock>,
    colors: Cell<Option<ProjectionColors>>,
    agent_imports: Cell<bool>,
    code_font: std::cell::RefCell<SharedString>,
    syntax_theme: std::cell::RefCell<Option<Arc<gpui_component::highlighter::HighlightTheme>>>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    latency_subscriptions: Option<(Subscription, Subscription, Subscription, Subscription)>,
    #[cfg(any(test, feature = "reader-test-support"))]
    worker_reports: Vec<okilum_core::open_diagnostics::Report>,
}
impl LivePreview {
    pub(super) fn block_markdown(&self, source: &str) -> Option<SharedString> {
        self.accepted
            .as_ref()?
            .block_markdown(source)
            .map(Into::into)
    }

    /// The inline formula the caret is in, while Live Preview shows this
    /// note and the selection stays inside that formula (#1645).
    pub(super) fn formula_at(
        &self,
        input: &EditorState,
    ) -> Option<crate::source_presentation::FormulaAt> {
        if !self.enabled {
            return None;
        }
        let selection = input.selected_range();
        let formula = self
            .accepted
            .as_ref()?
            .formula_at(input.source_stamp(), input.cursor())?;
        (formula.range.start <= selection.start && selection.end <= formula.range.end)
            .then_some(formula)
    }

    /// The source ranges Live Preview draws as rendered blocks in `source`
    /// when nothing touches them (#1642). Empty before the first
    /// classification. Not for the typing path: it scans the block list.
    pub(super) fn rendered_blocks(&self, source: &SourceSnapshot) -> Vec<std::ops::Range<usize>> {
        self.accepted
            .as_ref()
            .map(|provider| provider.rendered_blocks(source))
            .unwrap_or_default()
    }

    pub(super) fn new(
        reader: &Reader,
        entity: EntityId,
        store: &FileEditor,
        input: &Entity<EditorState>,
        markdown: bool,
    ) -> Self {
        let owner = nav::Owner::new(input.entity_id());
        Self {
            enabled: false,
            restore_after_find: false,
            origin: Origin {
                reader: entity,
                root: reader.vault_root.clone(),
                reader_path: reader.pane.current_rel.clone(),
                selected: reader.selected_file().to_owned(),
                file: store.path().to_owned(),
                input: input.entity_id(),
                markdown,
            },
            session: nav::Session::new(owner.clone()),
            owner,
            in_flight: Rc::new(Cell::new(false)),
            running: None,
            task: None,
            queued: None,
            needs_compute: false,
            accepted: None,
            block_focus: None,
            opened_block: None,
            colors: Cell::new(None),
            agent_imports: Cell::new(false),
            code_font: Default::default(),
            syntax_theme: Default::default(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            latency_subscriptions: None,
            #[cfg(any(test, feature = "reader-test-support"))]
            worker_reports: Vec::new(),
        }
    }
    fn supersede(&mut self) {
        self.needs_compute |= self.in_flight.get() || self.queued.is_some();
        let _ = self.session.begin(None);
        self.queued = None;
    }
    pub(super) fn suspend(&mut self) {
        self.supersede();
        self.task = None; // Drop runs the pre-poll guard; the worker owns no UI state.
        self.running = None;
        self.in_flight = Rc::new(Cell::new(false));
        // Keep only the old immutable legacy display, never pending delivery rights.
    }
    fn owns(&self, flight: &Rc<Flight>) -> bool {
        self.running.as_ref().is_some_and(|f| Rc::ptr_eq(f, flight))
    }
}

#[cfg(any(test, feature = "reader-test-support"))]
impl LivePreview {
    #[cfg_attr(test, allow(dead_code))]
    pub(super) fn accepted_provider(&self) -> Option<Arc<CachedProvider>> {
        self.accepted.clone()
    }

    pub(super) fn pending_marker(&self) -> Option<Rc<Cell<bool>>> {
        self.running.as_ref().map(|flight| flight.busy.clone())
    }
    pub(super) fn completed_navigation_bytes(&self) -> Vec<u64> {
        self.worker_reports
            .iter()
            .map(|r| r.counts["link_parse_bytes"])
            .collect()
    }
    /// The note as Live Preview draws it with nothing revealed, once it is
    /// classified: a test's proof that some Markdown really is concealed.
    pub(super) fn concealed_text(&self) -> Option<String> {
        use okilum_shell_editor::projection::{ActiveSource, ProjectionProvider as _};
        let provider = self.accepted.as_ref()?;
        let display = provider.compose(provider.source(), &ActiveSource::default())?;
        Some(display.text().to_string())
    }
}

fn projection_colors(cx: &App) -> ProjectionColors {
    let palette = brand::palette(cx);
    ProjectionColors {
        // Same heading colours as the Reader, per level (#3147, #3153).
        headings: brand::reader_palette(cx).headings,
        link: palette.link,
        accent: palette.accent,
        muted: palette.text_muted,
        // The same decoration slots as the Reader (#3154); bold only when the
        // note font has its own bold face.
        decorations: crate::source_presentation::live_preview_decorations(
            brand::reader_palette(cx).decorations,
            &reader_fonts::note(cx),
            |font| cx.text_system().resolve_font(font),
        ),
    }
}

impl Reader {
    /// Opt-in, cross-platform diagnostics. Sampling reads state only: no notify/draw.
    /// `OKILUM_EDITOR_LAYOUT_DIAGNOSTICS=1` logs a sample every second. It and
    /// every Sprint build also log one `editor_frame_layout` line per laid-out
    /// keystroke or caret move: what the layout cost and how far the view
    /// moved (#1621), so a Feedback log carries the numbers.
    pub(super) fn start_editor_layout_diagnostics(
        &self,
        input: Entity<EditorState>,
        cx: &mut Context<Self>,
    ) {
        let samples = std::env::var("OKILUM_EDITOR_LAYOUT_DIAGNOSTICS").as_deref() == Ok("1");
        if !samples && !crate::reader_feedback::sprint::enabled() {
            return;
        }
        let Some(trace) = self
            .loading
            .as_ref()
            .and_then(|load| load.opts.diagnostics.clone())
        else {
            return;
        };
        input.update(cx, |input, _| input.enable_layout_diagnostics());
        cx.spawn(async move |reader, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep = reader.update(cx, |reader, cx| {
                    let Some(editing) = reader.pane.editing.as_ref().filter(|e| e.input == input) else {
                        return false;
                    };
                    let editor = input.read(cx);
                    let Some(counts) = editor.layout_diagnostics() else { return false; };
                    if !samples {
                        return true;
                    }
                    let scroll = editor.scroll_offset();
                    let bounds = editor.input_bounds();
                    trace.event("editor_layout_sample", serde_json::json!({
                        "document": editor.source_stamp().document,
                        "generation": editor.source_stamp().generation,
                        "presentation_epoch": editing.live_host.read(cx).presentation_epoch(),
                        "live": editing.live_preview.enabled,
                        "classification_in_flight": editing.live_preview.in_flight.get(),
                        "layout_calls": counts.layout_calls,
                        "metric_changes": counts.metric_changes,
                        "scroll": [f32::from(scroll.x), f32::from(scroll.y)],
                        "bounds": [f32::from(bounds.origin.x), f32::from(bounds.origin.y),
                            f32::from(bounds.size.width), f32::from(bounds.size.height)],
                        "caret": editor.cursor_layout().map(|(b, _)| [f32::from(b.origin.x),
                            f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height)]),
                    }));
                    true
                }).unwrap_or(false);
                if !keep { break; }
            }
        }).detach();
    }

    pub(super) fn refresh_live_preview_colors(&self, cx: &mut Context<Self>) {
        let Some(editing) = self
            .pane
            .editing
            .as_ref()
            .filter(|e| e.live_preview.enabled)
        else {
            return;
        };
        let colors = projection_colors(cx);
        let code_font = reader_fonts::code(cx);
        let syntax_theme = cx.theme().highlight_theme.clone();
        let agent_imports = self.agent_document_enabled(cx);
        if editing.live_preview.agent_imports.get() == agent_imports
            && editing.live_preview.colors.get() == Some(colors)
            && *editing.live_preview.code_font.borrow() == code_font
            && editing
                .live_preview
                .syntax_theme
                .borrow()
                .as_ref()
                .is_some_and(|old| Arc::ptr_eq(old, &syntax_theme))
        {
            return;
        }
        let Some(provider) = self.checked_live_provider(cx.entity_id(), cx) else {
            return;
        };
        // Publish presentation before notifying the input: the resulting render
        // observes it and cannot reinstall the same provider recursively.
        editing.live_preview.colors.set(Some(colors));
        editing.live_preview.agent_imports.set(agent_imports);
        *editing.live_preview.code_font.borrow_mut() = code_font.clone();
        *editing.live_preview.syntax_theme.borrow_mut() = Some(syntax_theme.clone());
        let provider = provider.with_document_syntax(
            colors,
            code_font.to_string(),
            syntax_theme,
            agent_imports,
        );
        editing.live_host.update(cx, |host, cx| {
            host.set_projection_provider(Some(provider), cx)
        });
    }

    pub(crate) fn render_live_preview_control(
        &self,
        labels: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(editing) = &self.pane.editing else {
            return div().into_any_element();
        };
        let oversize =
            editing.input.read(cx).text().len() > okilum_core::source_classifier::MAX_BYTES;
        let limited = oversize
            || editing
                .live_preview
                .accepted
                .as_ref()
                .is_some_and(|p| p.limited());
        let live = editing.live_preview.enabled;
        // One control switches to the other editor mode (#992); the current
        // mode is what the page shows, so it needs no selected segment.
        let button = if live {
            Button::new("reader-source")
                .icon(Icon::default().path("icons/code-xml.svg"))
                .when(labels, |button| button.label("Source"))
                .accessibility_label("Source")
                .tooltip(if limited {
                    "Live Preview uses Source for this note. Switch to Source"
                } else {
                    "Switch to Source"
                })
                .debug_selector(|| "reader-source".into())
                .on_click(
                    cx.listener(|this, _, window, cx| this.set_live_preview(false, window, cx)),
                )
        } else {
            Button::new("reader-live-preview")
                .icon(IconName::Eye)
                .when(labels, |button| button.label("Live Preview"))
                .accessibility_label("Live Preview")
                .tooltip(reader_shortcuts::hint(
                    if limited {
                        "Live Preview uses Source for this note"
                    } else {
                        "Live Preview"
                    },
                    &OpenLivePreview,
                    cx,
                ))
                .debug_selector(|| "reader-live-preview".into())
                .on_click(
                    cx.listener(|this, _, window, cx| this.set_live_preview(true, window, cx)),
                )
        };
        button
            .ghost()
            .small()
            .h(px(28.))
            .when(!labels, |b| b.w(px(28.)))
            .into_any_element()
    }

    pub(crate) fn set_live_preview(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        self.install_editor_latency_diagnostics(
            std::env::var("OKILUM_EDITOR_LATENCY_DIAGNOSTICS").as_deref() == Ok("1"),
            window,
            cx,
        );
        if let Some(editing) = &mut self.pane.editing {
            editing.live_preview.restore_after_find = false;
            if editing.live_preview.enabled != enabled {
                self.toggle_live_preview(window, cx);
            }
        }
    }

    pub(crate) fn toggle_live_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane.editing.as_ref().is_some_and(|editing| {
            editing
                .table_grid
                .update(cx, |grid, cx| grid.retain_pending_cells(cx))
        }) {
            return;
        }
        if self.pane.file_preview.is_some() {
            return;
        }
        let colors = projection_colors(cx);
        let Some(editing) = &mut self.pane.editing else {
            return;
        };
        editing.live_preview.restore_after_find = false;
        // Both editors share one focus handle, so no blur tells them.
        editing.end_composition(window, cx);
        editing.live_preview.colors.set(Some(colors));
        editing.live_preview.enabled = !editing.live_preview.enabled;
        let input = editing.input.clone();
        let enabled = editing.live_preview.enabled;
        let held = if enabled {
            self.checked_live_provider(cx.entity_id(), cx)
        } else {
            None
        };
        input.update(cx, |input, cx| {
            // Native search operates on source offsets and suppresses projection.
            // Close it before adopting Live Preview; Find returns to Source.
            if enabled {
                input.close_search(cx);
            }
            input.set_searchable(!enabled, cx);
        });
        let agent_imports = self.agent_document_enabled(cx);
        if let Some(editing) = &self.pane.editing {
            editing.live_preview.agent_imports.set(agent_imports);
        }
        let provider = if enabled {
            held.map(|p| {
                p.with_document_syntax(
                    colors,
                    reader_fonts::code(cx).to_string(),
                    cx.theme().highlight_theme.clone(),
                    agent_imports,
                )
            })
        } else {
            None
        };
        // None retains the native exact-source/grapheme opt-in from ExactSource.
        // Neither mode replaces the buffer or touches its undo transaction chain.
        // Native LSP overlays require raw editor coordinates and deliberately
        // disable projection. Source owns that hover provider; rendered Live
        // blocks keep their own target-bound tooltips. Language marks already
        // keep Live on raw coordinates, so marked terms hover there too.
        let live_host = self.pane.editing.as_ref().unwrap().live_host.clone();
        let source_hover = (!enabled || self.agent_language_marked(cx))
            .then(|| reader_image_actions::source_hover(cx.entity().downgrade()));
        input.update(cx, |input, cx| {
            input.clear_hover_state(cx);
            input.lsp_mut().hover_provider = source_hover;
        });
        live_host.update(cx, |host, cx| {
            host.forget_reveal();
            host.set_projection_provider(provider, cx);
        });
        self.schedule_live_preview(cx);
        if enabled {
            live_host.focus_handle(cx).focus(window, cx);
        } else {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// Whether the open editor shows agent language marks (#1593).
    fn agent_language_marked(&self, cx: &App) -> bool {
        self.agent_language_marks.as_ref().is_some_and(|marks| {
            self.pane
                .editing
                .as_ref()
                .is_some_and(|editing| editing.input.entity_id() == marks.input)
                && !marks.collection.get_ranges(cx).is_empty()
        })
    }

    /// Editor decorations have no projected mapping, so language marks turn
    /// Live projection off and Live shows raw source coordinates. There the
    /// Source hover maps offsets exactly and shows a marked term's Latin form
    /// (#2953); without marks Live keeps projection and no native hover.
    pub(crate) fn sync_live_language_hover(&self, cx: &mut Context<Self>) {
        let Some(editing) = self
            .pane
            .editing
            .as_ref()
            .filter(|e| e.live_preview.enabled)
        else {
            return;
        };
        let hover = self
            .agent_language_marked(cx)
            .then(|| reader_image_actions::source_hover(cx.entity().downgrade()));
        editing.input.update(cx, |input, cx| {
            if input.lsp().hover_provider.is_some() != hover.is_some() {
                input.clear_hover_state(cx);
                input.lsp_mut().hover_provider = hover;
            }
        });
    }

    fn live_input(&self, entity: EntityId, cx: &App) -> Option<nav::Input> {
        let editing = self.pane.editing.as_ref()?;
        let state = &editing.live_preview;
        if !state.enabled || self.move_applying || !state.origin.matches(self, editing, entity) {
            return None;
        }
        let editor = editing.input.read(cx);
        if editor.text().len() > okilum_core::source_classifier::MAX_BYTES {
            return None;
        }
        // Observe actual snapshot construction through the existing public recorder.
        #[cfg(any(test, feature = "reader-test-support"))]
        let _snapshot_work = okilum_core::open_diagnostics::phase("reader_projection_snapshot");
        Some(nav::Input {
            binding: nav::Binding {
                owner: state.owner.clone(),
                workspace: serde_json::json!({
                    "reader_root": self.vault_root.as_os_str().as_encoded_bytes(),
                    "file": editing.store.path().as_os_str().as_encoded_bytes(),
                    "markdown": editing.markdown,
                }),
                path: self.selected_file().to_owned(),
            },
            source: editor.source_snapshot(),
        })
    }
    fn checked_live_provider(&self, entity: EntityId, cx: &App) -> Option<Arc<CachedProvider>> {
        if self.move_applying {
            return None;
        }
        let state = &self.pane.editing.as_ref()?.live_preview;
        let provider = state.accepted.as_ref()?;
        let live = self.live_input(entity, cx)?;
        (provider.source().stamp == live.source.stamp && provider.source().text == live.source.text)
            .then(|| provider.clone())
    }
    /// Called only after the real move callback has synchronized paths and text.
    pub(super) fn resume_live_preview(&mut self, cx: &mut Context<Self>) {
        if self.move_applying {
            return;
        }
        if self
            .pane
            .editing
            .as_ref()
            .is_some_and(|e| e.store.text() == e.input.read(cx).value().as_ref())
        {
            self.schedule_live_preview(cx);
        }
    }
    pub(super) fn schedule_live_preview(&mut self, cx: &mut Context<Self>) {
        // Refused inputs supersede below without copying the native buffer.
        let live = self.live_input(cx.entity_id(), cx);
        let Some(editing) = &mut self.pane.editing else {
            return;
        };
        let state = &mut editing.live_preview;
        // An identical already queued/running request is not a new attempt.
        if let Some(input) = &live {
            if state
                .queued
                .as_ref()
                .is_some_and(|j| state.session.is_pending(&j.request.key(), Some(input)))
                || state
                    .running
                    .as_ref()
                    .is_some_and(|f| state.session.is_pending(&f.key, Some(input)) && f.busy.get())
            {
                return;
            }
        }
        let held = live.as_ref().is_some_and(|i| {
            !state.needs_compute
                && state.accepted.as_ref().is_some_and(|p| {
                    p.source().stamp == i.source.stamp && p.source().text == i.source.text
                })
        });
        if held {
            // Same-snapshot legacy display reuse is NOT new NavSession adoption.
            let _ = state.session.begin(None);
            state.queued = None;
            return;
        }
        let interrupted = state.in_flight.get() || state.queued.is_some();
        let request = state.session.begin(live.clone()).ok(); // BEFORE every refusal/busy return.
        state.queued = None;
        let Some((input, request)) = live.zip(request) else {
            state.needs_compute |= interrupted;
            if editing.input.read(cx).text().len() > okilum_core::source_classifier::MAX_BYTES {
                state.accepted = None;
                editing
                    .live_host
                    .update(cx, |host, cx| host.set_projection_provider(None, cx));
            }
            return;
        };
        // Valid edits keep the installed legacy remap/raw-tail presentation.
        state.queued = Some(Job { input, request });
        self.start_live_preview(cx);
    }
    fn start_live_preview(&mut self, cx: &mut Context<Self>) {
        if self.move_applying {
            return;
        }
        let live = self.live_input(cx.entity_id(), cx);
        let Some(editing) = &mut self.pane.editing else {
            return;
        };
        let state = &mut editing.live_preview;
        if state.in_flight.get() {
            return;
        }
        if let Some(task) = state.task.take() {
            task.detach();
        }
        state.running = None;
        let Some(job) = state.queued.take() else {
            return;
        };
        let key = job.request.key();
        if !state.enabled || !state.session.is_pending(&key, live.as_ref()) {
            self.schedule_live_preview(cx);
            return;
        }
        let input = editing.input.clone();
        let flight = Rc::new(Flight {
            key,
            busy: Rc::new(Cell::new(true)),
        });
        let previous = state.accepted.clone();
        let guard = FlightGuard(flight.clone());
        state.in_flight = flight.busy.clone();
        state.running = Some(flight.clone());
        state.task = Some(cx.spawn(async move |this, cx| {
            let Job {
                input: source,
                request,
            } = job;
            let produced = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(any(test, feature = "reader-test-support"))]
                    {
                        okilum_core::open_diagnostics::capture(|| {
                            CachedProvider::classify_navigation_reusing(
                                request,
                                source,
                                previous.as_deref(),
                            )
                        })
                    }
                    #[cfg(not(any(test, feature = "reader-test-support")))]
                    {
                        CachedProvider::classify_navigation_reusing(
                            request,
                            source,
                            previous.as_deref(),
                        )
                    }
                })
                .await;
            #[cfg(any(test, feature = "reader-test-support"))]
            let (produced, report) = produced;
            guard.finish();
            let _ = this.update(cx, |this, cx| {
                let live = this.live_input(cx.entity_id(), cx);
                let colors = projection_colors(cx);
                let parked = this.move_applying;
                let agent_imports = this.agent_document_enabled(cx);
                let Some(editing) = &mut this.pane.editing else {
                    return;
                };
                let state = &mut editing.live_preview;
                if !state.owns(&flight) {
                    return;
                }
                if let Some(task) = state.task.take() {
                    task.detach();
                }
                state.running = None;
                #[cfg(any(test, feature = "reader-test-support"))]
                state.worker_reports.push(report);
                // Obsolete work never enters destructive adopt or clears a new queue.
                if !parked
                    && state.enabled
                    && editing.input == input
                    && state.session.is_pending(&flight.key, live.as_ref())
                {
                    match (produced, live) {
                        (Ok((provider, completion)), Some(live)) => {
                            if state.session.adopt(completion, Some(&live)).is_ok() {
                                let provider = Arc::new(provider);
                                state.accepted = Some(provider.clone());
                                state.needs_compute = false;
                                state.colors.set(Some(colors));
                                state.agent_imports.set(agent_imports);
                                *state.syntax_theme.borrow_mut() =
                                    Some(cx.theme().highlight_theme.clone());
                                editing.live_host.update(cx, |host, cx| {
                                    host.set_projection_provider(
                                        Some(provider.with_document_syntax(
                                            colors,
                                            reader_fonts::code(cx).to_string(),
                                            cx.theme().highlight_theme.clone(),
                                            agent_imports,
                                        )),
                                        cx,
                                    )
                                });
                            }
                        }
                        _ => state.supersede(),
                    }
                }
                this.start_live_preview(cx);
            });
        }));
    }
}

// Linux & macOS. Matches Python's time.monotonic_ns() (CLOCK_MONOTONIC on Linux,
// CLOCK_UPTIME_RAW / mach_absolute_time on macOS); diagnostic writer latency and
// wall-clock adjustments are excluded from the samples.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn latency_now_ns() -> u64 {
    #[cfg(target_os = "linux")]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
    #[cfg(target_os = "macos")]
    const CLOCK: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime initializes the correctly sized writable timespec.
    let result = unsafe { libc::clock_gettime(CLOCK, time.as_mut_ptr()) };
    assert_eq!(result, 0, "editor diagnostic monotonic clock failed");
    // SAFETY: successful clock_gettime initialized time.
    let time = unsafe { time.assume_init() };
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

/// The last traced (source stamp, presentation epoch, limited) identity.
#[cfg(any(target_os = "linux", target_os = "macos"))]
type LastClassification =
    Rc<Cell<Option<(okilum_shell_editor::projection::SourceStamp, u64, bool)>>>;

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Reader {
    fn install_editor_latency_diagnostics(
        &mut self,
        requested: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !requested {
            return;
        }
        let Some(trace) = self
            .loading
            .as_ref()
            .and_then(|l| l.opts.diagnostics.clone())
        else {
            return;
        };
        let Some(editing) = &mut self.pane.editing else {
            return;
        };
        if editing.live_preview.latency_subscriptions.is_some() {
            return;
        }
        let input = editing.input.clone();
        let live_host = editing.live_host.clone();
        // GPUI's interceptor runs at application key dispatch, before key
        // bindings, focused-editor actions and default text insertion. Observe
        // only: never stop propagation, notify or request an extra frame.
        let key_received = Rc::new(Cell::new(None));
        let key_seen = key_received.clone();
        let key_input = input.clone();
        let live_host_observed = live_host.clone();
        let key_host = live_host;
        let handle = window.window_handle();
        let key = cx.intercept_keystrokes(move |_, event_window, app| {
            let received_ns = latency_now_ns();
            if event_window.window_handle() != handle {
                return;
            }
            let editor = key_input.read(app);
            if editor.focus_handle(app).is_focused(event_window)
                || key_host.focus_handle(app).is_focused(event_window)
            {
                key_seen.set(Some((editor.source_stamp(), received_ns)));
            } else {
                key_seen.set(None);
            }
        });
        let edit_trace = trace.clone();
        let changed = cx.subscribe_in(
            &input,
            window,
            move |this, input, event: &gpui_component::input::InputEvent, window, cx| {
                if !matches!(event, gpui_component::input::InputEvent::Change) {
                    return;
                }
                let event = &SourceMutation {
                    stamp: input.read(cx).source_stamp(),
                    reason: okilum_shell_editor::projection::SourceMutationReason::Edit,
                };
                let mutation_ns = latency_now_ns();
                // One event can yield one measured mutation. Programmatic/IME
                // changes without a matching preceding key stay unmeasured.
                let key_ns = key_received
                    .take()
                    .filter(|(before, received)| {
                        before.document == event.stamp.document
                            && before.generation.checked_add(1) == Some(event.stamp.generation)
                            && *received <= mutation_ns
                            && mutation_ns - *received <= 1_000_000_000
                    })
                    .map_or(0, |(_, received)| received);
                this.trace_editor_latency_frame(
                    input.clone(),
                    event.stamp,
                    "edit",
                    mutation_ns,
                    key_ns,
                    edit_trace.clone(),
                    window,
                    cx,
                );
            },
        );
        // Classification finishes on a background task and only updates the
        // Live Preview host (#4016): observe the host as well as the input,
        // so the full frame is traced without a later source notification.
        let last = Rc::new(Cell::new(None));
        let classified = {
            let (last, trace) = (last.clone(), trace.clone());
            cx.observe_in(&input, window, move |this, input, window, cx| {
                this.trace_live_classification(input, &last, &trace, window, cx);
            })
        };
        let hosted = {
            let (input, trace) = (input.clone(), trace.clone());
            cx.observe_in(&live_host_observed, window, move |this, _, window, cx| {
                this.trace_live_classification(input.clone(), &last, &trace, window, cx);
            })
        };
        editing.live_preview.latency_subscriptions = Some((changed, classified, hosted, key));
        let stamp = input.read(cx).source_stamp();
        self.trace_editor_latency_frame(input, stamp, "open", 0, 0, trace, window, cx);
    }

    /// Traces `live_preview_accepted`/`_limited` and the full `live` frame once
    /// per (source stamp, presentation epoch, limited) identity.
    fn trace_live_classification(
        &self,
        input: Entity<EditorState>,
        last: &LastClassification,
        trace: &reader_diagnostics::Trace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = self.pane.editing.as_ref().filter(|e| e.input == input) else {
            return;
        };
        if !editing.live_preview.enabled {
            return;
        }
        let editor = input.read(cx);
        let stamp = editor.source_stamp();
        let oversize = editor.text().len() > okilum_core::source_classifier::MAX_BYTES;
        let accepted = editing
            .live_preview
            .accepted
            .as_ref()
            .filter(|provider| provider.source().stamp == stamp);
        if !oversize && accepted.is_none() {
            return;
        }
        let limited = oversize || accepted.is_some_and(|provider| provider.limited());
        let epoch = editing.live_host.read(cx).presentation_epoch();
        let identity = (stamp, epoch, limited);
        if last.replace(Some(identity)) == Some(identity) {
            return;
        }
        trace.event(
            if limited {
                "live_preview_limited"
            } else {
                "live_preview_accepted"
            },
            serde_json::json!({"document": stamp.document, "generation": stamp.generation,
                "presentation_epoch": epoch, "limited": limited,
                "monotonic_ns": latency_now_ns()}),
        );
        if !limited {
            self.trace_editor_latency_frame(
                input.clone(),
                stamp,
                "live",
                0,
                0,
                trace.clone(),
                window,
                cx,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_editor_latency_frame(
        &self,
        input: Entity<EditorState>,
        stamp: okilum_shell_editor::projection::SourceStamp,
        purpose: &'static str,
        mutation_ns: u64,
        key_ns: u64,
        trace: reader_diagnostics::Trace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // GPUI invokes next-frame callbacks BEFORE draw/present. The nested
        // callback is after that draw/present returned, before a later frame.
        // This is a conservative software post-frame boundary, never scanout.
        cx.on_next_frame(window, move |_, window, cx| {
            // Phase stamps for the breakdown (#3564): the frame that carries
            // the change starts now; a foreground task queued here first runs
            // once that frame's draw/present has returned to the event loop.
            let frame_ns = latency_now_ns();
            let presented = Rc::new(Cell::new(0));
            let presented_at = presented.clone();
            cx.spawn(async move |_, _| presented_at.set(latency_now_ns()))
                .detach();
            cx.on_next_frame(window, move |this, _, cx| {
                let matching = this.pane.editing.as_ref().filter(|e| e.input == input);
                let editor = input.read(cx);
                let current = editor.source_stamp();
                let live = matching.is_some_and(|e| e.live_preview.enabled);
                let limited = matching
                    .and_then(|e| e.live_preview.accepted.as_ref())
                    .is_none_or(|p| p.limited());
                let outcome = if matching.is_none() || current != stamp {
                    "superseded"
                } else if matching.is_some_and(|e| e.live_preview.enabled && e.markdown) {
                    if matching
                        .and_then(|e| e.live_host.read(cx).caret_bounds(cx))
                        .is_some()
                    {
                        "painted"
                    } else {
                        "unpainted"
                    }
                } else if editor
                    .range_to_bounds(&(editor.cursor()..editor.cursor()))
                    .is_some()
                {
                    "painted"
                } else {
                    "unpainted"
                };
                let epoch = this
                    .pane
                    .editing
                    .as_ref()
                    .map(|e| e.live_host.read(cx).presentation_epoch())
                    .unwrap_or(0);
                trace.event("editor_latency_frame", serde_json::json!({
                    "purpose": purpose, "outcome": outcome,
                    "document": stamp.document, "generation": stamp.generation,
                    "current_document": current.document, "current_generation": current.generation,
                    "presentation_epoch": epoch,
                    "mutation_ns": mutation_ns, "key_received_ns": key_ns,
                    "key_boundary": "gpui-before-key-bindings-and-text-input",
                    "monotonic_ns": latency_now_ns(),
                    "frame_start_ns": frame_ns, "presented_ns": presented.get(),
                    "live": live, "limited": limited,
                }));
            });
        });
    }
}

#[cfg(all(feature = "reader-test-support", not(test)))]
impl Reader {
    pub(crate) fn live_preview_projection_colors(cx: &App) -> ProjectionColors {
        projection_colors(cx)
    }

    pub(crate) fn live_preview_take_source_work_bytes() -> usize {
        super::block_entry::take_source_work_bytes()
    }

    pub(crate) fn live_preview_ime_settle() -> std::time::Duration {
        super::ime_guard::IME_SETTLE
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn live_preview_has_latency_subscriptions(&self) -> bool {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .latency_subscriptions
            .is_some()
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn live_preview_install_latency_diagnostics(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.install_editor_latency_diagnostics(enabled, window, cx);
    }

    pub(crate) fn live_preview_accepted_provider(&self) -> Option<Arc<CachedProvider>> {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .accepted
            .clone()
    }

    pub(crate) fn live_preview_code_font(&self) -> SharedString {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .code_font
            .borrow()
            .clone()
    }

    pub(crate) fn live_preview_syntax_theme(
        &self,
    ) -> Option<Arc<gpui_component::highlighter::HighlightTheme>> {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .syntax_theme
            .borrow()
            .clone()
    }

    pub(crate) fn live_preview_colors(&self) -> Option<ProjectionColors> {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .colors
            .get()
    }

    pub(crate) fn live_preview_rendered_blocks(
        &self,
        source: &SourceSnapshot,
    ) -> Vec<std::ops::Range<usize>> {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .rendered_blocks(source)
    }

    pub(crate) fn live_preview_concealed_text(&self) -> Option<String> {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .concealed_text()
    }

    pub(crate) fn live_preview_in_flight(&self) -> bool {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .in_flight
            .get()
    }

    pub(crate) fn live_preview_queued(&self) -> bool {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .queued
            .is_some()
    }

    pub(crate) fn live_preview_running_is_some(&self) -> bool {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .running
            .is_some()
    }

    pub(crate) fn live_preview_pending_marker(&self) -> Option<Rc<Cell<bool>>> {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .pending_marker()
    }

    pub(crate) fn live_preview_completed_navigation_bytes(&self) -> Vec<u64> {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .completed_navigation_bytes()
    }

    pub(crate) fn live_preview_editing_input(&self) -> Entity<EditorState> {
        self.pane.editing.as_ref().expect("editing").input.clone()
    }

    pub(crate) fn live_preview_editing_store_dirty(&self) -> bool {
        self.pane.editing.as_ref().expect("editing").store.dirty()
    }

    pub(crate) fn live_preview_editing_store_path(&self) -> PathBuf {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .store
            .path()
            .to_path_buf()
    }

    pub(crate) fn live_preview_editing_conflict_detected(&self) -> bool {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .conflict_detected
    }

    pub(crate) fn live_preview_editing_refresh_deferred(&self) -> bool {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .refresh_deferred
    }

    pub(crate) fn live_preview_worker_reports(&self) -> &[okilum_core::open_diagnostics::Report] {
        &self
            .pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .worker_reports
    }

    pub(crate) fn live_preview_checked_origin_provider(
        &self,
        cx: &App,
    ) -> Option<Arc<CachedProvider>> {
        let origin = self
            .pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .origin
            .reader;
        self.checked_live_provider(origin, cx)
    }

    pub(crate) fn live_preview_checked_self_provider(
        &self,
        entity: EntityId,
        cx: &App,
    ) -> Option<Arc<CachedProvider>> {
        self.checked_live_provider(entity, cx)
    }

    pub(crate) fn live_preview_input(&self, entity: EntityId, cx: &App) -> Option<nav::Input> {
        self.live_input(entity, cx)
    }

    pub(crate) fn live_preview_owner(&self) -> nav::Owner {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .owner
            .clone()
    }

    pub(crate) fn live_preview_running_key(&self) -> Option<nav::RequestKey> {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .running
            .as_ref()
            .map(|flight| flight.key.clone())
    }

    pub(crate) fn live_preview_is_pending(
        &self,
        key: &nav::RequestKey,
        live: Option<&nav::Input>,
    ) -> bool {
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .live_preview
            .session
            .is_pending(key, live)
    }

    pub(crate) fn live_preview_session_current_is_none(
        &mut self,
        live: Option<&nav::Input>,
    ) -> bool {
        self.pane
            .editing
            .as_mut()
            .expect("editing")
            .live_preview
            .session
            .current(live)
            .is_none()
    }

    pub(crate) fn live_preview_valid_block_focus(
        &self,
        cx: &App,
    ) -> Option<(std::ops::Range<usize>, usize)> {
        self.valid_block_focus(cx)
            .map(|focus| (focus.block, focus.caret))
    }

    pub(crate) fn live_preview_enter_focused_block(
        &mut self,
        secondary: bool,
        shift: bool,
        cx: &mut Context<Self>,
    ) {
        self.enter_focused_block(&gpui_component::input::Enter { secondary, shift }, cx);
    }

    pub(crate) fn live_preview_close_rendered_block(&mut self, cx: &mut Context<Self>) -> bool {
        self.close_rendered_block(cx)
    }

    pub(crate) fn live_preview_set_enabled(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_live_preview(enabled, window, cx);
    }

    pub(crate) fn live_preview_toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_live_preview(window, cx);
    }

    pub(crate) fn live_preview_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_live_preview(window, cx);
    }

    pub(crate) fn live_preview_schedule(&mut self, cx: &mut Context<Self>) {
        self.schedule_live_preview(cx);
    }

    pub(crate) fn live_preview_open_source_find(&mut self, cx: &mut Context<Self>) {
        self.open_source_find(cx);
    }

    pub(crate) fn live_preview_place_editor_at_reader_block(
        &mut self,
        block: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.pane.editing.as_ref().expect("editing").input.clone();
        let canonical = self.pane.note_canonical_source.clone().unwrap();
        let source = self.pane.note_source.clone();
        self.place_editor_at_reader(input, (block, canonical, source), window, cx);
    }

    pub(crate) fn live_preview_trigger_autosave(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let (id, epoch) = {
            let e = self.pane.editing.as_ref().expect("editing");
            (e.input.entity_id(), e.recovery_epoch)
        };
        self.autosave(id, epoch, window, cx);
        self.pane
            .editing
            .as_ref()
            .expect("editing")
            .autosaving
            .as_ref()
            .map(|text| str::to_owned(text))
    }
}
