//! Settings → Spelling (#3919, slices #3926, #3927): the third-party
//! spellcheck service, independent show/correct switches for Read and Edit
//! mode, optional LanguageTool Premium credentials (the key in the OS
//! credential store, or this session only) and a server test that sends a
//! fixed sample sentence, never note text.
use crate::{brand, reader_ui_state, settings_row::setting_row, spellcheck_service as service};
use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    switch::Switch,
    v_flex, Disableable as _, Sizable as _,
};
use okilum_core::spellcheck::{
    self,
    languagetool::{Checked, Credentials},
    Action, Mode, Settings,
};

pub struct SpellingSettings {
    endpoint: Entity<InputState>,
    language: Entity<InputState>,
    error: Option<&'static str>,
    /// Premium username and API key being typed. The key field is never
    /// prefilled: a saved key stays in the credential store.
    username: Entity<InputState>,
    api_key: Entity<InputState>,
    /// The key the credential store refused, kept until the user picks
    /// "Use this key for this session only" or edits it.
    refused: Option<Credentials>,
    key_error: Option<String>,
    test: TestState,
    _test_task: Option<Task<()>>,
}

#[derive(Clone, Default)]
enum TestState {
    #[default]
    Idle,
    Running,
    Done(Checked),
    Failed(String),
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
        service::ensure_key(cx);
        let username = cx.new(|cx| InputState::new(window, cx).placeholder("Account email"));
        let api_key = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste key")
                .masked(true)
        });
        Self {
            endpoint,
            language,
            error: None,
            username,
            api_key,
            refused: None,
            key_error: None,
            test: TestState::Idle,
            _test_task: None,
        }
    }

    fn typed_credentials(&self, cx: &App) -> Option<Credentials> {
        Credentials::new(
            &self.username.read(cx).value(),
            &self.api_key.read(cx).value(),
        )
    }

    fn save_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(credentials) = self.typed_credentials(cx) else {
            self.key_error = Some("Enter both the username and the API key.".into());
            cx.notify();
            return;
        };
        self.refused = None;
        self.key_error = None;
        let write = service::save_key(credentials.clone(), cx);
        cx.spawn_in(window, async move |this, cx| {
            let result = write.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => this.clear_key_inputs(window, cx),
                    Err(error) => {
                        diagnostic_error!("Spelling: API key not saved ({error:#})");
                        this.refused = Some(credentials);
                        this.key_error = Some(store_failure().into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn use_for_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(credentials) = self.refused.take() {
            service::use_for_session(credentials, cx);
            self.key_error = None;
            self.clear_key_inputs(window, cx);
        }
        cx.notify();
    }

    fn remove_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refused = None;
        self.key_error = None;
        let delete = service::remove_key(cx);
        cx.spawn_in(window, async move |this, cx| {
            if let Err(error) = delete.await {
                diagnostic_error!("Spelling: API key not removed ({error:#})");
                let _ = this.update(cx, |this, cx| {
                    this.key_error = Some(
                        "The key couldn’t be removed from the system credential store.".into(),
                    );
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn clear_key_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.username
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.api_key
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    fn test_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(task) = service::check_sample(cx) else {
            return;
        };
        self.test = TestState::Running;
        self._test_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.test = match result {
                    Ok(Some(checked)) => TestState::Done(checked),
                    Ok(None) => TestState::Idle,
                    Err(error) => TestState::Failed(error.status_text()),
                };
                cx.notify();
            });
        }));
        cx.notify();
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
            .child(self.premium(cx))
            .child(self.server_test(&settings, cx))
    }
}

/// Why a key save failed, with the way out.
fn store_failure() -> &'static str {
    if cfg!(target_os = "macos") {
        "The key couldn’t be saved: the login keychain is locked or not available. Unlock it in Keychain Access and save again, or use this key for this session only."
    } else if cfg!(target_os = "windows") {
        "The key couldn’t be saved in Windows Credential Manager. Check your Windows sign-in and save again, or use this key for this session only."
    } else {
        "The key couldn’t be saved: the desktop Secret Service is locked or unavailable. Unlock your keyring and save again, or use this key for this session only."
    }
}

