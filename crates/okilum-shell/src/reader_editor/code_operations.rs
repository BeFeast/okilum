//! Explicit source operations. The reader protocol and read-only preview never
//! gain write authority; every accepted edit uses the normal source Undo/save.
use super::*;
pub(super) mod file_chrome;
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use okilum_core::code_operations as model;
use okilum_shell_editor::reader_editor::source_edits;
use std::{ops::Range, time::Instant};

pub(crate) use okilum_shell_kit::actions::{FormatCode, RepairCode, ValidateCode};
use okilum_shell_viewers::reader_code_operations::{
    fence_language_is_fixed, file_language, indent_unit, validation_with_control,
};
pub(super) use okilum_shell_viewers::reader_code_operations::{
    file_language_is_fixed, picker_languages,
};

#[derive(Default)]
pub(super) struct State {
    language: Option<(usize, String)>,
    generation: u64,
    busy: bool,
    running: Option<Running>,
    last_action: Option<Action>,
    status: Option<(SourceStamp, Range<usize>, String, String)>,
    notice: Option<String>,
    notice_stamp: Option<SourceStamp>,
    preview: Option<Preview>,
    inventory: Option<Inventory>,
    inventory_requested: Option<SourceStamp>,
    inventory_task: Option<Task<()>>,
    #[cfg(all(feature = "reader-test-support", not(test)))]
    worker_gate: Option<futures::channel::oneshot::Receiver<()>>,
}

struct Running {
    control: model::Control,
    action: Action,
    scope: Scope,
}
impl Drop for Running {
    fn drop(&mut self) {
        self.control.cancel();
    }
}

