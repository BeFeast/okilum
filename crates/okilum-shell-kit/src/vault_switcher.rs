//! The known-vault list and its two presentations share status and row actions.
use crate::{brand, prelude::*, reader_recent_vaults};
use gpui_component::{
    input::{Input, InputEvent, InputState},
    menu::{DropdownMenu, PopupMenuItem},
    tooltip::Tooltip,
    Icon, IconName, WindowExt,
};
use std::collections::BTreeSet;

pub const MENU_LIMIT: usize = 6;
pub type OpenVault = Rc<dyn Fn(&Path, &mut App)>;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Availability {
    Checking,
    Available,
    Unavailable(String),
}

impl Availability {
    // Called on a worker. A disconnected mount must not block another row.
    fn probe(root: &Path, network: bool) -> Self {
        reader_recent_vaults::check(root, network)
            .reason()
            .map_or(Self::Available, Self::Unavailable)
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Checking => "Checking",
            Self::Available => "",
            Self::Unavailable(_) => "Unavailable",
        }
    }
}

#[derive(Clone)]
pub struct VaultRow {
    root: PathBuf,
    name: String,
    path: String,
    current: bool,
    status: Availability,
}

impl VaultRow {
    fn new(
        root: PathBuf,
        current: Option<&(PathBuf, String)>,
        cached_name: Option<String>,
    ) -> Self {
        let path = okilum_core::vault::display_path(&root);
        let current = current.filter(|(path, _)| path == &root);
        let name = current
            .map(|(_, name)| name.clone())
            .or(cached_name)
            .unwrap_or_else(|| {
                root.file_name()
                    .map(|part| part.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.clone())
            });
        Self {
            root,
            name,
            path,
            current: current.is_some(),
            status: Availability::Checking,
        }
    }

    fn matches(&self, query: &str) -> bool {
        self.name.to_lowercase().contains(query) || self.path.to_lowercase().contains(query)
    }

    fn short_path(&self) -> String {
        let tail = self.root.components().rev().take(2).collect::<Vec<_>>();
        if self.root.components().count() <= tail.len() {
            return self.path.clone();
        }
        let tail: PathBuf = tail.into_iter().rev().collect();
        format!(
            "…{}{}",
            std::path::MAIN_SEPARATOR,
            okilum_core::vault::display_path(&tail)
        )
    }

    fn can_open(&self) -> bool {
        self.status == Availability::Available
    }
}

#[derive(Default)]
pub struct Vaults {
    directory: Option<PathBuf>,
    pub rows: Vec<VaultRow>,
    loaded: bool,
    error: Option<String>,
    removing: BTreeSet<PathBuf>,
}

