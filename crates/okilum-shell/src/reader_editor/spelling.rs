//! Edit mode spelling (#3919, slice #3929).
//!
//! While Settings → Spelling has the service on and an Edit-mode switch on,
//! the paragraphs typed in are sent to LanguageTool once typing pauses
//! ([`spellcheck::DEBOUNCE`]). *Highlight mistakes* underlines what comes
//! back; *Offer corrections* lists the server's category, message and
//! replacements for the mistake under the caret, plus Ignore (#3947), on
//! right-click and with Alt+Enter. A replacement goes through the editor's
//! ordinary undoable edit; Ignore hides that rule on that word for the
//! session without a request. The two switches act independently.
//!
//! A result is used only for the text it was computed for: any edit while a
//! check runs cancels it, and its marks are dropped when the note changed.
use super::*;
use gpui_component::input::{TextDecoration, TextDecorationCollection};
use gpui_component::native_menu::NativeMenu;
use okilum_core::spellcheck::{
    self,
    languagetool::{CheckError, Checked},
    marks::{self, Marks},
    Action as Switch, Mode, Settings,
};
use okilum_shell_editor::projection::SourceMutationReason;
use okilum_shell_kit::spellcheck_service::{NoteChecks, SettingsRevision};
use std::ops::Range;

gpui::actions!(okilum, [ShowSpellingCorrections]);

/// Replace `word` at `range` with `replacement`, if the note still has that
/// word there.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = okilum, no_json, no_register)]
pub(crate) struct ApplySpellingCorrection {
    range: Range<usize>,
    word: String,
    replacement: String,
}

/// Ignore `rule_id` on `word` for the session (#3947); `range` is where it
/// was chosen, in the text of `stamp`.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = okilum, no_json, no_register)]
pub(crate) struct IgnoreSpellingMatch {
    rule_id: String,
    word: String,
}

/// What the menu shows for the mistake under the caret.
#[derive(Clone, PartialEq)]
pub(super) struct Offer {
    /// LanguageTool's `rule.category.name`; empty when none was sent.
    category: String,
    message: String,
    corrections: Vec<ApplySpellingCorrection>,
    ignore: IgnoreSpellingMatch,
}

/// What the editor's menu builder may read: it cannot read the editor.
#[derive(Default)]
pub(super) struct Shared {
    /// The text the marks belong to; `None` before the first check.
    stamp: Option<SourceStamp>,
    marks: Marks,
    /// *Offer corrections while editing* is on.
    correct: bool,
    /// The note's text at `stamp`.
    text: Option<String>,
}

#[derive(Default)]
pub(super) struct Spelling {
    shared: Rc<std::cell::RefCell<Shared>>,
    checks: NoteChecks,
    decorations: Option<TextDecorationCollection>,
    /// The settings in force, `None` while Edit mode sends nothing.
    settings: Option<Settings>,
    timer: Option<Task<()>>,
    request: Option<Task<()>>,
    /// Requests sent, for tests.
    #[cfg(all(feature = "reader-test-support", not(test)))]
    sent: Vec<(SourceStamp, Range<usize>)>,
}

impl Spelling {
    pub(super) fn shared(&self) -> Rc<std::cell::RefCell<Shared>> {
        self.shared.clone()
    }

    fn stop(&mut self) {
        self.checks.cancel();
        self.timer = None;
        self.request = None;
    }
}

pub(super) fn ensure_keys(cx: &mut App) {
    struct Bound;
    impl Global for Bound {}
    if cx.has_global::<Bound>() {
        return;
    }
    cx.set_global(Bound);
    cx.bind_keys([gpui::key_binding(
        "alt-enter",
        ShowSpellingCorrections,
        Some("ReaderSource > Input"),
    )]);
}

/// Follow edits and Settings → Spelling for the note editor `input`.
pub(super) fn watch(input: &Entity<EditorState>, cx: &mut Context<Reader>) -> Vec<Subscription> {
    ensure_keys(cx);
    vec![
        cx.subscribe(
            input,
            |this, input, event: &gpui_component::input::InputEvent, cx| {
                if matches!(event, gpui_component::input::InputEvent::Change) {
                    this.spelling_edited(&input, SourceMutationReason::Edit, cx);
                }
            },
        ),
        cx.observe_global::<SettingsRevision>(|this, cx| this.spelling_settings_changed(cx)),
    ]
}

