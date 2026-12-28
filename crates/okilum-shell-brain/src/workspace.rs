//! Ordinary application workspace selection. Backend roots are identities, never
//! paths to open on this desktop. Only the separate Reader uses local paths.
use crate::brand::{self, control, palette};
use crate::workspace_profile::{
    save_profile, settings_path, validate_identity, ConnectionAttempt, EntryPage, Profile,
};
use crate::{brain, connectors, export, hooks};
use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::{
    button::ButtonVariants as _,
    h_flex,
    input::{Input, InputState},
    v_flex, Disableable as _, IconName,
};
use okilum_shell_kit::wrapped_label::wrapped_label;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OpenControlsPresentation {
    Entry,
    Toolbar,
}

#[derive(Clone, Copy)]
pub struct WorkspaceHost {
    pub open_reader: fn(&mut Option<AnyView>, PathBuf, &mut Window, &mut App),
    pub focus_reader_document: fn(&AnyView, &mut Window, &mut App),
    pub open_controls: fn(OpenControlsPresentation) -> AnyElement,
    pub appearance_label: fn(&App) -> &'static str,
    pub cycle_appearance: fn(&mut Window, &mut App),
    pub reveal_file: fn(&Path, &mut Window, &mut App),
}

#[derive(Default)]
pub struct WorkspaceLaunch {
    pub initial_reader: Option<AnyView>,
    pub vault: Option<PathBuf>,
    pub defer_saved_connection: bool,
}

pub struct Workspace {
    host: WorkspaceHost,
    #[cfg(any(test, feature = "test-support"))]
    pub reader: Option<AnyView>,
    #[cfg(not(any(test, feature = "test-support")))]
    reader: Option<AnyView>,
    #[cfg(any(test, feature = "test-support"))]
    pub brain: Option<Entity<brain::BrainView>>,
    #[cfg(not(any(test, feature = "test-support")))]
    brain: Option<Entity<brain::BrainView>>,
    inbox_question: Option<(PathBuf, String)>,
    #[cfg(any(test, feature = "test-support"))]
    pub profile: Option<Profile>,
    #[cfg(not(any(test, feature = "test-support")))]
    profile: Option<Profile>,
    connectors: Option<Entity<connectors::ConnectorsView>>,
    showing_connectors: bool,
    connector_subscription: Option<Subscription>,
    discussion_subscription: Option<Subscription>,
    #[cfg(any(test, feature = "test-support"))]
    pub label: Entity<InputState>,
    #[cfg(not(any(test, feature = "test-support")))]
    label: Entity<InputState>,
    #[cfg(any(test, feature = "test-support"))]
    pub endpoint: Entity<InputState>,
    #[cfg(not(any(test, feature = "test-support")))]
    endpoint: Entity<InputState>,
    vault: Entity<InputState>,
    #[cfg(any(test, feature = "test-support"))]
    pub showing_brain: bool,
    #[cfg(not(any(test, feature = "test-support")))]
    showing_brain: bool,
    #[cfg(any(test, feature = "test-support"))]
    pub settings: bool,
    #[cfg(not(any(test, feature = "test-support")))]
    settings: bool,
    #[cfg(any(test, feature = "test-support"))]
    pub busy: bool,
    #[cfg(not(any(test, feature = "test-support")))]
    busy: bool,
    #[cfg(any(test, feature = "test-support"))]
    pub entry_page: EntryPage,
    #[cfg(not(any(test, feature = "test-support")))]
    entry_page: EntryPage,
    #[cfg(any(test, feature = "test-support"))]
    pub connection_details: bool,
    #[cfg(not(any(test, feature = "test-support")))]
    connection_details: bool,
    #[cfg(any(test, feature = "test-support"))]
    pub attempt: Option<ConnectionAttempt>,
    #[cfg(not(any(test, feature = "test-support")))]
    attempt: Option<ConnectionAttempt>,
    entry_return_focus: Option<FocusHandle>,
    #[cfg(any(test, feature = "test-support"))]
    pub entry_focus: FocusHandle,
    #[cfg(not(any(test, feature = "test-support")))]
    entry_focus: FocusHandle,
    initial_entry_focus_pending: bool,
    retry_entry_focus: FocusHandle,
    managed_entry_focus: FocusHandle,
    local_entry_focus: FocusHandle,
    #[cfg(any(test, feature = "test-support"))]
    pub local_form_focus: FocusHandle,
    #[cfg(not(any(test, feature = "test-support")))]
    local_form_focus: FocusHandle,
    overview_feedback: Option<(Option<String>, Option<ConnectionAttempt>)>,
    #[cfg(any(test, feature = "test-support"))]
    pub error: Option<String>,
    #[cfg(not(any(test, feature = "test-support")))]
    error: Option<String>,
    export_status: Option<String>,
    exported_path: Option<PathBuf>,
    showing_export: bool,
}