impl Vaults {
    pub fn load(
        directory: Option<PathBuf>,
        current: Option<(PathBuf, String)>,
        cached_name: fn(&Path, &App) -> Option<String>,
        read_name: fn(&Path) -> Option<String>,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|cx: &mut Context<Self>| {
            let source = directory.clone();
            cx.spawn(async move |vaults, cx| {
                let current_root = current.as_ref().map(|(root, _)| root.clone());
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let directory = source
                            .ok_or_else(|| anyhow::anyhow!("Application state is unavailable"))?;
                        reader_history::ReadingHistory::switcher_roots(
                            &directory,
                            current_root.as_deref(),
                        )
                    })
                    .await;
                let Ok(roots) = vaults.update(cx, |vaults, cx| {
                    vaults.loaded = true;
                    let roots = result.unwrap_or_else(|error| {
                        vaults.error = Some(format!("Known vaults could not be loaded: {error:#}"));
                        Vec::new()
                    });
                    vaults.rows = roots
                        .iter()
                        .map(|(root, _)| {
                            VaultRow::new(root.clone(), current.as_ref(), cached_name(root, cx))
                        })
                        .collect();
                    cx.notify();
                    roots
                }) else {
                    return;
                };
                for (root, network) in roots {
                    let vaults = vaults.clone();
                    cx.spawn(async move |cx| {
                        let probe = root.clone();
                        let (status, name) = cx
                            .background_executor()
                            .spawn(async move {
                                let status = Availability::probe(&probe, network);
                                let name = (status == Availability::Available)
                                    .then(|| read_name(&probe))
                                    .flatten();
                                (status, name)
                            })
                            .await;
                        let _ = vaults.update(cx, |vaults, cx| {
                            if let Some(row) = vaults.rows.iter_mut().find(|row| row.root == root) {
                                row.status = status;
                                if !row.current {
                                    if let Some(name) = name {
                                        row.name = name;
                                    }
                                }
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
                cx.background_executor()
                    .timer(reader_recent_vaults::CHECK_PATIENCE)
                    .await;
                let _ = vaults.update(cx, |vaults, cx| {
                    for row in &mut vaults.rows {
                        if row.status == Availability::Checking {
                            row.status = Availability::Unavailable(
                                reader_recent_vaults::Unavailable::NotResponding.reason(),
                            );
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            Self {
                directory,
                ..Self::default()
            }
        })
    }

    fn remove(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let Some(directory) = self.directory.clone() else {
            return;
        };
        if !self.removing.insert(root.clone()) {
            return;
        }
        cx.notify();
        cx.spawn(async move |vaults, cx| {
            let path = root.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    reader_history::ReadingHistory::remove_from_list(&directory, &path)
                })
                .await;
            let _ = vaults.update(cx, |vaults, cx| {
                vaults.removing.remove(&root);
                vaults.error = result
                    .err()
                    .map(|error| format!("Vault could not be removed from the list: {error:#}"));
                if vaults.error.is_none() {
                    vaults.rows.retain(|row| row.root != root);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn can_open(&self, row: &VaultRow) -> bool {
        row.can_open() && !self.removing.contains(&row.root)
    }

    pub fn status(&self) -> Option<&str> {
        if let Some(error) = &self.error {
            Some(error)
        } else if !self.loaded {
            Some("Loading…")
        } else if self.rows.is_empty() {
            Some("No known vaults")
        } else {
            None
        }
    }
}

impl VaultRow {
    fn icon(&self) -> Icon {
        match self.status {
            Availability::Unavailable(_) => Icon::new(IconName::TriangleAlert),
            _ => Icon::default().path(brand::READER_VAULT_ICON),
        }
    }

    fn face(
        &self,
        index: usize,
        model: Entity<Vaults>,
        show_icon: bool,
        cx: &App,
    ) -> Stateful<Div> {
        let palette = cx.theme();
        let tooltip = match &self.status {
            Availability::Unavailable(reason) => format!("{reason}\n{}", self.path),
            _ => self.path.clone(),
        };
        let status = self.status.label();
        let removing = model.read(cx).removing.contains(&self.root);
        let root = self.root.clone();
        let id: SharedString = self.path.clone().into();
        h_flex()
            .id(id)
            .debug_selector(move || format!("known-vault-{index}"))
            .flex_1()
            .min_w_0()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .when(self.current, |row| row.bg(palette.accent))
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .when(show_icon, |row| {
                row.child(self.icon().small().text_color(if self.can_open() {
                    palette.foreground
                } else {
                    palette.muted_foreground
                }))
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .when(!self.can_open(), |label| {
                        label.text_color(palette.muted_foreground)
                    })
                    .child(div().truncate().child(self.name.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.muted_foreground)
                            .truncate()
                            .child(self.short_path()),
                    ),
            )
            .when(self.current, |row| {
                row.child(
                    div()
                        .flex_none()
                        .rounded_md()
                        .px_1()
                        .bg(palette.secondary)
                        .text_xs()
                        .child("Current"),
                )
            })
            .when(!status.is_empty(), |row| {
                row.child(
                    div()
                        .debug_selector(move || format!("known-vault-status-{index}-{status}"))
                        .flex_none()
                        .text_xs()
                        .text_color(palette.muted_foreground)
                        .child(status),
                )
            })
            .child(
                Button::new(("known-vault-actions", index))
                    .debug_selector(move || format!("known-vault-actions-{index}"))
                    .accessibility_label("Vault actions")
                    .icon(IconName::Ellipsis)
                    .small()
                    .ghost()
                    .disabled(removing)
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                        let root = root.clone();
                        let model = model.clone();
                        menu.item(
                            PopupMenuItem::element(|_, _| {
                                div()
                                    .debug_selector(|| "remove-known-vault".into())
                                    .child("Remove from list")
                            })
                            .on_click(move |_, _, cx| {
                                let root = root.clone();
                                model.update(cx, |model, cx| model.remove(root, cx));
                            }),
                        )
                    }),
            )
    }

    pub fn menu_item(
        &self,
        index: usize,
        model: Entity<Vaults>,
        open: OpenVault,
        cx: &App,
    ) -> PopupMenuItem {
        let row = self.clone();
        let root = self.root.clone();
        let disabled = !model.read(cx).can_open(self);
        let icon = self.icon().text_color(if self.can_open() {
            cx.theme().foreground
        } else {
            cx.theme().muted_foreground
        });
        let render_model = model.clone();
        PopupMenuItem::element(move |_, cx| row.face(index, render_model.clone(), false, cx))
            .icon(icon)
            .disabled(disabled)
            .on_click(move |_, _, cx| {
                let state = model.read(cx);
                if state
                    .rows
                    .iter()
                    .any(|row| row.root == root && state.can_open(row))
                {
                    open(&root, cx);
                }
            })
    }
}

gpui::actions!(
    vault_switcher,
    [NextVault, PreviousVault, AcceptVault, DismissVaults]
);

pub fn bind_keys(cx: &mut App) {
    let context = Some("VaultSwitcher > Input");
    cx.bind_keys([
        gpui::key_binding("down", NextVault, context),
        gpui::key_binding("up", PreviousVault, context),
        gpui::key_binding("enter", AcceptVault, context),
        gpui::key_binding("escape", DismissVaults, Some("VaultSwitcher")),
    ]);
}

pub fn show(model: Entity<Vaults>, open: OpenVault, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let picker = cx.new(|cx| Switcher::new(model, open, window, cx));
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .title("All vaults")
            .width((window.viewport_size().width - px(24.)).clamp(px(180.), px(540.)))
            .child(picker.clone())
    });
}

struct Switcher {
    model: Entity<Vaults>,
    open: OpenVault,
    input: Entity<InputState>,
    selected: Option<PathBuf>,
    scroll: ScrollHandle,
    focus_on_mount: bool,
}

impl Switcher {
    fn new(
        model: Entity<Vaults>,
        open: OpenVault,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search vaults by name or path…"));
        cx.subscribe_in(&input, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.selected = None;
                this.scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
        })
        .detach();
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        Self {
            model,
            open,
            input,
            selected: None,
            scroll: ScrollHandle::new(),
            focus_on_mount: true,
        }
    }

    fn filtered<'a>(&self, cx: &'a App) -> Vec<&'a VaultRow> {
        let query = self.input.read(cx).value().trim().to_lowercase();
        self.model
            .read(cx)
            .rows
            .iter()
            .filter(|row| row.matches(&query))
            .collect()
    }

    fn selection(&self, rows: &[&VaultRow], cx: &App) -> Option<usize> {
        let model = self.model.read(cx);
        rows.iter()
            .position(|row| self.selected.as_ref() == Some(&row.root) && model.can_open(row))
            .or_else(|| rows.iter().position(|row| model.can_open(row)))
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let rows = self.filtered(cx);
        let Some(selected) = self.selection(&rows, cx) else {
            return;
        };
        let model = self.model.read(cx);
        let next = if forward {
            (selected + 1..rows.len())
                .chain(0..=selected)
                .find(|&i| model.can_open(rows[i]))
        } else {
            (0..selected)
                .rev()
                .chain((selected..rows.len()).rev())
                .find(|&i| model.can_open(rows[i]))
        };
        if let Some(index) = next {
            self.selected = Some(rows[index].root.clone());
            self.scroll.scroll_to_item(index);
            cx.notify();
        }
    }

    fn accept(&self, root: &Path, window: &mut Window, cx: &mut App) {
        let model = self.model.read(cx);
        if model
            .rows
            .iter()
            .any(|row| row.root == root && model.can_open(row))
        {
            window.close_dialog(cx);
            (self.open)(root, cx);
        }
    }
}

impl Render for Switcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.focus_on_mount) {
            let input = self.input.clone();
            window.defer(cx, move |window, cx| {
                input.update(cx, |input, cx| input.focus(window, cx))
            });
        }
        let model = self.model.read(cx);
        let rows = self.filtered(cx);
        let selected = self.selection(&rows, cx);
        let max_height = (window.viewport_size().height - px(180.)).clamp(px(80.), px(390.));
        v_flex()
            .id("vault-switcher")
            .key_context("VaultSwitcher")
            .gap_2()
            .on_action(cx.listener(|this, _: &NextVault, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousVault, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &AcceptVault, window, cx| {
                let rows = this.filtered(cx);
                if let Some(root) = this
                    .selection(&rows, cx)
                    .map(|index| rows[index].root.clone())
                {
                    this.accept(&root, window, cx);
                }
            }))
            .on_action(cx.listener(|_, _: &DismissVaults, window, cx| window.close_dialog(cx)))
            .child(Input::new(&self.input).cleanable(true))
            .children(
                model
                    .status()
                    .map(|status| div().text_sm().child(status.to_owned())),
            )
            .when(rows.is_empty() && model.status().is_none(), |body| {
                body.child(div().text_sm().child("No matching vaults"))
            })
            .child(
                v_flex()
                    .id("vault-switcher-rows")
                    .max_h(max_height)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows.into_iter().enumerate().map(|(index, row)| {
                        let root = row.root.clone();
                        let face = row.face(index, self.model.clone(), true, cx);
                        div()
                            .id(("vault-choice", index))
                            .rounded_md()
                            .border_1()
                            .border_color(if selected == Some(index) {
                                cx.theme().ring
                            } else {
                                transparent_black()
                            })
                            .when(model.can_open(row), |choice| {
                                choice.cursor_pointer().on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        this.accept(&root, window, cx);
                                    },
                                ))
                            })
                            .child(face)
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn missing_paths_are_marked_without_creating_or_forgetting_them() {
        let fixture = tempfile::tempdir().unwrap();
        let state = fixture.path().join("state");
        let root = fixture.path().join("unmounted-vault");
        reader_history::ReadingHistory::record_usable_document(&state, &root, "note.md").unwrap();
        let roots = reader_history::ReadingHistory::known_vault_roots(&state).unwrap();
        assert_eq!(roots, std::slice::from_ref(&root));
        assert!(matches!(
            Availability::probe(&root, false),
            Availability::Unavailable(_)
        ));
        assert!(!root.exists());
        std::fs::create_dir(&root).unwrap();
        assert_eq!(Availability::probe(&root, false), Availability::Available);
        assert_eq!(
            reader_history::ReadingHistory::known_vault_roots(&state).unwrap(),
            roots
        );
        let current = fixture.path().join("current");
        assert_eq!(
            reader_history::ReadingHistory::switcher_roots(&state, Some(&current)).unwrap(),
            [(current, false), (root.clone(), false)]
        );
        reader_history::ReadingHistory::remove_from_list(&state, &root).unwrap();
        assert!(
            reader_history::ReadingHistory::switcher_roots(&state, Some(&root))
                .unwrap()
                .is_empty()
        );
        let file = fixture.path().join("not-a-vault");
        std::fs::write(&file, b"file").unwrap();
        assert_eq!(
            Availability::probe(&file, false),
            Availability::Unavailable(reader_recent_vaults::Unavailable::NotAFolder.reason())
        );
    }
}