/// The correction entries for the mistake under the caret, before the rest
/// of `menu`. Nothing unless corrections are on and the marks belong to the
/// text the caret is in.
pub(super) fn menu(
    menu: NativeMenu,
    shared: &Rc<std::cell::RefCell<Shared>>,
    caret: Option<(SourceStamp, usize)>,
) -> NativeMenu {
    let Some(offer) = corrections(&shared.borrow(), caret) else {
        return menu;
    };
    let menu = if offer.category.is_empty() {
        menu
    } else {
        menu.menu_with_disabled(offer.category, true, Box::new(gpui::NoAction))
    };
    let menu = menu.menu_with_disabled(offer.message, true, Box::new(gpui::NoAction));
    let menu = if offer.corrections.is_empty() {
        menu.menu_with_disabled("No suggestions", true, Box::new(gpui::NoAction))
    } else {
        offer
            .corrections
            .into_iter()
            .fold(menu, |menu, correction| {
                menu.menu(correction.replacement.clone(), Box::new(correction))
            })
    };
    menu.separator()
        .menu("Ignore", Box::new(offer.ignore))
        .separator()
}

fn corrections(shared: &Shared, caret: Option<(SourceStamp, usize)>) -> Option<Offer> {
    let (stamp, offset) = caret?;
    if !shared.correct || shared.stamp != Some(stamp) {
        return None;
    }
    let found = shared.marks.at(offset)?;
    let word = shared.text.as_deref()?.get(found.range.clone())?.to_owned();
    let corrections = found
        .replacements
        .iter()
        .map(|replacement| ApplySpellingCorrection {
            range: found.range.clone(),
            word: word.clone(),
            replacement: replacement.clone(),
        })
        .collect();
    Some(Offer {
        category: found.category.clone(),
        message: found.text().to_owned(),
        corrections,
        ignore: IgnoreSpellingMatch {
            rule_id: found.rule_id.clone(),
            word,
        },
    })
}

impl Reader {
    fn spelling(&mut self) -> Option<&mut Editing> {
        self.pane
            .editing
            .as_mut()
            .filter(|editing| editing.markdown)
    }

    /// Start checking a freshly opened note editor.
    pub(super) fn start_spelling(&mut self, cx: &mut Context<Self>) {
        self.spelling_settings_changed(cx);
    }