#[derive(Default)]
struct JobGate(std::sync::Arc<std::sync::atomic::AtomicBool>);
impl gpui::Global for JobGate {}
struct Permit(std::sync::Arc<std::sync::atomic::AtomicBool>);
impl Permit {
    fn acquire(cx: &mut App) -> Option<Self> {
        use std::sync::atomic::Ordering;
        if cx.try_global::<JobGate>().is_none() {
            cx.set_global(JobGate::default());
        }
        let gate = cx.global::<JobGate>().0.clone();
        gate.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(Self(gate))
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

struct Inventory {
    stamp: SourceStamp,
    blocks: Vec<code_comforts::Block>,
    line_ending: model::LineEnding,
}

impl State {
    pub(super) fn clear_notice(&mut self) {
        self.notice = None;
        self.notice_stamp = None;
    }
    pub(super) fn preview_present(&self) -> bool {
        self.preview.is_some()
    }
    pub(super) fn park(&mut self) {
        // A completion may arrive while the editor is temporarily removed or
        // after it is reassembled. Retire that request in either case.
        *self = Self {
            generation: self.generation.wrapping_add(1),
            language: self.language.take(),
            inventory: self.inventory.take(),
            ..Default::default()
        };
    }

    pub(super) fn source_changed(&mut self, stamp: SourceStamp) -> bool {
        if let Some(running) = self.running.as_ref().filter(|run| run.scope.stamp != stamp) {
            running.control.cancel();
        }
        let notice_stale =
            self.notice.is_some() && self.notice_stamp.is_some_and(|known| known != stamp);
        if notice_stale {
            self.notice = None;
            self.notice_stamp = None;
        }
        let stale = self
            .status
            .as_ref()
            .is_some_and(|(known, _, _, _)| *known != stamp);
        if stale {
            self.status = None;
        }
        let preview_stale = self
            .preview
            .as_ref()
            .is_some_and(|p| p.target.stamp != stamp);
        if preview_stale {
            self.preview = None;
            self.notice = Some("Repair preview is stale after editing; run Repair again.".into());
            self.notice_stamp = Some(stamp);
        }
        stale || preview_stale || notice_stale
    }
}

#[derive(Clone)]
struct Target {
    binding_root: PathBuf,
    binding_file: String,
    range: Range<usize>,
    language: String,
    text: String,
    stamp: SourceStamp,
    line_ending: model::LineEnding,
}

#[derive(Clone)]
struct Scope {
    range: Range<usize>,
    language: String,
    /// The file type or the fence names the language: no picker (#2909).
    fixed: bool,
    stamp: SourceStamp,
    line_ending: Option<model::LineEnding>,
}

struct Preview {
    target: Target,
    proposed: String,
    /// `proposed` as exact replacements of `target.text` (#2804).
    edits: Vec<(Range<usize>, String)>,
    explanation: String,
    validation: String,
    before: Entity<EditorState>,
    after: Entity<EditorState>,
}

use okilum_shell_kit::code_operation_status::Action;

/// Apply a worker's exact replacements of `target` as one Undo step. Bytes
/// between them are never rewritten; the selection follows them (#2804).
fn apply_source_edits(
    state: &mut EditorState,
    target: &Target,
    edits: Vec<(Range<usize>, String)>,
    markdown: bool,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> bool {
    // A Live Preview note recomposes its whole projection once per native
    // edit; there one replacement of the changed span is cheaper (#2804).
    let mut edits =
        if markdown && state.text().len() <= okilum_shell_editor::projection::MAX_SOURCE_BYTES {
            source_edits::merged(&target.text, edits)
        } else {
            edits
        };
    let base = target.range.start;
    for (range, _) in &mut edits {
        *range = base + range.start..base + range.end;
    }
    let shifted = edits;
    let selected = state.selected_range();
    let selection = source_edits::map_offset(&shifted, selected.start)
        ..source_edits::map_offset(&shifted, selected.end);
    state.replace_source_edits(&shifted, selection, window, cx)
}

impl Reader {
    pub(crate) fn run_format_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.code_operation(Action::Format, window, cx);
    }
    pub(crate) fn run_validate_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.code_operation(Action::Validate, window, cx);
    }
    pub(super) fn schedule_code_inventory(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = self.pane.editing.as_mut().filter(|e| e.markdown) else {
            return;
        };
        let input_id = editing.input.entity_id();
        let stamp = editing.input.read(cx).source_stamp();
        if editing.operations.inventory_requested == Some(stamp)
            || editing
                .operations
                .inventory
                .as_ref()
                .is_some_and(|i| i.stamp == stamp)
        {
            return;
        }
        editing.operations.inventory_requested = Some(stamp);
        // Debounce revisions and cancel superseded requests before taking a
        // snapshot. No source materialization/scanning belongs on the UI path.
        // Keep only an EntityId across waits: a closed app must not retain its
        // native input while cancellation of a pending timer is being drained.
        editing.operations.inventory_task = Some(cx.spawn(async move |reader, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            let snapshot = reader
                .update(cx, |reader, cx| {
                    let editing = reader
                        .pane
                        .editing
                        .as_ref()
                        .filter(|e| e.input.entity_id() == input_id)?;
                    let state = editing.input.read(cx);
                    (state.source_stamp() == stamp
                        && editing.operations.inventory_requested == Some(stamp))
                    .then(|| state.source_snapshot())
                })
                .ok()
                .flatten();
            let Some(snapshot) = snapshot else {
                return;
            };
            let inventory = cx
                .background_executor()
                .spawn(async move {
                    let text = snapshot.text.rope().to_string();
                    Inventory {
                        stamp,
                        blocks: code_comforts::blocks(&text),
                        line_ending: model::line_ending(&text),
                    }
                })
                .await;
            let _ = reader.update(cx, |reader, cx| {
                let before = reader.code_operation_target_key(cx);
                let Some(editing) = reader
                    .pane
                    .editing
                    .as_mut()
                    .filter(|e| e.input.entity_id() == input_id)
                else {
                    return;
                };
                if editing.input.read(cx).source_stamp() != stamp
                    || editing.operations.inventory_requested != Some(stamp)
                {
                    return;
                }
                editing.operations.inventory = Some(inventory);
                if before != reader.code_operation_target_key(cx) {
                    cx.notify();
                }
            });
        }));
    }

    fn code_scope(&self, cx: &App) -> Option<Scope> {
        self.code_scope_for_display(cx, false)
    }

