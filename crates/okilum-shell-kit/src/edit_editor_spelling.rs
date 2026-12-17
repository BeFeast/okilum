//! Edit-mode LanguageTool underlines on a plain [`EditorState`] (#3929, #3948).
//!
//! While Settings → Spelling has the service on and Edit → *Highlight mistakes*
//! on, typed text is sent after [`spellcheck::DEBOUNCE`]. The note editor's
//! correction menu lives in `okilum-shell`; this module only drives checks and
//! underlines.
use crate::{
    brand, reader_ui_state,
    spellcheck_service::{NoteChecks, SettingsRevision},
};
use gpui::{px, App, Context, Entity, HighlightStyle, Subscription, Task, UnderlineStyle};
use gpui_component::input::{EditorState, InputEvent, TextDecoration, TextDecorationCollection};
use okilum_core::spellcheck::{
    self,
    languagetool::{CheckError, Checked},
    marks::{self, Marks},
    Action as Switch, Mode, Settings,
};
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use okilum_shell_editor::projection::{SourceMutationReason, SourceStamp};
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

/// What a correction menu may read for the note editor.
#[derive(Default)]
pub struct Shared {
    pub stamp: Option<SourceStamp>,
    pub marks: Marks,
    /// *Offer corrections while editing* is on.
    pub correct: bool,
    pub text: Option<String>,
}

#[derive(Default)]
pub struct EditEditorSpelling {
    pub shared: Rc<RefCell<Shared>>,
    checks: NoteChecks,
    decorations: Option<TextDecorationCollection>,
    settings: Option<Settings>,
    timer: Option<Task<()>>,
    request: Option<Task<()>>,
    #[cfg(test)]
    pub sent: Vec<(SourceStamp, Range<usize>)>,
}

impl EditEditorSpelling {
    pub fn shared(&self) -> Rc<RefCell<Shared>> {
        self.shared.clone()
    }

    fn stop(&mut self) {
        self.checks.cancel();
        self.timer = None;
        self.request = None;
    }