/// The test result as one quiet line.
fn test_summary(checked: &Checked) -> String {
    let sample = service::SAMPLE;
    let mut text = match checked.matches.len() {
        0 => "Server answered: no mistakes in the sample.".to_string(),
        1 => "Server answered: 1 possible mistake in the sample".to_string(),
        n => format!("Server answered: {n} possible mistakes in the sample"),
    };
    if let Some(first) = checked.matches.first() {
        let word = sample.get(first.range.clone()).unwrap_or_default();
        match first.replacements.first() {
            Some(fix) => text.push_str(&format!(", {word} → {fix}.")),
            None => text.push_str(&format!(", {word}.")),
        }
    }
    text
}

impl SpellingSettings {
    fn premium(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = brand::palette(cx);
        let (status, saved) = match service::key_state(cx) {
            service::KeyState::Unread | service::KeyState::Reading => {
                ("Checking the system credential store…".to_string(), false)
            }
            service::KeyState::Known(None) => {
                ("No API key: the free service is used.".to_string(), false)
            }
            service::KeyState::Known(Some(credentials)) if service::session_only(cx) => (
                format!(
                    "Key for {} in use for this session only. It is not saved.",
                    credentials.username
                ),
                true,
            ),
            service::KeyState::Known(Some(credentials)) => (
                format!(
                    "Key for {} saved in the system credential store.",
                    credentials.username
                ),
                true,
            ),
        };
        let save = cx.listener(|this, _, window, cx| this.save_key(window, cx));
        let remove = cx.listener(|this, _, window, cx| this.remove_key(window, cx));
        let session = cx.listener(|this, _, window, cx| this.use_for_session(window, cx));
        v_flex()
            .gap_1()
            .child(heading("LanguageTool Premium"))
            .child(setting_row(
                "Username and API key",
                "Optional, for LanguageTool Premium (server https://api.languagetoolplus.com/v2/check). The key stays in the system credential store.",
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .debug_selector(|| "settings-spelling-username".into())
                            .w(px(150.))
                            .child(Input::new(&self.username).small()),
                    )
                    .child(
                        div()
                            .debug_selector(|| "settings-spelling-api-key".into())
                            .w(px(110.))
                            .child(Input::new(&self.api_key).small()),
                    )
                    .child(
                        Button::new("settings-spelling-save-key")
                            .debug_selector(|| "settings-spelling-save-key".into())
                            .small()
                            .label("Save key")
                            .on_click(save),
                    ),
                cx,
            ))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .debug_selector(|| "settings-spelling-key-status".into())
                            .text_sm()
                            .text_color(p.text_muted)
                            .child(status),
                    )
                    .when(saved, |row| {
                        row.child(
                            Button::new("settings-spelling-remove-key")
                                .small()
                                .ghost()
                                .label("Remove key")
                                .on_click(remove),
                        )
                    }),
            )
            .children(self.key_error.clone().map(|error| {
                div()
                    .debug_selector(|| "settings-spelling-key-error".into())
                    .text_sm()
                    .text_color(p.danger)
                    .child(error)
            }))
            .when(self.refused.is_some(), |column| {
                column.child(
                    h_flex().child(
                        Button::new("settings-spelling-session-key")
                            .debug_selector(|| "settings-spelling-session-key".into())
                            .small()
                            .label("Use this key for this session only")
                            .on_click(session),
                    ),
                )
            })
    }

    fn server_test(&self, settings: &Settings, cx: &mut Context<Self>) -> impl IntoElement {
        let p = brand::palette(cx);
        let (line, failed) = match &self.test {
            TestState::Idle if !settings.enabled => (
                Some("Turn the service on to test the server.".to_string()),
                false,
            ),
            TestState::Idle => (None, false),
            TestState::Running => (Some("Checking the sample…".to_string()), false),
            TestState::Done(checked) => (Some(test_summary(checked)), false),
            TestState::Failed(reason) => (Some(reason.clone()), true),
        };
        let test = cx.listener(|this, _, window, cx| this.test_server(window, cx));
        v_flex()
            .gap_1()
            .child(heading("Test"))
            .child(setting_row(
                "Test the server",
                "Sends one fixed sample sentence, never note text, with the key above if one is set.",
                Button::new("settings-spelling-test")
                    .debug_selector(|| "settings-spelling-test".into())
                    .small()
                    .label("Check a sample")
                    .disabled(!settings.enabled || matches!(self.test, TestState::Running))
                    .on_click(test),
                cx,
            ))
            .children(line.map(|line| {
                div()
                    .debug_selector(|| "settings-spelling-test-status".into())
                    .text_sm()
                    .text_color(if failed { p.danger } else { p.text_muted })
                    .child(line)
            }))
    }
}
