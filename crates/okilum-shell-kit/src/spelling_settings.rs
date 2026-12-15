//! Settings → Spelling (#3919, slice #3926): the third-party spellcheck
//! service and independent show/correct switches for Read and Edit mode.
//! This only stores the configuration; nothing here contacts the service.
use crate::{brand, reader_ui_state, settings_row::setting_row};
use gpui::*;
use gpui_component::{
    button::Button,
    h_flex,
    input::{Input, InputState},
    switch::Switch,
    v_flex, Sizable as _,
};
use okilum_core::spellcheck::{self, Action, Mode, Settings};

pub struct SpellingSettings {
    endpoint: Entity<InputState>,
    language: Entity<InputState>,
    error: Option<&'static str>,
}

impl SpellingSettings {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let saved = reader_ui_state::spellcheck(cx);
        let endpoint = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(spellcheck::LANGUAGETOOL_ENDPOINT)
                .default_value(saved.endpoint)
        });
        let language = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(spellcheck::AUTO_LANGUAGE)
                .default_value(saved.language)
        });
        Self {
            endpoint,
            language,
            error: None,
        }
    }

    fn save_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let endpoint = self.endpoint.read(cx).value().to_string();
        let language = self.language.read(cx).value().to_string();
        match (
            spellcheck::validate_endpoint(&endpoint),
            spellcheck::validate_language(&language),
        ) {
            (Ok(endpoint), Ok(language)) => {
                self.error = None;
                self.endpoint.update(cx, |input, cx| {
                    input.set_value(endpoint.clone(), window, cx)
                });
                self.language.update(cx, |input, cx| {
                    input.set_value(language.clone(), window, cx)
                });
                reader_ui_state::set_spellcheck(
                    Settings {
                        endpoint,
                        language,
                        ..reader_ui_state::spellcheck(cx)
                    },
                    cx,
                );
            }
            (Err(error), _) | (_, Err(error)) => self.error = Some(error),
        }
        cx.notify();
    }
}

/// The stable id of one per-mode switch, e.g. `settings-spelling-read-show`.
pub fn switch_id(mode: Mode, action: Action) -> &'static str {
    match (mode, action) {
        (Mode::Read, Action::Show) => "settings-spelling-read-show",
        (Mode::Read, Action::Correct) => "settings-spelling-read-correct",
        (Mode::Edit, Action::Show) => "settings-spelling-edit-show",
        (Mode::Edit, Action::Correct) => "settings-spelling-edit-correct",
    }
}

fn mode_switch(
    mode: Mode,
    action: Action,
    label: &'static str,
    help: &'static str,
    settings: &Settings,
    cx: &App,
) -> impl IntoElement {
    let id = switch_id(mode, action);
    setting_row(
        label,
        help,
        div().debug_selector(move || format!("{id}-control")).child(
            Switch::new(id)
                .accessibility_label(label)
                .checked(settings.switch(mode, action))
                .on_click(move |value, _, cx| {
                    let next = reader_ui_state::spellcheck(cx).with_switch(mode, action, *value);
                    reader_ui_state::set_spellcheck(next, cx);
                }),
        ),
        cx,
    )
}

fn heading(text: &'static str) -> Div {
    div()
        .pt_3()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

impl Render for SpellingSettings {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = reader_ui_state::spellcheck(cx);
        let p = brand::palette(cx);
        let status = if settings.enabled {
            "On: note text is sent to the server below when a mode's switch asks for a check."
        } else {
            "Off: Okilum sends no note text anywhere."
        };
        let save = cx.listener(|this, _, window, cx| this.save_server(window, cx));
        v_flex()
            .debug_selector(|| "settings-spelling".into())
            .gap_1()
            .child(setting_row(
                "Check spelling with LanguageTool",
                "Spelling and grammar are checked by a LanguageTool server: the public service at languagetool.org or your own.",
                div()
                    .debug_selector(|| "settings-spelling-enabled-control".into())
                    .child(
                        Switch::new("settings-spelling-enabled")
                            .accessibility_label("Check spelling with LanguageTool")
                            .checked(settings.enabled)
                            .on_click(|value, _, cx| {
                                let next = Settings {
                                    enabled: *value,
                                    ..reader_ui_state::spellcheck(cx)
                                };
                                reader_ui_state::set_spellcheck(next, cx);
                            }),
                    ),
                cx,
            ))
            .child(
                div()
                    .debug_selector(|| "settings-spelling-status".into())
                    .text_sm()
                    .text_color(p.text_muted)
                    .child(status),
            )
            .child(setting_row(
                "Server",
                "The check URL (https, or http for a server on this computer) and the language: auto, or a code like en-US.",
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .debug_selector(|| "settings-spelling-endpoint".into())
                            .w(px(260.))
                            .child(Input::new(&self.endpoint).small()),
                    )
                    .child(
                        div()
                            .debug_selector(|| "settings-spelling-language".into())
                            .w(px(80.))
                            .child(Input::new(&self.language).small()),
                    )
                    .child(
                        Button::new("settings-spelling-save")
                            .debug_selector(|| "settings-spelling-save".into())
                            .small()
                            .label("Save")
                            .on_click(save),
                    ),
                cx,
            ))
            .children(self.error.map(|error| {
                div()
                    .debug_selector(|| "settings-spelling-error".into())
                    .text_sm()
                    .text_color(p.danger)
                    .child(error)
            }))
            .child(heading("Read mode"))
            .child(mode_switch(
                Mode::Read,
                Action::Show,
                "Highlight mistakes while reading",
                "Underline words the server reports in Read mode.",
                &settings,
                cx,
            ))
            .child(mode_switch(
                Mode::Read,
                Action::Correct,
                "Offer corrections while reading",
                "Clicking a mistake in Read mode lists the server's suggestions.",
                &settings,
                cx,
            ))
            .child(heading("Edit mode"))
            .child(mode_switch(
                Mode::Edit,
                Action::Show,
                "Highlight mistakes while editing",
                "Underline words the server reports as you type.",
                &settings,
                cx,
            ))
            .child(mode_switch(
                Mode::Edit,
                Action::Correct,
                "Offer corrections while editing",
                "Replace a mistake with one of the server's suggestions.",
                &settings,
                cx,
            ))
    }
}