    /// Follow edits and Settings → Spelling for `input` on `host`.
    pub fn watch<V: 'static>(
        host: &Entity<V>,
        input: &Entity<EditorState>,
        cx: &mut Context<V>,
        access: fn(&mut V) -> &mut Self,
    ) -> Vec<Subscription> {
        let host_edit = host.clone();
        let host_settings = host.clone();
        let input_settings = input.clone();
        vec![
            cx.subscribe(input, move |view, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    access(view).edited(&input, SourceMutationReason::Edit, &host_edit, cx, access);
                }
            }),
            cx.observe_global::<SettingsRevision>(move |view, cx| {
                access(view).settings_changed(&input_settings, &host_settings, cx, access);
            }),
        ]
    }

    pub fn edited<V: 'static>(
        &mut self,
        input: &Entity<EditorState>,
        reason: SourceMutationReason,
        host: &Entity<V>,
        cx: &mut Context<V>,
        access: fn(&mut V) -> &mut Self,
    ) {
        if self.settings.is_none() {
            return;
        }
        self.stop();
        if reason == SourceMutationReason::Reset {
            let mut shared = self.shared.borrow_mut();
            *shared = Shared {
                correct: shared.correct,
                ..Shared::default()
            };
        }
        let input = input.clone();
        let host = host.clone();
        self.timer = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(spellcheck::DEBOUNCE).await;
            weak.update(cx, |view, cx| {
                access(view).check(&input, &host, cx, access);
            })
            .ok();
        }));
    }

    pub fn settings_changed<V: 'static>(
        &mut self,
        input: &Entity<EditorState>,
        host: &Entity<V>,
        cx: &mut Context<V>,
        access: fn(&mut V) -> &mut Self,
    ) {
        let settings = reader_ui_state::spellcheck(cx);
        if !spellcheck::wants_check(&settings, Mode::Edit) {
            if self.settings.take().is_some() {
                self.stop();
                *self.shared.borrow_mut() = Shared::default();
                self.paint(input, cx);
            }
            return;
        }
        let same_server = self.settings.as_ref().is_some_and(|old| {
            old.endpoint == settings.endpoint
                && old.language == settings.language
                && old.provider == settings.provider
        });
        self.shared.borrow_mut().correct = settings.active(Mode::Edit, Switch::Correct);
        self.settings = Some(settings);
        if same_server {
            self.paint(input, cx);
        } else {
            self.stop();
            {
                let mut shared = self.shared.borrow_mut();
                shared.stamp = None;
                shared.text = None;
                shared.marks = Marks::default();
            }
            self.check(input, host, cx, access);
        }
    }

    pub fn check<V: 'static>(
        &mut self,
        input: &Entity<EditorState>,
        _host: &Entity<V>,
        cx: &mut Context<V>,
        access: fn(&mut V) -> &mut Self,
    ) {
        if self.settings.is_none() {
            return;
        }
        self.timer = None;
        let state = input.read(cx);
        let stamp = state.source_stamp();
        let text = state.text().to_string();
        let dirty = {
            let mut shared = self.shared.borrow_mut();
            match shared.text.as_deref() {
                Some(old) => {
                    if let Some(edit) = marks::edit_between(old, &text) {
                        shared.marks.edit(&edit);
                    }
                }
                None => shared.marks = Marks::unchecked(text.len()),
            }
            shared.stamp = Some(stamp);
            shared.text = Some(text.clone());
            shared.marks.dirty()
        };
        self.paint(input, cx);
        let Some(dirty) = dirty else {
            return;
        };
        let range = marks::paragraphs(&text, dirty);
        let Some(task) = self.checks.check_range(Mode::Edit, text, range.clone(), cx) else {
            return;
        };
        #[cfg(test)]
        self.sent.push((stamp, range.clone()));
        let input = input.clone();
        self.request = Some(cx.spawn(async move |weak, cx| {
            let result = task.await;
            weak.update(cx, |view, cx| {
                access(view).apply_result(stamp, range, result, &input, cx);
            })
            .ok();
        }));
    }

    fn apply_result(
        &mut self,
        stamp: SourceStamp,
        range: Range<usize>,
        result: Result<Option<Checked>, CheckError>,
        input: &Entity<EditorState>,
        cx: &mut App,
    ) {
        let current = input.read(cx).source_stamp();
        let found = match result {
            Ok(None) => return,
            Ok(Some(found)) => found,
            Err(error) => {
                diagnostic_error!("Spelling: {}", error.status_text());
                return;
            }
        };
        {
            let mut shared = self.shared.borrow_mut();
            if current != stamp || shared.stamp != Some(stamp) {
                return;
            }
            shared.marks.checked(range, found);
        }
        self.paint(input, cx);
    }

    pub fn paint(&mut self, input: &Entity<EditorState>, cx: &mut App) {
        let danger = brand::palette(cx).danger;
        let show = self
            .settings
            .as_ref()
            .is_some_and(|settings| settings.active(Mode::Edit, Switch::Show));
        let ranges: Vec<Range<usize>> = if show {
            let shared = self.shared.borrow();
            shared
                .marks
                .matches()
                .iter()
                .map(|m| m.range.clone())
                .collect()
        } else {
            Vec::new()
        };
        if ranges.is_empty() && self.decorations.is_none() {
            return;
        }
        let style = HighlightStyle {
            underline: Some(UnderlineStyle {
                color: Some(danger),
                thickness: px(1.5),
                wavy: true,
            }),
            ..Default::default()
        };
        let decorations = self
            .decorations
            .get_or_insert_with(|| {
                input.update(cx, |state, cx| {
                    state.create_decorations_collection(Vec::new(), cx)
                })
            })
            .clone();
        decorations.set(
            ranges
                .into_iter()
                .map(|range| TextDecoration::new(range, style))
                .collect(),
            cx,
        );
    }

    pub fn remove_mark_before_replace(
        &mut self,
        input: &Entity<EditorState>,
        range: &Range<usize>,
        word: &str,
        cx: &mut App,
    ) -> bool {
        let stamp = input.read(cx).source_stamp();
        let unmarked = {
            let mut shared = self.shared.borrow_mut();
            let current = shared.stamp == Some(stamp)
                && shared.text.as_deref().and_then(|t| t.get(range.clone())) == Some(word);
            current && shared.marks.remove(range)
        };
        if unmarked {
            self.paint(input, cx);
        }
        unmarked
    }
}
