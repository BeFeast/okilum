//! Settings → Vaults: per-vault attachments folder configuration (#3637).
use crate::note_paste_settings::{
    describe_default_attachment_folder, parse_attachment_setting, picked_vault_folder,
    validate_attachment_setting, AttachmentLocationMode,
};
use crate::prelude::*;
use crate::reader_ui_state;
use gpui_component::{
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenuItem},
    IconName,
};

pub struct AttachmentFolderControl {
    vault_root: PathBuf,
    mode: AttachmentLocationMode,
    input: Entity<InputState>,
    saved: Option<String>,
    default_description: String,
    error: Option<String>,
    _subscription: Subscription,
}

impl AttachmentFolderControl {
    pub fn new(vault_root: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let saved = reader_ui_state::attachment_folder(&vault_root, cx);
        let (mode, initial_path) = parse_attachment_setting(saved.as_deref());
        let default_description = describe_default_attachment_folder(&vault_root);
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder(placeholder_for(mode));
            if !initial_path.is_empty() {
                state.set_value(initial_path, window, cx);
            }
            state
        });
        let _subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.apply(window, cx),
                InputEvent::Change if this.error.take().is_some() => {
                    cx.notify();
                }
                _ => {}
            });
        Self {
            vault_root,
            mode,
            input,
            saved,
            default_description,
            error: None,
            _subscription,
        }
    }

    pub fn sync_slot(
        slot: &mut Option<Entity<Self>>,
        vault_root: Option<PathBuf>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(root) = vault_root else {
            return;
        };
        match slot {
            Some(control) => control.update(cx, |c, cx| c.sync_vault(&root, window, cx)),
            None => *slot = Some(cx.new(|cx| Self::new(root, window, cx))),
        }
    }

    pub fn sync_vault(&mut self, vault_root: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let current_saved = reader_ui_state::attachment_folder(vault_root, cx);
        if self.vault_root == vault_root && self.saved == current_saved {
            return;
        }
        self.vault_root = vault_root.to_path_buf();
        self.saved = current_saved;
        let (mode, path) = parse_attachment_setting(self.saved.as_deref());
        self.mode = mode;
        self.default_description = describe_default_attachment_folder(&self.vault_root);
        self.error = None;
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder_for(mode), window, cx);
            input.set_value(path, window, cx);
        });
        cx.notify();
    }

    fn select_mode(
        &mut self,
        mode: AttachmentLocationMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mode = mode;
        self.error = None;
        match mode {
            AttachmentLocationMode::Default => {
                reader_ui_state::set_attachment_folder(&self.vault_root, None, cx);
                self.saved = None;
                self.input.update(cx, |input, cx| {
                    input.set_placeholder(placeholder_for(mode), window, cx);
                    input.set_value("", window, cx);
                });
            }
            AttachmentLocationMode::NoteFolder => {
                match validate_attachment_setting(&self.vault_root, mode, "") {
                    Ok(setting) => {
                        reader_ui_state::set_attachment_folder(
                            &self.vault_root,
                            setting.clone(),
                            cx,
                        );
                        self.saved = setting;
                        self.input.update(cx, |input, cx| {
                            input.set_placeholder(placeholder_for(mode), window, cx);
                            input.set_value("", window, cx);
                        });
                    }
                    Err(error) => self.error = Some(error),
                }
            }
            AttachmentLocationMode::VaultFolder | AttachmentLocationMode::NoteSubfolder => {
                let (_, existing) = parse_attachment_setting(self.saved.as_deref());
                let seed = if existing.is_empty() || existing == "/" {
                    "attachments".to_owned()
                } else {
                    existing
                };
                self.input.update(cx, |input, cx| {
                    input.set_placeholder(placeholder_for(mode), window, cx);
                    if input.value().trim().is_empty() {
                        input.set_value(seed, window, cx);
                    }
                    input.focus(window, cx);
                });
            }
        }
        cx.notify();
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.input.read(cx).value().to_string();
        match validate_attachment_setting(&self.vault_root, self.mode, &raw) {
            Ok(setting) => {
                reader_ui_state::set_attachment_folder(&self.vault_root, setting.clone(), cx);
                self.saved = setting.clone();
                let (_, display) = parse_attachment_setting(setting.as_deref());
                self.input
                    .update(cx, |input, cx| input.set_value(display, window, cx));
                self.error = None;
            }
            Err(error) => {
                self.error = Some(error);
            }
        }
        cx.notify();
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose attachments folder".into()),
        });
        let root = self.vault_root.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = prompt.await else {
                return;
            };
            let Some(chosen) = paths.into_iter().next() else {
                return;
            };
            let result = picked_vault_folder(&root, &chosen);
            let _ = this.update_in(cx, |this, window, cx| {
                if this.vault_root != root {
                    return;
                }
                match result {
                    Ok(folder) => {
                        this.mode = AttachmentLocationMode::VaultFolder;
                        this.saved = Some(folder.clone());
                        reader_ui_state::set_attachment_folder(
                            &this.vault_root,
                            Some(folder.clone()),
                            cx,
                        );
                        this.input.update(cx, |input, cx| {
                            input.set_placeholder(
                                placeholder_for(AttachmentLocationMode::VaultFolder),
                                window,
                                cx,
                            );
                            input.set_value(folder, window, cx);
                        });
                        this.error = None;
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn help_text(&self) -> String {
        match self.mode {
            AttachmentLocationMode::Default => format!(
                "Where pasted and dropped images and files are saved. Using {}. Existing attachments are not moved.",
                self.default_description
            ),
            AttachmentLocationMode::VaultFolder => match self.saved.as_deref() {
                Some(path) if !path.starts_with('.') => format!(
                    "Saving new attachments in {path}. Existing attachments are not moved."
                ),
                _ => "Choose a folder inside this vault for new attachments. Existing attachments are not moved.".into(),
            },
            AttachmentLocationMode::NoteFolder => {
                "Saving new attachments in the same folder as the current note (./). Existing attachments are not moved.".into()
            }
            AttachmentLocationMode::NoteSubfolder => match self.saved.as_deref() {
                Some(path) if path.starts_with("./") => format!(
                    "Saving new attachments in {path} under the current note's folder. Existing attachments are not moved."
                ),
                _ => "Choose a subfolder name under the current note's folder. Existing attachments are not moved.".into(),
            },
        }
    }
}

fn placeholder_for(mode: AttachmentLocationMode) -> &'static str {
    match mode {
        AttachmentLocationMode::VaultFolder => "e.g. attachments or Media/Images",
        AttachmentLocationMode::NoteSubfolder => "e.g. attachments or assets",
        _ => "",
    }
}

impl Render for AttachmentFolderControl {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = brand::palette(cx);
        let current_mode = self.mode;
        let entity = cx.entity().downgrade();
        let needs_path = matches!(
            current_mode,
            AttachmentLocationMode::VaultFolder | AttachmentLocationMode::NoteSubfolder
        );
        v_flex()
            .gap_2()
            .debug_selector(|| "settings-attachments".into())
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .gap_4()
                    .py_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child("Attachments folder")
                            .child(
                                div()
                                    .debug_selector(|| "setting-help-Attachments folder".into())
                                    .text_sm()
                                    .text_color(p.text_muted)
                                    .child(self.help_text()),
                            ),
                    )
                    .child(
                        div().flex_none().child(
                            Button::new("settings-attachments-mode")
                                .debug_selector(|| "settings-attachments-mode".into())
                                .outline()
                                .small()
                                .label(current_mode.label())
                                .dropdown_caret(true)
                                .dropdown_menu(move |mut menu, _, _| {
                                    for mode in AttachmentLocationMode::ALL {
                                        let entity = entity.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(mode.label())
                                                .checked(mode == current_mode)
                                                .on_click(move |_, window, cx| {
                                                    let _ = entity.update(cx, |this, cx| {
                                                        this.select_mode(mode, window, cx)
                                                    });
                                                }),
                                        );
                                    }
                                    menu
                                }),
                        ),
                    ),
            )
            .when(needs_path, |this| {
                this.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .debug_selector(|| "settings-attachments-path".into())
                                .child(Input::new(&self.input).small()),
                        )
                        .when(current_mode == AttachmentLocationMode::VaultFolder, |row| {
                            row.child(
                                Button::new("settings-attachments-browse")
                                    .debug_selector(|| "settings-attachments-browse".into())
                                    .ghost()
                                    .icon(IconName::FolderOpen)
                                    .accessibility_label("Browse attachments folder")
                                    .tooltip("Choose a folder inside this vault")
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.browse(window, cx)),
                                    ),
                            )
                        })
                        .child(
                            Button::new("settings-attachments-save")
                                .debug_selector(|| "settings-attachments-save".into())
                                .small()
                                .outline()
                                .label("Save")
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.apply(window, cx)),
                                ),
                        ),
                )
            })
            .children(self.error.as_ref().map(|error| {
                div()
                    .debug_selector(|| "settings-attachments-error".into())
                    .text_sm()
                    .text_color(p.danger)
                    .child(error.clone())
            }))
    }
}
