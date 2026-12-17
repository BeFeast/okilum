//! The Grove «Идеи» card (#3990): one quick-capture field over the idea list.
//!
//! Saving writes exactly one new note in `state/dev/intake/ideas/` through
//! `okilum_core::ideas::capture`: no network, T3 session, spend or publishing.
//! The card is its own view so the host only wires opening notes and links.
use super::*;
use gpui_component::input::{Input, InputEvent, InputState};
use okilum_core::ideas::{self as core_ideas, Idea, Link, Outcome, Stage};
use std::rc::Rc;

/// Opens an idea note (`Link::Note`) or an outcome link on the host.
pub(super) type Opener = Rc<dyn Fn(&Link, &mut Window, &mut App)>;

pub(super) struct IdeasCard {
    root: PathBuf,
    outcome: Option<Outcome>,
    load: Option<Task<()>>,
    input: Option<Entity<InputState>>,
    _input_events: Option<Subscription>,
    clear_input: bool,
    saving: bool,
    notice: Option<(bool, String)>,
    open: Opener,
}

impl IdeasCard {
    pub(super) fn new(root: PathBuf, open: Opener, cx: &mut Context<Self>) -> Self {
        let mut card = Self {
            root,
            outcome: None,
            load: None,
            input: None,
            _input_events: None,
            clear_input: false,
            saving: false,
            notice: None,
            open,
        };
        card.reload(cx);
        card
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// Re-read the folder and the nightly snapshot off the UI thread.
    pub(super) fn reload(&mut self, cx: &mut Context<Self>) {
        let root = self.root.clone();
        self.load = Some(cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { core_ideas::load(&root) })
                .await;
            let _ = this.update(cx, |card, cx| {
                card.outcome = Some(outcome);
                cx.notify();
            });
        }));
    }

    pub(super) fn visible(&self) -> bool {
        matches!(self.outcome, Some(Outcome::Ready(_)))
    }

    pub(super) fn ideas(&self) -> &[Idea] {
        match &self.outcome {
            Some(Outcome::Ready(ideas)) => ideas,
            _ => &[],
        }
    }

    /// `3 идеи · 1 в работе · 1 в проекте` for the card header.
    pub(super) fn summary(&self) -> String {
        let count =
            |pick: fn(Stage) -> bool| self.ideas().iter().filter(|idea| pick(idea.stage)).count();
        let raw = count(|stage| stage == Stage::Captured);
        let work = count(|stage| matches!(stage, Stage::InWork(_)));
        let done = count(|stage| stage == Stage::Promoted);
        format!("{raw} новых · {work} в работе · {done} в проекте")
    }

    fn input(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<InputState> {
        if let Some(input) = &self.input {
            return input.clone();
        }
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Записать идею или ссылку…"));
        self._input_events = Some(cx.subscribe_in(
            &input,
            window,
            |card, input, event: &InputEvent, _, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let text = input.read(cx).value().to_string();
                    card.save(text, cx);
                }
                InputEvent::Change
                    if card.notice.is_some() && !input.read(cx).value().is_empty() =>
                {
                    card.notice = None;
                    cx.notify();
                }
                _ => {}
            },
        ));
        self.input = Some(input.clone());
        input
    }

    /// Writes one new idea note, then reloads the list. Blank text writes nothing.
    pub(super) fn save(&mut self, text: String, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        if text.trim().is_empty() {
            self.notice = Some((false, "Напишите идею или вставьте ссылку.".into()));
            cx.notify();
            return;
        }
        self.saving = true;
        self.notice = None;
        let root = self.root.clone();
        let today = chrono::Local::now().date_naive();
        cx.spawn(async move |this, cx| {
            let (saved, outcome) = cx
                .background_executor()
                .spawn(async move {
                    let saved = core_ideas::capture(&root, &text, today);
                    (saved, core_ideas::load(&root))
                })
                .await;
            let _ = this.update(cx, |card, cx| {
                card.saving = false;
                card.outcome = Some(outcome);
                card.notice = Some(match saved {
                    Ok(path) => {
                        card.clear_input = true;
                        let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
                        (true, format!("Сохранено: {name}"))
                    }
                    Err(error) => (false, format!("{error:#}")),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn row(&self, index: usize, idea: &Idea, cx: &mut Context<Self>) -> AnyElement {
        let palette = okilum_shell_kit::brand::palette(cx);
        let color = match idea.stage {
            Stage::Captured => palette.link,
            Stage::InWork(_) => palette.warning,
            Stage::Promoted => palette.success,
            Stage::Parked | Stage::Rejected => palette.text_muted,
        };
        let badge = div()
            .flex_none()
            .px(px(7.))
            .rounded(px(4.))
            .text_size(px(12.))
            .line_height(px(18.))
            .text_color(color)
            .bg(color.opacity(0.12))
            .child(idea.stage.label());
        let date = idea
            .updated
            .or(idea.created)
            .map(|date| date.format("%d.%m.%Y").to_string());
        let note = Link::Note(idea.path.clone());
        let outcome = idea.promoted_to.clone().map(|link| {
            let open = self.open.clone();
            div()
                .id(("idea-outcome", index))
                .debug_selector(move || format!("idea-outcome-{index}"))
                .flex_none()
                .text_size(px(12.))
                .text_color(palette.link)
                .cursor_pointer()
                .hover(|link| link.text_color(palette.text))
                .child(format!("→ {}", link.label()))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    open(&link, window, cx);
                })
        });
        let open = self.open.clone();
        let muted = matches!(idea.stage, Stage::Parked | Stage::Rejected);
        h_flex()
            .id(("idea-row", index))
            .debug_selector(move || format!("idea-row-{index}"))
            .w_full()
            .min_w_0()
            .items_start()
            .gap_2()
            .py(px(4.))
            .cursor_pointer()
            .hover(|row| row.text_color(palette.link))
            .child(div().pt(px(1.)).child(badge))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .line_clamp(2)
                            .when(muted, |title| title.text_color(palette.text_muted))
                            .child(idea.title.clone()),
                    )
                    .when(date.is_some() || outcome.is_some(), |column| {
                        column.child(
                            h_flex()
                                .gap_2()
                                .text_size(px(12.))
                                .text_color(palette.text_muted)
                                .children(date)
                                .children(outcome),
                        )
                    }),
            )
            .on_click(move |_, window, cx| open(&note, window, cx))
            .into_any_element()
    }
}

impl Render for IdeasCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let input = self.input(window, cx);
        if std::mem::take(&mut self.clear_input) {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        let palette = okilum_shell_kit::brand::palette(cx);
        let rows: Vec<_> = self
            .ideas()
            .to_vec()
            .iter()
            .enumerate()
            .map(|(index, idea)| self.row(index, idea, cx))
            .collect();
        let empty = rows.is_empty();
        let saving = self.saving;
        v_flex()
            .min_w_0()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(|| "ideas-input".to_owned())
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&input).small()),
                    )
                    .child(
                        Button::new("ideas-save")
                            .small()
                            .outline()
                            .label(if saving {
                                "Сохраняю…"
                            } else {
                                "Сохранить"
                            })
                            .disabled(saving)
                            .on_click(cx.listener(|card, _, _, cx| {
                                let text = card
                                    .input
                                    .as_ref()
                                    .map(|input| input.read(cx).value().to_string())
                                    .unwrap_or_default();
                                card.save(text, cx);
                            })),
                    ),
            )
            .when_some(self.notice.clone(), |card, (ok, notice)| {
                card.child(
                    div()
                        .id("ideas-notice")
                        .text_size(px(12.))
                        .text_color(if ok { palette.success } else { palette.danger })
                        .child(notice),
                )
            })
            .when(empty, |card| {
                card.child(
                    div()
                        .text_sm()
                        .text_color(palette.text_muted)
                        .child("Идей пока нет."),
                )
            })
            .when(!empty, |card| {
                card.child(
                    v_flex()
                        .id("ideas-list")
                        .max_h(px(300.))
                        .overflow_y_scroll()
                        .children(rows),
                )
            })
    }
}

