//! «Copy for agent»: structured `okilum-context/v1` clipboard export (#3967).

use super::*;
use gpui_component::text::SelectionFormat;
use okilum_core::agent_context::{self, BuildOptions};
use okilum_core::agent_write::AgentWriteStore;

gpui::actions!(reader_agent_context, [CopyForAgent]);

impl Reader {
    fn agent_context_options(&self, cx: &App) -> BuildOptions {
        let mut budget = agent_context::DEFAULT_TOKEN_BUDGET;
        if let Some(state_dir) = reader_ui_state::state_directory(cx).ok() {
            if let Ok(store) = AgentWriteStore::open(&self.vault_root, Some(&state_dir)) {
                if let Ok(settings) = store.load_settings() {
                    budget = settings.context_token_budget.max(256);
                }
            }
        }
        BuildOptions {
            token_budget: budget,
        }
    }

    fn write_agent_context(
        &self,
        payload: Result<String, okilum_core::agent_source::AgentSourceError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match payload {
            Ok(json) => {
                cx.write_to_clipboard(ClipboardItem::new_string(json));
                reader_toast::transient("Copied for agent", window, cx);
            }
            Err(err) => {
                reader_toast::error(format!("Copy for agent failed: {err}"), window, cx);
            }
        }
    }

    pub(super) fn copy_for_agent(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editing) = self.pane.editing.as_ref().filter(|e| e.is_markdown()) {
            let input = editing.input().read(cx);
            let selected = input.selected_text().to_string();
            let path = self.selected_file().to_owned();
            if path.is_empty() {
                return;
            }
            let options = self.agent_context_options(cx);
            let vault_root = self.vault_root.to_string_lossy().into_owned();
            let result = if selected.is_empty() {
                agent_context::build_for_note(&self.vault, &vault_root, &path, &options)
            } else {
                agent_context::build_for_selection(
                    &self.vault,
                    &vault_root,
                    &path,
                    &selected,
                    &options,
                )
            };
            self.write_agent_context(result, window, cx);
            return;
        }
        let path = self.selected_file().to_owned();
        if path.is_empty() {
            return;
        }
        let content = self.pane.content.read(cx);
        let selected = content.selected_text_as(SelectionFormat::Source);
        let options = self.agent_context_options(cx);
        let vault_root = self.vault_root.to_string_lossy().into_owned();
        let result = if selected.is_empty() {
            agent_context::build_for_note(&self.vault, &vault_root, &path, &options)
        } else {
            agent_context::build_for_selection(&self.vault, &vault_root, &path, &selected, &options)
        };
        self.write_agent_context(result, window, cx);
    }

    pub(crate) fn copy_for_agent_note(
        &self,
        rel: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let options = self.agent_context_options(cx);
        let vault_root = self.vault_root.to_string_lossy().into_owned();
        let result = agent_context::build_for_note(&self.vault, &vault_root, rel, &options);
        self.write_agent_context(result, window, cx);
    }

    pub(crate) fn copy_for_agent_folder(
        &self,
        folder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let options = self.agent_context_options(cx);
        let vault_root = self.vault_root.to_string_lossy().into_owned();
        let result = agent_context::build_for_folder(&self.vault, &vault_root, folder, &options);
        self.write_agent_context(result, window, cx);
    }
}
