//! Read-mode LanguageTool highlights (#3928).
use super::*;
use okilum_core::spellcheck::{languagetool::Checked, Action, Mode};
use okilum_shell_kit::spellcheck_service::{CheckTask, NoteChecks};

#[derive(Clone, PartialEq, Eq)]
struct SpellCache {
    path: String,
    source: Arc<str>,
    watcher: u64,
    checked: Checked,
}

#[derive(Default)]
pub(super) struct ReaderSpellcheck {
    checks: NoteChecks,
    request_id: u64,
    pending_id: Option<u64>,
    cache: Option<SpellCache>,
    error: Option<String>,
}

impl ReaderSpellcheck {
    pub(crate) fn reset_for_note_open(&mut self) {
        self.checks.cancel();
        self.cache = None;
        self.error = None;
        self.pending_id = None;
    }
}

impl Reader {
    pub(super) fn sync_reader_spellcheck(&mut self, cx: &mut Context<Self>) {
        if !self.reader_spellcheck_active(cx) {
            self.spellcheck.checks.cancel();
            self.spellcheck.pending_id = None;
            if self.spellcheck.cache.is_some() || self.spellcheck.error.is_some() {
                self.spellcheck.cache = None;
                self.spellcheck.error = None;
                self.apply_reader_spellcheck_marks(cx);
            }
            return;
        }
        self.apply_reader_spellcheck_marks(cx);
        let Some(original) = self.spellcheck_source(cx) else {
            self.spellcheck.cache = None;
            self.apply_reader_spellcheck_marks(cx);
            return;
        };
        let path = self.pane.current_rel.clone();
        let watcher = self.watcher_generation;
        if self.spellcheck.cache.as_ref().is_some_and(|cache| {
            cache.path == path && cache.watcher == watcher && cache.source == original
        }) {
            return;
        }
        self.spellcheck.checks.cancel();
        let Some(task) = self
            .spellcheck
            .checks
            .request(Mode::Read, original.to_string(), cx)
        else {
            self.spellcheck.pending_id = None;
            return;
        };
        self.spellcheck.request_id = self.spellcheck.request_id.wrapping_add(1);
        let id = self.spellcheck.request_id;
        self.spellcheck.pending_id = Some(id);
        self.spellcheck.error = None;
        self.spawn_spellcheck_task(task, id, cx);
    }

    fn spawn_spellcheck_task(&mut self, task: CheckTask, id: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                if this.spellcheck.pending_id != Some(id) {
                    return;
                }
                this.spellcheck.pending_id = None;
                match result {
                    Ok(Some(checked)) => {
                        if let Some(source) = this.spellcheck_source(cx) {
                            this.spellcheck.cache = Some(SpellCache {
                                path: this.pane.current_rel.clone(),
                                source,
                                watcher: this.watcher_generation,
                                checked,
                            });
                        }
                        this.spellcheck.error = None;
                    }
                    Ok(None) => {}
                    Err(error) => {
                        this.spellcheck.cache = None;
                        this.spellcheck.error = Some(error.status_text());
                    }
                }
                this.apply_reader_spellcheck_marks(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn reader_spellcheck_active(&self, cx: &App) -> bool {
        if self.pane.editing.is_some() || self.pane.use_html {
            return false;
        }
        let settings = okilum_shell_kit::reader_ui_state::spellcheck(cx);
        settings.enabled && settings.active(Mode::Read, Action::Show)
    }

    fn spellcheck_source(&self, cx: &App) -> Option<Arc<str>> {
        let _ = cx;
        self.pane
            .link_original_source
            .clone()
            .or_else(|| self.pane.note_canonical_source.clone())
    }

    fn apply_reader_spellcheck_marks(&mut self, cx: &mut Context<Self>) {
        let original = self
            .pane
            .link_original_source
            .as_deref()
            .or(self.pane.note_canonical_source.as_deref())
            .unwrap_or(self.pane.note_source.as_str());
        let active = self.reader_spellcheck_active(cx);
        let checked = active
            .then(|| self.spellcheck.cache.as_ref().map(|c| &c.checked))
            .flatten();
        let color = okilum_shell_kit::brand::palette(cx).warning;
        okilum_shell_text::reader_spellcheck::apply_marks(
            &self.pane.content,
            original,
            checked,
            color,
            cx,
        );
    }
}
