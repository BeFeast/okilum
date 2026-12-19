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
    #[cfg(test)]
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
            #[cfg(test)]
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

#[cfg(test)]
impl LivePreview {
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
        #[cfg(test)]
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
                    #[cfg(test)]
                    {
                        okilum_core::open_diagnostics::capture(|| {
                            CachedProvider::classify_navigation_reusing(
                                request,
                                source,
                                previous.as_deref(),
                            )
                        })
                    }
                    #[cfg(not(test))]
                    {
                        CachedProvider::classify_navigation_reusing(
                            request,
                            source,
                            previous.as_deref(),
                        )
                    }
                })
                .await;
            #[cfg(test)]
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
                #[cfg(test)]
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

#[cfg(test)]
mod tests {
    #[gpui::test]
    fn issue3147_live_preview_headings_use_the_reader_heading_colour(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            for mode in [
                gpui_component::ThemeMode::Light,
                gpui_component::ThemeMode::Dark,
            ] {
                Theme::change(mode, None, cx);
                brand::apply_theme(cx);
                let heading = brand::reader_palette(cx).heading;
                assert_ne!(heading, brand::palette(cx).text, "headings are coloured");
                let colors = projection_colors(cx);
                assert!((1..=6).all(|level| colors.heading(level) == heading));
            }
        });
    }

    #[gpui::test]
    fn issue3153_live_preview_heading_levels_match_the_reader(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            cx.set_global(brand::ThemeChoice(brand::ThemeId::Obsidianite));
            for mode in [
                gpui_component::ThemeMode::Light,
                gpui_component::ThemeMode::Dark,
            ] {
                Theme::change(mode, None, cx);
                brand::apply_theme(cx);
                // The Reader takes the same palette (brand.rs
                // selected_theme_drives_palette_and_native_tokens).
                let reader = brand::reader_palette(cx).headings;
                let colors = projection_colors(cx);
                for level in 1..=6u8 {
                    assert_eq!(
                        colors.heading(level),
                        reader[usize::from(level) - 1],
                        "H{level}"
                    );
                }
                assert_ne!(
                    colors.heading(1),
                    colors.heading(2),
                    "Obsidianite H1 differs"
                );
            }
        });
    }

    #[test]
    fn latency_fence_fixture_forces_raw_tail_after_local_remap_refuses() {
        use okilum_core::{
            source_classifier::{classify, RetainedPresentation},
            source_projection::Snapshot,
        };
        let source = include_str!("../../../../scripts/perf/editor/raw-tail-60k.md");
        assert_eq!(source.len(), 60 * 1024);
        let original = Snapshot::new("raw-tail-latency", 1, source);
        let retained = RetainedPresentation::new(&classify(&original));
        let edited = Snapshot::new("raw-tail-latency", 2, format!("{source}\n"));
        assert!(
            retained.remap(&edited).is_none(),
            "the latency workload must exercise the fallback, not a local remap"
        );
        assert!(
            retained.remap_raw_tail(&edited).is_some(),
            "Enter at EOF inside this unclosed fence must run remap_raw_tail"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[gpui::test]
    fn latency_diagnostics_require_opt_in_and_trace(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let vault = fixture.path().join("notes");
        let state = fixture.path().join("state");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(vault.join("Note.md"), "# Note\n\nBody\n").unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            reader_ui_state::install(&state, cx);
            cx.set_global(reader_history::TestSessionDirectory(
                fixture.path().join("history"),
            ));
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(vault.clone()),
                        note: Some("Note.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |reader, window, cx| {
            reader.toggle_source(window, cx);
            reader.loading.as_mut().unwrap().opts.diagnostics = None;
            reader.install_editor_latency_diagnostics(true, window, cx);
            assert!(reader
                .pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .latency_subscriptions
                .is_none());
            reader.loading.as_mut().unwrap().opts.diagnostics = Some(
                reader_diagnostics::Trace::new(Some(state.clone()), Some(vault.clone())),
            );
            reader.install_editor_latency_diagnostics(false, window, cx);
            assert!(reader
                .pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .latency_subscriptions
                .is_none());
        });
        visual.simulate_keystrokes("x");
        visual.run_until_parked();
        assert!(
            !std::fs::read_to_string(state.join("reader-diagnostic.log"))
                .unwrap_or_default()
                .contains("editor_latency_frame")
        );
        reader.update_in(visual, |reader, window, cx| {
            reader.install_editor_latency_diagnostics(true, window, cx);
            assert!(reader
                .pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .latency_subscriptions
                .is_some());
        });
        visual.simulate_keystrokes("y");
        visual.run_until_parked();
        for _ in 0..2 {
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
        // Diagnostics are asynchronous; wait only for the writer, outside the
        // measured path. A positive control proves the disabled assertion above.
        let log = state.join("reader-diagnostic.log");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let events: Vec<serde_json::Value> = std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
            if events.iter().any(|event| {
                event["phase"] == "editor_latency_frame"
                    && event["details"]["purpose"] == "edit"
                    && event["details"]["outcome"] == "painted"
            }) {
                let measured = events
                    .iter()
                    .find(|event| {
                        event["phase"] == "editor_latency_frame"
                            && event["details"]["purpose"] == "edit"
                            && event["details"]["outcome"] == "painted"
                    })
                    .unwrap();
                let key_ns = measured["details"]["key_received_ns"].as_u64().unwrap();
                let mutation_ns = measured["details"]["mutation_ns"].as_u64().unwrap();
                assert!(
                    key_ns > 0 && key_ns <= mutation_ns,
                    "the app key-dispatch positive control must precede mutation"
                );
                // #3564 phase stamps: the carrying frame starts after the
                // mutation and before the post-frame endpoint.
                let frame_ns = measured["details"]["frame_start_ns"].as_u64().unwrap();
                let end_ns = measured["details"]["monotonic_ns"].as_u64().unwrap();
                assert!(mutation_ns <= frame_ns && frame_ns <= end_ns);
                let presented_ns = measured["details"]["presented_ns"].as_u64().unwrap();
                assert!(presented_ns == 0 || (frame_ns..=end_ns).contains(&presented_ns));
                assert!(
                    events
                        .iter()
                        .any(|event| event["phase"] == "editor_latency_frame"
                            && event["details"]["outcome"] == "superseded"),
                    "the older open generation must not become a latency sample"
                );
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "enabled frame event missing"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// #4016: the perf probe waits for a painted `live` frame once Live
    /// Preview has classified the note. Classification finishes on a
    /// background task and only updates the host, so the trace must not
    /// depend on the source input being notified again afterwards.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[gpui::test]
    fn latency_live_frame_follows_background_classification(cx: &mut TestAppContext) {
        let fixture = tempfile::tempdir().unwrap();
        let vault = fixture.path().join("notes");
        let state = fixture.path().join("state");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(
            vault.join("Note.md"),
            "# Note\n\nBody with **bold** and `code`.\n\n- item\n",
        )
        .unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            reader_ui_state::install(&state, cx);
            cx.set_global(reader_history::TestSessionDirectory(
                fixture.path().join("history"),
            ));
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(vault.clone()),
                        note: Some("Note.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        // As at a Live Preview launch: diagnostics are installed while the
        // classification is still pending (the positive control below).
        reader.update_in(visual, |reader, window, cx| {
            reader.toggle_source(window, cx);
            reader.set_live_preview(true, window, cx);
            reader.loading.as_mut().unwrap().opts.diagnostics = Some(
                reader_diagnostics::Trace::new(Some(state.clone()), Some(vault.clone())),
            );
            let editing = reader.pane.editing.as_ref().unwrap();
            assert!(editing.live_preview.enabled);
            assert!(
                editing.live_preview.accepted.is_none(),
                "positive control: classification is still pending at install"
            );
            reader.install_editor_latency_diagnostics(true, window, cx);
        });
        for _ in 0..3 {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
        reader.read_with(visual, |reader, _| {
            let accepted = reader
                .pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .accepted
                .as_ref();
            assert!(
                accepted.is_some_and(|provider| !provider.limited()),
                "positive control: the small note was classified in full"
            );
        });
        let log = state.join("reader-diagnostic.log");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let events: Vec<serde_json::Value> = std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
            let frame = |purpose: &str| {
                events.iter().find(|event| {
                    event["phase"] == "editor_latency_frame"
                        && event["details"]["purpose"] == purpose
                })
            };
            if let (Some(open), Some(live)) = (frame("open"), frame("live")) {
                assert_eq!(open["details"]["live"], true, "{open}");
                assert_eq!(live["details"]["outcome"], "painted", "{live}");
                assert_eq!(live["details"]["live"], true, "{live}");
                assert_eq!(live["details"]["limited"], false, "{live}");
                assert!(
                    events
                        .iter()
                        .any(|event| event["phase"] == "live_preview_accepted"),
                    "the accepted classification is traced"
                );
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no full Live Preview frame after classification: {:?}",
                events
                    .iter()
                    .filter(|event| event["phase"] == "editor_latency_frame"
                        || event["phase"]
                            .as_str()
                            .is_some_and(|p| p.starts_with("live_preview")))
                    .collect::<Vec<_>>()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(unix)]
    #[gpui::test]
    fn mode_segments_follow_labels_preference_and_switch_editor_presentation(
        cx: &mut TestAppContext,
    ) {
        let fixture = tempfile::tempdir().unwrap();
        let vault = fixture.path().join("Personal knowledge — 研究");
        std::fs::create_dir(&vault).unwrap();
        std::fs::write(vault.join("Note.md"), "# Note\n\nBody text\n").unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            reader_ui_state::install(&fixture.path().join("state"), cx);
            cx.set_global(reader_history::TestSessionDirectory(
                fixture.path().join("history"),
            ));
        });
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let entity = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(vault.clone()),
                        note: Some("Note.md".into()),
                        index_dir: Some(fixture.path().join("index")),
                        panel_settings_override: Some(fixture.path().join("panels.json")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(entity.clone());
            Root::new(entity, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        visual.simulate_resize(size(px(1400.), px(900.)));
        visual.run_until_parked();
        let icon_width = visual.debug_bounds("reader-edit").unwrap().size.width;
        visual.update(|_, cx| reader_ui_state::set_toolbar_labels(true, cx));
        visual.run_until_parked();
        let edit = visual.debug_bounds("reader-edit").unwrap();
        assert!(
            edit.size.width > icon_width,
            "labels change the actual rendered control"
        );
        visual.simulate_click(edit.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| assert!(reader.pane.editing.is_some()));
        assert!(
            visual.debug_bounds("source-save").is_none(),
            "clean source needs no Save glyph"
        );
        let live = visual.debug_bounds("reader-live-preview").unwrap();
        visual.simulate_click(live.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(reader.pane.editing.as_ref().unwrap().live_preview.enabled)
        });
        let source = visual.debug_bounds("reader-source").unwrap();
        visual.simulate_click(source.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(!reader.pane.editing.as_ref().unwrap().live_preview.enabled)
        });
        // The editor offers only Read, never a second, selected Edit (#992).
        assert!(visual.debug_bounds("reader-edit").is_none());
        let read = visual.debug_bounds("reader-read").unwrap();
        visual.simulate_click(read.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(reader.pane.editing.is_none());
            assert!(reader.renaming.is_none());
        });
        // Reader offers only Edit: the pencil, never Rename (#871).
        assert!(visual.debug_bounds("reader-read").is_none());
        let pencil = visual.debug_bounds("reader-edit").unwrap();
        visual.simulate_click(pencil.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(reader.pane.editing.is_some(), "pencil enters the editor");
            assert!(!reader.source_live_preview());
        });
        reader.update_in(visual, |reader, window, cx| {
            reader.set_live_preview(true, window, cx)
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(reader.pane.editing.is_none());
            assert!(
                reader.ui_state.live_preview,
                "Reader retains the last editor mode"
            );
        });
        reader.update_in(visual, |reader, _, cx| {
            assert!(reader.leave_source(cx), "repeated leave is a no-op");
            assert!(reader.ui_state.live_preview);
        });
        let pencil = visual.debug_bounds("reader-edit").unwrap();
        visual.simulate_click(pencil.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(reader.pane.editing.is_some(), "pencil re-enters the editor");
            assert!(reader.source_live_preview());
        });
        let read = visual.debug_bounds("reader-read").unwrap();
        visual.simulate_click(read.center(), Modifiers::default());
        visual.run_until_parked();
        // One mode button and one mode toggle leave room for labels at 480px (#992).
        visual.simulate_resize(size(px(360.), px(900.)));
        reader.update_in(visual, |reader, window, cx| {
            reader.toggle_source(window, cx)
        });
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds("reader-read").unwrap().size.width,
            icon_width,
            "optional labels yield to glyphs in a narrow editor"
        );
        visual.simulate_keystrokes("f2");
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(reader.renaming.as_ref().unwrap().in_header)
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        let title = visual.debug_bounds("reader-document-root").unwrap();
        visual.simulate_click(title.center(), Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |reader, _| {
            assert!(
                reader.renaming.as_ref().unwrap().in_header,
                "title click renames"
            );
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        let header = visual.debug_bounds("document-header").unwrap();
        assert!(visual.debug_bounds("reader-edit").is_none());
        assert!(visual.debug_bounds("reader-live-preview").is_none());
        for control in [
            "reader-history-back",
            "reader-history-forward",
            "reader-read",
            "reader-source",
            "document-more",
        ] {
            let bounds = visual.debug_bounds(control).unwrap();
            assert!(
                bounds.left() >= header.left() && bounds.right() <= header.right(),
                "{control} stays inside narrow header"
            );
        }
        visual.simulate_resize(size(px(1100.), px(900.)));
        reader.update_in(visual, |reader, _, cx| {
            reader.panel_widths.notes = 200.;
            reader.panels.open(reader_layout::Panel::Notes);
            cx.notify();
        });
        visual.run_until_parked();
        let panel = visual.debug_bounds("reader-notes-panel").unwrap();
        // The current Tree header keeps its creation and folder actions
        // permanent, including in the narrow Notes panel.
        for selector in [
            "tree-vault-index",
            "sidebar-new-note",
            "sidebar-new-folder",
            "sidebar-collapse-all",
            "sidebar-show-hidden",
        ] {
            let bounds = visual.debug_bounds(selector).unwrap();
            assert!(
                bounds.left() >= panel.left() && bounds.right() <= panel.right(),
                "{selector} stays inside the narrow Notes panel: {bounds:?}"
            );
        }
        let title = visual.debug_bounds("tree-vault-index").unwrap();
        let new_note = visual.debug_bounds("sidebar-new-note").unwrap();
        assert!(
            title.right() <= new_note.left(),
            "the title cannot cover an action"
        );
        assert!(
            visual.debug_bounds("sidebar-reveal-current").is_none(),
            "Reveal belongs to the file context menu"
        );
    }

    use super::*;
    use ::core::prelude::v1::test;
    use okilum_shell_editor::projection::{ActiveSource, SourceByte};

    const ORIGINAL: &str =
        "\u{feff}# Привет 🧠\r\n\r\n**Жирный** e\u{301} и `code` [[target|ссылка]]\r\n\r\nTail\r\n";

    pub(super) fn fixture<'a>(
        cx: &'a mut TestAppContext,
        text: &str,
    ) -> (Entity<Reader>, &'a mut VisualTestContext, tempfile::TempDir) {
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
        });
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), text).unwrap();
        std::fs::write(root.join("target.md"), "# Other\n\n**target**\n").unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        open_path: Some(root.join("note.md")),
                        index_dir: Some(directory.path().join("index")),
                        session_directory: Some(directory.path().join("state")),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        (reader, visual, directory)
    }

    /// Same-process renderer evidence. This is not physical display latency or
    /// acceptance of the weak-Linux/M4 frame budgets.
    #[gpui::test]
    fn short_note_native_typing_ime_undo_and_scroll(cx: &mut TestAppContext) {
        check_large_note(cx, 25 * 1024);
    }

    #[gpui::test]
    fn large_note_native_typing_ime_undo_and_scroll(cx: &mut TestAppContext) {
        check_large_note(cx, 1024 * 1024);
    }

    #[gpui::test]
    fn long_note_native_typing_ime_undo_and_scroll(cx: &mut TestAppContext) {
        check_large_note(cx, 130 * 1024);
    }

    fn check_large_note(cx: &mut TestAppContext, bytes: usize) {
        let block = format!("Paragraph **bold** {}\r\n\r\n", "a".repeat(2048));
        let mixed = "# Large note\r\n\r\n- [ ] task\r\n\r\n> quote\r\n\r\n```rust\r\nfn main() {}\r\n```\r\n\r\n";
        let mut original = format!("{block}{mixed}");
        for row in 0..bytes / block.len() {
            let next = format!("Row {row} {block}");
            if original.len() + next.len() > bytes {
                break;
            }
            original.push_str(&next);
        }
        original.push_str(&"z".repeat(bytes - original.len()));
        let (reader, visual, directory) = fixture(cx, &original);
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        reader.update_in(visual, |r, window, cx| {
            input.update(cx, |i, _| i.enable_layout_diagnostics());
            r.toggle_live_preview(window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            let e = r.pane.editing.as_ref().unwrap();
            let provider = e
                .live_preview
                .accepted
                .as_ref()
                .expect("actual worker adopted");
            let frame = provider
                .compose(provider.source(), &ActiveSource::default())
                .unwrap();
            assert!(!frame.text().contains("**"), "real Markdown concealed");
            assert_eq!(input.read(cx).value().as_ref(), original);
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let mutation = Rc::new(Cell::new(None::<std::time::Instant>));
        let seen = mutation.clone();
        let _subscription = reader.update_in(visual, |_, window, cx| {
            cx.subscribe_in(&input, window, move |_, _, event: &InputEvent, _, _| {
                if matches!(event, InputEvent::Change) {
                    seen.set(Some(std::time::Instant::now()));
                }
            })
        });
        okilum_core::source_projection::revision::reset_work();
        okilum_shell_editor::projection::take_flattened_bytes();
        reader.update_in(visual, |_, window, cx| {
            input.update(cx, |i, cx| {
                i.set_selected_range(0..0, cx);
                i.replace_text_in_range(Some(0..1), "x", window, cx);
            });
        });
        let started = mutation.get().expect("SourceMutation positive control");
        // Draw before allowing deferred reclassification: unchanged paragraphs
        // must remain projected in the immediate edit frame.
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        let elapsed = started.elapsed().as_secs_f64() * 1000.;
        let work = okilum_core::source_projection::revision::take_work();
        let native_flat = okilum_shell_editor::projection::take_flattened_bytes();
        assert_eq!(
            native_flat, 0,
            "compose and anchors must retain the native Rope"
        );
        assert_eq!(
            work.flattened_bytes, 0,
            "no contiguous core source on the input thread"
        );
        assert_eq!(
            work.display_builds, 0,
            "display must carry predecessor nodes"
        );
        assert!(
            work.scanned_bytes < 64 * 1024,
            "bounded source scans at {bytes}: {work:?}"
        );
        assert!(
            work.display_bytes < 64 * 1024,
            "bounded display edits at {bytes}: {work:?}"
        );
        {
            use std::io::Write as _;
            writeln!(
                std::io::stdout().lock(),
                "ROPE_KEY_WORK bytes={bytes} native_flat={native_flat} work={work:?}"
            )
            .unwrap();
        }
        // Old input construction really is visible to the same counter.
        let control = input.read_with(visual, |i, _| i.source_snapshot());
        let _flattened = control.text.as_ref();
        assert!(okilum_shell_editor::projection::take_flattened_bytes() >= bytes);

        input.read_with(visual, |i, _| {
            assert_eq!(i.value().as_ref(), format!("x{}", &original[1..]));
            assert_eq!(i.selected_range(), 1..1);
            diagnostic_println!(
                "LARGE_LP_RENDERER source_bytes={} SourceMutation_to_draw_ms={elapsed:.3}",
                original.len()
            );
        });
        visual.run_until_parked();
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-z");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-z");
        visual.run_until_parked();
        input.read_with(visual, |i, _| assert_eq!(i.value().as_ref(), original));
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-shift-z");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-y");
        visual.run_until_parked();
        input.read_with(visual, |i, _| {
            assert_eq!(i.value().as_ref(), format!("x{}", &original[1..]))
        });
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-z");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-z");
        visual.run_until_parked();
        reader.update_in(visual, |_, window, cx| {
            input.update(cx, |i, cx| {
                i.replace_and_mark_text_in_range(Some(0..3), "中", Some(0..1), window, cx);
                assert_eq!(i.marked_text_range(window, cx), Some(0..1));
                i.unmark_text(window, cx);
            });
        });
        visual.run_until_parked();
        input.read_with(visual, |i, _| {
            assert_eq!(i.value().as_ref(), format!("中{}", &original[3..]))
        });
        input.update(visual, |i, cx| i.set_selected_range(0..bytes, cx));
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-c");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-c");
        visual.update(|_, cx| {
            let expected = format!("中{}", &original[3..]);
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some(expected.as_str()),
                "large projected Copy preserves exact authored CRLF bytes"
            );
        });
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-down");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-end");
        visual.run_until_parked();
        input.read_with(visual, |i, _| {
            assert!(
                i.cursor() > original.len() / 2,
                "navigation reached distant source"
            );
        });
        // A distant visible edit exercises the 1 MiB anchor admission too.
        use okilum_shell_text::input_anchor_tests::assert_held;
        let at = input.read_with(visual, |i, _| i.cursor() - 1);
        input.update(visual, |i, cx| i.set_selected_range(at..at, cx));
        visual.run_until_parked();
        let reference = at.saturating_sub(16);
        draw_live(&reader, reference, visual);
        let before = draw_live(&reader, reference, visual);
        let scroll = {
            use crate::reader_editor::viewport::test_support as viewport;
            let y = viewport::scroll_offset(&reader, visual).y;
            assert!(y < px(-200.), "scrolled positive control");
            viewport::scroll_offset(&reader, visual)
        };
        reader.update_in(visual, |_, window, cx| {
            input.update(cx, |i, cx| {
                let utf16 = i.text().byte_to_utf16_idx(at);
                i.replace_text_in_range(Some(utf16..utf16 + 1), "q", window, cx);
            });
        });
        let immediate = draw_live(&reader, reference, visual);
        assert_held(&before, &immediate, "distant immediate edit");
        input.read_with(visual, |i, _| {
            assert_eq!(i.selected_range(), at + 1..at + 1);
        });
        {
            use crate::reader_editor::viewport::test_support as viewport;
            assert!(
                (f32::from(viewport::scroll_offset(&reader, visual).y - scroll.y)).abs() < 0.5,
                "first visible row stays at the same pixel"
            );
        }
        visual.run_until_parked();
        let adopted = draw_live(&reader, reference, visual);
        assert_held(&immediate, &adopted, "distant classification adoption");
        let _provider = reader.read_with(visual, |r, _| {
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .accepted
                .clone()
                .unwrap()
        });
        reader.update_in(visual, |_, window, cx| {
            input.update(cx, |i, cx| {
                i.set_value("x".repeat(1024 * 1024 + 1), window, cx);
            });
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert!(
                r.pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .live_preview
                    .accepted
                    .is_none(),
                "the real Reader refuses an above-limit source revision"
            );
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        input.read_with(visual, |i, _| {
            assert_eq!(i.value().as_ref(), "x".repeat(1024 * 1024 + 1));
        });
        assert_eq!(
            std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
            original
        );
    }

    #[gpui::test]
    fn code_fences_reveal_on_focus_and_undo_keeps_authored_containers(cx: &mut TestAppContext) {
        for (block, offset) in [
            ("```c\nint x;\n```", 0),
            ("- ```c\n  int x;\n  ```", 2),
            ("> ```c\n> int x;\n> ```", 2),
            ("- item\n\n  ```c\n  int x;\n  ```", 0),
            ("100. item\n\n     ```c\n     int x;\n     ```", 0),
            ("> 100. item\n>\n>      ```c\n>      int x;\n>      ```", 2),
        ] {
            let note = format!("before\n\n{block}\n\ntail\n");
            let (reader, visual, directory) = fixture(cx, &note);
            visual.simulate_resize(size(px(1000.), px(800.)));
            reader.update_in(visual, |reader, window, cx| {
                if !reader.pane.editing.as_ref().unwrap().live_preview.enabled {
                    reader.toggle_live_preview(window, cx);
                }
            });
            let input = reader.read_with(visual, |reader, _| {
                reader.pane.editing.as_ref().unwrap().input.clone()
            });
            let draw = |visual: &mut VisualTestContext| {
                visual.run_until_parked();
                visual.update(|window, cx| window.draw(cx).clear(cx));
                visual.run_until_parked();
                visual.update(|window, cx| window.draw(cx).clear(cx));
            };
            input.update(visual, |input, cx| {
                input.set_selected_range(note.len()..note.len(), cx)
            });
            draw(visual);
            // The pinned GPUI test API takes &'static str selectors.
            let (copy, language) = match offset {
                0 => ("reader-code-copy-0", "reader-code-language-0"),
                2 => ("reader-code-copy-2", "reader-code-language-2"),
                _ => unreachable!("fixture code starts at byte 0 or 2"),
            };
            assert!(
                visual.debug_bounds(copy).is_some(),
                "rendered code positive control: {block:?}"
            );
            assert!(visual.debug_bounds(language).is_some(), "language glyph");
            visual.update(|_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string("sentinel".to_owned()))
            });
            let button = visual.debug_bounds(copy).unwrap();
            visual.simulate_click(button.center(), Modifiers::default());
            draw(visual);
            visual.update(|_, cx| {
                assert_eq!(
                    cx.read_from_clipboard().unwrap().text().as_deref(),
                    Some("int x;\n"),
                    "Live Copy excludes fences and container indentation: {block:?}"
                )
            });
            input.read_with(visual, |input, _| {
                assert_eq!(
                    input.selected_range(),
                    note.len()..note.len(),
                    "Copy must not move the caret into the code block"
                );
                assert_eq!(input.value().as_ref(), note);
            });
            let stamp = input.read_with(visual, |input, _| input.source_stamp());
            for body in [false, true] {
                let glyph = visual
                    .debug_bounds(language)
                    .expect("rendered language glyph");
                let position = if body {
                    point(glyph.left() - px(24.), button.center().y)
                } else {
                    glyph.center()
                };
                if body {
                    visual.update(|window, cx| {
                        let background: gpui::Background = brand::reader_palette(cx).code_bg.into();
                        assert!(
                            window.painted_quads().iter().any(|quad| {
                                quad.background == background
                                    && quad.bounds.size.width > quad.bounds.size.height
                                    && quad.bounds.contains(&position.scale(window.scale_factor()))
                            }),
                            "body click positive control: inside the painted code surface"
                        );
                    });
                }
                visual.simulate_click(position, Modifiers::default());
                draw(visual);
                assert!(
                    visual.debug_bounds(language).is_none(),
                    "language/body click reveals authored source"
                );
                let opener = note.find("```c").unwrap();
                let start = note[..opener].rfind('\n').map_or(0, |at| at + 1);
                let end = note.rfind("```").unwrap() + 3;
                input.read_with(visual, |input, _| {
                    assert!(
                        (start..=end).contains(&input.cursor()),
                        "click puts the caret in the code block"
                    );
                    assert_eq!(input.source_stamp(), stamp);
                    assert_eq!(input.value().as_ref(), note);
                });
                input.update(visual, |input, cx| {
                    input.set_selected_range(note.len()..note.len(), cx)
                });
                draw(visual);
            }
            let at = note.find("int x").unwrap();
            reader.update_in(visual, |_, window, cx| {
                input.focus_handle(cx).focus(window, cx)
            });
            input.update(visual, |input, cx| input.set_selected_range(at..at, cx));
            draw(visual);
            assert!(
                visual.debug_bounds(copy).is_none(),
                "focused block shows native source"
            );
            input.read_with(visual, |input, _| {
                assert_eq!(input.value().as_ref(), note);
                assert_eq!(input.source_stamp(), stamp, "focus is not a source edit");
            });
            reader.update_in(visual, |_, window, cx| {
                input.update(cx, |input, cx| {
                    input.replace_text_in_range(Some(at..at), "unsigned ", window, cx)
                });
            });
            draw(visual);
            input.read_with(visual, |input, _| {
                assert_eq!(
                    input.value().as_ref(),
                    note.replacen("int x", "unsigned int x", 1)
                )
            });
            #[cfg(target_os = "macos")]
            visual.simulate_keystrokes("cmd-z");
            #[cfg(not(target_os = "macos"))]
            visual.simulate_keystrokes("ctrl-z");
            draw(visual);
            input.read_with(visual, |input, _| assert_eq!(input.value().as_ref(), note));
            input.update(visual, |input, cx| {
                input.set_selected_range(note.len()..note.len(), cx)
            });
            draw(visual);
            assert!(
                visual.debug_bounds(copy).is_some(),
                "unfocused again after Undo"
            );
            assert_eq!(
                std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
                note
            );
        }
    }

    #[gpui::test]
    fn live_code_font_and_syntax_follow_settings_theme_and_undo(cx: &mut TestAppContext) {
        use gpui_base::input::HighlightStyleResolver as _;
        use gpui_component::highlighter::{HighlightTheme, SyntaxHighlighter};
        let note = "# Heading\n\n```c#\nclass Demo { public int N = 7; }\n```\n\nprose\n";
        let (reader, visual, directory) = fixture(cx, note);
        visual.update(|_, cx| {
            brand::load_fonts(cx).unwrap();
            reader_fonts::install(cx);
            reader_ui_state::install(&directory.path().join("font-state"), cx);
            reader_ui_state::set_selected_font(reader_fonts::Role::Note, brand::SANS_FONT, cx);
        });
        reader.update_in(visual, |reader, window, cx| {
            if !reader.pane.editing.as_ref().unwrap().live_preview.enabled {
                reader.toggle_live_preview(window, cx);
            }
        });
        let input = reader.read_with(visual, |reader, _| {
            reader.pane.editing.as_ref().unwrap().input.clone()
        });
        let at = note.find("class").unwrap();
        input.update(visual, |input, cx| input.set_selected_range(at..at, cx));
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        };
        let assert_code = |visual: &mut VisualTestContext, expected_font: &str| {
            reader.read_with(visual, |reader, cx| {
                let live = &reader.pane.editing.as_ref().unwrap().live_preview;
                assert!(live.enabled);
                assert_eq!(live.code_font.borrow().as_ref(), expected_font);
                let theme = cx.theme().highlight_theme.clone();
                assert!(live
                    .syntax_theme
                    .borrow()
                    .as_ref()
                    .is_some_and(|published| Arc::ptr_eq(published, &theme)));
                let accepted = live.accepted.as_ref().unwrap();
                let projection = accepted
                    .clone()
                    .with_code_syntax(
                        projection_colors(cx),
                        reader_fonts::code(cx).to_string(),
                        theme.clone(),
                    )
                    .compose(
                        accepted.source(),
                        &ActiveSource {
                            anchor: SourceByte(at),
                            head: SourceByte(at),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                let pos = projection
                    .to_projected(
                        SourceByte(at),
                        okilum_shell_editor::projection::ConcealBias::Left,
                    )
                    .unwrap()
                    .0;
                assert!(
                    projection.styles().iter().any(|style| {
                        style.range.start.0 <= pos
                            && pos < style.range.end.0
                            && style.font_family.as_deref() == Some(expected_font)
                    }),
                    "active block uses Settings code font, independently of prose"
                );
                let color = projection
                    .styles()
                    .iter()
                    .rev()
                    .filter(|style| style.range.start.0 <= pos && pos < style.range.end.0)
                    .find_map(|style| style.color);
                let body = "class Demo { public int N = 7; }\n";
                let mut reader_code = SyntaxHighlighter::new("csharp");
                reader_code.update(None, &gpui_component::Rope::from_str(body), None);
                let (_, capture) = reader_code
                    .semantic_spans(&(0..body.len()))
                    .into_iter()
                    .rev()
                    .find(|(range, _)| range.contains(&0))
                    .expect("positive control: Reader captures the C# keyword");
                assert_eq!(capture.as_ref(), "keyword");
                let reader_color = reader_code
                    .styles(&(0..body.len()), &*theme)
                    .into_iter()
                    .find_map(|(range, style)| range.contains(&0).then_some(style.color).flatten());
                assert_eq!(
                    reader_color,
                    theme.style(&capture).and_then(|style| style.color),
                    "Reader positive control: class is a C# keyword"
                );
                assert_eq!(color, reader_color, "Live matches Reader in the same theme");
                assert!(
                    color.is_some(),
                    "actual semantic keyword color positive control"
                );
                assert_eq!(input.read(cx).value().as_ref(), note);
            });
        };
        // GPUI's NoopTextSystem ignores families in glyph metrics. Verify the
        // actual Settings publication and projection font, not fake equal widths.
        for theme in [
            HighlightTheme::default_light(),
            HighlightTheme::default_dark(),
        ] {
            for font in [brand::SANS_FONT, brand::MONO_FONT] {
                visual.update(|window, cx| {
                    cx.global_mut::<Theme>().highlight_theme = theme.clone();
                    reader_ui_state::set_selected_font(reader_fonts::Role::Code, font, cx);
                    window.refresh();
                });
                draw(visual);
                assert_code(visual, font);
            }
        }
        reader.update_in(visual, |_, window, cx| {
            input.focus_handle(cx).focus(window, cx);
            input.update(cx, |input, cx| {
                input.replace_text_in_range(Some(at..at), "// local\n", window, cx)
            });
        });
        draw(visual);
        input.read_with(visual, |input, _| {
            assert!(input.value().contains("// local\nclass"))
        });
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-z");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-z");
        draw(visual);
        assert_code(visual, brand::MONO_FONT);
        assert_eq!(
            std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
            note
        );
    }

    #[gpui::test]
    fn document_fonts_refresh_open_live_styles_without_changing_text(cx: &mut TestAppContext) {
        let note = "iiiiiiiiiiii\n\n`code`\n\nTail\n";
        let (reader, visual, directory) = fixture(cx, note);
        visual.update(|_, cx| {
            brand::load_fonts(cx).unwrap();
            reader_fonts::install(cx);
            reader_ui_state::install(&directory.path().join("font-state"), cx);
        });
        reader.update_in(visual, |reader, window, cx| {
            if reader.pane.editing.as_ref().unwrap().live_preview.enabled {
                reader.toggle_live_preview(window, cx);
            }
        });
        let input = reader.read_with(visual, |reader, _| {
            reader.pane.editing.as_ref().unwrap().input.clone()
        });
        input.update(visual, |input, cx| input.set_selected_range(12..12, cx));
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        };
        draw(visual);
        // GPUI 0.3.3 uses a family-insensitive NoopTextSystem. Assert the
        // live provider publication and source authority here, not fake pixel metrics.
        visual.update(|_, cx| {
            reader_ui_state::set_selected_font(reader_fonts::Role::Code, brand::SANS_FONT, cx)
        });
        draw(visual);
        visual.update(|_, cx| assert_eq!(reader_fonts::code(cx), brand::SANS_FONT));
        reader.update_in(visual, |reader, window, cx| {
            reader.toggle_live_preview(window, cx)
        });
        draw(visual);
        let accepted = reader.read_with(visual, |reader, _| {
            reader
                .pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .accepted
                .clone()
                .unwrap()
        });
        visual.update(|_, cx| {
            reader_ui_state::set_selected_font(reader_fonts::Role::Note, brand::MONO_FONT, cx)
        });
        draw(visual);
        visual.update(|_, cx| assert_eq!(reader_fonts::note(cx), brand::MONO_FONT));
        reader.read_with(visual, |reader, _| {
            assert_eq!(
                reader
                    .pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .live_preview
                    .code_font
                    .borrow()
                    .as_ref(),
                brand::SANS_FONT,
                "positive control: the open Live provider used the first selected code font"
            );
        });
        visual.update(|_, cx| {
            reader_ui_state::set_selected_font(reader_fonts::Role::Code, brand::MONO_FONT, cx)
        });
        draw(visual);
        reader.read_with(visual, |reader, cx| {
            let live = &reader.pane.editing.as_ref().unwrap().live_preview;
            assert!(
                Arc::ptr_eq(live.accepted.as_ref().unwrap(), &accepted),
                "font change reuses classification"
            );
            assert_eq!(live.code_font.borrow().as_ref(), brand::MONO_FONT);
            let display = accepted
                .clone()
                .with_code_font(projection_colors(cx), reader_fonts::code(cx).to_string())
                .compose(
                    accepted.source(),
                    &ActiveSource {
                        anchor: SourceByte(note.len()),
                        head: SourceByte(note.len()),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(
                display
                    .styles()
                    .iter()
                    .any(|style| style.font_family.as_deref() == Some(brand::MONO_FONT)),
                "inline code is a positive control"
            );
        });
        input.read_with(visual, |input, _| {
            assert_eq!(input.value().as_ref(), note);
            assert_eq!(input.selected_range(), 12..12);
        });
        assert_eq!(
            std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
            note
        );
    }

    /// #1192: in Live Preview a callout's chevron folds and unfolds the
    /// rendered callout; the press does not reveal its source.
    #[gpui::test]
    fn live_preview_callout_chevron_toggles_fold_without_revealing(cx: &mut TestAppContext) {
        let note = "# Callouts\n\n> [!note]- First callout\n> FIRST BODY\n\n\
            > [!tip]- Second callout\n> SECOND BODY\n\nControl **bold**\n";
        let (reader, visual, _directory) = fixture(cx, note);
        reader.update_in(visual, |r, window, cx| {
            if !r.pane.editing.as_ref().unwrap().live_preview.enabled {
                r.toggle_live_preview(window, cx);
            }
        });
        visual.run_until_parked();
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        input.update(visual, |input, cx| {
            input.set_selected_range(note.len()..note.len(), cx)
        });
        let draw = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        };
        draw(visual);
        // Positive control: both callouts are rendered and folded.
        let chevron = visual
            .debug_bounds("reader-callout-fold-0")
            .expect("a rendered callout chevron");
        assert!(visual.debug_bounds("reader-callout-body-0").is_none());
        visual.simulate_click(chevron.center(), Modifiers::default());
        draw(visual);
        input.read_with(visual, |input, _| {
            assert_eq!(
                input.selected_range(),
                note.len()..note.len(),
                "caret stays"
            );
            assert_eq!(input.value().as_ref(), note);
        });
        assert!(
            visual.debug_bounds("reader-callout-body-0").is_some(),
            "the first callout unfolds, rendered"
        );
    }

    /// Live Preview on, caret at the note's end, blocks drawn and measured.
    fn live_fixture<'a>(
        cx: &'a mut TestAppContext,
        note: &str,
    ) -> (
        Entity<Reader>,
        Entity<EditorState>,
        &'a mut VisualTestContext,
        tempfile::TempDir,
    ) {
        let (reader, visual, directory) = fixture(cx, note);
        visual.simulate_resize(size(px(1000.), px(700.)));
        reader.update_in(visual, |r, window, cx| {
            if !r.pane.editing.as_ref().unwrap().live_preview.enabled {
                r.toggle_live_preview(window, cx);
            }
        });
        visual.run_until_parked();
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        let end = note.len();
        input.update_in(visual, |input, window, cx| {
            input.focus(window, cx);
            input.set_selected_range(end..end, cx)
        });
        block_draw(visual);
        (reader, input, visual, directory)
    }

    fn draw_live(
        reader: &Entity<Reader>,
        reference: usize,
        visual: &mut VisualTestContext,
    ) -> okilum_shell_text::input_anchor_tests::Frame {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        reader.read_with(visual, |r, cx| {
            let editing = r.pane.editing.as_ref().unwrap();
            let cursor = editing.input.read(cx).cursor();
            okilum_shell_text::input_anchor_tests::Frame {
                view: editing.input_bounds(cx),
                caret: editing.range_to_bounds(&(cursor..cursor), cx),
                reference: editing
                    .range_to_bounds(&(reference..reference), cx)
                    .map(|bounds| bounds.top()),
                line: editing.cursor_layout(cx).expect("a painted caret").1,
            }
        })
    }

    #[gpui::test]
    fn math_2684_live_array_renders_and_reveals_unchanged_source(cx: &mut TestAppContext) {
        let fixtures: Vec<serde_json::Value> = serde_json::from_str(include_str!(
            "../../../okilum-core/tests/fixtures/tex-environments.json"
        ))
        .unwrap();
        for fixture in fixtures {
            let endings: &[&str] = if fixture["name"] == "reported-jupyter-triple-backslash-newline"
            {
                &["\n", "\r\n"]
            } else {
                &["\r\n"]
            };
            for newline in endings {
                for delimiter in ["$$", "$"] {
                    let tex = fixture["tex"].as_str().unwrap().replace('\n', newline);
                    let formula = format!("{delimiter}{tex}{delimiter}");
                    if delimiter == "$"
                        && okilum_core::tex::single_dollar_environment(&formula).is_none()
                    {
                        continue;
                    }
                    let note = format!(
                        "Before.{newline}{newline}{formula}{newline}{newline}End.{newline}"
                    );
                    let start = note.find(delimiter).unwrap();
                    let (_reader, input, visual, directory) = live_fixture(cx, &note);
                    assert!(
                        visual.debug_bounds("reader-math-formula-0").is_some(),
                        "{} {delimiter}",
                        fixture["name"]
                    );
                    assert!(
                        visual.debug_bounds("math-array").is_some(),
                        "{}",
                        fixture["name"]
                    );
                    assert!(visual.debug_bounds("reader-math-error-0").is_none());
                    input.update(visual, |input, cx| {
                        let caret = start + delimiter.len();
                        input.set_selected_range(caret..caret, cx)
                    });
                    block_draw(visual);
                    assert!(visual.debug_bounds("reader-math-formula-0").is_none());
                    assert_eq!(input.read_with(visual, |i, _| i.value().to_string()), note);
                    input.update(visual, |input, cx| {
                        input.set_selected_range(note.len()..note.len(), cx)
                    });
                    block_draw(visual);
                    assert!(visual.debug_bounds("math-array").is_some());
                    assert_eq!(
                        std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
                        note
                    );
                    visual.update(|window, _| window.remove_window());
                }
            }
        }
    }

    #[gpui::test]
    fn math_2596_live_display_renders_and_reveals_exact_source(cx: &mut TestAppContext) {
        for formula in ["$$\\frac{a}{b^2}$$", "$$\r\n\\sum_{i=1}^n i\r\n$$"] {
            let note = format!("Before $x^2$; pay $5 and $2$.\r\n\r\n{formula}\r\n\r\nEnd.\r\n");
            let start = note.find("$$").unwrap();
            let range = start..start + formula.len();
            let (reader, input, visual, directory) = live_fixture(cx, &note);
            assert!(
                visual.debug_bounds("reader-math-formula-0").is_some(),
                "inactive display math uses the shared two-dimensional renderer"
            );
            reader.read_with(visual, |r, cx| {
                assert!(r
                    .pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .live_preview
                    .rendered_blocks(&input.read(cx).source_snapshot())
                    .contains(&range));
            });
            input.update(visual, |input, cx| {
                input.set_selected_range(start + 2..start + 2, cx)
            });
            block_draw(visual);
            assert!(
                visual.debug_bounds("reader-math-formula-0").is_none(),
                "caret reveals the source"
            );
            assert_eq!(input.read_with(visual, |i, _| i.value().to_string()), note);
            input.update(visual, |input, cx| {
                input.set_selected_range(note.len()..note.len(), cx)
            });
            block_draw(visual);
            assert!(visual.debug_bounds("reader-math-formula-0").is_some());
            assert_eq!(
                std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
                note
            );
        }
    }

    fn block_draw(visual: &mut VisualTestContext) {
        for _ in 0..3 {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        visual.run_until_parked();
    }

    fn press(visual: &mut VisualTestContext, at: Point<Pixels>, count: usize) {
        press_with_modifiers(visual, at, count, Modifiers::default());
    }

    fn press_with_modifiers(
        visual: &mut VisualTestContext,
        at: Point<Pixels>,
        count: usize,
        modifiers: Modifiers,
    ) {
        visual.simulate_event(gpui::MouseDownEvent {
            position: at,
            button: MouseButton::Left,
            click_count: count,
            first_mouse: false,
            modifiers,
        });
        visual.simulate_event(gpui::MouseUpEvent {
            position: at,
            button: MouseButton::Left,
            click_count: count,
            modifiers,
        });
    }

    const TABLE_NOTE: &str = "Intro line above the table.\n\n\
        | Name | Count |\n|---|---|\n| apple | 3 |\n| pear | 12 |\n\nText after the table.\n";

    /// #1642: a click on a rendered table cell puts the caret in that cell's
    /// source; Esc draws the table rendered again with a focus ring and the
    /// editor open; Enter opens it again with its whole source selected and
    /// inserts nothing; Esc returns the caret where Enter found it. Once the
    /// caret moves, Enter is a new line again.
    #[gpui::test]
    fn modified_table_cell_click_esc_and_enter_open_and_close_the_rendered_table(
        cx: &mut TestAppContext,
    ) {
        let note = TABLE_NOTE;
        let table = note.find("| Name").unwrap()..note.find("| 12 |").unwrap() + "| 12 |".len();
        let (reader, input, visual, _directory) = live_fixture(cx, note);
        // Positive control: the table is rendered, no focus ring yet.
        let cell = visual
            .debug_bounds("table-cell-2-1")
            .expect("a rendered table cell");
        assert!(visual.debug_bounds("live-block-focus").is_none());
        // A plain click now opens the persistent grid. A modified click keeps
        // the source-entry hook whose Esc/Enter round trip is exercised here.
        press_with_modifiers(
            visual,
            cell.center(),
            1,
            Modifiers {
                control: true,
                ..Default::default()
            },
        );
        block_draw(visual);
        input.read_with(visual, |input, _| {
            assert_eq!(input.selected_range(), {
                let at = note.find("12 |").unwrap();
                at..at
            });
        });
        assert!(
            visual.debug_bounds("table-cell-2-1").is_none(),
            "the table shows its source"
        );

        visual.simulate_keystrokes("escape");
        block_draw(visual);
        let after = table.end + 1;
        input.read_with(visual, |input, _| {
            assert_eq!(
                input.selected_range(),
                after..after,
                "the line after the table"
            );
            assert_eq!(input.value().as_ref(), note);
        });
        assert!(
            reader.read_with(visual, |r, _| r.pane.editing.is_some()),
            "Esc kept the editor"
        );
        assert!(
            visual.debug_bounds("table-cell-2-1").is_some(),
            "rendered again"
        );
        assert!(
            visual.debug_bounds("live-block-focus").is_some(),
            "with a focus ring"
        );

        visual.simulate_keystrokes("enter");
        block_draw(visual);
        input.read_with(visual, |input, _| {
            assert_eq!(input.value().as_ref(), note, "Enter inserted nothing");
            assert_eq!(
                input.selected_range(),
                table.clone(),
                "the whole table is selected"
            );
            assert_eq!(input.cursor(), table.start);
        });
        assert!(visual.debug_bounds("table-cell-2-1").is_none());

        visual.simulate_keystrokes("escape");
        block_draw(visual);
        input.read_with(visual, |input, _| {
            assert_eq!(
                input.selected_range(),
                after..after,
                "back where Enter found it"
            );
        });
        assert!(visual.debug_bounds("live-block-focus").is_some());

        // The caret moves: the focus is gone and Enter is the editor's.
        visual.simulate_keystrokes("right enter");
        block_draw(visual);
        input.read_with(visual, |input, _| {
            assert_eq!(input.value().len(), note.len() + 1, "a new line");
        });
        assert!(visual.debug_bounds("live-block-focus").is_none());
    }

    /// #1642: F2 next to a rendered image opens its source with the embed
    /// selected; Esc puts the caret back. Away from any block F2 still
    /// renames the note.
    #[gpui::test]
    fn f2_next_to_a_rendered_image_opens_its_source(cx: &mut TestAppContext) {
        let note = "Intro\n\n![[missing-picture.png]]\n\nEnd of note\n";
        let image = note.find("![[").unwrap()..note.find("]]").unwrap() + 2;
        let (reader, input, visual, _directory) = live_fixture(cx, note);
        let rendered = |visual: &mut VisualTestContext| {
            reader.read_with(visual, |r, cx| {
                r.pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .live_preview
                    .concealed_text()
                    .is_some()
                    && r.pane
                        .editing
                        .as_ref()
                        .unwrap()
                        .live_preview
                        .rendered_blocks(&input.read(cx).source_snapshot())
                        == [image.clone()]
            })
        };
        assert!(
            rendered(visual),
            "positive control: the image is a rendered block"
        );
        input.update(visual, |input, cx| input.set_selected_range(5..5, cx));
        visual.simulate_keystrokes("f2");
        block_draw(visual);
        input.read_with(visual, |input, _| {
            assert_eq!(input.selected_range(), image.clone());
            assert_eq!(input.value().as_ref(), note);
        });
        #[cfg(any(unix, windows))]
        assert!(
            reader.read_with(visual, |r, _| r.renaming.is_none()),
            "no rename"
        );
        visual.simulate_keystrokes("escape");
        block_draw(visual);
        input.read_with(visual, |input, _| assert_eq!(input.selected_range(), 5..5));

        // Text between the caret and the image: F2 is Rename, as before.
        let inside = note.find("of note").unwrap();
        input.update(visual, |input, cx| {
            input.set_selected_range(inside..inside, cx)
        });
        visual.simulate_keystrokes("f2");
        block_draw(visual);
        input.read_with(visual, |input, _| {
            assert_eq!(input.selected_range(), inside..inside)
        });
        #[cfg(any(unix, windows))]
        assert!(
            reader.read_with(visual, |r, _| r.renaming.is_some()),
            "F2 renames"
        );
    }

    /// Pointer entry is exact; keyboard entry is the only select-block gesture.
    /// Exercise every cell, including non-ASCII source before and inside it.
    #[gpui::test]
    fn rendered_table_clicks_and_double_clicks_keep_exact_cell_offsets(cx: &mut TestAppContext) {
        let note = "α Intro\n\n| Name | Count |\n|---|---|\n| яблоко | 3 |\n| pear | 12 |\n\nEnd\n";
        let (_reader, input, visual, _directory) = live_fixture(cx, note);
        input.update(visual, |i, _| i.enable_layout_diagnostics());
        for (count, first_press) in [(1, false), (2, false), (2, true)] {
            for (row, col, text, selector) in [
                (0, 0, "Name", "table-cell-0-0"),
                (0, 1, "Count", "table-cell-0-1"),
                (1, 0, "яблоко", "table-cell-1-0"),
                (1, 1, "3 |", "table-cell-1-1"),
                (2, 0, "pear", "table-cell-2-0"),
                (2, 1, "12 |", "table-cell-2-1"),
            ] {
                // This short fixture must expose the reference paragraph. The
                // source bounds API cannot prove stability for an offscreen row.
                input.update(visual, |i, cx| {
                    i.set_scroll_offset(point(px(0.), px(0.)), cx)
                });
                block_draw(visual);
                let cell = visual
                    .debug_bounds(selector)
                    .expect("positive control: the target cell is rendered");
                let reference =
                    input.read_with(visual, |i, _| i.range_to_bounds(&(0..0)).unwrap().origin);
                input.read_with(visual, |i, _| {
                    assert!(
                        i.input_bounds().contains(&reference),
                        "positive control: reference paragraph is visible"
                    )
                });
                // Include both actual presses with the grid repainted between
                // them, as well as the direct double-click event.
                if first_press {
                    press(visual, cell.center(), 1);
                    block_draw(visual);
                    assert!(
                        visual.debug_bounds("editable-table-grid").is_some(),
                        "positive control: the first press opened the persistent grid"
                    );
                    input.read_with(visual, |i, _| {
                        assert_eq!(
                            i.range_to_bounds(&(0..0)).unwrap().origin,
                            reference,
                            "first grid press, cell {row}/{col}: paragraph stays put"
                        )
                    });
                }
                // Modified single clicks use the source hook; ordinary single
                // clicks retain the persistent table grid's existing contract.
                press_with_modifiers(
                    visual,
                    cell.center(),
                    count,
                    Modifiers {
                        control: count == 1,
                        ..Default::default()
                    },
                );
                block_draw(visual);
                input.read_with(visual, |i, _| {
                    let at = note.find(text).unwrap();
                    assert_eq!(
                        i.selected_range(),
                        at..at,
                        "click {count}, cell {row}/{col}"
                    );
                    assert_eq!(i.value().as_ref(), note);
                    assert_eq!(
                        i.range_to_bounds(&(0..0)).unwrap().origin,
                        reference,
                        "click {count}, first_press={first_press}, cell {row}/{col}: paragraph above stays put"
                    );
                });
                assert!(visual.debug_bounds(selector).is_none());
                visual.simulate_keystrokes("escape");
                block_draw(visual);
                assert_eq!(
                    visual.debug_bounds(selector),
                    Some(cell),
                    "return restores the exact rendered geometry"
                );
            }
        }
    }

    /// The full Reader key routing, provider and GPUI layout participate. Each
    /// absence check has a rendered/source/focus or source-edit positive control.
    #[gpui::test]
    fn enter_and_f2_select_rendered_block_contents_without_source_work_or_layout_shift(
        cx: &mut TestAppContext,
    ) {
        let tall_table = format!(
            "| Name | Count |\n|---|---|\n{}",
            (0..30)
                .map(|i| format!("| row {i} | {i} |\n"))
                .collect::<String>()
        )
        .trim_end()
        .to_owned();
        for source in [
            "| Name | Count |\n|---|---|\n| pear | 12 |",
            "![[missing-picture.png]]",
            "> [!note] Title\n> callout body",
            tall_table.as_str(),
        ] {
            let prefix = format!("{}Above marker α\n\n", "Earlier paragraph\n\n".repeat(30));
            let note = format!("{prefix}{source}\n\n{}", "End of note\n\n".repeat(30));
            let reference_at = note.find("Above marker").unwrap();
            let reference_line = note[..reference_at].bytes().filter(|&b| b == b'\n').count();
            let block = note.find(source).unwrap()..note.find(source).unwrap() + source.len();
            let (reader, input, visual, _directory) = live_fixture(cx, &note);
            let stamp = input.read_with(visual, |i, _| i.source_stamp());
            input.update(visual, |i, cx| {
                i.set_selected_range(block.start..block.start, cx)
            });
            block_draw(visual);
            visual.simulate_keystrokes("escape");
            block_draw(visual);
            let held = reader.read_with(visual, |r, cx| r.valid_block_focus(cx).unwrap());
            assert_eq!(
                held.block, block,
                "positive control: Esc holds the rendered block"
            );
            // Explicitly expose the reference source row: an offscreen range
            // is not evidence of stable painted geometry.
            use crate::reader_editor::viewport::test_support as viewport;
            let painted = |visual: &mut VisualTestContext| {
                viewport::range_to_bounds(&reader, visual, &(reference_at..reference_at))
                    .unwrap()
                    .origin
            };
            viewport::scroll_line_to_top(&reader, visual, reference_line);
            block_draw(visual);
            assert!(
                viewport::visible_row_range(&reader, visual)
                    .unwrap()
                    .contains(&reference_line),
                "positive control: the actual reference source row is laid out"
            );
            assert!(viewport::input_bounds(&reader, visual).contains(&painted(visual)));
            let reference = painted(visual);
            let scroll = viewport::scroll_offset(&reader, visual);
            assert!(
                scroll.y < px(-200.),
                "positive control: the editor is scrolled"
            );
            for key in ["enter", "f2", "enter"] {
                crate::reader_editor::block_entry::take_source_work_bytes();
                visual.simulate_keystrokes(key);
                block_draw(visual);
                assert_eq!(
                    crate::reader_editor::block_entry::take_source_work_bytes(),
                    0,
                    "{key}: presentation entry retains native Rope source"
                );
                input.read_with(visual, |i, _| {
                    assert_eq!(i.selected_range(), block, "{key}: whole {source} selected");
                    assert_eq!(i.cursor(), block.start);
                    assert_eq!(i.source_stamp(), stamp, "entry changes no authored bytes");
                });
                assert_eq!(painted(visual), reference);
                crate::reader_editor::block_entry::take_source_work_bytes();
                visual.simulate_keystrokes("escape");
                block_draw(visual);
                assert_eq!(
                    crate::reader_editor::block_entry::take_source_work_bytes(),
                    0,
                    "Escape retains native Rope source"
                );
                reader.read_with(visual, |r, cx| {
                    assert_eq!(r.valid_block_focus(cx), Some(held.clone()))
                });
                input.read_with(visual, |i, _| {
                    assert_eq!(i.selected_range(), held.caret..held.caret);
                    assert_eq!(i.value().as_ref(), note);
                });
                assert_eq!(painted(visual), reference);
            }
            visual.simulate_keystrokes("enter");
            block_draw(visual);
            visual.simulate_input("R");
            block_draw(visual);
            input.read_with(visual, |i, _| {
                assert_eq!(i.value().as_ref(), note.replacen(source, "R", 1))
            });
            #[cfg(target_os = "macos")]
            visual.simulate_keystrokes("cmd-z");
            #[cfg(not(target_os = "macos"))]
            visual.simulate_keystrokes("ctrl-z");
            block_draw(visual);
            input.read_with(visual, |i, _| {
                assert_eq!(i.value().as_ref(), note, "Undo restores exact source")
            });
        }
    }

    #[gpui::test]
    fn block_round_trip_retains_typewriter_view_and_arrow_resumes_follow(cx: &mut TestAppContext) {
        let source = "![[missing-picture.png]]";
        let note = format!(
            "{}Above marker α\n\n{source}\n\nAfter marker\n\n{}",
            "Earlier paragraph\n\n".repeat(40),
            "Later paragraph\n\n".repeat(40),
        );
        let block = note.find(source).unwrap()..note.find(source).unwrap() + source.len();
        let reference = note.find("Above marker").unwrap();
        let (reader, input, visual, directory) = live_fixture(cx, &note);
        visual.update(|_, cx| {
            reader_ui_state::install(&directory.path().join("writing-state"), cx);
            reader_ui_state::set_typewriter_mode(true, cx);
        });
        input.update(visual, |state, cx| {
            state.set_selected_range(block.start..block.start, cx)
        });
        block_draw(visual);
        // Read from the painted editor, the Live Preview host (#4007).
        use crate::reader_editor::viewport::test_support as viewport;
        let position = |visual: &mut VisualTestContext| {
            assert!(
                visual.update(|_, cx| reader_ui_state::typewriter_mode(cx)),
                "positive control: continuous centring is enabled"
            );
            assert!(
                reader.read_with(visual, |r, cx| r
                    .pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .live_host
                    .read(cx)
                    .is_typewriter()),
                "positive control: the painted editor centres"
            );
            let position = viewport::range_to_bounds(&reader, visual, &(reference..reference))
                .unwrap()
                .origin;
            assert!(
                viewport::input_bounds(&reader, visual).contains(&position),
                "positive control: the unchanged reference is visible"
            );
            assert!(
                viewport::scroll_offset(&reader, visual).y < px(-200.),
                "the editor is scrolled"
            );
            position
        };
        let before = position(visual);
        visual.simulate_keystrokes("escape");
        block_draw(visual);
        assert!(
            reader.read_with(visual, |r, cx| r.valid_block_focus(cx).is_some()),
            "Escape holds the rendered block"
        );
        assert_eq!(
            position(visual),
            before,
            "Escape preserves an actively followed view"
        );
        for key in ["enter", "f2"] {
            crate::reader_editor::block_entry::take_source_work_bytes();
            visual.simulate_keystrokes(key);
            block_draw(visual);
            assert_eq!(
                input.read_with(visual, |state, _| state.selected_range()),
                block
            );
            assert_eq!(position(visual), before, "{key}: retain the view");
            visual.simulate_keystrokes("escape");
            block_draw(visual);
            assert_eq!(position(visual), before);
            assert_eq!(
                crate::reader_editor::block_entry::take_source_work_bytes(),
                0,
                "typewriter block transitions do no whole-note source work"
            );
        }
        // A real caret movement ends the presentation pause. The fixture is
        // far from either document edge, so centring must visibly move it.
        let held_scroll = viewport::scroll_offset(&reader, visual);
        visual.simulate_keystrokes("right");
        block_draw(visual);
        assert!(visual.update(|_, cx| reader_ui_state::typewriter_mode(cx)));
        let scroll = viewport::scroll_offset(&reader, visual);
        assert!(
            (scroll.y - held_scroll.y).abs() > px(1.),
            "positive control: arrow movement resumes typewriter centring"
        );
        let caret = input.read_with(visual, |state, _| state.cursor());
        let bounds = viewport::range_to_bounds(&reader, visual, &(caret..caret)).unwrap();
        let view = viewport::input_bounds(&reader, visual);
        assert!(view.contains(&bounds.origin));
        assert!(
            (bounds.center().y - view.center().y).abs() < px(32.),
            "the moved caret is centred again"
        );
        input.read_with(visual, |state, _| assert_eq!(state.value().as_ref(), note));
        visual.update(|_, cx| reader_ui_state::set_typewriter_mode(false, cx));
    }

    #[gpui::test]
    fn block_status_reuses_paint_facts_and_observes_native_edits_before_save(
        cx: &mut TestAppContext,
    ) {
        let note = "Intro\n\n![[missing-picture.png]]\n\nEnd\n";
        let (reader, input, visual, directory) = live_fixture(cx, note);
        reader.read_with(visual, |r, cx| assert!(!r.source_indicator_dirty(cx)));
        crate::reader_editor::block_entry::take_source_work_bytes();
        block_draw(visual);
        reader.read_with(visual, |r, cx| assert!(!r.source_indicator_dirty(cx)));
        assert_eq!(
            crate::reader_editor::block_entry::take_source_work_bytes(),
            0,
            "unchanged paint does neither source copies nor status comparisons"
        );
        reader.update_in(visual, |r, window, cx| {
            input.update(cx, |state, cx| {
                assert!(state.replace_source_range(0..5, "Changed", window, cx));
            });
            // Query before the deferred SourceMutation subscriber adopts text.
            assert!(
                r.source_indicator_dirty(cx),
                "native revision is already dirty"
            );
            assert!(r.source_is_dirty(cx), "the independent action guard agrees");
        });
        assert_eq!(
            crate::reader_editor::block_entry::take_source_work_bytes(),
            0,
            "a new authored revision uses shared revision facts, without scanning status bytes"
        );
        input.read_with(visual, |i, _| {
            let _ = i.value();
        });
        assert!(
            crate::reader_editor::block_entry::take_source_work_bytes() >= note.len(),
            "positive control: legacy native materialization is still observed"
        );
        block_draw(visual);
        reader.update_in(visual, |r, _, cx| {
            let stamp = input.read(cx).source_stamp();
            assert!(r.source_indicator_dirty(cx));
            assert!(r.save_source(cx));
            assert_eq!(
                input.read(cx).source_stamp(),
                stamp,
                "Save changes only the baseline"
            );
            assert!(
                !r.source_indicator_dirty(cx),
                "the saved baseline invalidates paint facts"
            );
            assert!(!r.source_is_dirty(cx));
        });
        block_draw(visual);
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-z");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-z");
        block_draw(visual);
        reader.read_with(visual, |r, cx| {
            assert!(
                r.source_indicator_dirty(cx),
                "Undo differs from the saved baseline"
            );
            assert!(r.source_is_dirty(cx));
            assert_eq!(input.read(cx).value().as_ref(), note);
        });
        let saved = std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap();
        assert_eq!(saved, note.replacen("Intro", "Changed", 1));
    }

    #[gpui::test]
    fn block_keys_leave_ime_composition_and_commit_settle_alone(cx: &mut TestAppContext) {
        let note = "Intro\n\n![[missing.png]]\n\nEnd\n";
        let (reader, input, visual, _directory) = live_fixture(cx, note);
        input.update(visual, |i, cx| i.set_selected_range(5..5, cx));
        visual.simulate_keystrokes("f2");
        block_draw(visual);
        assert!(
            !input.read_with(visual, |i, _| i.selected_range().is_empty()),
            "positive control: F2 opens the image without an IME"
        );
        visual.simulate_keystrokes("escape");
        block_draw(visual);
        input.update_in(visual, |i, window, cx| {
            i.replace_and_mark_text_in_range(None, "か", None, window, cx);
        });
        block_draw(visual);
        for composing in [true, false] {
            let before =
                input.read_with(visual, |i, _| (i.value().to_string(), i.selected_range()));
            visual.simulate_keystrokes("f2");
            reader.update_in(visual, |r, _, cx| {
                r.enter_focused_block(
                    &gpui_component::input::Enter {
                        secondary: false,
                        shift: false,
                    },
                    cx,
                );
                assert!(r.close_rendered_block(cx));
            });
            block_draw(visual);
            input.read_with(visual, |i, cx| {
                assert_eq!(i.ime_composing(), composing);
                assert!(i.ime_settling(cx));
                assert_eq!((i.value().to_string(), i.selected_range()), before);
            });
            assert!(reader.read_with(visual, |r, _| r.renaming.is_none()));
            if composing {
                input.update_in(visual, |i, window, cx| {
                    let marked = i.marked_text_range(window, cx);
                    assert!(marked.is_some(), "positive control: real preedit");
                    i.replace_text_in_range(marked, "漢", window, cx);
                });
                block_draw(visual);
            }
        }
        visual.executor().advance_clock(
            super::super::ime_guard::IME_SETTLE + std::time::Duration::from_millis(100),
        );
        visual.simulate_keystrokes("f2");
        block_draw(visual);
        input.read_with(visual, |i, _| {
            let text = i.value();
            let start = text.find("![[").unwrap();
            assert_eq!(
                i.selected_range(),
                start..start + "![[missing.png]]".len(),
                "positive control: F2 works again after settle"
            );
        });
    }

    /// #1642: a press on a rendered image lands on its embed's source, not on
    /// the raw text that happens to lie under the pointer.
    #[gpui::test]
    fn a_press_on_a_rendered_image_lands_on_its_embed(cx: &mut TestAppContext) {
        let note = "Intro\n\n![[a-missing-picture-with-a-long-name.png]]\n\nEnd\n";
        let embed = note.find("![[").unwrap();
        let (_reader, input, visual, _directory) = live_fixture(cx, note);
        let image = visual
            .debug_bounds("live-image-unavailable")
            .expect("positive control: the image block is rendered");
        // Right of the start, where the raw source under the pointer is the
        // middle of the embed.
        press(visual, point(image.center().x, image.center().y), 1);
        block_draw(visual);
        input.read_with(visual, |input, _| {
            assert_eq!(input.selected_range(), embed..embed);
        });
    }

    /// #1621: Enter on the blank lines after a long CSS fence at the end of a
    /// note, below a heading, a long link, a table and a callout. Each edit
    /// frame is drawn before the background classification returns, as on a
    /// slow machine. That frame drew the whole note as source with no anchor:
    /// the rows above changed height and the view jumped on every Enter.
    #[gpui::test]
    fn enter_after_a_fence_below_rendered_blocks_keeps_the_view(cx: &mut TestAppContext) {
        use okilum_shell_text::input_anchor_tests::assert_held;
        let css: String = (0..60)
            .map(|i| format!("  .rule-{i} {{ padding: {i}px; }}\n"))
            .collect();
        let note = format!(
            "# Days Gone\n\n## Section\n\n[a long link label](https://example.com/{})\n\n\
             | a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |\n\n> [!note] Callout\n> body\n\n\
             ```css\n{css}```\n\n",
            "x".repeat(300)
        );
        let (reader, visual, _directory) = fixture(cx, &note);
        visual.simulate_resize(size(px(1000.), px(600.)));
        reader.update_in(visual, |r, window, cx| {
            if !r.pane.editing.as_ref().unwrap().live_preview.enabled {
                r.toggle_live_preview(window, cx);
            }
        });
        visual.run_until_parked();
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        input.update(visual, |input, cx| {
            input.set_selected_range(note.len()..note.len(), cx)
        });
        let bounds = crate::reader_editor::viewport::test_support::input_bounds(&reader, visual);
        visual.simulate_event(ScrollEvent {
            position: bounds.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-100_000.))),
            ..Default::default()
        });
        visual.run_until_parked();
        // The closing fence line, a few rows above the caret.
        let reference = note.rfind("```").unwrap();
        draw_live(&reader, reference, visual);
        visual.run_until_parked();
        let mut before = draw_live(&reader, reference, visual);
        assert!(
            crate::reader_editor::viewport::test_support::scroll_offset(&reader, visual).y
                < px(-200.),
            "positive control: the editor is scrolled"
        );
        input.read_with(visual, |input, _| {
            assert!(input.value().starts_with("# Days Gone"));
        });
        assert!(before.caret.is_some() && before.reference.is_some());
        for key in 1..=8 {
            visual.update(|window, cx| {
                window.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
            });
            let edit = draw_live(&reader, reference, visual);
            input.read_with(visual, |input, _| {
                assert_eq!(
                    input.value().len(),
                    note.len() + key,
                    "Enter {key} reached the editor"
                )
            });
            assert_held(
                &before,
                &edit,
                &format!("Enter {key}, before classification"),
            );
            visual.run_until_parked();
            let adopted = draw_live(&reader, reference, visual);
            assert_held(
                &edit,
                &adopted,
                &format!("Enter {key}, classification adopted"),
            );
            // Blocks measured in that frame take their height in the next one.
            visual.run_until_parked();
            let settled = draw_live(&reader, reference, visual);
            assert_held(&adopted, &settled, &format!("Enter {key}, settled"));
            before = settled;
        }
    }

    #[gpui::test]
    fn save_echo_batches_preserve_editor_projection_and_viewport(cx: &mut TestAppContext) {
        let original = format!(
            "# Echo\n\n{}",
            "**Bold** wrapped paragraph with [[target|label]].\n\n".repeat(80)
        );
        let (reader, visual, dir) = fixture(cx, &original);
        reader.update_in(visual, |r, window, cx| {
            r.toggle_live_preview(window, cx);
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .input
                .update(cx, |input, cx| {
                    input.enable_layout_diagnostics();
                    input.set_value(format!("{original}Saved\n"), window, cx);
                });
            assert!(r.save_source(cx));
        });
        visual.run_until_parked();
        crate::reader_editor::viewport::test_support::set_scroll_offset(
            &reader,
            visual,
            point(px(0.), px(-120.)),
        );
        visual.run_until_parked();
        let snapshot = |r: &Reader, cx: &App| {
            let e = r.pane.editing.as_ref().unwrap();
            let input = e.input.read(cx);
            (
                e.input.entity_id(),
                input.source_stamp(),
                e.live_host.read(cx).presentation_epoch(),
                input.selected_range(),
                e.scroll_offset(cx),
                input.value().to_string(),
            )
        };
        let before = reader.read_with(visual, snapshot);
        let work = reader.read_with(visual, |r, _| {
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .completed_navigation_bytes()
        });
        assert!(
            !work.is_empty(),
            "actual classification worker positive control"
        );
        let accepted = reader.read_with(visual, |r, _| {
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .accepted
                .clone()
                .unwrap()
        });
        assert!(
            before.4.y < px(0.),
            "positive control: genuinely scrolled editor"
        );
        for _ in 0..3 {
            // Same bytes, new metadata: includes sync/save echo that must still be indexed.
            let path = dir.path().join("vault/note.md");
            let bytes = std::fs::read(&path).unwrap();
            std::fs::write(&path, bytes).unwrap();
            reader.update_in(visual, |r, window, cx| {
                r.apply_vault_changes(
                    okilum_core::Changes {
                        changed: ["note.md".to_owned()].into(),
                        directories: [String::new()].into(),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            visual.run_until_parked();
            assert_eq!(reader.read_with(visual, snapshot), before);
            reader.read_with(visual, |r, cx| {
                assert_eq!(
                    r.pane
                        .editing
                        .as_ref()
                        .unwrap()
                        .live_preview
                        .completed_navigation_bytes(),
                    work,
                    "same-byte metadata echo cannot reparse classification"
                );
                let (_, report) = okilum_core::open_diagnostics::capture(|| {
                    assert!(r
                        .checked_live_provider(
                            r.pane.editing.as_ref().unwrap().live_preview.origin.reader,
                            cx
                        )
                        .is_some());
                });
                assert!(!report.counts.contains_key("link_parse_bytes"));
                assert!(!report.phases.contains_key("parse"));
            });
            reader.read_with(visual, |r, _| {
                assert!(Arc::ptr_eq(
                    &accepted,
                    r.pane
                        .editing
                        .as_ref()
                        .unwrap()
                        .live_preview
                        .accepted
                        .as_ref()
                        .unwrap()
                ))
            });
        }
        // Different bytes must not be hidden by the echo guard.
        std::fs::write(dir.path().join("vault/note.md"), "# Real external change\n").unwrap();
        reader.update_in(visual, |r, window, cx| {
            r.apply_vault_changes(
                okilum_core::Changes {
                    changed: ["note.md".to_owned()].into(),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        visual.run_until_parked();
        let after = reader.read_with(visual, snapshot);
        assert_ne!(after.1, before.1);
        assert_eq!(after.5, "# Real external change\n");
    }

    #[gpui::test]
    fn layout_counter_sampling_does_not_request_presentation_changes(cx: &mut TestAppContext) {
        let (reader, visual, _) = fixture(cx, ORIGINAL);
        reader.update_in(visual, |r, window, cx| {
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .input
                .update(cx, |input, _| input.enable_layout_diagnostics());
            r.toggle_live_preview(window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            let editing = r.pane.editing.as_ref().unwrap();
            let input = editing.input.read(cx);
            let counts = input.layout_diagnostics().unwrap();
            let epoch = editing.live_host.read(cx).presentation_epoch();
            for _ in 0..100 {
                assert_eq!(input.layout_diagnostics(), Some(counts));
                assert_eq!(editing.live_host.read(cx).presentation_epoch(), epoch);
            }
        });
    }

    #[gpui::test]
    fn find_returns_to_source_and_live_preview_closes_source_search(cx: &mut TestAppContext) {
        let (reader, visual, _) = fixture(cx, ORIGINAL);
        reader.update_in(visual, |r, window, cx| {
            r.open_source_find(cx);
            assert!(
                r.pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .input
                    .read(cx)
                    .search_session()
                    .open
            );
            r.toggle_live_preview(window, cx);
            let input = r.pane.editing.as_ref().unwrap().input.clone();
            assert!(!input.read(cx).search_session().open);
            // Positive control: native search must be disabled while projected.
            input.update(cx, |input, cx| input.open_search(false, cx));
            assert!(!input.read(cx).search_session().open);
            let stamp = input.read(cx).source_stamp();
            r.open_source_find(cx);
            assert!(!r.pane.editing.as_ref().unwrap().live_preview.enabled);
            assert!(input.read(cx).search_session().open);
            assert_eq!(input.read(cx).source_stamp(), stamp);
            assert_eq!(input.read(cx).value().as_ref(), ORIGINAL);
        });
    }

    #[gpui::test]
    fn closing_find_restores_live_preview_but_preserves_source(cx: &mut TestAppContext) {
        let (reader, visual, _) = fixture(cx, ORIGINAL);
        reader.update_in(visual, |r, window, cx| r.toggle_live_preview(window, cx));
        visual.run_until_parked();
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        let stamp = input.read_with(visual, |input, _| input.source_stamp());
        // The menu action, including repeated activation, must remember Live Preview.
        reader.update_in(visual, |r, window, cx| {
            r.open_find(window, cx);
            r.open_find(window, cx);
            assert!(!r.pane.editing.as_ref().unwrap().live_preview.enabled);
            assert!(input.read(cx).search_session().open);
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            assert!(!input.read(cx).search_session().open);
            assert!(r.pane.editing.as_ref().unwrap().live_preview.enabled);
            assert_eq!(input.read(cx).source_stamp(), stamp);
            assert_eq!(input.read(cx).value().as_ref(), ORIGINAL);
        });
        // The toolbar close uses this same EditorState close notification.
        reader.update_in(visual, |r, window, cx| r.open_find(window, cx));
        input.update(visual, |input, cx| input.close_search(cx));
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert!(r.pane.editing.as_ref().unwrap().live_preview.enabled)
        });
        reader.update_in(visual, |r, window, cx| {
            r.toggle_live_preview(window, cx);
            r.open_find(window, cx);
        });
        input.update(visual, |input, cx| input.close_search(cx));
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert!(!r.pane.editing.as_ref().unwrap().live_preview.enabled)
        });
    }

    /// #2484: a successful Source search must keep its actual glyph position
    /// when the large document returns to projected layout. The caret remains
    /// elsewhere: Find does not move the editing selection.
    #[gpui::test]
    fn issue2484_large_find_close_keeps_match_visible(cx: &mut TestAppContext) {
        use gpui_component::WindowExt as _;
        let query = "Concurrent identical first submissions";
        let block = "## Section\n\nA public **paragraph** with `code` and enough text to wrap. ".to_owned()
            + &"More documentation text. ".repeat(12)
            + "\n\n> A quoted explanation.\n\n- First list entry\n- Second list entry\n\n```rust\nfn example() {}\n```\n\n";
        let note = format!(
            "# Large public note\n\n{}## Acceptance\n\n1. {query} return one original conversation.\n\n{}",
            block.repeat(220), block.repeat(90)
        );
        assert!(note.len() >= 120 * 1024);
        let (reader, visual, _directory) = fixture(cx, &note);
        visual.simulate_resize(size(px(1600.), px(1000.)));
        reader.update_in(visual, |r, window, cx| r.toggle_live_preview(window, cx));
        visual.run_until_parked();
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        let untouched = input.read_with(visual, |i, _| (i.source_stamp(), i.selected_range()));
        let at = note.find(query).unwrap();
        reader.update_in(visual, |r, window, cx| {
            // A cold heading/Back handoff can finish after Find is opened.
            // Search leaves the editing selection unchanged, so revision and
            // selection alone cannot cancel that earlier placement.
            r.place_editor_at_reader(
                input.clone(),
                (
                    2,
                    r.pane.note_canonical_source.clone().unwrap(),
                    r.pane.note_source.clone(),
                ),
                window,
                cx,
            );
            r.open_find(window, cx);
        });
        visual.run_until_parked();
        input.update(visual, |i, cx| {
            i.set_search_query(query, false, cx);
            assert_eq!(i.next_search_match(cx), Some(at..at + query.len()));
            assert_eq!(i.search_session().matcher.len(), 1);
            assert_eq!(i.search_session().matcher.current_match_index(), 0);
        });
        visual.run_until_parked();
        let before = input.read_with(visual, |i, _| {
            let bounds = i
                .range_to_bounds(&(at..at + query.len()))
                .expect("Source match has painted geometry");
            assert!(
                i.input_bounds().contains(&bounds.center()),
                "1/1 match is visible in Source"
            );
            diagnostic_error!("ISSUE2484_FIND_POSITIVE_CONTROL=1/1 y={:?}", bounds.top());
            bounds.top() - i.input_bounds().top()
        });
        input.update(visual, |i, cx| i.close_search(cx));
        visual.run_until_parked();
        for _ in 0..4 {
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.run_until_parked();
        }
        reader.read_with(visual, |r, cx| {
            assert!(r.live_preview_shown());
            assert!(
                r.link_notice.is_none(),
                "reachable landing: {:?}",
                r.link_notice
            );
            let i = input.read(cx);
            assert_eq!(i.value().as_ref(), note);
            assert_eq!(
                (i.source_stamp(), i.selected_range()),
                untouched,
                "Find and projection do not edit or move the editing caret"
            );
            let bounds = i
                .range_to_bounds(&(at..at + query.len()))
                .expect("#2484: match must remain laid out after Find closes");
            assert!(
                i.input_bounds().contains(&bounds.center()),
                "#2484: match must remain visible"
            );
            let after = bounds.top() - i.input_bounds().top();
            assert!(
                (after - before).abs() < px(1.),
                "#2484: matched row moved: {before:?} -> {after:?}"
            );
        });
        reader.update(visual, |r, cx| {
            r.link_notice = Some("The document did not finish rendering at the requested position. Heading/Back landing failed; try again.".into());
            cx.notify();
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert_eq!(
                window.notifications(cx).len(),
                1,
                "positive control: the stale landing error is actually displayed"
            )
        });
        input.update_in(visual, |i, window, cx| {
            i.set_selected_range(at..at, cx);
            i.replace_text_in_range(None, "x", window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert!(
                r.link_notice.is_none(),
                "an obsolete landing error must not remain while editing"
            )
        });
        reader.read_with(visual, |r, _| {
            assert!(
                r.displayed_notice.is_none(),
                "typing immediately retires the presented landing notice"
            );
        });
        // The existing notification lifecycle keeps an exiting toast mounted
        // for 200 ms, ticking every 50 ms. No further edit or autosave (300 ms)
        // is needed to finish its normal dismissal.
        visual.executor().advance_clock(Duration::from_millis(250));
        visual.run_until_parked();
        visual.update(|window, cx| {
            assert!(
                window.notifications(cx).is_empty(),
                "editing must retire the displayed toast, not just its backing field"
            )
        });
        visual.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        });
        visual.run_until_parked();
        input.read_with(visual, |i, _| {
            assert_eq!(i.value().as_ref(), note, "Undo after returning from Find")
        });
    }

    #[gpui::test]
    fn issue2484_large_heading_landing_prepares_without_painted_list(cx: &mut TestAppContext) {
        let note = format!(
            "# Start\n\n{}## Landing\n\n{}",
            "A paragraph of public documentation.\n\n".repeat(2600),
            "Tail.\n\n".repeat(4500)
        );
        assert!(note.len() >= 120 * 1024);
        let (reader, visual, _directory) = fixture(cx, &note);
        let block = reader.read_with(visual, |r, _| {
            r.pane
                .outline
                .iter()
                .find(|h| h.text == "Landing")
                .unwrap()
                .target
                .block
        });
        reader.update_in(visual, |r, _, cx| {
            // Session restoration can publish a prepared replacement while the
            // editor is already visible. This new list has never been painted.
            r.pane.content = cx.new(|cx| TextViewState::markdown(&note, cx).scrollable(true));
            assert_eq!(r.pane.content.read(cx).list_state().item_count(), 0);
            r.scroll_to_block(block, cx);
        });
        for _ in 0..105 {
            visual.executor().advance_clock(Duration::from_millis(50));
            visual.run_until_parked();
        }
        reader.read_with(visual, |r, cx| {
            assert!(
                r.pane.navigation.pending_landing.is_none(),
                "reachable heading must finish"
            );
            assert!(
                r.link_notice.is_none(),
                "#2484: hidden Reader landing failed: {:?}",
                r.link_notice
            );
            assert_eq!(
                r.pane
                    .content
                    .read(cx)
                    .list_state()
                    .logical_scroll_top()
                    .item_ix,
                block
            );
        });
    }

    #[gpui::test]
    fn issue2484_large_live_heading_and_back_land_on_visible_editor(cx: &mut TestAppContext) {
        let note = format!(
            "# Start\n\n{}## Landing\n\n{}",
            "Public **documentation** paragraph.\n\n".repeat(3200),
            "Following paragraph.\n\n".repeat(900)
        );
        assert!(note.len() >= 120 * 1024);
        let line = note[..note.find("## Landing").unwrap()]
            .bytes()
            .filter(|b| *b == b'\n')
            .count();
        let (reader, visual, _directory) = fixture(cx, &note);
        reader.update_in(visual, |r, window, cx| {
            r.toggle_live_preview(window, cx);
            r.open_note_at("note.md", None, Some("Landing"), window, cx);
        });
        for _ in 0..8 {
            visual.run_until_parked();
            visual.executor().advance_clock(Duration::from_millis(50));
        }
        reader.read_with(visual, |r, cx| {
            assert!(r.live_preview_shown(), "heading keeps Live Preview");
            let e = r.pane.editing.as_ref().unwrap();
            let i = e.input.read(cx);
            assert_eq!(
                e.top_visible_line(cx),
                Some(line),
                "large heading is visible"
            );
            assert_eq!(i.cursor_position().line as usize, line);
            assert!(r.link_notice.is_none(), "{:?}", r.link_notice);
        });
        reader.update_in(visual, |r, window, cx| {
            r.open_note("target.md", None, window, cx)
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, _| {
            assert_eq!(
                r.pane.current_rel, "target.md",
                "navigation positive control"
            )
        });
        reader.update_in(visual, |r, window, cx| r.history_move(-1, window, cx));
        for _ in 0..110 {
            visual.run_until_parked();
            visual.executor().advance_clock(Duration::from_millis(50));
        }
        reader.read_with(visual, |r, cx| {
            assert_eq!(r.pane.current_rel, "note.md");
            assert!(r.live_preview_shown(), "Back keeps Live Preview");
            assert_eq!(
                r.pane.editing.as_ref().unwrap().top_visible_line(cx),
                Some(line),
                "Back restores the large-note heading"
            );
            assert!(r.pane.navigation.pending_landing.is_none());
            assert!(
                r.link_notice.is_none(),
                "Back must not time out: {:?}",
                r.link_notice
            );
        });
    }

    #[gpui::test]
    fn issue2484_closed_find_supersedes_pending_editor_handoff(cx: &mut TestAppContext) {
        let (reader, visual, _directory) = fixture(cx, ORIGINAL);
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        let untouched = input.read_with(visual, |i, _| (i.source_stamp(), i.selected_range()));
        reader.update_in(visual, |r, window, cx| {
            r.place_editor_at_reader(
                input.clone(),
                (
                    1,
                    r.pane.note_canonical_source.clone().unwrap(),
                    r.pane.note_source.clone(),
                ),
                window,
                cx,
            );
            let activation = input.read(cx).search_activation_revision();
            r.open_find(window, cx);
            assert!(
                input.read(cx).search_activation_revision() > activation,
                "positive control: Find really opened"
            );
            input.update(cx, |i, cx| i.close_search(cx));
            assert!(
                !input.read(cx).search_session().open,
                "Find closed before the old placement can complete"
            );
        });
        visual.run_until_parked();
        input.read_with(visual, |i, _| {
            assert_eq!((i.source_stamp(), i.selected_range()), untouched, "a completed Find supersedes the old Reader position even without an edit or caret move");
            assert_eq!(i.value().as_ref(), ORIGINAL);
        });
    }

    #[gpui::test]
    fn issue2484_editor_handoff_preserves_later_sidebar_focus(cx: &mut TestAppContext) {
        let (reader, visual, _directory) = fixture(cx, ORIGINAL);
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        reader.update_in(visual, |r, window, cx| {
            r.place_editor_at_reader(
                input.clone(),
                (
                    1,
                    r.pane.note_canonical_source.clone().unwrap(),
                    r.pane.note_source.clone(),
                ),
                window,
                cx,
            );
            r.focus_sidebar_search(window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| {
            assert_eq!(
                input.read(cx).cursor_position().line,
                2,
                "positive control: the Reader-to-editor placement completed"
            );
            assert!(
                r.sidebar_search_focus.is_focused(window),
                "a late landing must not steal focus from the next action"
            );
            assert_eq!(input.read(cx).value().as_ref(), ORIGINAL);
        });
    }

    #[gpui::test]
    fn theme_changes_reuse_classification_without_editing_source(cx: &mut TestAppContext) {
        let (reader, visual, directory) = fixture(cx, ORIGINAL);
        reader.update_in(visual, |r, window, cx| r.toggle_live_preview(window, cx));
        visual.run_until_parked();
        let (accepted, stamp, height) = reader.read_with(visual, |r, cx| {
            let editing = r.pane.editing.as_ref().unwrap();
            (
                editing.live_preview.accepted.clone().unwrap(),
                editing.input.read(cx).source_stamp(),
                editing.input.read(cx).line_height(),
            )
        });
        for mode in [
            gpui_component::ThemeMode::Dark,
            gpui_component::ThemeMode::Light,
        ] {
            visual.update(|window, cx| set_appearance(Some(mode), None, window, cx));
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            reader.read_with(visual, |r, cx| {
                let editing = r.pane.editing.as_ref().unwrap();
                assert!(Arc::ptr_eq(
                    &accepted,
                    editing.live_preview.accepted.as_ref().unwrap()
                ));
                assert_eq!(
                    editing.live_preview.colors.get(),
                    Some(projection_colors(cx))
                );
                assert_eq!(editing.input.read(cx).source_stamp(), stamp);
                assert_eq!(editing.input.read(cx).value().as_ref(), ORIGINAL);
                assert_eq!(editing.input.read(cx).line_height(), height);
                assert!(!editing.store.dirty());
            });
            let epoch = reader.read_with(visual, |r, cx| {
                r.pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .live_host
                    .read(cx)
                    .presentation_epoch()
            });
            visual.update(|window, cx| window.draw(cx).clear(cx));
            reader.read_with(visual, |r, cx| {
                assert_eq!(
                    r.pane
                        .editing
                        .as_ref()
                        .unwrap()
                        .live_host
                        .read(cx)
                        .presentation_epoch(),
                    epoch,
                    "unchanged palette must not reinstall its provider on redraw"
                );
            });
        }
        assert_eq!(
            std::fs::read(directory.path().join("vault/note.md")).unwrap(),
            ORIGINAL.as_bytes()
        );
    }

    #[gpui::test]
    fn latest_only_classification_rejects_stale_notes_and_preserves_large_source(
        cx: &mut TestAppContext,
    ) {
        let (reader, visual, directory) = fixture(cx, ORIGINAL);
        let input = reader.update_in(visual, |r, window, cx| {
            r.toggle_live_preview(window, cx);
            let editing = r.pane.editing.as_ref().unwrap();
            assert!(
                editing.live_preview.in_flight.get(),
                "positive control: actual background classification started"
            );
            let input = editing.input.clone();
            input.update(cx, |s, cx| {
                s.replace_text_in_range(Some(0..0), "first ", window, cx)
            });
            input.update(cx, |s, cx| {
                s.replace_text_in_range(Some(0..0), "latest ", window, cx)
            });
            input
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            let e = r.pane.editing.as_ref().unwrap();
            assert!(!e.live_preview.in_flight.get() && e.live_preview.queued.is_none());
            let p = e.live_preview.accepted.as_ref().unwrap();
            assert_eq!(p.source().stamp, input.read(cx).source_stamp());
            assert_eq!(
                p.source().text.as_ref(),
                ORIGINAL.replacen('\u{feff}', "\u{feff}latest first ", 1)
            );
            let display = p.compose(p.source(), &ActiveSource::default()).unwrap();
            assert_ne!(
                display.text(),
                p.source().text.as_ref(),
                "positive control: non-active Markdown is concealed"
            );
        });
        reader.update_in(visual, |r, window, cx| {
            input.update(cx, |s, cx| {
                s.replace_text_in_range(Some(0..0), "pending ", window, cx)
            });
            r.schedule_live_preview(cx);
            assert!(r
                .pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .in_flight
                .get());
            assert!(r.leave_source(cx));
            r.open_note("target.md", None, window, cx);
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, _, _| {
            assert_eq!(
                r.pane.current_rel, "target.md",
                "actual next note was accepted"
            );
            assert_ne!(
                r.pane
                    .editing
                    .as_ref()
                    .expect("chosen editor restored after selection")
                    .input,
                input,
                "the next note owns a new actual editor"
            );
            assert!(
                r.source_live_preview(),
                "actual note selection restores the chosen Live Preview mode"
            );
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            let e = r.pane.editing.as_ref().unwrap();
            assert_ne!(e.input, input);
            assert_eq!(
                e.live_preview
                    .accepted
                    .as_ref()
                    .unwrap()
                    .source()
                    .text
                    .as_ref(),
                "# Other\n\n**target**\n"
            );
            assert_eq!(e.input.read(cx).value().as_ref(), "# Other\n\n**target**\n");
        });
        let large = format!(
            "# {}\r\n",
            "🧠".repeat(okilum_core::source_classifier::MAX_BYTES / 4 + 1)
        );
        reader.update_in(visual, |r, window, cx| {
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .input
                .update(cx, |s, cx| s.set_value(large.clone(), window, cx));
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            let e = r.pane.editing.as_ref().unwrap();
            assert!(e.live_preview.accepted.is_none());
            assert_eq!(e.input.read(cx).value().as_ref(), large);
        });
        assert_eq!(
            std::fs::read_to_string(directory.path().join("vault/target.md")).unwrap(),
            "# Other\n\n**target**\n"
        );
    }

    #[gpui::test]
    fn glyph_toggle_preserves_buffer_undo_copy_and_durable_conflict(cx: &mut TestAppContext) {
        let (reader, visual, directory) = fixture(cx, ORIGINAL);
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        let stamp = input.read_with(visual, |i, _| i.source_stamp());
        let toggle = visual.debug_bounds("reader-live-preview").unwrap().center();
        visual.simulate_click(toggle, Modifiers::default());
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            assert!(r.pane.editing.as_ref().unwrap().live_preview.enabled);
            assert_eq!(input.read(cx).source_stamp(), stamp);
            assert_eq!(input.read(cx).value().as_ref(), ORIGINAL);
            assert!(!r.pane.editing.as_ref().unwrap().store.dirty());
        });
        reader.update_in(visual, |_, window, cx| {
            input.update(cx, |i, cx| {
                i.set_selected_range(0..ORIGINAL.len(), cx);
                assert_eq!(
                    i.text_for_range(0..ORIGINAL.encode_utf16().count(), &mut None, window, cx)
                        .as_deref(),
                    Some(ORIGINAL)
                );
            })
        });
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-c");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-c");
        visual.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some(ORIGINAL)
            )
        });
        reader.update_in(visual, |_, window, cx| {
            input.update(cx, |i, cx| {
                i.set_selected_range(0..0, cx);
                i.replace_text_in_range(Some(0..0), "local ", window, cx);
            })
        });
        visual.run_until_parked();
        // Actual toolbar clicks must not save on focus loss or create history
        // transactions. The single mode toggle offers the other mode (#992).
        for id in ["reader-source", "reader-live-preview"] {
            assert!(visual
                .debug_bounds(if id == "reader-source" {
                    "reader-live-preview"
                } else {
                    "reader-source"
                })
                .is_none());
            let toggle = visual.debug_bounds(id).unwrap().center();
            visual.simulate_click(toggle, Modifiers::default());
            visual.run_until_parked();
        }
        reader.read_with(visual, |r, _| {
            assert!(r.pane.editing.as_ref().unwrap().live_preview.enabled)
        });
        assert_eq!(
            std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
            ORIGINAL
        );
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-z");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-z");
        visual.run_until_parked();
        input.read_with(visual, |i, _| assert_eq!(i.value().as_ref(), ORIGINAL));
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-shift-z");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-y");
        visual.run_until_parked();
        input.read_with(visual, |i, _| {
            assert_eq!(
                i.value().as_ref(),
                ORIGINAL.replacen('\u{feff}', "\u{feff}local ", 1)
            )
        });
        std::fs::write(directory.path().join("vault/note.md"), "external").unwrap();
        reader.update_in(visual, |r, _, cx| {
            assert!(!r.save_source(cx));
            assert!(r.pane.editing.as_ref().unwrap().conflict_detected);
        });
        let journal = std::fs::read_dir(directory.path().join("state/editor-drafts"))
            .unwrap()
            .flatten()
            .find(|e| e.path().extension().is_some_and(|x| x == "json"))
            .unwrap()
            .path();
        let draft: serde_json::Value =
            serde_json::from_slice(&std::fs::read(journal).unwrap()).unwrap();
        assert_eq!(
            draft["text"].as_str(),
            Some(ORIGINAL.replacen('\u{feff}', "\u{feff}local ", 1).as_str())
        );
        assert_eq!(
            std::fs::read_to_string(directory.path().join("vault/note.md")).unwrap(),
            "external"
        );
    }
    #[gpui::test]
    fn native_reveal_drag_graphemes_and_ime_bridge_keep_source_coordinates(
        cx: &mut TestAppContext,
    ) {
        let original = "# Title\n\n**Ж** e\u{301} 🧠\n\nend\n";
        let (reader, visual, _directory) = fixture(cx, original);
        reader.update_in(visual, |r, window, cx| r.toggle_live_preview(window, cx));
        visual.run_until_parked();
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        let start = original.find('Ж').unwrap();
        let end = original.find('🧠').unwrap();
        let from = crate::reader_editor::viewport::test_support::range_to_bounds(
            &reader,
            visual,
            &(start..start + 2),
        )
        .unwrap()
        .center();
        visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let to = {
            let bounds = crate::reader_editor::viewport::test_support::range_to_bounds(
                &reader,
                visual,
                &(end..end + 4),
            )
            .unwrap();
            point(bounds.right(), bounds.center().y)
        };
        visual.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        input.read_with(visual, |i, _| {
            let selection = i.selected_range();
            assert!(
                original.is_char_boundary(selection.start)
                    && original.is_char_boundary(selection.end)
            );
            assert!(
                original[selection].contains("e\u{301} 🧠"),
                "drag selects authored Unicode through reveal"
            );
            assert_eq!(i.value().as_ref(), original);
        });
        let combining = original.find("e\u{301}").unwrap();
        reader.update_in(visual, |_, _, cx| {
            input.update(cx, |i, cx| i.set_selected_range(combining..combining, cx))
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("right");
        input.read_with(visual, |i, _| {
            assert_eq!(i.cursor(), combining + "e\u{301}".len())
        });
        visual.simulate_keystrokes("left");
        input.read_with(visual, |i, _| assert_eq!(i.cursor(), combining));
        visual.simulate_keystrokes("home");
        input.read_with(visual, |i, _| {
            assert_eq!(i.cursor(), original.find("**Ж").unwrap())
        });
        visual.simulate_keystrokes("end");
        input.read_with(visual, |i, _| assert_eq!(i.cursor(), end + 4));
        reader.update_in(visual, |_, window, cx| {
            input.update(cx, |i, cx| {
                let eof = original.encode_utf16().count();
                i.replace_and_mark_text_in_range(Some(eof..eof), "中", Some(0..1), window, cx);
                assert_eq!(i.marked_text_range(window, cx), Some(eof..eof + 1));
                assert_eq!(i.value().as_ref(), format!("{original}中"));
                i.unmark_text(window, cx);
            })
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| r.toggle_live_preview(window, cx));
        #[cfg(target_os = "macos")]
        visual.simulate_keystrokes("cmd-z");
        #[cfg(not(target_os = "macos"))]
        visual.simulate_keystrokes("ctrl-z");
        visual.run_until_parked();
        input.read_with(visual, |i, _| assert_eq!(i.value().as_ref(), original));
    }
    fn legacy_equivalent(actual: &dyn SourceProjection, expected: &dyn SourceProjection) {
        use okilum_shell_editor::projection::{ConcealBias, ProjectedByte, SourceByte};
        assert_eq!(actual.source().stamp, expected.source().stamp);
        assert_eq!(actual.text(), expected.text());
        assert_eq!(actual.styles(), expected.styles());
        assert_eq!(actual.line_scales(), expected.line_scales());
        assert_eq!(actual.blocks(), expected.blocks());
        assert_eq!(
            format!("{:?}", actual.markers()),
            format!("{:?}", expected.markers())
        );
        for offset in 0..=actual.source().text.len() {
            for bias in [ConcealBias::Left, ConcealBias::Right] {
                assert_eq!(
                    actual.to_projected(SourceByte(offset), bias),
                    expected.to_projected(SourceByte(offset), bias)
                );
            }
        }
        for offset in 0..=actual.text().len() {
            for bias in [ConcealBias::Left, ConcealBias::Right] {
                assert_eq!(
                    actual.to_source(ProjectedByte(offset), bias),
                    expected.to_source(ProjectedByte(offset), bias)
                );
            }
        }
        for marker in actual.markers() {
            assert_eq!(
                actual.marker_scope_is_raw(&marker.scope),
                expected.marker_scope_is_raw(&marker.scope)
            );
        }
    }

    #[gpui::test]
    fn actual_latest_inputs_keep_legacy_metadata_and_one_navigation_producer(
        cx: &mut TestAppContext,
    ) {
        let original = "# Heading\r\n\r\n| a | b |\r\n| - | - |\r\n| c | d |\r\n\r\n**tail** e\u{301} 👩‍💻 [[target|alias]]\r\n";
        let (reader, visual, _dir) = fixture(cx, original);
        reader.update_in(visual, |r, window, cx| r.set_live_preview(true, window, cx));
        visual.run_until_parked();
        let held = reader.read_with(visual, |r, _| {
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .accepted
                .clone()
                .unwrap()
        });
        let expected = CachedProvider::classify(held.source().clone());
        for insert in ["x", "y"] {
            reader.update_in(visual, |r, window, cx| {
                let input = r.pane.editing.as_ref().unwrap().input.clone();
                input.update(cx, |i, cx| {
                    let at = i.value().find("** e").unwrap();
                    i.set_selected_range(at..at, cx);
                    i.replace(insert, window, cx);
                });
                r.schedule_live_preview(cx);
                let e = r.pane.editing.as_ref().unwrap();
                assert!(Arc::ptr_eq(
                    e.live_preview.accepted.as_ref().unwrap(),
                    &held
                ));
                let snapshot = input.read(cx).source_snapshot();
                let active = ActiveSource {
                    anchor: okilum_shell_editor::projection::SourceByte(snapshot.text.len()),
                    head: okilum_shell_editor::projection::SourceByte(snapshot.text.len()),
                    ..Default::default()
                };
                let actual = held.compose(&snapshot, &active).unwrap();
                let reference = expected.compose(&snapshot, &active).unwrap();
                legacy_equivalent(actual.as_ref(), reference.as_ref());
                assert!(
                    !actual.blocks().is_empty(),
                    "rendered table above dirty tail remains rendered"
                );
            });
        }
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            let e = r.pane.editing.as_ref().unwrap();
            let source = e.input.read(cx).value();
            assert!(source.contains("tailxy"));
            assert!(r
                .checked_live_provider(e.live_preview.origin.reader, cx)
                .is_some());
            let reports = &e.live_preview.worker_reports;
            assert_eq!(
                reports.len(),
                3,
                "initial cold, old physical job, latest queued job"
            );
            assert_eq!(reports[0].counts["link_parse_bytes"], original.len() as u64);
            assert_eq!(
                reports[1].counts["link_parse_bytes"],
                (original.len() + 1) as u64
            );
            assert_eq!(reports[2].counts["link_parse_bytes"], source.len() as u64);
            assert!(reports.iter().all(|r| r.phases["parse"].calls > 0));
            assert!(!e.live_preview.in_flight.get() && e.live_preview.queued.is_none());
        });
    }

    #[gpui::test]
    fn actual_refusal_restore_and_binding_checks_do_not_adopt_old_work(cx: &mut TestAppContext) {
        let (reader, visual, _dir) = fixture(cx, ORIGINAL);
        reader.update_in(visual, |r, window, cx| {
            r.set_live_preview(true, window, cx);
            let old_key = r
                .pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .running
                .as_ref()
                .unwrap()
                .key
                .clone();
            r.set_live_preview(false, window, cx); // Refusal supersedes before return.
            r.set_live_preview(true, window, cx); // Same bytes, distinct new attempt.
            let live = r.live_input(cx.entity_id(), cx).unwrap();
            let state = &r.pane.editing.as_ref().unwrap().live_preview;
            assert!(!state.session.is_pending(&old_key, Some(&live)));
            assert!(state.queued.is_some());
        });
        visual.run_until_parked();
        reader.update_in(visual, |r, _, cx| {
            let root = r.vault_root.clone();
            let path = r.pane.current_rel.clone();
            assert!(r.checked_live_provider(cx.entity_id(), cx).is_some());
            r.vault_root = root.join("different-owner-root");
            r.schedule_live_preview(cx);
            assert!(r.checked_live_provider(cx.entity_id(), cx).is_none());
            r.vault_root = root;
            r.pane.current_rel = "foreign.md".into();
            r.schedule_live_preview(cx);
            assert!(r.checked_live_provider(cx.entity_id(), cx).is_none());
            r.pane.current_rel = path;
            // An exact held legacy snapshot is reusable, not fresh Nav admission.
            assert!(r.checked_live_provider(cx.entity_id(), cx).is_some());
            let live = r.live_input(cx.entity_id(), cx).unwrap();
            assert!(r
                .pane
                .editing
                .as_mut()
                .unwrap()
                .live_preview
                .session
                .current(Some(&live))
                .is_none());
        });
    }

    #[gpui::test]
    async fn real_park_resume_failed_move_and_deferred_save_echo_keep_delivery_owned(
        cx: &mut TestAppContext,
    ) {
        let original =
            "# Heading\n\n| a | b |\n| - | - |\n| c | d |\n\n[target](target.md)\n\n**tail**\n";
        let (reader, visual, dir) = fixture(cx, original);
        std::fs::create_dir(dir.path().join("vault/New")).unwrap();
        reader.update_in(visual, |r, window, cx| r.set_live_preview(true, window, cx));
        visual.run_until_parked();
        let baseline = reader.read_with(visual, |r, _| {
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .accepted
                .clone()
                .unwrap()
        });
        let preview = okilum_core::link_rewrite::Preview::prepare(
            &dir.path().join("vault"),
            "target.md",
            "New/target.md",
        )
        .unwrap();
        assert!(
            preview.editor_paths().contains(&"note.md".to_owned()),
            "explicit Markdown destination actually changes, so the real move must park this note"
        );
        let old = reader.update_in(visual, |r, window, cx| {
            let input = r.pane.editing.as_ref().unwrap().input.clone();
            // A real reset changes generation even though the final bytes return.
            input.update(cx, |i, cx| i.set_value(format!("{original} "), window, cx));
            input.update(cx, |i, cx| i.set_value(original, window, cx));
            r.schedule_live_preview(cx);
            let old = r
                .pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .pending_marker()
                .unwrap();
            assert!(
                old.get(),
                "actual classification task pending before real park"
            );
            old
        });
        let task = reader.update_in(visual, |r, window, cx| {
            assert!(r.save_source(cx));
            assert!(!r.source_is_dirty(cx));
            let input = r.pane.editing.as_ref().unwrap().input.clone();
            let task = r.apply_link_move(&preview, window, cx).unwrap();
            assert!(
                r.move_applying && r.pane.editing.is_none(),
                "actual Editing::park path"
            );
            assert!(!input.read(cx).is_editable());
            task
        });
        assert!(task.await.unwrap().moved);
        assert!(
            !old.get(),
            "canceled pre-poll job settles its OWN marker; no parse is claimed for it"
        );
        reader.update_in(visual, |r, window, cx| {
            r.finish_move_editor(cx);
            r.sync_move_input(window, cx); // The real complete_move synchronization hook.
            let e = r.pane.editing.as_ref().unwrap();
            assert!(
                e.live_preview.in_flight.get(),
                "explicit resume starts latest work"
            );
            assert!(Arc::ptr_eq(
                e.live_preview.accepted.as_ref().unwrap(),
                &baseline
            ));
            let text = e.input.read(cx).value();
            assert!(text.contains("New/target"));
            let expected = CachedProvider::classify(baseline.source().clone());
            let snapshot = SourceSnapshot {
                stamp: e.input.read(cx).source_stamp(),
                text: okilum_shell_editor::projection::SourceText::from(text.as_ref()),
            };
            let active = ActiveSource::default();
            legacy_equivalent(
                baseline.compose(&snapshot, &active).unwrap().as_ref(),
                expected.compose(&snapshot, &active).unwrap().as_ref(),
            );
            let input = e.input.clone();
            input.update(cx, |i, _| i.enable_layout_diagnostics());
            let live_host = e.live_host.clone();
            let facts = |cx: &App| {
                let i = input.read(cx);
                (i.source_stamp(), live_host.read(cx).presentation_epoch(), i.selected_range(), i.scroll_offset(),
                    i.value())
            };
            let before_echo = facts(cx);
            let flight = r.pane.editing.as_ref().unwrap().live_preview.running.clone().unwrap();
            let file = dir.path().join("vault/note.md");
            std::fs::write(&file, std::fs::read(&file).unwrap()).unwrap();
            r.apply_vault_changes(okilum_core::Changes { changed: ["note.md".into()].into(), ..Default::default() }, window, cx);
            assert_eq!(facts(cx), before_echo, "same-byte echo while resumed work is pending does not reinstall/reset native presentation");
            assert!(Rc::ptr_eq(&flight, r.pane.editing.as_ref().unwrap().live_preview.running.as_ref().unwrap()),
                "echo cannot launch a second classification worker");
            // A real autosave starts while resumed classification is pending.
            input.update(cx, |i, cx| i.replace("x", window, cx));
        });
        let saved_text = reader.update_in(visual, |r, window, cx| {
            let e = r.pane.editing.as_ref().unwrap();
            let id = e.input.entity_id();
            let epoch = e.recovery_epoch;
            r.autosave(id, epoch, window, cx);
            let editing = r.pane.editing.as_ref().unwrap();
            let saved_text = editing
                .autosaving
                .clone()
                .expect("REAL autosave worker is pending");
            let sources = std::collections::HashMap::from([(
                r.pane.current_rel.clone(),
                std::fs::read_to_string(editing.store.path()).unwrap(),
            )]);
            // Separate consumer-boundary proof: deliver the EXISTING publication
            // callback during an actual save. apply_vault_changes is asynchronous;
            // the full entry/echo regression above and its drained test stay separate.
            r.reconcile_inventory_document(&sources, window, cx);
            assert!(
                r.pane.editing.as_ref().unwrap().refresh_deferred,
                "DELIVERED consumer callback defers behind the REAL pending save"
            );
            saved_text
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            let e = r.pane.editing.as_ref().unwrap();
            assert!(!e.refresh_deferred && !e.conflict_detected);
            assert_eq!(e.input.read(cx).value().as_ref(), &*saved_text);
            assert_eq!(std::fs::read_to_string(e.store.path()).unwrap(), saved_text);
            assert_eq!(
                *e.live_preview.completed_navigation_bytes().last().unwrap(),
                saved_text.len() as u64
            );
            assert!(e.live_preview.worker_reports.last().unwrap().phases["parse"].calls > 0);
            assert!(r
                .checked_live_provider(e.live_preview.origin.reader, cx)
                .is_some());
            assert!(!e.live_preview.in_flight.get());
            assert!(
                e.live_preview.worker_reports.len() >= 2,
                "actual baseline/resumed cold worker controls"
            );
        });
        // A destination race fails a REAL move, then the real resume hook recovers.
        let failed = okilum_core::link_rewrite::Preview::prepare(
            &dir.path().join("vault"),
            "New/target.md",
            "target.md",
        )
        .unwrap();
        std::fs::write(dir.path().join("vault/target.md"), "destination raced").unwrap();
        let task = reader.update_in(visual, |r, window, cx| {
            r.apply_link_move(&failed, window, cx).unwrap()
        });
        let outcome = task.await;
        assert!(!matches!(outcome, Ok(ref a) if a.moved));
        reader.update_in(visual, |r, window, cx| {
            r.finish_move_editor(cx);
            r.sync_move_input(window, cx);
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            assert!(r
                .checked_live_provider(
                    r.pane.editing.as_ref().unwrap().live_preview.origin.reader,
                    cx
                )
                .is_some());
            assert!(!r
                .pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .in_flight
                .get());
        });
    }

    #[gpui::test]
    fn real_close_and_different_root_reopen_retire_only_the_old_flight(cx: &mut TestAppContext) {
        let (reader, visual, _dir) = fixture(cx, ORIGINAL);
        let old = reader.update_in(visual, |r, window, cx| {
            r.set_live_preview(true, window, cx);
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .pending_marker()
                .unwrap()
        });
        assert!(old.get());
        visual.update(|window, _| window.remove_window());
        drop(reader);
        let (reader, visual, _other_dir) = fixture(cx, ORIGINAL);
        let new = reader.update_in(visual, |r, window, cx| {
            r.set_live_preview(true, window, cx);
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .pending_marker()
                .unwrap()
        });
        assert!(!Rc::ptr_eq(&old, &new));
        visual.run_until_parked();
        assert!(!old.get() && !new.get());
        reader.read_with(visual, |r, cx| {
            assert!(r
                .checked_live_provider(
                    r.pane.editing.as_ref().unwrap().live_preview.origin.reader,
                    cx
                )
                .is_some());
        });
    }

    #[gpui::test]
    fn real_own_path_rename_recreates_the_reader_editing_owner(cx: &mut TestAppContext) {
        let (reader, visual, dir) = fixture(cx, ORIGINAL);
        reader.update_in(visual, |r, window, cx| r.set_live_preview(true, window, cx));
        visual.run_until_parked();
        // Persist the LP preference through the REAL exit/reopen path first.
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| r.open_live_preview(window, cx));
        visual.run_until_parked();
        let owner = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().live_preview.owner.clone()
        });
        reader.update_in(visual, |r, window, cx| {
            r.rename_note_title(window, cx);
            r.renaming
                .as_ref()
                .unwrap()
                .input
                .update(cx, |i, cx| i.set_value("renamed.md", window, cx));
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            assert_eq!(r.pane.current_rel, "renamed.md");
            assert!(!dir.path().join("vault/note.md").exists());
            let e = r.pane.editing.as_ref().unwrap();
            assert!(
                e.live_preview.owner != owner,
                "actual rename/complete_move retires old Editing"
            );
            assert!(r
                .checked_live_provider(e.live_preview.origin.reader, cx)
                .is_some());
        });
    }
    #[gpui::test]
    fn real_find_refusal_before_first_poll_requires_new_delivery_on_restore(
        cx: &mut TestAppContext,
    ) {
        let (reader, visual, _dir) = fixture(cx, ORIGINAL);
        let (old, latest) = reader.update_in(visual, |r, window, cx| {
            r.set_live_preview(true, window, cx);
            let flight = r
                .pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .running
                .clone()
                .unwrap();
            let live = r.live_input(cx.entity_id(), cx).unwrap();
            r.open_source_find(cx); // Real direct enabled=false/source-clear path.
            assert!(r.live_input(cx.entity_id(), cx).is_none());
            assert!(!r
                .pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .session
                .is_pending(&flight.key, Some(&live)));
            assert!(
                r.pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .input
                    .read(cx)
                    .search_session()
                    .open
            );
            r.toggle_live_preview(window, cx); // Actual restore path closes native Find.
            let latest = r
                .pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .running
                .clone()
                .unwrap();
            assert!(!Rc::ptr_eq(&flight, &latest));
            assert!(r
                .pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .session
                .is_pending(&latest.key, Some(&live)));
            (flight.busy.clone(), latest.busy.clone())
        });
        visual.run_until_parked();
        assert!(!old.get() && !latest.get());
        reader.read_with(visual, |r, cx| {
            let e = r.pane.editing.as_ref().unwrap();
            assert_eq!(
                e.live_preview.completed_navigation_bytes(),
                vec![ORIGINAL.len() as u64],
                "the canceled pre-poll request is not a completed immutable parse"
            );
            assert!(r
                .checked_live_provider(e.live_preview.origin.reader, cx)
                .is_some());
        });
    }
    #[gpui::test]
    fn refused_actual_reader_inputs_have_zero_snapshot_construction_calls(cx: &mut TestAppContext) {
        let (reader, visual, _dir) = fixture(cx, ORIGINAL);
        let snapshot_construction_calls = |r: &okilum_core::open_diagnostics::Report| {
            r.phases
                .get("reader_projection_snapshot")
                .map_or(0, |phase| phase.calls)
        };
        reader.update_in(visual, |r, window, cx| {
            let input = r.pane.editing.as_ref().unwrap().input.clone();
            assert!(!r.pane.editing.as_ref().unwrap().live_preview.enabled);
            let (_, source_work) = okilum_core::open_diagnostics::capture(|| {
                input.update(cx, |i, cx| i.replace("x", window, cx));
                r.schedule_live_preview(cx);
            });
            assert_eq!(
                snapshot_construction_calls(&source_work),
                0,
                "ordinary Source mode has zero snapshot construction calls"
            );
            let large = format!(
                "# {}\n",
                "🧠".repeat(okilum_core::source_classifier::MAX_BYTES / 4 + 1)
            );
            assert!(large.len() > okilum_core::source_classifier::MAX_BYTES);
            let (_, refused_work) = okilum_core::open_diagnostics::capture(|| {
                input.update(cx, |i, cx| i.set_value(large, window, cx));
                r.schedule_live_preview(cx);
                r.set_live_preview(true, window, cx); // Oversized LP also refuses before copying.
                r.schedule_live_preview(cx);
            });
            assert_eq!(
                snapshot_construction_calls(&refused_work),
                0,
                "oversized refusal has zero snapshot construction calls"
            );
            assert!(r
                .pane
                .editing
                .as_ref()
                .unwrap()
                .live_preview
                .running
                .is_none());
            let (_, admitted_work) = okilum_core::open_diagnostics::capture(|| {
                input.update(cx, |i, cx| i.set_value(ORIGINAL, window, cx));
                r.schedule_live_preview(cx);
            });
            assert!(
                snapshot_construction_calls(&admitted_work) > 0,
                "positive control: actual bounded LP snapshot construction calls are observed"
            );
        });
        visual.run_until_parked();
        reader.read_with(visual, |r, cx| {
            let e = r.pane.editing.as_ref().unwrap();
            assert!(r
                .checked_live_provider(e.live_preview.origin.reader, cx)
                .is_some());
            assert_eq!(
                *e.live_preview.completed_navigation_bytes().last().unwrap(),
                ORIGINAL.len() as u64
            );
        });
    }
}
