//! Settings management of the same app-owned list as the vault-name menu.
use crate::prelude::*;
use crate::reader_history::{KnownVault, ReadingHistory};
use crate::vault_name;
use gpui_component::menu::DropdownMenu as _;
use std::rc::Rc;

#[derive(Clone)]
struct Row {
    vault: KnownVault,
    available: Option<bool>,
}

pub type CurrentVaultFn = Rc<dyn Fn(&App) -> Option<PathBuf>>;
pub type OpenInNewWindowFn = Rc<dyn Fn(PathBuf, PathBuf, &mut App)>;
pub type OpenFolderFn = Rc<dyn Fn(&mut Window, &mut App)>;

/// Host callbacks binding [`Vaults`] to app-level vault/window opening without
/// depending on `Reader` directly.
#[derive(Clone)]
pub struct VaultsHost {
    pub current_vault: CurrentVaultFn,
    pub open_in_new_window: OpenInNewWindowFn,
    pub open_folder: OpenFolderFn,
}

pub struct Vaults {
    directory: Option<PathBuf>,
    host: VaultsHost,
    rows: Vec<Row>,
    loading: bool,
    pending: bool,
    generation: u64,
    error: Option<String>,
}

enum Change {
    Remove(PathBuf),
    Default(Option<PathBuf>),
}

