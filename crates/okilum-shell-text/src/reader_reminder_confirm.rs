//! Lightweight confirmation dialog before inserting a reminder line (#724).
//! Prefilled with the trimmed selected sentence and resolved date; Enter
//! confirms and Escape cancels with no modal chain.
use gpui::{
    div, prelude::FluentBuilder as _, px, App, AppContext as _, Context, Entity,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, Styled as _,
    Subscription, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex, ActiveTheme as _, Sizable as _, WindowExt as _,
};
use okilum_core::{reminder_dates, reminder_task};
use std::rc::Rc;

pub type OnApplyFn = Rc<dyn Fn(String, time::Date, &mut Window, &mut App)>;

struct ConfirmDialog {
    document: String,
    destination: String,
    heading: Option<String>,
    today: fn() -> time::Date,
    on_apply: OnApplyFn,
    text_input: Entity<InputState>,
    date_input: Entity<InputState>,
    error: Option<String>,
    submitted: bool,
    _subscriptions: Vec<Subscription>,
}

impl ConfirmDialog {
    #[allow(clippy::too_many_arguments)]
    fn new(
        initial_date: String,
        document: String,
        destination: String,
        sentence: String,
        heading: Option<String>,
        today: fn() -> time::Date,
        on_apply: OnApplyFn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Reminder text");
            input.set_value(sentence.trim().to_owned(), window, cx);
            input
        });
        let date_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("YYYY-MM-DD");
            input.set_value(initial_date, window, cx);
            input
        });
        let text_sub = cx.subscribe_in(
            &text_input,
            window,
            |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.submit(window, cx);
                }
                InputEvent::Change if this.error.take().is_some() => {
                    cx.notify();
                }
                _ => {}
            },
        );
        let date_sub = cx.subscribe_in(
            &date_input,
            window,
            |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.submit(window, cx);
                }
                InputEvent::Change if this.error.take().is_some() => {
                    cx.notify();
                }
                _ => {}
            },
        );
        Self {
            document,
            destination,
            heading,
            today,
            on_apply,
            text_input,
            date_input,
            error: None,
            submitted: false,
            _subscriptions: vec![text_sub, date_sub],
        }
    }

    fn focus_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.text_input.update(cx, |input, cx| {
            input.focus(window, cx);
        });
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.submitted {
            return true;
        }
        let text = self.text_input.read(cx).value().to_string();
        let date_raw = self.date_input.read(cx).value().to_string();
        let Some(date) = reminder_dates::parse(&date_raw, (self.today)()) else {
            self.error = Some("Enter a valid date (for example 2026-11-01 or 1 Nov 2026).".into());
            cx.notify();
            return false;
        };
        let line = match reminder_task::format(&text, &self.document, self.heading.as_deref(), date)
        {
            Ok(line) => line,
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
                return false;
            }
        };
        self.submitted = true;
        let on_apply = self.on_apply.clone();
        window.close_dialog(cx);
        on_apply(line, date, window, cx);
        true
    }
}

impl Render for ConfirmDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let destination = self.destination.clone();
        v_flex()
            .debug_selector(|| "remind-confirm-dialog".into())
            .gap_3()
            .on_key_down(|event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    window.close_dialog(cx);
                    cx.stop_propagation();
                }
            })
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Reminder"),
                    )
                    .child(
                        div()
                            .debug_selector(|| "remind-confirm-text".into())
                            .child(Input::new(&self.text_input).small()),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("Date"),
                    )
                    .child(
                        div()
                            .debug_selector(|| "remind-confirm-date".into())
                            .child(Input::new(&self.date_input).small()),
                    ),
            )
            .when_some(self.error.clone(), |col, error| {
                col.child(
                    div()
                        .debug_selector(|| "remind-confirm-error".into())
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(error),
                )
            })
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("Saved to {destination}")),
            )
    }
}

#[allow(clippy::too_many_arguments)]
pub fn open_dialog(
    initial_date: String,
    document: String,
    destination: String,
    sentence: String,
    heading: Option<String>,
    today: fn() -> time::Date,
    on_apply: OnApplyFn,
    window: &mut Window,
    cx: &mut App,
) {
    let dialog = cx.new(|cx| {
        ConfirmDialog::new(
            initial_date,
            document,
            destination,
            sentence,
            heading,
            today,
            on_apply,
            window,
            cx,
        )
    });
    let content = dialog.clone();
    let on_ok_dialog = dialog.clone();
    let submit_dialog = dialog.clone();
    window.open_dialog(cx, move |d, _, _| {
        let on_ok_dialog = on_ok_dialog.clone();
        let submit_dialog = submit_dialog.clone();
        d.title("Add reminder")
            .width(px(440.))
            .on_ok(move |_, window, cx| on_ok_dialog.update(cx, |d, cx| d.submit(window, cx)))
            .on_cancel(|_, _, _| true)
            .child(content.clone())
            .footer(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("remind-confirm-cancel")
                            .debug_selector(|| "remind-confirm-cancel".into())
                            .ghost()
                            .label("Cancel")
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("remind-confirm-submit")
                            .debug_selector(|| "remind-confirm-submit".into())
                            .primary()
                            .label("Add reminder")
                            .on_click(move |_, window, cx| {
                                submit_dialog.update(cx, |d, cx| {
                                    d.submit(window, cx);
                                });
                            }),
                    ),
            )
    });
    window.defer(cx, move |window, cx| {
        dialog.update(cx, |d, cx| d.focus_first(window, cx));
    });
}