    fn spelling_edited(
        &mut self,
        input: &Entity<EditorState>,
        reason: SourceMutationReason,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = self.spelling() else {
            return;
        };
        if editing.input.entity_id() != input.entity_id() || editing.spelling.settings.is_none() {
            return;
        }
        let spelling = &mut editing.spelling;
        // Whatever is being checked is for the text before this edit.
        spelling.stop();
        if reason == SourceMutationReason::Reset {
            // A reload replaced the text: check it all again.
            let mut shared = spelling.shared.borrow_mut();
            *shared = Shared {
                correct: shared.correct,
                ..Shared::default()
            };
        }
        spelling.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(spellcheck::DEBOUNCE).await;
            this.update(cx, |this, cx| this.spelling_check(cx)).ok();
        }));
    }

    pub(super) fn spelling_settings_changed(&mut self, cx: &mut Context<Self>) {
        let settings = reader_ui_state::spellcheck(cx);
        let Some(editing) = self.spelling() else {
            return;
        };
        let spelling = &mut editing.spelling;
        if !spellcheck::wants_check(&settings, Mode::Edit) {
            if spelling.settings.take().is_some() {
                spelling.stop();
                *spelling.shared.borrow_mut() = Shared::default();
                self.spelling_paint(cx);
            }
            return;
        }
        let same_server = spelling.settings.as_ref().is_some_and(|old| {
            old.endpoint == settings.endpoint
                && old.language == settings.language
                && old.provider == settings.provider
        });
        spelling.shared.borrow_mut().correct = settings.active(Mode::Edit, Switch::Correct);
        spelling.settings = Some(settings);
        if same_server {
            self.spelling_paint(cx);
        } else {
            spelling.stop();
            {
                let mut shared = spelling.shared.borrow_mut();
                shared.stamp = None;
                shared.text = None;
                shared.marks = Marks::default();
            }
            self.spelling_check(cx);
        }
    }

    /// Bring the marks up to the current text and check what is dirty.
    fn spelling_check(&mut self, cx: &mut Context<Self>) {
        let Some(editing) = self.spelling() else {
            return;
        };
        if editing.spelling.settings.is_none() {
            return;
        }
        editing.spelling.timer = None;
        let state = editing.input.read(cx);
        let stamp = state.source_stamp();
        let text = state.text().to_string();
        let dirty = {
            let mut shared = editing.spelling.shared.borrow_mut();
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
        self.spelling_paint(cx);
        let Some(dirty) = dirty else {
            return;
        };
        let range = marks::paragraphs(&text, dirty);
        let Some(editing) = self.spelling() else {
            return;
        };
        let Some(task) = editing
            .spelling
            .checks
            .check_range(Mode::Edit, text, range.clone(), cx)
        else {
            return;
        };
        #[cfg(all(feature = "reader-test-support", not(test)))]
        editing.spelling.sent.push((stamp, range.clone()));
        editing.spelling.request = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.spelling_result(stamp, range, result, cx)
            })
            .ok();
        }));
    }

    fn spelling_result(
        &mut self,
        stamp: SourceStamp,
        range: Range<usize>,
        result: Result<Option<Checked>, CheckError>,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = self.spelling() else {
            return;
        };
        let current = editing.input.read(cx).source_stamp();
        let found = match result {
            // Replaced by a newer check.
            Ok(None) => return,
            Ok(Some(found)) => found,
            Err(error) => {
                diagnostic_error!("Spelling: {}", error.status_text());
                return;
            }
        };
        {
            let mut shared = editing.spelling.shared.borrow_mut();
            // The note changed while this ran: these offsets are for text
            // that is gone. The edit has scheduled its own check.
            if current != stamp || shared.stamp != Some(stamp) {
                return;
            }
            shared.marks.checked(range, found);
        }
        self.spelling_paint(cx);
    }

    /// Underline the marks while *Highlight mistakes while editing* is on.
    fn spelling_paint(&mut self, cx: &mut Context<Self>) {
        let danger = brand::palette(cx).danger;
        let Some(editing) = self.spelling() else {
            return;
        };
        let show = editing
            .spelling
            .settings
            .as_ref()
            .is_some_and(|settings| settings.active(Mode::Edit, Switch::Show));
        let ranges: Vec<Range<usize>> = if show {
            let shared = editing.spelling.shared.borrow();
            shared
                .marks
                .matches()
                .iter()
                .map(|m| m.range.clone())
                .collect()
        } else {
            Vec::new()
        };
        let live_host = editing.live_host.clone();
        let host_ranges = ranges.clone();
        if ranges.is_empty() && editing.spelling.decorations.is_none() {
            live_host.update(cx, |host, cx| {
                host.set_spelling_underlines(Vec::new(), danger, cx);
            });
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
        let decorations = editing
            .spelling
            .decorations
            .get_or_insert_with(|| {
                editing.input.update(cx, |input, cx| {
                    input.create_decorations_collection(Vec::new(), cx)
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
        live_host.update(cx, |host, cx| {
            host.set_spelling_underlines(host_ranges, danger, cx);
        });
    }

    pub(crate) fn apply_spelling_correction(
        &mut self,
        action: &ApplySpellingCorrection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = self.spelling() else {
            return;
        };
        let stamp = editing.input.read(cx).source_stamp();
        let unmarked = {
            let mut shared = editing.spelling.shared.borrow_mut();
            // Unmark the word before replacing it, while the marks' offsets
            // are still those of the editor's text; the editor moves the
            // other underlines with the edit.
            let current = shared.stamp == Some(stamp)
                && shared
                    .text
                    .as_deref()
                    .and_then(|t| t.get(action.range.clone()))
                    == Some(action.word.as_str());
            current && shared.marks.remove(&action.range)
        };
        if unmarked {
            self.spelling_paint(cx);
        }
        let Some(editing) = self.spelling() else {
            return;
        };
        editing.input.update(cx, |state, cx| {
            let text = state.text().to_string();
            if text.get(action.range.clone()) != Some(action.word.as_str()) {
                return false;
            }
            state.replace_source_range(action.range.clone(), &action.replacement, window, cx)
        });
    }

    /// Ignore: drop this rule on this word from the marks now and from
    /// every later check this session. Sends nothing; the text is unchanged.
    pub(crate) fn ignore_spelling_match(
        &mut self,
        action: &IgnoreSpellingMatch,
        cx: &mut Context<Self>,
    ) {
        okilum_shell_kit::spellcheck_service::ignore(&action.rule_id, &action.word, cx);
        let ignored = okilum_shell_kit::spellcheck_service::ignored(cx);
        let Some(editing) = self.spelling() else {
            return;
        };
        let dropped = {
            let mut shared = editing.spelling.shared.borrow_mut();
            let Shared { marks, text, .. } = &mut *shared;
            text.as_deref()
                .is_some_and(|text| marks.ignore(&ignored, text))
        };
        if dropped {
            self.spelling_paint(cx);
        }
    }

    /// Alt+Enter: the correction menu for the mistake under the caret.
    pub(crate) fn show_spelling_corrections(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editing) = self.spelling() else {
            return;
        };
        let state = editing.input.read(cx);
        let caret = state.cursor();
        let position = if editing.live_preview.enabled {
            editing
                .live_host
                .read(cx)
                .caret_bounds(cx)
                .map(|bounds| bounds.bottom_left())
        } else {
            state
                .range_to_bounds(&(caret..caret))
                .map(|bounds| bounds.bottom_left())
        }
        .unwrap_or_else(|| window.mouse_position());
        let menu = menu(
            NativeMenu::new(),
            &editing.spelling.shared,
            Some((state.source_stamp(), caret)),
        );
        let menu = if menu.is_empty() {
            NativeMenu::new().menu_with_disabled(
                "No spelling suggestions here",
                true,
                Box::new(gpui::NoAction),
            )
        } else {
            menu
        };
        menu.show(position, window, cx);
    }
}

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