impl Vaults {
    pub fn new(
        directory: anyhow::Result<PathBuf>,
        host: VaultsHost,
        cx: &mut Context<Self>,
    ) -> Self {
        let (directory, error) = match directory {
            Ok(directory) => (Some(directory), None),
            Err(error) => (None, Some(format!("Vault list is unavailable: {error:#}"))),
        };
        let mut this = Self {
            directory,
            host,
            rows: Vec::new(),
            loading: false,
            pending: false,
            generation: 0,
            error,
        };
        this.reload(cx);
        this
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let Some(directory) = self.directory.clone() else {
            return;
        };
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.loading = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { ReadingHistory::known_vaults(&directory) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(vaults) => {
                        this.error = None;
                        this.rows = vaults
                            .into_iter()
                            .map(|vault| Row {
                                vault,
                                available: None,
                            })
                            .collect();
                        for row in &this.rows {
                            let root = row.vault.root.clone();
                            cx.spawn(async move |this, cx| {
                                let checked = root.clone();
                                let available = cx
                                    .background_executor()
                                    .spawn(async move {
                                        std::fs::metadata(checked)
                                            .is_ok_and(|metadata| metadata.is_dir())
                                    })
                                    .await;
                                let _ = this.update(cx, |this, cx| {
                                    if this.generation != generation {
                                        return;
                                    }
                                    if let Some(row) =
                                        this.rows.iter_mut().find(|row| row.vault.root == root)
                                    {
                                        row.available = Some(available);
                                        cx.notify();
                                    }
                                });
                            })
                            .detach();
                        }
                    }
                    Err(error) => {
                        this.error = Some(format!("Vault list could not be loaded: {error:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn is_default(&self, root: &Path) -> bool {
        self.rows
            .iter()
            .any(|row| row.vault.root == root && row.vault.is_default)
    }

    /// Keep the current vault's list actions reachable from its card.
    pub fn current_actions(entity: &Entity<Self>, root: &Path, cx: &App) -> AnyElement {
        let this = entity.read(cx);
        let Some(row) = this.rows.iter().find(|row| row.vault.root == root) else {
            return div().into_any_element();
        };
        let default_root = (!row.vault.is_default).then(|| root.to_path_buf());
        let remove_root = root.to_path_buf();
        let open_root = root.to_path_buf();
        let directory = this.directory.clone();
        let open_in_new_window = this.host.open_in_new_window.clone();
        let default_entity = entity.clone();
        let remove_entity = entity.clone();
        let is_default = row.vault.is_default;
        h_flex()
            .gap_2()
            .justify_between()
            .child(
                div()
                    .text_sm()
                    .text_color(brand::palette(cx).text_muted)
                    .child(format!(
                        "Last opened: {}",
                        opened_label(row.vault.last_opened)
                    )),
            )
            .child(
                Button::new("current-vault-actions")
                    .debug_selector(|| "settings-current-vault-actions".into())
                    .ghost()
                    .small()
                    .label("More…")
                    .disabled(this.pending)
                    .dropdown_menu(move |menu, _, _| {
                        use gpui_component::menu::PopupMenuItem;
                        let directory = directory.clone();
                        let open_in_new_window = open_in_new_window.clone();
                        let open_root = open_root.clone();
                        let default_root = default_root.clone();
                        let remove_root = remove_root.clone();
                        let default_entity = default_entity.clone();
                        let remove_entity = remove_entity.clone();
                        menu.item(PopupMenuItem::new("Open in new window").on_click(
                            move |_, _, cx| {
                                if let Some(directory) = &directory {
                                    open_in_new_window(open_root.clone(), directory.clone(), cx);
                                }
                            },
                        ))
                        .item(
                            PopupMenuItem::new(if is_default {
                                "Clear default"
                            } else {
                                "Make default"
                            })
                            .on_click(move |_, _, cx| {
                                default_entity.update(cx, |this, cx| {
                                    this.change(Change::Default(default_root.clone()), cx)
                                });
                            }),
                        )
                        .item(
                            PopupMenuItem::new("Remove from list").on_click(move |_, _, cx| {
                                remove_entity.update(cx, |this, cx| {
                                    this.change(Change::Remove(remove_root.clone()), cx)
                                });
                            }),
                        )
                    }),
            )
            .into_any_element()
    }

    fn change(&mut self, change: Change, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let Some(directory) = self.directory.clone() else {
            return;
        };
        self.pending = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match change {
                        Change::Remove(root) => ReadingHistory::remove_from_list(&directory, &root),
                        Change::Default(root) => {
                            ReadingHistory::set_default_vault(&directory, root.as_deref())
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.pending = false;
                match result {
                    Ok(()) => this.reload(cx),
                    Err(error) => {
                        this.error = Some(format!("Vault list could not be saved: {error:#}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }
}

fn opened_label(seconds: Option<u64>) -> String {
    seconds
        .and_then(|seconds| i64::try_from(seconds).ok())
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map(|date| {
            date.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M %Z")
                .to_string()
        })
        .unwrap_or_else(|| "Not recorded".into())
}

impl Render for Vaults {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = (self.host.current_vault)(cx);
        let palette = brand::palette(cx);
        let open_folder = self.host.open_folder.clone();
        v_flex()
            .gap_3()
            .debug_selector(|| "settings-vaults-list".into())
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Other vaults"))
            .child("Removing a vault from this list keeps its files and last reading position.")
            .child(div().text_sm().text_color(palette.text_muted).child("The default opens when no previous window can be restored. Explicit file and folder opens take priority."))
            .child(
                h_flex()
                    .gap_2()
                    .child(Button::new("vaults-open-folder").label("Open folder…").on_click(
                        move |_, window, cx| open_folder(window, cx),
                    ))
                    .child(
                        Button::new("vaults-refresh")
                            .label("Refresh")
                            .disabled(self.pending || self.loading)
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
            )
            .when(self.loading, |view| view.child("Loading vaults…"))
            .when(
                !self.loading
                    && self
                        .rows
                        .iter()
                        .all(|row| current.as_ref() == Some(&row.vault.root)),
                |view| view.child("No other vaults. Open a folder to add one."),
            )
            .children(
                self.error
                    .as_ref()
                    .map(|error| div().text_color(palette.danger).child(error.clone())),
            )
            .children(
                self.rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| current.as_ref() != Some(&row.vault.root))
                    .map(|(index, row)| {
                        let root = row.vault.root.clone();
                        let open_root = root.clone();
                        let remove_root = root.clone();
                        let default_root = (!row.vault.is_default).then_some(root.clone());
                        let status = match row.available {
                            Some(true) => None,
                            Some(false) => Some("Unavailable"),
                            None => Some("Checking…"),
                        };
                        let directory = self.directory.clone();
                        let open_in_new_window = self.host.open_in_new_window.clone();
                        v_flex()
                            .gap_2()
                            .p_3()
                            .border_1()
                            .border_color(palette.border_subtle)
                            .rounded(px(6.))
                            .debug_selector(move || format!("settings-vault-row-{index}"))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(vault_name::shown(&root, cx)),
                                    )
                                    .when(row.vault.is_default, |view| view.child("Default"))
                                    .children(status.map(|status| {
                                        div()
                                            .debug_selector(move || {
                                                format!("settings-vault-status-{index}")
                                            })
                                            .text_color(palette.text_muted)
                                            .child(status)
                                    })),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(palette.text_muted)
                                    .child(vault_name::path_tooltip(&root)),
                            )
                            .child(div().text_sm().text_color(palette.text_muted).child(
                                format!("Last opened: {}", opened_label(row.vault.last_opened)),
                            ))
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(
                                        Button::new(("vaults-new-window", index))
                                            .debug_selector(move || {
                                                format!("vaults-new-window-{index}")
                                            })
                                            .label("Open in new window")
                                            .disabled(self.pending || row.available != Some(true))
                                            .on_click(move |_, _, cx| {
                                                if let Some(directory) = &directory {
                                                    open_in_new_window(
                                                        open_root.clone(),
                                                        directory.clone(),
                                                        cx,
                                                    );
                                                }
                                            }),
                                    )
                                    .child(
                                        Button::new(("vaults-default", index))
                                            .debug_selector(move || {
                                                format!("vaults-default-{index}")
                                            })
                                            .label(if row.vault.is_default {
                                                "Clear default"
                                            } else {
                                                "Make default"
                                            })
                                            .disabled(self.pending)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.change(
                                                    Change::Default(default_root.clone()),
                                                    cx,
                                                )
                                            })),
                                    )
                                    .child(
                                        Button::new(("vaults-remove", index))
                                            .debug_selector(move || {
                                                format!("vaults-remove-{index}")
                                            })
                                            .label("Remove from list")
                                            .disabled(self.pending)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.change(
                                                    Change::Remove(remove_root.clone()),
                                                    cx,
                                                )
                                            })),
                                    ),
                            )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui_component::Root;

    fn test_host() -> VaultsHost {
        VaultsHost {
            current_vault: Rc::new(|_| None),
            open_in_new_window: Rc::new(|_, _, _| {}),
            open_folder: Rc::new(|_, _| {}),
        }
    }

    #[test]
    fn unknown_opening_dates_are_not_fabricated() {
        assert_eq!(opened_label(None), "Not recorded");
        assert_eq!(opened_label(Some(u64::MAX)), "Not recorded");
        assert_ne!(opened_label(Some(1_700_000_000)), "Not recorded");
    }

    #[gpui::test]
    fn settings_actions_persist_default_and_remove_without_touching_vault_bytes(
        cx: &mut gpui::TestAppContext,
    ) {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let vault = fixture.path().join("vault");
        let absent = fixture.path().join("unmounted");
        std::fs::create_dir(&vault).unwrap();
        let bytes = b"# Exact bytes\r\n";
        std::fs::write(vault.join("note.md"), bytes).unwrap();
        ReadingHistory::record_document_mode(&state, &absent, "offline.md", false).unwrap();
        ReadingHistory::record_document_opened(
            &state,
            &vault,
            "note.md",
            false,
            Some(1_700_000_000),
        )
        .unwrap();
        cx.update(gpui_component::init);
        let mut entity = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| Vaults::new(Ok(state.clone()), test_host(), cx));
            entity = Some(view.clone());
            Root::new(view, window, cx)
        });
        let view = entity.unwrap();
        visual.run_until_parked();
        view.read_with(visual, |view, _| {
            assert_eq!(view.rows.len(), 2);
            assert_eq!(view.rows[0].available, Some(true));
            assert_eq!(view.rows[1].available, Some(false));
        });
        let default = visual.debug_bounds("vaults-default-0").unwrap();
        visual.simulate_click(default.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            ReadingHistory::default_vault(&state).unwrap(),
            Some(vault.clone())
        );
        view.read_with(visual, |view, _| assert!(view.rows[0].vault.is_default));
        let remove = visual.debug_bounds("vaults-remove-0").unwrap();
        visual.simulate_click(remove.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(ReadingHistory::default_vault(&state).unwrap(), None);
        assert_eq!(
            ReadingHistory::known_vault_roots(&state).unwrap(),
            std::slice::from_ref(&absent)
        );
        view.read_with(visual, |view, _| {
            assert_eq!(view.rows.len(), 1);
            assert_eq!(view.rows[0].vault.root, absent);
            assert_eq!(view.rows[0].available, Some(false));
        });
        assert_eq!(std::fs::read(vault.join("note.md")).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&vault).unwrap().count(), 1);
        assert!(!absent.exists());
        // A temporarily unmounted vault can remain the default. Remounting
        // and refreshing changes availability, never its identity/preference.
        let make_default = visual.debug_bounds("vaults-default-0").unwrap();
        visual.simulate_click(make_default.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            ReadingHistory::default_vault(&state).unwrap(),
            Some(absent.clone())
        );
        view.read_with(visual, |view, _| {
            assert_eq!(view.rows[0].available, Some(false));
            assert!(view.rows[0].vault.is_default);
            assert!(view.rows[0].vault.last_opened.is_none());
        });
        std::fs::create_dir(&absent).unwrap();
        let offline_bytes = b"# Remounted\r\n";
        std::fs::write(absent.join("offline.md"), offline_bytes).unwrap();
        view.update(visual, |view, cx| view.reload(cx));
        visual.run_until_parked();
        view.read_with(visual, |view, _| {
            assert_eq!(view.rows.len(), 1);
            assert_eq!(view.rows[0].vault.root, absent);
            assert_eq!(view.rows[0].available, Some(true));
            assert!(view.rows[0].vault.is_default);
            assert!(
                view.rows[0].vault.last_opened.is_none(),
                "Refresh is not a successful vault opening"
            );
        });
        let clear_default = visual.debug_bounds("vaults-default-0").unwrap();
        visual.simulate_click(clear_default.center(), Modifiers::default());
        visual.run_until_parked();
        assert_eq!(ReadingHistory::default_vault(&state).unwrap(), None);
        assert_eq!(
            ReadingHistory::known_vault_roots(&state).unwrap(),
            std::slice::from_ref(&absent)
        );
        assert_eq!(
            std::fs::read(absent.join("offline.md")).unwrap(),
            offline_bytes
        );
        assert_eq!(std::fs::read(vault.join("note.md")).unwrap(), bytes);
    }
}