impl Workspace {
    pub fn new(
        launch: WorkspaceLaunch,
        host: WorkspaceHost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let loaded = match std::fs::read(settings_path()) {
            Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
                .map_err(|e| e.to_string())
                .and_then(|v| Profile::from_value(&v))
                .map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("Cannot read saved workspace: {e}")),
        };
        Self::with_loaded_profile(launch, host, loaded, window, cx)
    }

    pub fn for_inbox(
        root: PathBuf,
        path: String,
        host: WorkspaceHost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut workspace = Self::new(
            WorkspaceLaunch {
                defer_saved_connection: true,
                ..WorkspaceLaunch::default()
            },
            host,
            window,
            cx,
        );
        workspace.inbox_question = Some((root, path));
        match &workspace.profile {
            Some(profile) if workspace.inbox_root_matches(profile) => {
                workspace.connect(false, window, cx)
            }
            _ => {
                workspace.error = Some(
                    "Connect a managed Brain for this vault to draft the Inbox question.".into(),
                )
            }
        }
        workspace
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn fixture_for_tests(
        host: WorkspaceHost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = Self {
            host,
            reader: None,
            brain: None,
            inbox_question: None,
            profile: None,
            connectors: None,
            showing_connectors: false,
            connector_subscription: None,
            discussion_subscription: None,
            label: cx.new(|cx| InputState::new(window, cx)),
            endpoint: cx.new(|cx| InputState::new(window, cx)),
            vault: cx.new(|cx| InputState::new(window, cx)),
            showing_brain: true,
            settings: true,
            busy: false,
            entry_page: EntryPage::Overview,
            connection_details: false,
            attempt: None,
            entry_return_focus: None,
            entry_focus: cx.focus_handle(),
            initial_entry_focus_pending: true,
            retry_entry_focus: cx.focus_handle(),
            managed_entry_focus: cx.focus_handle(),
            local_entry_focus: cx.focus_handle(),
            local_form_focus: cx.focus_handle(),
            overview_feedback: None,
            error: None,
            export_status: None,
            exported_path: None,
            showing_export: false,
        };
        view.focus_initial_entry(window, cx);
        view
    }

    fn inbox_root_matches(&self, profile: &Profile) -> bool {
        self.inbox_question.as_ref().is_some_and(|(root, _)| {
            profile.identity["root"]
                .as_str()
                .is_some_and(|path| Path::new(path) == root)
        })
    }

    pub fn with_loaded_profile(
        launch: WorkspaceLaunch,
        host: WorkspaceHost,
        loaded: Result<Option<Profile>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        window.on_window_should_close(cx, |window, cx| {
            hooks::window_close_requested(window, cx, "native platform request");
            hooks::save_window(
                window.window_handle(),
                |window, cx| {
                    if hooks::save_window(window.window_handle(), |_, _| {}, cx) {
                        window.remove_window();
                    }
                },
                cx,
            )
        });
        let error = loaded.as_ref().err().cloned();
        let profile = loaded.ok().flatten();
        let label = cx.new(|cx| InputState::new(window, cx).placeholder("Project label"));
        let endpoint = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Backend address, e.g. 127.0.0.1:24161")
        });
        let vault = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Local vault directory (read-only notes)")
        });
        if let Some(profile) = &profile {
            label.update(cx, |s, cx| s.set_value(profile.label.clone(), window, cx));
            endpoint.update(cx, |s, cx| {
                s.set_value(profile.endpoint.to_string(), window, cx)
            });
        }
        let reader = launch.initial_reader;
        if let Some(root) = &launch.vault {
            vault.update(cx, |s, cx| {
                s.set_value(root.display().to_string(), window, cx)
            });
        }
        let showing_brain = reader.is_none();
        let settings = reader.is_none();
        let this = Self {
            host,
            reader,
            brain: None,
            inbox_question: None,
            profile,
            connectors: None,
            showing_connectors: false,
            connector_subscription: None,
            discussion_subscription: None,
            label,
            endpoint,
            vault,
            showing_brain,
            settings,
            busy: false,
            entry_page: EntryPage::Overview,
            connection_details: false,
            attempt: None,
            entry_return_focus: None,
            entry_focus: cx.focus_handle(),
            initial_entry_focus_pending: true,
            retry_entry_focus: cx.focus_handle(),
            managed_entry_focus: cx.focus_handle(),
            local_entry_focus: cx.focus_handle(),
            local_form_focus: cx.focus_handle(),
            overview_feedback: None,
            error,
            export_status: None,
            exported_path: None,
            showing_export: false,
        };
        this.focus_initial_entry(window, cx);
        if crate::reader_features::enabled(crate::reader_features::Feature::SecondBrain, cx)
            && this.profile.is_some()
            && this.reader.is_none()
            && !launch.defer_saved_connection
        {
            cx.spawn_in(window, {
                let module_access = crate::reader_features::access(
                    crate::reader_features::Feature::SecondBrain,
                    cx,
                );
                async move |this, cx| {
                    okilum_t3::scope_network(module_access, async move {
                        let _ =
                            this.update_in(cx, |this, window, cx| this.connect(false, window, cx));
                    })
                    .await
                }
            })
            .detach();
        }
        this
    }

    fn focus_initial_entry(&self, window: &mut Window, cx: &mut App) {
        if self.reader.is_none() && self.brain.is_none() {
            // Root's Tab actions need a focused descendant before the first click.
            // This container is not a tab stop and never steals retained-view focus.
            self.entry_focus.focus(window, cx);
        }
    }

    pub fn choose_entry(&mut self, page: EntryPage, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.entry_page == EntryPage::Overview && page != EntryPage::Overview {
            self.overview_feedback = Some((self.error.take(), self.attempt.take()));
        }
        self.entry_page = page;
        self.connection_details = false;
        self.error = None;
        self.attempt = None;
        if page == EntryPage::Overview {
            if let Some((error, attempt)) = self.overview_feedback.take() {
                self.error = error;
                self.attempt = attempt;
            }
            if let Some(focus) = self.entry_return_focus.take() {
                // The anchor is not a tab stop; its next stop is the retained choice
                // button. Toolkit buttons intentionally suppress pointer focus.
                window.focus(&focus, cx);
                window.focus_next(cx);
            } else {
                window.blur(cx);
                window.focus_next(cx);
            }
        } else {
            self.entry_return_focus = Some(if page == EntryPage::Managed {
                self.managed_entry_focus.clone()
            } else {
                self.local_entry_focus.clone()
            });
            if page == EntryPage::Managed {
                window.focus(&self.label.read(cx).focus_handle(cx), cx);
            } else {
                window.focus(&self.local_form_focus, cx);
            }
        }
        cx.notify();
    }

    fn render_entry(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        let mut content = v_flex()
            .w_full()
            .max_w(px(if self.entry_page == EntryPage::Overview {
                480.
            } else {
                640.
            }))
            .min_w_0()
            .whitespace_normal()
            .gap_4()
            .child(
                h_flex()
                    .gap_2()
                    .child(brand::logo(24., cx))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Okilum")),
            )
            .child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(wrapped_label(
                        "workspace-title",
                        self.profile
                            .as_ref()
                            .map(|p| p.label.clone())
                            .unwrap_or_else(|| "Open your workspace".into()),
                    )),
            );
        let status = if self.busy {
            "Connecting…"
        } else if self.entry_page == EntryPage::Overview
            && self.error.is_some()
            && self.attempt.is_some()
        {
            "Brain unavailable"
        } else if self.brain.is_some() {
            "Your workspace is open."
        } else if self.profile.is_some() {
            "Open your saved brain or choose another workspace."
        } else {
            "Connect to a project brain or read a local vault."
        };
        content = content.child(div().text_color(colors.text_muted).child(status));
        if self.entry_page == EntryPage::Overview && self.profile.is_some() {
            content = content.child(
                div()
                    .track_focus(&self.retry_entry_focus)
                    .tab_group()
                    .tab_stop(false)
                    .child(
                        control("retry-brain", cx)
                            .w_full()
                            .primary()
                            .label("Retry saved brain")
                            .disabled(self.busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.connect(false, window, cx)),
                            ),
                    ),
            );
        }
        // Keep choice buttons mounted so returning from either form restores its invoker.
        content = content
            .child(
                div()
                    .id("managed-entry-choice")
                    .track_focus(&self.managed_entry_focus)
                    .tab_group()
                    .tab_stop(false)
                    .child(
                        control("choose-managed-brain", cx)
                            .debug_selector(|| "choose-managed-brain".into())
                            .ghost()
                            .w_full()
                            .justify_start()
                            .accessibility_label(if self.profile.is_some() {
                                "Open another brain"
                            } else {
                                "Open a project brain"
                            })
                            .child(div().flex_1().text_left().child(if self.profile.is_some() {
                                "Open another brain"
                            } else {
                                "Open a project brain"
                            }))
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose_entry(EntryPage::Managed, window, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .id("local-entry-choice")
                    .track_focus(&self.local_entry_focus)
                    .tab_group()
                    .tab_stop(false)
                    .child(
                        control("choose-local-vault", cx)
                            .debug_selector(|| "choose-local-vault".into())
                            .ghost()
                            .w_full()
                            .justify_start()
                            .accessibility_label("Open local vault (read-only)")
                            .child(
                                div()
                                    .flex_1()
                                    .text_left()
                                    .child("Open local vault (read-only)"),
                            )
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose_entry(EntryPage::Local, window, cx)
                            })),
                    ),
            );
        match self.entry_page {
            EntryPage::Overview => {
                if self.profile.is_some() || self.error.is_some() {
                    content =
                        content.child(
                            control("connection-details", cx)
                                .ghost()
                                .justify_start()
                                .accessibility_label(if self.connection_details {
                                    "Hide connection details"
                                } else {
                                    "Connection details"
                                })
                                .child(div().flex_1().text_left().child(
                                    if self.connection_details {
                                        "Hide connection details"
                                    } else {
                                        "Connection details"
                                    },
                                ))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.connection_details = !this.connection_details;
                                    cx.notify();
                                })),
                        );
                    if self.connection_details {
                        if let Some(attempt) = &self.attempt {
                            content = content.child(div().child(attempt.description()));
                        }
                        if let Some(profile) = &self.profile {
                            content = content
                                .child(div().child(format!("Saved endpoint: {}", profile.endpoint)))
                                .child(div().child(format!(
                                    "Backend root: {}",
                                    profile.identity["root"].as_str().unwrap_or_default()
                                )))
                                .child(div().text_sm().text_color(colors.text_muted).child("The backend root identifies the workspace on the server. It is not a folder on this computer."));
                        }
                        if let Some(error) = &self.error {
                            content = content.child(
                                div()
                                    .text_color(colors.danger)
                                    .child(wrapped_label("workspace-error", error.clone())),
                            );
                        }
                    }
                }
            }
            EntryPage::Managed => {
                content = content
                    .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child("Open a project brain"))
                    .child("Selecting this backend changes the selected workspace to the brain it identifies. No service or tunnel is started.")
                    .child("Workspace name")
                    .child(Input::new(&self.label).disabled(self.busy))
                    .child("Backend address")
                    .child(Input::new(&self.endpoint).disabled(self.busy))
                    .child(
                        control("select-brain", cx)
                            .primary()
                            .label("Select project brain")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.connect(true, window, cx))),
                    );
            }
            EntryPage::Local => {
                content = content
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Read-only local vault"),
                    )
                    .child("Your files stay unchanged.")
                    .child(
                        div()
                            .id("local-open-actions")
                            .track_focus(&self.local_form_focus)
                            .child((self.host.open_controls)(OpenControlsPresentation::Entry)),
                    )
                    .child(
                        control("local-advanced-path", cx)
                            .ghost()
                            .label("Enter a folder path…")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.connection_details = !this.connection_details;
                                this.error = None;
                                if this.connection_details {
                                    this.vault.update(cx, |s, cx| s.focus(window, cx));
                                }
                                cx.notify();
                            })),
                    )
                    .when(self.connection_details, |content| {
                        content
                            .child("Paste a literal path without surrounding quotes or added backslashes before spaces.")
                            .child(Input::new(&self.vault).disabled(self.busy))
                            .child(
                                control("open-readonly", cx)
                                    .label("Open folder")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_reader(window, cx)
                                    })),
                            )
                    });
            }
        }
        if self.entry_page != EntryPage::Overview {
            if let Some(error) = &self.error {
                if let Some(attempt) = &self.attempt {
                    content = content.child(div().child(attempt.description()));
                }
                content = content.child(
                    div()
                        .text_color(colors.danger)
                        .child(wrapped_label("workspace-error", error.clone())),
                );
            }
            content = content.child(
                control("entry-back", cx)
                    .ghost()
                    .justify_start()
                    .accessibility_label("Back")
                    .child(div().flex_1().text_left().child("Back"))
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.choose_entry(EntryPage::Overview, window, cx)
                    })),
            );
        }
        v_flex()
            .id("workspace-entry")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .p_6()
            .items_center()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" && !this.busy {
                    if this.connection_details {
                        this.connection_details = false;
                    } else if this.entry_page != EntryPage::Overview {
                        this.choose_entry(EntryPage::Overview, window, cx);
                    }
                    cx.notify();
                }
            }))
            .child(content)
    }

    pub fn install_brain(
        &mut self,
        profile: &Profile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !crate::reader_features::enabled(crate::reader_features::Feature::SecondBrain, cx) {
            return;
        }
        let inbox = self
            .inbox_root_matches(profile)
            .then(|| self.inbox_question.take())
            .flatten();
        let view = cx.new(|cx| {
            let mut view = brain::BrainView::new_guarded(
                profile.endpoint,
                Some(profile.identity.clone()),
                window,
                cx,
            );
            view.set_discussion_workspace_label(profile.label.clone());
            if let Some((_, path)) = inbox {
                view.offer_inbox_question(path);
            }
            view
        });
        self.discussion_subscription = Some(cx.subscribe_in(
            &view,
            window,
            |this, _, event: &brain::OpenDiscussionOwner, window, cx| {
                this.open_discussion_owner(event.clone(), window, cx);
            },
        ));
        self.brain = Some(view);
    }

    fn open_discussion_owner(
        &mut self,
        event: brain::OpenDiscussionOwner,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.brain.as_ref().is_some_and(|b| b.read(cx).dirty(cx)) {
            return;
        }
        let profile = Profile {
            label: "Retained Discussion workspace".into(),
            endpoint: event.endpoint,
            identity: event.workspace,
        };
        self.busy = true;
        cx.spawn_in(window, {
            let module_access =
                crate::reader_features::access(crate::reader_features::Feature::SecondBrain, cx);
            async move |this, cx| {
                okilum_t3::scope_network(module_access, async move {
                    let result = cx
                        .background_executor()
                        .spawn(okilum_t3::scope_current_network(async move {
                            validate_identity(&profile.identity)?;
                            let capabilities =
                                brain::rpc(profile.endpoint, json!({"op":"capabilities"}))?;
                            profile.verify(&capabilities)?;
                            Ok::<_, String>(profile)
                        }))
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.busy = false;
                        if this.brain.as_ref().is_some_and(|b| b.read(cx).dirty(cx)) {
                            this.error = Some("The source draft changed while connecting. Keep or finish it before opening the original Discussion workspace.".into());
                            cx.notify();
                            return;
                        }
                        match result {
                            Ok(profile) => {
                                if let Err(e) = save_profile(&settings_path(), &profile) {
                                    this.error = Some(e);
                                    cx.notify();
                                    return;
                                }
                                this.install_brain(&profile, window, cx);
                                this.label.update(cx, |input, cx| {
                                    input.set_value(profile.label.clone(), window, cx)
                                });
                                this.endpoint.update(cx, |input, cx| {
                                    input.set_value(profile.endpoint.to_string(), window, cx)
                                });
                                this.profile = Some(profile);
                                this.connectors = None;
                                this.connector_subscription = None;
                                this.showing_connectors = false;
                                this.showing_brain = true;
                                this.settings = false;
                                this.error = None;
                                if let Some(view) = &this.brain {
                                    view.update(cx, |view, _cx| {
                                        view.queue_retained_discussion(event.operation_id)
                                    });
                                }
                            }
                            Err(e) => {
                                this.error = Some(format!(
                                    "{e} The retained operation was not resent; the current workspace is unchanged."
                                ))
                            }
                        }
                        cx.notify();
                    });
                })
                .await
            }
        })
        .detach();
        cx.notify();
    }

    pub fn connect(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::reader_features::enabled(crate::reader_features::Feature::SecondBrain, cx) {
            return;
        }
        if self.busy {
            return;
        }
        if self.brain.as_ref().is_some_and(|b| b.read(cx).dirty(cx)) {
            self.error = Some(
                "Save or explicitly discard the open source draft before changing the backend."
                    .into(),
            );
            cx.notify();
            return;
        }
        let attempt = match ConnectionAttempt::new(
            replace,
            self.profile.as_ref(),
            self.label.read(cx).value().as_ref(),
            self.endpoint.read(cx).value().as_ref(),
        ) {
            Ok(attempt) => attempt,
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                return;
            }
        };
        self.attempt = Some(attempt.clone());
        let endpoint = match attempt.validate() {
            Ok(endpoint) => endpoint,
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                return;
            }
        };
        self.busy = true;
        self.settings = true;
        self.error = None;
        cx.notify();
        cx.spawn_in(window, {
            let module_access =
                crate::reader_features::access(crate::reader_features::Feature::SecondBrain, cx);
            async move |this, cx| {
                okilum_t3::scope_network(module_access, async move {
                    let result = cx
                        .background_executor()
                        .spawn(okilum_t3::scope_current_network(async move {
                            let capabilities = brain::rpc(endpoint, json!({"op":"capabilities"}))?;
                            let profile = attempt.accept(&capabilities)?;
                            Ok::<_, String>(profile)
                        }))
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.finish_connection(result, &settings_path(), window, cx);
                    });
                })
                .await
            }
        })
        .detach();
    }

    pub fn finish_connection(
        &mut self,
        result: Result<Profile, String>,
        profile_path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !crate::reader_features::enabled(crate::reader_features::Feature::SecondBrain, cx) {
            return;
        }
        self.busy = false;
        match result {
            Ok(profile) => {
                if self.brain.as_ref().is_some_and(|b| b.read(cx).dirty(cx)) {
                    self.error = Some("The open draft changed while connecting. Save or discard it before selecting a backend.".into());
                    cx.notify();
                    return;
                }
                if let Err(error) = save_profile(profile_path, &profile) {
                    self.error = Some(error);
                    cx.notify();
                    return;
                }
                self.install_brain(&profile, window, cx);
                self.connector_subscription = None;
                self.connectors = None;
                self.showing_connectors = false;
                self.profile = Some(profile);
                self.showing_brain = true;
                self.settings = false;
                self.entry_page = EntryPage::Overview;
                self.connection_details = false;
                self.error = None;
            }
            Err(e) => {
                self.error = Some(e);
                self.settings = true;
            }
        }
        cx.notify();
    }

    fn export_brain(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::reader_features::enabled(crate::reader_features::Feature::SecondBrain, cx) {
            return;
        }
        if self.busy || self.brain.is_none() {
            return;
        }
        let Some(profile) = self.profile.clone() else {
            return;
        };
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let downloads = home.join("Downloads");
        let directory = if downloads.is_dir() { downloads } else { home };
        let receiver = cx.prompt_for_new_path(&directory, Some("brain-export.tar"));
        self.busy = true;
        self.export_status =
            Some("Choose where to save the brain archive on this computer…".into());
        self.exported_path = None;
        cx.notify();
        cx.spawn_in(window, {
            let module_access =
                crate::reader_features::access(crate::reader_features::Feature::SecondBrain, cx);
            async move |this, cx| {
                okilum_t3::scope_network(module_access, async move {
                    let selected = match receiver.await {
                        Ok(Ok(path)) => Ok(path),
                        Ok(Err(e)) => Err(format!("Cannot open the save dialog: {e}")),
                        Err(_) => Err("The save dialog closed unexpectedly.".into()),
                    };
                    let result = match selected {
                        Ok(Some(path)) => {
                            let _ = this.update_in(cx, |this, _, cx| {
                                this.export_status =
                                    Some("Exporting saved Markdown and attachments…".into());
                                cx.notify();
                            });
                            cx.background_executor()
                                .spawn(okilum_t3::scope_current_network(async move {
                                    let ready = export::download(
                                        profile.endpoint,
                                        &profile.identity,
                                        &path,
                                    )?;
                                    let count = |key: &str| {
                                        ready["manifest"][key].as_array().map_or(0, Vec::len)
                                    };
                                    Ok::<_, String>(Some((
                                        path,
                                        count("files"),
                                        count("exclusions"),
                                        count("dependencies"),
                                    )))
                                }))
                                .await
                        }
                        Ok(None) => Ok(None),
                        Err(error) => Err(error),
                    };
                    let _ = this.update_in(cx, |this, _, cx| {
                        this.busy = false;
                        match result {
                            Ok(Some((path, files, exclusions, dependencies))) => {
                                this.export_status = Some(format!(
                                    "Saved {} — {files} files. {exclusions} excluded paths; {dependencies} link dependencies to inspect. Details are in manifest.json.",
                                    path.display()
                                ));
                                this.exported_path = Some(path);
                            }
                            Ok(None) => this.export_status = None,
                            Err(error) => {
                                this.export_status = Some(format!("Export failed: {error}"))
                            }
                        }
                        cx.notify();
                    });
                })
                .await
            }
        })
        .detach();
    }

    pub fn show_surface(&mut self, brain: bool, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.showing_connectors = false;
        self.showing_export = false;
        self.showing_brain = brain;
        self.settings = false;
        cx.notify();
    }

    fn open_reader(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let value = self.vault.read(cx).value();
        if value.trim().is_empty() {
            return;
        }
        let root = PathBuf::from(value.as_ref());
        (self.host.open_reader)(&mut self.reader, root, window, cx);
        self.showing_connectors = false;
        self.showing_brain = false;
        self.settings = false;
        self.error = None;
        cx.notify();
    }

    fn open_connections(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if let Some(profile) = &self.profile {
            if self.connectors.is_none() {
                let view = cx.new(|cx| {
                    connectors::ConnectorsView::new(
                        profile.endpoint,
                        profile.identity.clone(),
                        window,
                        cx,
                    )
                });
                self.connector_subscription = Some(cx.subscribe_in(
                    &view,
                    window,
                    |this, _, _: &connectors::ConnectionsChanged, window, cx| {
                        if let Some(brain) = &this.brain {
                            brain.update(cx, |brain, cx| brain.refresh_connections(window, cx));
                        }
                    },
                ));
                self.connectors = Some(view);
            }
            self.showing_connectors = true;
            self.settings = false;
            self.showing_export = false;
            cx.notify();
        }
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !crate::reader_features::enabled(crate::reader_features::Feature::SecondBrain, cx) {
            return div()
                .size_full()
                .children(self.reader.clone())
                .when(self.reader.is_none(), |view| {
                    view.child("Second brain is off.").child(
                        gpui_component::button::Button::new("workspace-features")
                            .label("Settings → Modules")
                            .on_click(|_, _, cx| hooks::show_features(cx)),
                    )
                })
                .into_any_element();
        }
        use brain::Collection;
        let host = self.host;
        let colors = palette(cx);
        let label = self
            .profile
            .as_ref()
            .map(|p| p.label.clone())
            .unwrap_or_else(|| "Your workspace".into());
        let brain_visible = self.showing_brain
            && !self.settings
            && !self.showing_connectors
            && !self.showing_export;
        let entry_only = self.reader.is_none() && self.brain.is_none();
        let local_only = self.reader.is_some() && self.brain.is_none();
        let initial_focus = (entry_only
            && self.settings
            && !self.busy
            && self.initial_entry_focus_pending)
            .then(|| {
                let view = cx.entity().downgrade();
                canvas(
                    |_, _, _| (),
                    move |_, _, window, cx| {
                        // Defer from paint so the complete entry focus tree is committed.
                        window.defer(cx, move |window, cx| {
                            let _ = view.update(cx, |this, cx| {
                                if this.busy || !this.settings || !this.initial_entry_focus_pending
                                {
                                    return;
                                }
                                this.initial_entry_focus_pending = false;
                                // Never steal a control the user has already focused.
                                if this.entry_focus.is_focused(window) {
                                    let anchor = if this.profile.is_some() {
                                        &this.retry_entry_focus
                                    } else {
                                        &this.managed_entry_focus
                                    };
                                    anchor.focus(window, cx);
                                    window.focus_next(cx);
                                }
                            });
                        });
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size(px(1.))
            });
        let mut nav = v_flex()
            .id("workspace-navigation")
            .w(px(if window.viewport_size().width < px(1100.) {
                174.
            } else {
                208.
            }))
            .flex_shrink_0()
            .h_full()
            .p_3()
            // Native traffic lights occupy the window corner, outside the detail TitleBar.
            .when(cfg!(target_os = "macos"), |nav| {
                nav.pt(gpui_component::TITLE_BAR_HEIGHT + px(12.))
            })
            .gap_2()
            .bg(colors.sidebar)
            .border_r_1()
            .border_color(colors.border_subtle)
            .child(
                h_flex()
                    .h(px(44.))
                    .gap_2()
                    .child(brand::logo(24., cx))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_lg()
                            .child("Okilum"),
                    ),
            )
            .child(
                control("workspace-settings", cx)
                    .ghost()
                    .h_auto()
                    .py_3()
                    .justify_start()
                    .accessibility_label(label.clone())
                    .tooltip(label.clone())
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_left()
                            .text_ellipsis()
                            .child(label.clone()),
                    )
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.settings = true;
                        this.showing_connectors = false;
                        this.showing_export = false;
                        cx.notify();
                    })),
            );
        for (id, title, collection) in [
            ("workspace-inbox", "Inbox", Collection::Inbox),
            ("workspace-attention", "Attention", Collection::Attention),
            ("workspace-brain", "All goals", Collection::Goals),
            ("workspace-sources", "Project brain", Collection::Sources),
        ] {
            let selected = brain_visible
                && self
                    .brain
                    .as_ref()
                    .is_some_and(|b| b.read(cx).collection() == collection);
            nav = nav.child(
                control(id, cx)
                    .ghost()
                    .justify_start()
                    .w_full()
                    .accessibility_label(title)
                    .child(div().flex_1().text_left().child(title))
                    .icon(match collection {
                        Collection::Inbox | Collection::Attention => IconName::Inbox,
                        Collection::Goals => IconName::CircleCheck,
                        Collection::Sources => IconName::FileText,
                    })
                    .when(selected, |b| b.bg(colors.selected).text_color(colors.link))
                    .disabled(self.busy || self.brain.is_none())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(brain) = &this.brain {
                            brain.update(cx, |brain, cx| {
                                brain.select_collection(collection, window, cx);
                                brain.refresh_connections(window, cx);
                            });
                        }
                        this.show_surface(true, cx);
                    })),
            );
        }
        nav = nav
            .child(
                control("workspace-reader", cx)
                    .ghost()
                    .justify_start()
                    .accessibility_label("Read-only vault")
                    .child(div().flex_1().text_left().child("Read-only vault"))
                    .icon(IconName::BookOpen)
                    .disabled(self.busy || self.reader.is_none())
                    .when(
                        !self.showing_brain
                            && !self.settings
                            && !self.showing_connectors
                            && !self.showing_export,
                        |b| b.bg(colors.selected),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.show_surface(false, cx))),
            )
            .child(div().flex_1())
            .child(
                control("workspace-connectors", cx)
                    .ghost()
                    .justify_start()
                    .accessibility_label("Connections")
                    .child(div().flex_1().text_left().child("Connections"))
                    .icon(IconName::Settings)
                    .when(self.showing_connectors, |b| b.bg(colors.selected))
                    .disabled(self.busy || self.brain.is_none())
                    .on_click(cx.listener(|this, _, window, cx| this.open_connections(window, cx))),
            )
            .child(
                control("workspace-export", cx)
                    .ghost()
                    .justify_start()
                    .accessibility_label("Export brain")
                    .child(div().flex_1().text_left().child("Export brain"))
                    .when(self.showing_export, |b| b.bg(colors.selected))
                    .disabled(self.busy || self.brain.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.showing_export = true;
                        this.settings = false;
                        this.showing_connectors = false;
                        cx.notify();
                    })),
            )
            .child(
                control("workspace-theme", cx)
                    .ghost()
                    .justify_start()
                    .accessibility_label("Change appearance")
                    .child(
                        div()
                            .flex_1()
                            .text_left()
                            .child(format!("Appearance: {}", (host.appearance_label)(cx))),
                    )
                    .on_click(
                        cx.listener(move |_, _, window, cx| (host.cycle_appearance)(window, cx)),
                    ),
            )
            .child(div().pt_3().text_xs().text_color(colors.text_muted).child(
                if self.brain.is_some() {
                    "Managed brain"
                } else {
                    "Local workspace"
                },
            ));
        let mut toolbar = h_flex().w_full().gap_3().px_5().h(px(56.));
        if brain_visible {
            if let Some(brain) = &self.brain {
                toolbar = toolbar.child(
                    div()
                        .flex_1()
                        .max_w(px(650.))
                        .child(Input::new(&brain.read(cx).search_input())),
                );
            }
        } else {
            toolbar = toolbar.child(
                div()
                    .flex_1()
                    .text_sm()
                    .text_color(colors.text_muted)
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(if self.showing_connectors {
                        "Workspace / Connections"
                    } else if self.showing_export {
                        "Workspace / Export"
                    } else if self.settings {
                        if entry_only {
                            if self.profile.is_some() {
                                "Workspace recovery"
                            } else {
                                "Open workspace"
                            }
                        } else {
                            "Workspace settings"
                        }
                    } else {
                        "Local vault · read-only"
                    }),
            );
        }
        if brain_visible {
            toolbar = toolbar.child(
                control("workspace-refresh", cx)
                    .ghost()
                    .label("Refresh")
                    .disabled(self.busy || self.brain.as_ref().is_none_or(|b| b.read(cx).busy()))
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(brain) = &this.brain {
                            brain.update(cx, |brain, cx| brain.refresh_workspace(window, cx));
                        }
                    })),
            );
        }
        toolbar = toolbar.when(local_only, |toolbar| {
            toolbar
                .when(!self.settings, |toolbar| {
                    toolbar.child(
                        control("local-workspace-settings", cx)
                            .ghost()
                            .label("Workspace")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.settings = true;
                                this.showing_connectors = false;
                                this.showing_export = false;
                                cx.notify();
                            })),
                    )
                })
                .when(self.settings, |toolbar| {
                    toolbar.child(
                        control("local-return-reader", cx)
                            .ghost()
                            .label("Return to Reader")
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.show_surface(false, cx);
                                if let Some(reader) = &this.reader {
                                    (host.focus_reader_document)(reader, window, cx);
                                }
                            })),
                    )
                })
        });
        toolbar = toolbar.when(
            !entry_only || self.entry_page != EntryPage::Local,
            |toolbar| {
                toolbar.child(
                    div()
                        .id("workspace-open-actions")
                        .child((host.open_controls)(OpenControlsPresentation::Toolbar)),
                )
            },
        );
        toolbar = toolbar.when(entry_only || local_only, |toolbar| {
            toolbar.child(
                control("entry-appearance", cx)
                    .ghost()
                    .label(if local_only {
                        "Appearance".to_owned()
                    } else {
                        format!("Appearance: {}", (host.appearance_label)(cx))
                    })
                    .tooltip(format!("Appearance: {}", (host.appearance_label)(cx)))
                    .on_click(
                        cx.listener(move |_, _, window, cx| (host.cycle_appearance)(window, cx)),
                    ),
            )
        });
        toolbar = toolbar.when(!entry_only && !local_only, |toolbar| {
            toolbar.child(
                control("workspace-capture", cx)
                    .primary()
                    .label("New thought")
                    .icon(IconName::Plus)
                    .disabled(self.busy || self.brain.as_ref().is_none_or(|b| b.read(cx).busy()))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.show_surface(true, cx);
                        if let Some(brain) = &this.brain {
                            brain.update(cx, |brain, cx| brain.begin_thought(window, cx));
                        }
                    })),
            )
        });
        // GNOME draws our own close button; it closes like the platform
        // request (#2805), never by bare removal.
        let close_brain = self.brain.as_ref().map(|brain| brain.downgrade());
        let title_bar = gpui_component::TitleBar::new().on_close_window(move |_, window, cx| {
            hooks::window_close_requested(window, cx, "title bar close button");
            let close = match &close_brain {
                Some(brain) => brain
                    .update(cx, |brain, cx| brain.request_window_close(window, cx))
                    .unwrap_or(true),
                None => hooks::save_window(
                    window.window_handle(),
                    |window, cx| {
                        if hooks::save_window(window.window_handle(), |_, _| {}, cx) {
                            window.remove_window();
                        }
                    },
                    cx,
                ),
            };
            if close {
                window.remove_window();
            }
        });
        let mut detail = v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .child(title_bar.h(px(56.)).child(toolbar));
        if self.showing_export {
            let dirty = self.brain.as_ref().is_some_and(|b| b.read(cx).dirty(cx));
            let mut export = v_flex()
                .id("workspace-export-detail")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_6()
                .gap_4()
                .child(div().text_2xl().font_weight(FontWeight::SEMIBOLD).child("Export your brain"))
                .child("A portable archive of saved Markdown, attachments and records, with an exact file manifest.")
                .child(div().p_4().rounded(px(8.)).bg(colors.surface_raised).child("Execution journals and credentials are not included. Opening this archive never resumes work."));
            if dirty {
                export = export
                    .child(div().p_4().border_1().border_color(colors.warning).rounded(px(8.)).child("Your source draft is unsaved. It stays in this window; the archive contains the saved file."))
                    .child(
                        control("export-return-draft", cx)
                            .label("Return to draft")
                            .on_click(cx.listener(|this, _, _, cx| this.show_surface(true, cx))),
                    );
            }
            export = export.child(
                control("export-download", cx)
                    .primary()
                    .label(if dirty {
                        "Export saved files"
                    } else {
                        "Choose location & export"
                    })
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.export_brain(window, cx))),
            );
            if let Some(status) = &self.export_status {
                export = export.child(
                    div()
                        .p_4()
                        .bg(colors.surface_raised)
                        .rounded(px(8.))
                        .child(status.clone()),
                );
            }
            if let Some(path) = &self.exported_path {
                let path = path.clone();
                export = export.child(
                    control("show-export", cx)
                        .label("Show file")
                        .on_click(move |_, window, cx| (host.reveal_file)(&path, window, cx)),
                );
            }
            detail = detail.child(export);
        } else if self.showing_connectors {
            if let Some(connectors) = &self.connectors {
                detail = detail.child(div().flex_1().min_h_0().child(connectors.clone()));
            }
        } else if self.settings {
            detail = detail.child(self.render_entry(window, cx));
        } else if self.showing_brain {
            if let Some(brain) = &self.brain {
                detail = detail.child(div().flex_1().min_h_0().child(brain.clone()));
            }
        } else if let Some(reader) = &self.reader {
            detail = detail.child(div().flex_1().min_h_0().child(reader.clone()));
        }
        h_flex()
            .track_focus(&self.entry_focus)
            .tab_stop(false)
            .key_context("OkilumWorkspace")
            .on_action(cx.listener(|this, _: &brain::SearchBrain, window, cx| {
                this.show_surface(true, cx);
                if let Some(brain) = &this.brain {
                    brain.update(cx, |brain, cx| brain.focus_search(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &brain::CaptureThought, window, cx| {
                this.show_surface(true, cx);
                if let Some(brain) = &this.brain {
                    brain.update(cx, |brain, cx| brain.begin_thought(window, cx));
                }
            }))
            .size_full()
            .min_h_0()
            .bg(colors.canvas)
            .text_color(colors.text)
            .when(!entry_only && !local_only, |shell| shell.child(nav))
            .child(detail)
            .when_some(initial_focus, |shell, hook| shell.child(hook))
            .into_any_element()
    }
}
