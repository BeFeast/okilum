//! Settings → Agents: per-vault allowed folders for direct `write_source` (#3963).
//!
//! Default is empty: until the user explicitly adds a vault-relative folder,
//! agents can only submit reviewable proposals (`propose_edit`).

use crate::prelude::*;
use gpui_component::input::{Input, InputEvent, InputState};
use okilum_core::agent_write::AgentWriteStore;

pub struct AgentWriteFoldersControl {
    vault_root: PathBuf,
    state_dir: Option<PathBuf>,
    allowed_folders: Vec<String>,
    context_token_budget: u32,
    vault_folders: Vec<String>,
    input: Entity<InputState>,
    budget_input: Entity<InputState>,
    error: Option<String>,
    _subscription: Subscription,
    _budget_subscription: Subscription,
}

impl AgentWriteFoldersControl {
    pub fn new(
        vault_root: PathBuf,
        state_dir: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx
            .new(|cx| InputState::new(window, cx).placeholder("Vault-relative folder, e.g. Inbox"));
        let budget_input = cx
            .new(|cx| InputState::new(window, cx).placeholder("4000 tokens for clipboard packets"));
        let _subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.add_from_input(window, cx),
                InputEvent::Change if this.error.take().is_some() => cx.notify(),
                _ => {}
            });
        let _budget_subscription = cx.subscribe_in(
            &budget_input,
            window,
            |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.save_token_budget(window, cx),
                _ => {}
            },
        );
        let mut control = Self {
            vault_root,
            state_dir,
            allowed_folders: Vec::new(),
            context_token_budget: okilum_core::agent_context::DEFAULT_TOKEN_BUDGET,
            vault_folders: Vec::new(),
            input,
            budget_input,
            error: None,
            _subscription,
            _budget_subscription,
        };
        control.reload();
        let budget = control.context_token_budget;
        control.budget_input.update(cx, |input, cx| {
            input.set_value(budget.to_string(), window, cx);
        });
        control
    }

    pub fn sync_slot(
        slot: &mut Option<Entity<Self>>,
        vault_root: Option<PathBuf>,
        state_dir: Option<PathBuf>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(root) = vault_root else {
            return;
        };
        match slot {
            Some(control) => control.update(cx, |c, cx| c.sync_vault(&root, state_dir, cx)),
            None => *slot = Some(cx.new(|cx| Self::new(root, state_dir, window, cx))),
        }
    }

    pub fn sync_vault(
        &mut self,
        vault_root: &Path,
        state_dir: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.vault_root == vault_root && self.state_dir == state_dir {
            return;
        }
        self.vault_root = vault_root.to_path_buf();
        self.state_dir = state_dir;
        self.error = None;
        self.reload();
        cx.notify();
    }

    fn store(&self) -> Result<AgentWriteStore, String> {
        AgentWriteStore::open(&self.vault_root, self.state_dir.as_deref())
            .map_err(|err| err.message)
    }

    fn reload(&mut self) {
        match self.store() {
            Ok(store) => {
                match store.load_settings() {
                    Ok(settings) => {
                        self.allowed_folders = settings.allowed_folders;
                        self.context_token_budget = settings.context_token_budget;
                        self.error = None;
                    }
                    Err(err) => {
                        self.error = Some(err.message);
                    }
                }
                self.vault_folders = store.list_vault_folders();
            }
            Err(err) => {
                self.error = Some(err);
            }
        }
    }

    fn add_folder(&mut self, folder: &str, cx: &mut Context<Self>) {
        match self
            .store()
            .and_then(|store| store.add_allowed_folder(folder).map_err(|err| err.message))
        {
            Ok(settings) => {
                self.allowed_folders = settings.allowed_folders;
                self.error = None;
            }
            Err(err) => {
                self.error = Some(err);
            }
        }
        cx.notify();
    }

    fn add_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.input.read(cx).value().to_string();
        match self
            .store()
            .and_then(|store| store.add_allowed_folder(&raw).map_err(|err| err.message))
        {
            Ok(settings) => {
                self.allowed_folders = settings.allowed_folders;
                self.error = None;
                self.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
            Err(err) => {
                self.error = Some(err);
            }
        }
        cx.notify();
    }

    fn save_token_budget(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.budget_input.read(cx).value().trim().to_string();
        let parsed = raw
            .parse::<u32>()
            .unwrap_or(okilum_core::agent_context::DEFAULT_TOKEN_BUDGET)
            .clamp(256, 1_000_000);
        match self.store() {
            Ok(store) => {
                let mut settings = match store.load_settings() {
                    Ok(settings) => settings,
                    Err(err) => {
                        self.error = Some(err.message);
                        cx.notify();
                        return;
                    }
                };
                settings.context_token_budget = parsed;
                match store.save_settings(&settings) {
                    Ok(()) => {
                        self.context_token_budget = parsed;
                        self.error = None;
                        self.budget_input.update(cx, |input, cx| {
                            input.set_value(parsed.to_string(), window, cx);
                        });
                    }
                    Err(err) => self.error = Some(err.message),
                }
            }
            Err(err) => self.error = Some(err),
        }
        cx.notify();
    }

    fn remove_folder(&mut self, folder: &str, cx: &mut Context<Self>) {
        match self.store().and_then(|store| {
            store
                .remove_allowed_folder(folder)
                .map_err(|err| err.message)
        }) {
            Ok(settings) => {
                self.allowed_folders = settings.allowed_folders;
                self.error = None;
            }
            Err(err) => {
                self.error = Some(err);
            }
        }
        cx.notify();
    }
}

