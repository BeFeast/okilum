//! Ideas view in the Now sidebar.
use crate::brand;
use gpui::{
    div, prelude::FluentBuilder as _, px, AnyElement, App, ClickEvent, InteractiveElement as _,
    IntoElement as _, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex, v_flex, Disableable as _, Icon, IconName, Sizable as _,
};
use okilum_core::{
    ideas_ranked::{self, Idea, LoadOutcome, Proposal},
    now_actions::{self, IdeaChoice, IdeaTarget, Receipt},
};
use std::{collections::BTreeSet, path::Path, rc::Rc};

#[derive(Default)]
pub struct Panel {
    pub open: bool,
    pub selected: Option<String>,
    pub loaded: Option<Loaded>,
}

pub struct Loaded {
    outcome: LoadOutcome,
    target: Option<(String, IdeaTarget)>,
}

pub fn load(root: &Path, selected: Option<&str>) -> Loaded {
    let outcome = ideas_ranked::load(root);
    let target = match (&outcome, selected) {
        (LoadOutcome::Ready(items), Some(id)) => {
            items.iter().find(|idea| idea.id == id).and_then(|idea| {
                now_actions::load_idea_target(root, idea).map(|target| (idea.id.clone(), target))
            })
        }
        _ => None,
    };
    Loaded { outcome, target }
}

impl Loaded {
    fn target(&self, id: &str) -> Option<&IdeaTarget> {
        let (selected, target) = self.target.as_ref()?;
        (selected == id).then_some(target)
    }
}

type Select = Rc<dyn Fn(Option<String>, &mut Window, &mut App)>;
type Answer = Rc<dyn Fn(&str, &Proposal, IdeaChoice, &mut Window, &mut App)>;

impl Panel {
    pub fn changed(&self, changes: &okilum_core::Changes) -> bool {
        let panel = self;
        panel.open
            && (ideas_ranked::snapshot_changed(changes)
                || panel.loaded.as_ref().is_some_and(|loaded| {
                    matches!(&loaded.outcome, LoadOutcome::Ready(items) if items.iter().any(|idea| {
                        panel.selected.as_ref() == Some(&idea.id)
                            && (changes.changed.contains(&idea.source_path)
                                || changes.removed.contains(&idea.source_path))
                    }))
                }))
    }

    pub fn current_target(&self, id: &str, proposal: &Proposal) -> Option<&IdeaTarget> {
        let loaded = self.loaded.as_ref()?;
        let LoadOutcome::Ready(items) = &loaded.outcome else {
            return None;
        };
        if !self.open
            || self.selected.as_deref() != Some(id)
            || !items
                .iter()
                .any(|idea| idea.id == id && idea.proposed_actions.contains(proposal))
        {
            return None;
        }
        loaded.target(id)
    }

    pub fn record(&mut self, id: &str, receipt: &Receipt, proposal: Proposal, choice: IdeaChoice) {
        if let Some((_, target)) = self
            .loaded
            .as_mut()
            .and_then(|loaded| loaded.target.as_mut())
            .filter(|(selected, _)| selected == id)
        {
            target.record(receipt, proposal, choice);
        }
    }

    pub fn render(
        &self,
        loading: bool,
        pending: &BTreeSet<String>,
        select: Select,
        answer: Answer,
        toolbar: AnyElement,
        cx: &App,
    ) -> AnyElement {
        let view = IdeasRows {
            panel: self,
            loading,
            pending,
            select,
            answer,
        };
        let rows = match self.loaded.as_ref().map(|loaded| &loaded.outcome) {
            Some(LoadOutcome::Ready(items)) if !items.is_empty() => {
                v_flex().children(items.iter().map(|idea| view.row(idea, cx)))
            }
            outcome => {
                let message = match outcome {
                    None => "Loading ideas…".to_owned(),
                    Some(LoadOutcome::Absent) => "Ideas snapshot is missing".to_owned(),
                    Some(LoadOutcome::Invalid(error)) => format!("Invalid Ideas snapshot: {error}"),
                    Some(LoadOutcome::Ready(_)) => "No ranked ideas".to_owned(),
                };
                v_flex().px_3().py_2().child(message)
            }
        };
        v_flex()
            .size_full()
            .min_h_0()
            .text_size(px(brand::READER_CHROME_FONT_SIZE))
            .child(toolbar)
            .child(
                div()
                    .id("now-ideas-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(rows),
            )
            .into_any_element()
    }
}

struct IdeasRows<'a> {
    panel: &'a Panel,
    loading: bool,
    pending: &'a BTreeSet<String>,
    select: Select,
    answer: Answer,
}

impl IdeasRows<'_> {
    fn row(&self, idea: &Idea, cx: &App) -> AnyElement {
        let tokens = brand::palette(cx);
        let open = self.panel.selected.as_ref() == Some(&idea.id);
        let id = idea.id.clone();
        let select = self.select.clone();
        v_flex()
            .id(SharedString::from(format!("now-idea-{id}")))
            .w_full()
            .border_b_1()
            .border_color(tokens.border_subtle)
            .child(
                h_flex()
                    .id("toggle")
                    .w_full()
                    .min_w_0()
                    .h(px(30.))
                    .px_3()
                    .gap_2()
                    .cursor_pointer()
                    .child(
                        Icon::new(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .xsmall(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(idea.title.clone()),
                    )
                    .child(format!("{}", idea.score))
                    .on_click(move |_: &ClickEvent, window, cx| {
                        select((!open).then(|| id.clone()), window, cx);
                    }),
            )
            .when(open, |row| row.child(self.detail(idea, cx)))
            .into_any_element()
    }

    fn detail(&self, idea: &Idea, cx: &App) -> AnyElement {
        let tokens = brand::palette(cx);
        let parts = &idea.score_parts;
        let mut detail =
            v_flex()
                .px_3()
                .pb_2()
                .gap_1()
                .child(div().text_color(tokens.text_muted).child(format!(
                    "Fit {} · Market {}\nEffort {} · Recurrence {}",
                    parts.fit, parts.market, parts.effort, parts.recurrence,
                )));
        if !idea.proposed_actions.is_empty() {
            let target = self
                .panel
                .loaded
                .as_ref()
                .and_then(|loaded| loaded.target(&idea.id));
            for (index, proposal) in idea.proposed_actions.iter().enumerate() {
                let mut action = v_flex()
                    .id(("proposal", index))
                    .child(proposal.label.clone());
                if let Some(target) = target {
                    if let Some(answer) = target.answer(proposal) {
                        action = action.child(
                            div()
                                .text_color(tokens.text_muted)
                                .child(format!("Answer saved: {}", answer.label())),
                        );
                    }
                    let mut controls = h_flex().gap_1();
                    for choice in IdeaChoice::ALL {
                        if target.can_answer(proposal, choice) {
                            let (id, proposal, answer) =
                                (idea.id.clone(), proposal.clone(), self.answer.clone());
                            controls = controls.child(
                                Button::new(choice.label())
                                    .small()
                                    .ghost()
                                    .label(choice.label())
                                    .disabled(self.pending.contains(target.path()))
                                    .on_click(move |_, window, cx| {
                                        answer(&id, &proposal, choice, window, cx)
                                    }),
                            );
                        }
                    }
                    action = action.child(controls);
                }
                detail = detail.child(action);
            }
            if target.is_none() {
                detail = detail.child(div().text_color(tokens.text_muted).child(if self.loading {
                    "Loading answers…"
                } else {
                    "Idea note unavailable for answers"
                }));
            }
        }
        detail.into_any_element()
    }
}