/// Keep the card bound to the Grove root; reload on watcher changes.
pub(super) fn sync<H: Host>(
    slot: &mut Option<Entity<IdeasCard>>,
    grove_root: Option<&Path>,
    changes: Option<&okilum_core::Changes>,
    cx: &mut Context<H>,
) {
    let Some(root) = grove_root else {
        *slot = None;
        return;
    };
    if let Some(card) = slot.as_ref().filter(|card| card.read(cx).root() == root) {
        if changes.is_some_and(core_ideas::changed) {
            card.update(cx, |card, cx| card.reload(cx));
        }
        return;
    }
    let host = cx.weak_entity();
    let open: Opener = Rc::new(move |link, window, cx| {
        let link = link.clone();
        let _ = host.update(cx, |host, cx| match &link {
            Link::Note(path) => feed::open_note(host, path, "Заметка недоступна.", window, cx),
            Link::Url(url) => cx.open_url(url),
        });
    });
    let root = root.to_path_buf();
    *slot = Some(cx.new(|cx| IdeasCard::new(root, open, cx)));
}

/// The «Идеи» card for the Grove dashboard, when the vault has the folder.
pub(super) fn render<H: Host>(
    card: Option<&Entity<IdeasCard>>,
    cx: &mut Context<H>,
) -> Option<gpui::Div> {
    let card = card?;
    let (visible, summary) = {
        let state = card.read(cx);
        (state.visible(), state.summary())
    };
    visible.then(|| super::card("Идеи", summary, cx).child(card.clone()))
}

#[cfg(test)]
#[path = "ideas_tests.rs"]
mod tests;
