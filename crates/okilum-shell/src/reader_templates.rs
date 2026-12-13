//! User-selected templates, loaded only after explicit Settings/create actions.
//! Pure preference storage and folder listing live in
//! `okilum_shell_text::reader_templates` (#3241).
use super::*;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
pub(super) use okilum_shell_text::reader_templates::configured_folder;
use okilum_shell_text::reader_templates::list;
#[cfg(test)]
pub(super) use okilum_shell_text::reader_templates::preferences_path;
pub use okilum_shell_text::reader_templates::{load, save, DEFAULT_FOLDER};

impl Reader {
    pub(super) fn new_from_template(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = self.session_directory.clone() else {
            return;
        };
        let root = self.vault_root.clone();
        cx.spawn_in(window, async move |this, cx| {
            let scan_root = root.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let folder = load(&scan_root, &state)?;
                    let templates = list(&scan_root, &folder)?;
                    Ok::<_, anyhow::Error>((folder, templates))
                })
                .await;
            let _ = this.update_in_own_window(cx, |this, window, cx| {
                if this.vault_root != root {
                    return;
                }
                match result {
                    Ok((_folder, templates)) => {
                        let reader = cx.entity().downgrade();
                        let popup = PopupMenu::build(window, cx, move |mut menu, _, _| {
                            for path in &templates {
                                let path = path.clone();
                                let reader = reader.clone();
                                let label = path
                                    .file_stem()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into_owned();
                                menu = menu.item(PopupMenuItem::new(label).on_click(
                                    move |_, window, cx| {
                                        let _ = reader.update(cx, |reader, cx| {
                                            reader.create_from_template(path.clone(), window, cx)
                                        });
                                    },
                                ));
                            }
                            menu
                        });
                        cx.subscribe(&popup, |this, dismissed, _: &DismissEvent, cx| {
                            if this
                                .file_menu
                                .as_ref()
                                .is_some_and(|(menu, _)| menu.entity_id() == dismissed.entity_id())
                            {
                                this.file_menu = None;
                                cx.notify();
                            }
                        })
                        .detach();
                        popup.focus_handle(cx).focus(window, cx);
                        this.file_menu = Some((popup, window.mouse_position()));
                        cx.notify();
                    }
                    Err(error) => {
                        this.link_notice = Some(format!("Cannot use template: {error:#}").into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
    fn create_from_template(
        &mut self,
        template: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = template
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned);
        self.new_note(None, window, cx);
        if let Some(name) = name {
            self.choose_creation_template(Some(name), window, cx);
        }
    }
}