    // Keep the last toolbar while the debounced fence inventory catches up.
    // Actions still require the exact current revision through code_scope().
    fn code_scope_for_display(&self, cx: &App, retain_inventory: bool) -> Option<Scope> {
        let editing = self.pane.editing.as_ref()?;
        if retain_inventory {
            if let Some(running) = &editing.operations.running {
                return Some(running.scope.clone());
            }
        }
        let input = editing.input.read(cx);
        let stamp = input.source_stamp();
        let (range, language, line_ending, fixed) = if editing.markdown {
            let selection = input.selected_range();
            let inventory = editing
                .operations
                .inventory
                .as_ref()
                .filter(|i| retain_inventory || i.stamp == stamp)?;
            let at = inventory
                .blocks
                .partition_point(|block| block.body.end < selection.start);
            let block = inventory.blocks.get(at).filter(|block| {
                block.body.start <= selection.start && selection.end <= block.body.end
            })?;
            (
                block.body.clone(),
                block.language.clone().unwrap_or_else(|| "text".into()),
                Some(inventory.line_ending),
                fence_language_is_fixed(block.language.as_deref()),
            )
        } else {
            (
                // Keep BOM metadata outside the atomic body edit. The native
                // user Undo path preserves a leading BOM; replacing it as
                // source content would restore a second BOM on Undo.
                usize::from(input.text().bytes().take(3).eq("\u{feff}".bytes())) * 3
                    ..input.text().len(),
                if self.selected_json_association(cx) {
                    "json".into()
                } else {
                    file_language(self.selected_file())
                },
                None,
                self.selected_json_association(cx) || file_language_is_fixed(self.selected_file()),
            )
        };
        let language = editing
            .operations
            .language
            .as_ref()
            .filter(|(start, _)| *start == range.start)
            .map(|(_, name)| name.clone())
            .unwrap_or(language);
        Some(Scope {
            line_ending,
            range,
            language,
            fixed,
            stamp,
        })
    }

    #[cfg(all(feature = "reader-test-support", not(test)))]
    fn code_target(&self, cx: &App) -> Option<Target> {
        let scope = self.code_scope(cx)?;
        let input = self.pane.editing.as_ref()?.input.read(cx);
        let text = input
            .source_snapshot()
            .text
            .rope()
            .slice(scope.range.clone())
            .to_string();
        Some(Target {
            binding_root: self.vault_root.clone(),
            binding_file: self.selected_file().to_owned(),
            line_ending: scope
                .line_ending
                .unwrap_or_else(|| model::line_ending(&text)),
            range: scope.range,
            language: scope.language,
            stamp: scope.stamp,
            text,
        })
    }

    fn refresh_code_host(&self, cx: &mut Context<Self>) {
        if let Some(file) = self
            .pane
            .editing
            .as_ref()
            .and_then(|e| e.file_chrome.clone())
        {
            file.update(cx, |_, cx| cx.notify());
        } else {
            cx.notify();
        }
    }

    fn cancel_code_operation(&mut self, cx: &mut Context<Self>) {
        if let Some(editing) = self.pane.editing.as_mut() {
            if let Some(running) = &editing.operations.running {
                running.control.cancel();
                editing.operations.notice = Some("Cancelling…".into());
                editing.operations.notice_stamp = Some(editing.input.read(cx).source_stamp());
            }
        }
        self.refresh_code_host(cx);
    }