impl Render for AgentWriteFoldersControl {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = brand::palette(cx);
        let available_folders: Vec<String> = self
            .vault_folders
            .iter()
            .filter(|f| !self.allowed_folders.contains(*f))
            .cloned()
            .collect();

        v_flex()
            .w_full()
            .gap_3()
            .debug_selector(|| "settings-agents-folders".into())
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Copy for agent token budget"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.text_muted)
                            .child("Maximum estimated tokens in a copied okilum-context/v1 packet. Press Enter to save."),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .w(px(120.))
                                    .child(self.budget_input.clone()),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(p.text_muted)
                                    .child(format!("Current: {}", self.context_token_budget)),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Agent write folders"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.text_muted)
                            .child("Direct agent writes (write_source) are allowed only inside the folders selected below, and only when the note revision is unchanged. Everywhere else, agents can only submit proposals for your review."),
                    ),
            )
            .child(
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(p.border)
                    .bg(p.surface)
                    .when(self.allowed_folders.is_empty(), |box_el| {
                        box_el.child(
                            div()
                                .text_sm()
                                .text_color(p.text_muted)
                                .child("No folders allowed — agents can only propose edits."),
                        )
                    })
                    .children(self.allowed_folders.iter().enumerate().map(|(ix, folder)| {
                        let folder_name = folder.clone();
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(folder.clone()))
                            .child(
                                Button::new(("agent-folder-remove", ix))
                                    .small()
                                    .ghost()
                                    .label("Remove")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_folder(&folder_name, cx);
                                    })),
                            )
                    })),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.input).small()))
                    .child(
                        Button::new("agent-folder-add")
                            .small()
                            .outline()
                            .label("Add folder")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_from_input(window, cx);
                            })),
                    ),
            )
            .when(!available_folders.is_empty(), |col| {
                col.child(
                    v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child("Folders in this vault (click to allow):"),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_2()
                                .children(available_folders.into_iter().enumerate().map(
                                    |(ix, folder)| {
                                        let pick = folder.clone();
                                        Button::new(("agent-folder-pick", ix))
                                            .small()
                                            .outline()
                                            .label(folder)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.add_folder(&pick, cx);
                                            }))
                                    },
                                )),
                        ),
                )
            })
            .when_some(self.error.clone(), |col, err| {
                col.child(div().text_sm().text_color(cx.theme().danger).child(err))
            })
    }
}