    fn code_operation(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scope) = self.code_scope(cx) else {
            return;
        };
        if !self.ime_allows(ime_guard::Trigger::Text, cx) {
            return;
        }
        let binding_root = self.vault_root.clone();
        let binding_file = self.selected_file().to_owned();
        let editing = self.pane.editing.as_mut().unwrap();
        if editing.operations.busy
            || editing.conflict_detected
            || editing.save_failed
            || !editing.input.read(cx).is_editable()
        {
            return;
        }
        editing.operations.last_action = Some(action);
        if scope.range.len() > model::MAX_BYTES {
            editing.operations.status = None;
            editing.operations.preview = None;
            editing.operations.notice = Some(model::size_notice(action.name(), scope.range.len()));
            editing.operations.notice_stamp = Some(scope.stamp);
            self.refresh_code_host(cx);
            return;
        }
        let Some(permit) = Permit::acquire(cx) else {
            editing.operations.notice =
                Some("Another code operation is finishing; try again.".into());
            editing.operations.notice_stamp = Some(scope.stamp);
            self.refresh_code_host(cx);
            return;
        };
        let control = model::Control::default();
        editing.operations.generation = editing.operations.generation.wrapping_add(1);
        let generation = editing.operations.generation;
        editing.operations.busy = true;
        editing.operations.notice = None;
        editing.operations.notice_stamp = None;
        editing.operations.status = None;
        editing.operations.preview = None;
        editing.operations.running = Some(Running {
            control: control.clone(),
            action,
            scope: scope.clone(),
        });
        let input = editing.input.clone();
        // Pin an immutable native revision; flattening and newline scans belong
        // to the admitted worker, not the button/focus event on the UI thread.
        let snapshot = input.read(cx).source_snapshot();
        crate::source_presentation::code_languages::install();
        let snapshot_stamp = scope.stamp;
        let started = Instant::now();
        let bytes = scope.range.len();
        let trace = reader_diagnostics::trace(cx);
        if let Some(trace) = &trace {
            trace.event("code_operation_queued", serde_json::json!({"action":action.name(), "bytes":bytes, "thread":format!("{:?}", std::thread::current().id())}));
        }
        let worker_trace = trace.clone();
        let worker_control = control.clone();
        let indent = indent_unit();
        let target_root = binding_root.clone();
        let target_file = binding_file.clone();
        #[cfg(all(feature = "reader-test-support", not(test)))]
        let worker_gate = editing.operations.worker_gate.take();
        let task = cx.background_executor().spawn(async move {
            #[cfg(all(feature = "reader-test-support", not(test)))]
            if let Some(gate) = worker_gate { let _ = gate.await; }
            let worker_started = Instant::now();
            let result = (|| {
                if worker_control.cancelled() {
                    return None;
                }
                let text = snapshot.text.rope().slice(scope.range.clone()).to_string();
                let target = Target {
                    binding_root: target_root,
                    binding_file: target_file,
                    line_ending: scope
                        .line_ending
                        .unwrap_or_else(|| model::line_ending(&text)),
                    range: scope.range,
                    language: scope.language,
                    stamp: scope.stamp,
                    text,
                };
                let mut status = None;
                let mut format = None;
                let mut repair = None;
                let mut proposed_validation = None;
                // The exact bytes that change (#2804), computed here so the
                // UI applies, and Undo restores, only those ranges.
                let mut edits = None;
                match action {
                    Action::Validate => {
                        status = Some(validation_with_control(
                            &target.language,
                            &target.text,
                            &worker_control,
                        ))
                    }
                    Action::Format => {
                        // XML refuses exactly what Validate reports, with its
                        // line and column (#2912).
                        let verdict = (target.language == "xml").then(|| {
                            validation_with_control(&target.language, &target.text, &worker_control)
                        });
                        if worker_control.cancelled() {
                            return None;
                        }
                        let invalid = verdict
                            .as_deref()
                            .filter(|v| v.starts_with("Syntax error"))
                            .and_then(okilum_shell_kit::code_operation_status::location);
                        let result = match invalid {
                            Some((line, column)) => {
                                model::Formatted::Unchanged(model::xml_invalid_notice(line, column))
                            }
                            None => model::format_indented(
                                &target.language,
                                &target.text,
                                target.line_ending,
                                &indent,
                                &worker_control,
                            )?,
                        };
                        match &result {
                            model::Formatted::Changed(text) => {
                                status = Some(validation_with_control(
                                    &target.language,
                                    text,
                                    &worker_control,
                                ));
                                edits = Some(source_edits::source_edits(
                                    &target.text,
                                    text,
                                    &worker_control,
                                )?);
                            }
                            model::Formatted::Unchanged(reason)
                                if reason == "Already formatted."
                                    || reason.starts_with("JSON is invalid")
                                    || reason.starts_with("XML is invalid") =>
                            {
                                status = Some(verdict.unwrap_or_else(|| {
                                    validation_with_control(
                                        &target.language,
                                        &target.text,
                                        &worker_control,
                                    )
                                }))
                            }
                            _ => {}
                        }
                        format = Some(result);
                    }
                    Action::Repair => {
                        let mut result = model::repair_controlled(
                            &target.language,
                            &target.text,
                            &worker_control,
                        )?;
                        if let Ok(repair) = &mut result {
                            // Target already owns the exact original revision.
                            // Drop the model's compatibility copy on this worker.
                            drop(std::mem::take(&mut repair.source));
                            // Core has already checked both the invalid original
                            // and the complete strict-JSON proposal on this worker.
                            status = Some("Repair proposal ready.".into());
                            proposed_validation = Some("Valid strict JSON".into());
                            edits = Some(source_edits::source_edits(
                                &target.text,
                                &repair.proposed,
                                &worker_control,
                            )?);
                        }
                        repair = Some(result);
                    }
                }
                if worker_control.cancelled() {
                    return None;
                }
                Some((target, status, format, repair, proposed_validation, edits))
            })();
            if let Some(trace) = &worker_trace {
                trace.event("code_operation_worker", serde_json::json!({"action":action.name(), "bytes":bytes, "duration_ms":worker_started.elapsed().as_secs_f64()*1000., "cancelled":worker_control.cancelled(), "thread":format!("{:?}", std::thread::current().id())}));
            }
            // Admission remains held until UI consumption drops all transient
            // results, even after Cancel, navigation or a retired editor.
            (result, permit)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (result, _permit) = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let composition_ready = this.ime_allows(ime_guard::Trigger::Text, cx);
                let binding_ready = this.vault_root == binding_root && this.selected_file() == binding_file;
                let Some(editing) = this.pane.editing.as_mut().filter(|e| e.input == input) else { return; };
                if editing.operations.generation != generation { return; }
                // Snapshot cancellation before dropping its cancel-on-retirement guard.
                let cancelled = control.cancelled();
                if let Some(trace) = &trace {
                    trace.event("code_operation_delivered", serde_json::json!({"action":action.name(), "bytes":bytes, "duration_ms":started.elapsed().as_secs_f64()*1000., "cancelled":cancelled, "binding_current":binding_ready, "source_current":input.read(cx).source_stamp()==snapshot_stamp}));
                }
                editing.operations.busy = false;
                editing.operations.running = None;
                editing.operations.notice_stamp = Some(input.read(cx).source_stamp());
                if !binding_ready || !composition_ready || input.read(cx).source_stamp() != snapshot_stamp
                    || editing.conflict_detected || editing.save_failed || !input.read(cx).is_editable() {
                    editing.operations.notice = Some("Source changed; run the operation again. No result applied.".into());
                    this.publish_file_operation_notice(window, cx); this.refresh_code_host(cx); return;
                }
                let Some((target, status, format, repair, proposed_validation, mut edits)) = result else {
                    editing.operations.notice = Some(if input.read(cx).source_stamp() != snapshot_stamp { "Source changed; run the operation again. No result applied." } else { "Operation cancelled." }.into());
                    this.publish_file_operation_notice(window, cx); this.refresh_code_host(cx); return;
                };
                if cancelled {
                    editing.operations.notice = Some("Operation cancelled.".into());
                    this.publish_file_operation_notice(window, cx); this.refresh_code_host(cx); return;
                }
                let mut status_range = target.range.clone();
                match format {
                    Some(model::Formatted::Changed(text)) => {
                        let markdown = editing.markdown;
                        if !markdown {
                            this.retire_large_plain_preview(input.read(cx).text().len() - target.range.len() + text.len());
                        }
                        let edits = edits.take().expect("prepared format edits");
                        let applied = input.update(cx, |state, cx| {
                            let applied = apply_source_edits(state, &target, edits, markdown, window, cx);
                            state.focus(window, cx);
                            applied
                        });
                        // A refused edit changes nothing; never report it as applied.
                        if !applied {
                            let editing = this.pane.editing.as_mut().unwrap();
                            editing.operations.notice = Some("Format could not be applied; the source is unchanged.".into());
                            editing.operations.notice_stamp = Some(input.read(cx).source_stamp());
                            this.publish_file_operation_notice(window, cx); this.refresh_code_host(cx); return;
                        }
                        status_range.end = status_range.start + text.len();
                        this.pane.editing.as_mut().unwrap().operations.notice = Some(
                            "Formatted. Validation refreshed; Undo restores the original source.".into());
                    }
                    Some(model::Formatted::Unchanged(reason)) => editing.operations.notice = Some(reason),
                    None => {}
                }
                let editing = this.pane.editing.as_mut().unwrap();
                editing.operations.status = status.map(|status| (input.read(cx).source_stamp(), status_range, target.language.clone(), status));
                if let Some(result) = repair {
                    match result {
                        Err(reason) => editing.operations.notice = Some(reason),
                        Ok(repair) => {
                            let before = cx.new(|cx| preview_editor(preview_excerpt(&target.text), &target.language, window, cx));
                            let after = cx.new(|cx| preview_editor(preview_excerpt(&repair.proposed), &target.language, window, cx));
                            let mut explanation = repair.explanation;
                            if target.text.len() > PREVIEW_BYTES || repair.proposed.len() > PREVIEW_BYTES {
                                explanation.push_str(" Preview shows the first 64 KiB of each version; Apply uses the complete result.");
                            }
                            editing.operations.preview = Some(Preview { target, proposed: repair.proposed,
                                edits: edits.take().expect("prepared repair edits"), explanation,
                                validation: proposed_validation.expect("prepared repair validation"), before, after });
                        }
                    }
                }
                this.pane.editing.as_mut().unwrap().operations.notice_stamp = Some(input.read(cx).source_stamp());
                this.publish_file_operation_notice(window, cx);
                this.refresh_code_host(cx);
            });
        }).detach();
        self.refresh_code_host(cx);
    }

    fn apply_code_repair(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.code_scope(cx) else {
            return;
        };
        if !self.ime_allows(ime_guard::Trigger::Text, cx) {
            return;
        }
        let binding_root = self.vault_root.clone();
        let binding_file = self.selected_file().to_owned();
        let editing = self.pane.editing.as_mut().unwrap();
        let Some(preview) = editing.operations.preview.as_ref() else {
            return;
        };
        if binding_root != preview.target.binding_root
            || binding_file != preview.target.binding_file
            || current.stamp != preview.target.stamp
            || current.range != preview.target.range
            || current.language != preview.target.language
            || editing.conflict_detected
            || editing.save_failed
            || !editing.input.read(cx).is_editable()
        {
            editing.operations.notice = Some("Repair preview is stale or source is in conflict. Nothing applied; review a fresh proposal.".into());
            editing.operations.notice_stamp = Some(editing.input.read(cx).source_stamp());
            if !editing.markdown {
                editing.operations.preview = None;
                self.publish_file_operation_notice(window, cx);
            }
            self.refresh_code_host(cx);
            return;
        }
        let preview = editing.operations.preview.take().unwrap();
        let input = editing.input.clone();
        let markdown = editing.markdown;
        let status = preview.validation;
        if !editing.markdown {
            self.retire_large_plain_preview(
                input.read(cx).text().len() - preview.target.range.len() + preview.proposed.len(),
            );
        }
        let applied = input.update(cx, |state, cx| {
            apply_source_edits(state, &preview.target, preview.edits, markdown, window, cx)
        });
        let editing = self.pane.editing.as_mut().unwrap();
        // A refused edit changes nothing; never report it as applied.
        if !applied {
            editing.operations.notice =
                Some("Repair could not be applied; the source is unchanged.".into());
            editing.operations.notice_stamp = Some(input.read(cx).source_stamp());
            self.publish_file_operation_notice(window, cx);
            self.refresh_code_host(cx);
            return;
        }
        editing.operations.status = Some((
            input.read(cx).source_stamp(),
            current.range.start..current.range.start + preview.proposed.len(),
            current.language,
            status,
        ));
        editing.operations.notice =
            Some("Repair applied as one Undo step. Save behavior is unchanged.".into());
        editing.operations.notice_stamp = Some(input.read(cx).source_stamp());
        input.update(cx, |state, cx| state.focus(window, cx));
        self.publish_file_operation_notice(window, cx);
        self.refresh_code_host(cx);
    }

    /// Every Reader edit draw calls this, usually only to return `None` for a
    /// file editor. Keep that check in a small frame: unoptimized Button
    /// builder temporaries otherwise reserve hundreds of KiB on the native
    /// main stack for the whole nested Reader render (#2825).
    pub(super) fn render_code_operations(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // Hotfix #3695: no code chrome in edit mode; it changed line heights while typing.
        if !super::edit_code_chrome() {
            return None;
        }
        if self
            .pane
            .editing
            .as_ref()
            .is_some_and(|editing| !editing.markdown)
        {
            return None;
        }
        let target = self.code_scope_for_display(cx, true)?;
        self.pane.editing.as_ref()?;
        Some(self.code_operations_panel(target, cx))
    }

    #[inline(never)]
    fn code_operations_panel(&self, target: Scope, cx: &mut Context<Self>) -> AnyElement {
        let editing = self.pane.editing.as_ref().unwrap();
        let state = &editing.operations;
        let disabled = state.busy
            || editing.conflict_detected
            || editing.save_failed
            || !editing.input.read(cx).is_editable();
        let status = state
            .status
            .as_ref()
            .filter(|(stamp, range, language, _)| {
                *stamp == target.stamp && *range == target.range && *language == target.language
            })
            .map(|(_, _, _, text)| text.clone())
            .unwrap_or_else(|| "Validation not checked for this revision".into());
        let status = if state.busy {
            state.notice.clone().unwrap_or_else(|| {
                state
                    .running
                    .as_ref()
                    .map(|run| run.action.busy_text())
                    .unwrap_or("Working…")
                    .into()
            })
        } else {
            state.notice.clone().unwrap_or(status)
        };
        let controls = code_operation_controls(
            [
                if target.fixed {
                    // Named by the fence: a label, not a choice (#2909).
                    div()
                        .text_sm()
                        .debug_selector(|| "source-code-language-label".into())
                        .child(
                            okilum_core::code_language::display_name(&target.language).to_owned(),
                        )
                        .into_any_element()
                } else {
                    self.code_language_selector(target.language.clone(), disabled, cx)
                },
                code_operation_button(
                    "source-code-format",
                    "Format",
                    false,
                    disabled,
                    cx.listener(|this, _, window, cx| {
                        this.code_operation(Action::Format, window, cx)
                    }),
                ),
                code_operation_button(
                    "source-code-validate",
                    "Validate",
                    true,
                    disabled,
                    cx.listener(|this, _, window, cx| {
                        this.code_operation(Action::Validate, window, cx)
                    }),
                ),
                code_operation_button(
                    "source-code-repair",
                    "Repair…",
                    true,
                    disabled,
                    cx.listener(|this, _, window, cx| {
                        this.code_operation(Action::Repair, window, cx)
                    }),
                ),
            ],
            state.busy.then(|| {
                code_operation_button(
                    "source-code-operation-cancel",
                    "Cancel",
                    true,
                    false,
                    cx.listener(|this, _, _, cx| this.cancel_code_operation(cx)),
                )
            }),
        );
        let preview = state
            .preview
            .as_ref()
            .map(|preview| self.code_repair_preview(preview, cx));
        code_operations_column(controls, status, preview)
    }

    #[inline(never)]
    fn code_language_selector(
        &self,
        language: String,
        disabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let owner = cx.entity().downgrade();
        Button::new("source-code-language")
            .disabled(disabled)
            .small()
            .ghost()
            .label(okilum_core::code_language::display_name(&language).to_owned())
            .debug_selector(|| "source-code-language".into())
            .dropdown_menu(move |menu, _, cx| {
                // Snapshot the current scope when the popup opens, not on the
                // last Reader render. Ordinary typing need not rebuild Reader.
                let Some(menu_target) = owner
                    .upgrade()
                    .and_then(|reader| reader.read(cx).code_scope(cx))
                else {
                    return menu;
                };
                picker_languages().into_iter().fold(menu, |menu, name| {
                    let owner = owner.clone();
                    let target = menu_target.clone();
                    let label = okilum_core::code_language::display_name(name);
                    menu.item(
                        PopupMenuItem::new(label)
                            .checked(name == language)
                            .on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.select_code_language(&target, name, cx);
                                });
                            }),
                    )
                })
            })
            .into_any_element()
    }

    #[inline(never)]
    fn code_repair_preview(&self, preview: &Preview, cx: &mut Context<Self>) -> [AnyElement; 3] {
        let columns = h_flex()
            .gap_2()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child("Original (unchanged)")
                    .child(Editor::new(&preview.before).readonly(true).h(px(160.))),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child("Proposed repair")
                    .child(Editor::new(&preview.after).readonly(true).h(px(160.))),
            )
            .into_any_element();
        let apply = code_operation_button(
            "source-code-repair-apply",
            "Apply repair",
            false,
            false,
            cx.listener(|this, _, window, cx| this.apply_code_repair(window, cx)),
        );
        let cancel = code_operation_button(
            "source-code-repair-cancel",
            "Cancel",
            true,
            false,
            cx.listener(|this, _, _, cx| {
                if let Some(editing) = this.pane.editing.as_mut() {
                    editing.operations.preview = None;
                    editing.operations.status = None;
                    editing.operations.notice = Some("Repair cancelled.".into());
                    editing.operations.notice_stamp = Some(editing.input.read(cx).source_stamp());
                }
                cx.notify();
            }),
        );
        [
            div()
                .text_sm()
                .child(preview.explanation.clone())
                .into_any_element(),
            columns,
            repair_actions(apply, cancel),
        ]
    }

    fn select_code_language(&mut self, target: &Scope, name: &str, cx: &mut Context<Self>) {
        // A menu can outlive its originating caret location or revision.
        // Never let an old item assign a language to a different code body.
        if self.code_scope(cx).is_none_or(|current| {
            current.stamp != target.stamp
                || current.range != target.range
                || current.language != target.language
        }) {
            return;
        }
        let Some(editing) = self.pane.editing.as_mut() else {
            return;
        };
        if editing.operations.busy {
            return;
        }
        let generation = editing.operations.generation.wrapping_add(1);
        editing.operations = State {
            language: Some((target.range.start, name.into())),
            generation,
            inventory: editing.operations.inventory.take(),
            inventory_requested: editing.operations.inventory_requested,
            inventory_task: editing.operations.inventory_task.take(),
            ..Default::default()
        };
        self.refresh_code_host(cx);
    }

    pub(super) fn code_operation_target_key(&self, cx: &App) -> Option<(usize, String)> {
        // Body length changes on every key; it is not a toolbar boundary.
        self.code_scope_for_display(cx, true)
            .map(|target| (target.range.start, target.language))
    }

    pub(super) fn code_operation_actions(&self, column: Div, cx: &mut Context<Self>) -> Div {
        column
            .on_action(cx.listener(|this, _: &FormatCode, window, cx| {
                this.code_operation(Action::Format, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ValidateCode, window, cx| {
                this.code_operation(Action::Validate, window, cx)
            }))
            .on_action(cx.listener(|this, _: &RepairCode, window, cx| {
                this.code_operation(Action::Repair, window, cx)
            }))
    }
}

const PREVIEW_BYTES: usize = 64 * 1024;
fn preview_excerpt(text: &str) -> &str {
    let mut end = text.len().min(PREVIEW_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn preview_editor(
    text: &str,
    language: &str,
    window: &mut Window,
    cx: &mut Context<EditorState>,
) -> EditorState {
    let mut editor = EditorState::new(window, cx)
        .language(language.to_owned())
        .line_number(true)
        .soft_wrap(true);
    editor.set_value(text.to_owned(), window, cx);
    editor.set_readonly(true, cx);
    editor
}

// Each Button chain gets its own short-lived frame; none of them stays
// reserved while the rest of a nested Reader draw runs (#2825).
#[inline(never)]
fn code_operation_button(
    id: &'static str,
    label: &'static str,
    ghost: bool,
    disabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    Button::new(id)
        .small()
        .when(ghost, |button| button.ghost())
        .label(label)
        .disabled(disabled)
        .debug_selector(move || id.into())
        .on_click(on_click)
        .into_any_element()
}

#[inline(never)]
fn code_operation_controls(buttons: [AnyElement; 4], cancel: Option<AnyElement>) -> AnyElement {
    h_flex()
        .gap_2()
        .flex_wrap()
        .children(buttons)
        .children(cancel)
        .into_any_element()
}

#[inline(never)]
fn code_operations_column(
    controls: AnyElement,
    status: String,
    preview: Option<[AnyElement; 3]>,
) -> AnyElement {
    v_flex()
        .px_4()
        .py_2()
        .gap_1()
        .child(controls)
        .child(
            div()
                .text_sm()
                .debug_selector(|| "source-code-validation".into())
                .child(status),
        )
        .children(preview.into_iter().flatten())
        .into_any_element()
}

#[inline(never)]
fn repair_actions(apply: AnyElement, cancel: AnyElement) -> AnyElement {
    h_flex()
        .gap_2()
        .child(apply)
        .child(cancel)
        .into_any_element()
}

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
