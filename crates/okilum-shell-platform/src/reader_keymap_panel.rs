//! Settings UI panel for user key bindings (`keymap.json`).
use crate::reader_keymap::{
    adopt, conflicts, context, ensure_rows, global_context, is_recording, key_label, normalize_key,
    put, read, save, set_recording, target_args, Document, Keymap, Override, Row,
};
use gpui::{
    div, list, px, AnyElement, AnyView, App, AppContext as _, Context, Entity, FocusHandle,
    FontWeight, InteractiveElement as _, IntoElement, ListAlignment, ListOffset, ListState,
    Modifiers, ParentElement as _, Render, SharedString, Styled as _, Subscription, Window,
    WindowId,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::InputState,
    v_flex, ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
};
use okilum_shell_kit::{brand, reader_layout};
use std::{path::PathBuf, rc::Rc};

struct Pending {
    owner: WindowId,
    generation: u64,
    row: Row,
    key: Option<String>,
    conflicts: Vec<String>,
    warnings: Vec<String>,
    reset: Option<Document>,
}

pub type VaultRootFn = Rc<dyn Fn(&App) -> Option<PathBuf>>;

pub struct KeyboardSettings {
    vault_root: VaultRootFn,
    draft_shortcut: Option<AnyView>,
    pub search: Entity<InputState>,
    focus: FocusHandle,
    pending: Option<Pending>,
    error: Option<String>,
    status: Option<String>,
    saving: bool,
    visible: Vec<Row>,
    list: ListState,
    list_key: Option<(String, u64)>,
    _subscriptions: Vec<Subscription>,
}

impl KeyboardSettings {
    pub fn new(
        vault_root: VaultRootFn,
        draft_shortcut: Option<AnyView>,
        install_keymap: fn(&mut App),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if !cx.has_global::<Keymap>() {
            install_keymap(cx);
        } else {
            ensure_rows(cx);
        }
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search actions, contexts or shortcuts")
        });
        let weak = cx.entity().downgrade();
        let intercept = cx.intercept_keystrokes(move |event, window, cx| {
            if !is_recording(window, cx) {
                return;
            }
            cx.stop_propagation();
            let key = event.keystroke.clone();
            let weak = weak.clone();
            // Keep the recording flag through the low-level capture phase,
            // so Settings cannot interpret a cancelling Esc as Close Settings.
            window.defer(cx, move |window, cx| {
                let _ = weak.update(cx, |this, cx| this.capture(&key, window, cx));
            });
        });
        Self {
            _subscriptions: vec![
                intercept,
                cx.observe(&search, |_, _, cx| cx.notify()),
                cx.observe_global::<Keymap>(|_, cx| cx.notify()),
            ],
            vault_root,
            draft_shortcut,
            search,
            focus: cx.focus_handle(),
            pending: None,
            error: None,
            status: None,
            saving: false,
            visible: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(200.)),
            list_key: None,
        }
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| cx.global::<Keymap>().recording == Some(p.owner))
        {
            set_recording(None, cx);
        }
        self.pending = None;
        cx.notify();
    }

    pub fn deactivate(&mut self, cx: &mut Context<Self>) {
        self.cancel(cx);
    }

    fn record(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        self.status = None;
        self.pending = Some(Pending {
            owner: window.window_handle().window_id(),
            generation: cx.global::<Keymap>().generation,
            row,
            key: None,
            conflicts: Vec::new(),
            warnings: Vec::new(),
            reset: None,
        });
        set_recording(Some(window.window_handle().window_id()), cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn capture(&mut self, key: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending.is_none() || !is_recording(window, cx) {
            return;
        }
        cx.stop_propagation();
        if key.key == "escape" && key.modifiers == Modifiers::default() {
            self.cancel(cx);
            return;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.key.is_some() || p.reset.is_some())
        {
            return;
        }
        if [
            "shift", "control", "alt", "super", "cmd", "ctrl", "fn", "function", "platform",
        ]
        .contains(&key.key.as_str())
        {
            return;
        }
        let key = match normalize_key(&key.unparse(okilum_shell_editor::editor_ext::host_os())) {
            Ok(key) => key,
            Err(error) => {
                self.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let generation = cx.global::<Keymap>().generation;
        let pending = self.pending.as_mut().unwrap();
        pending.generation = generation;
        (pending.conflicts, pending.warnings) = conflicts(&pending.row, &key, cx);
        pending.key = Some(key);
        cx.notify();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut pending) = self.pending.take() else {
            return;
        };
        if pending.generation != cx.global::<Keymap>().generation {
            set_recording(None, cx);
            self.error = Some(
                "Shortcuts changed while recording. Review the updated list and record again."
                    .into(),
            );
            cx.notify();
            return;
        }
        let document = if let Some(document) = pending.reset.take() {
            document
        } else {
            let Some(key) = pending.key.take() else {
                self.pending = Some(pending);
                return;
            };
            let mut document = cx.global::<Keymap>().document.clone();
            put(
                &mut document,
                Override {
                    context: pending.row.context,
                    key,
                    action: Some(pending.row.action),
                    args: pending.row.args,
                },
            );
            document
        };
        set_recording(None, cx);
        self.persist(document, false, window, cx);
    }

    fn persist(
        &mut self,
        document: Document,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.saving {
            return;
        }
        let state = cx.global::<Keymap>();
        if state.error.is_some() {
            self.error = Some(
                "Fix keymap.json and reload before saving. Your file has been kept intact.".into(),
            );
            cx.notify();
            return;
        }
        let Some(path) = state.path.clone() else {
            self.error = Some("The user settings directory is unavailable.".into());
            cx.notify();
            return;
        };
        if let Some(vault_root) = (self.vault_root)(cx) {
            if reader_layout::settings_path_at(&vault_root, path.clone()).is_none() {
                self.error = Some("The keymap must be stored outside the open vault.".into());
                cx.notify();
                return;
            }
        }
        if let Err(error) = state.validate(&document, cx) {
            self.error = Some(error.to_string());
            cx.notify();
            return;
        }
        let expected = state.seen().clone();
        self.saving = true;
        self.error = None;
        self.status = None;
        cx.spawn_in(window, async move |this, cx| {
            let destination = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { save(&destination, &expected, &document) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                match result {
                    Ok(bytes) => {
                        adopt(Ok(Some(bytes)), cx);
                        this.status = Some("Shortcuts saved".into());
                        if open {
                            if let Ok(url) = url::Url::from_file_path(&path) {
                                cx.open_url(url.as_str());
                            }
                        }
                    }
                    Err(error) => this.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn reset_row(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let mut document = cx.global::<Keymap>().document.clone();
        document.bindings.retain(|entry| {
            let scope = context(&entry.context)
                .ok()
                .flatten()
                .unwrap_or_else(global_context);
            !(scope == row.context
                && ((entry.action.as_deref() == Some(row.action.as_str())
                    && target_args(entry) == row.args)
                    || normalize_key(&entry.key)
                        .ok()
                        .is_some_and(|key| row.defaults.contains(&key))))
        });
        let reassigned: Vec<_> = cx
            .global::<Keymap>()
            .rows
            .iter()
            .filter(|other| {
                (other.action != row.action || other.args != row.args)
                    && other.context == row.context
                    && other.keys.iter().any(|key| row.defaults.contains(key))
            })
            .map(|other| other.label.clone())
            .collect();
        if reassigned.is_empty() {
            self.persist(document, false, window, cx);
        } else {
            self.pending = Some(Pending {
                owner: window.window_handle().window_id(),
                generation: cx.global::<Keymap>().generation,
                row,
                key: None,
                conflicts: reassigned,
                warnings: Vec::new(),
                reset: Some(document),
            });
            set_recording(Some(window.window_handle().window_id()), cx);
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = self.visible[index].clone();
        let record = row.clone();
        let reset = row.clone();
        h_flex()
            .id(("keymap-row", index))
            .debug_selector(move || format!("keymap-row-{index}"))
            .w_full()
            .min_h(px(76.))
            .gap_3()
            .p_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .child(row.label.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child(format!("{} · {}", row.context, row.action)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .child(if row.changed { "Modified" } else { "Default" }),
                    ),
            )
            .child(
                h_flex()
                    .id(("keymap-keys", index))
                    .debug_selector(move || format!("keymap-keys-{index}"))
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap_1()
                    .max_w(px(260.))
                    .min_w_0()
                    .children(row.keys.iter().enumerate().map(|(key_index, key)| {
                        let entry = Override {
                            context: row.context.clone(),
                            key: key.clone(),
                            action: None,
                            args: None,
                        };
                        Button::new(SharedString::from(format!(
                            "keymap-remove-{index}-{key_index}"
                        )))
                        .debug_selector(move || format!("keymap-remove-{index}-{key_index}"))
                        .small()
                        .ghost()
                        .label(format!("{} ×", key_label(key)))
                        .tooltip("Disable this shortcut")
                        .disabled(self.saving || self.pending.is_some())
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                let mut document = cx.global::<Keymap>().document.clone();
                                put(&mut document, entry.clone());
                                this.persist(document, false, window, cx);
                            },
                        ))
                    })),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .child(
                        Button::new(("keymap-record", index))
                            .small()
                            .label("Record")
                            .debug_selector(move || format!("keymap-record-{index}"))
                            .disabled(self.saving || self.pending.is_some())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.record(record.clone(), window, cx)
                            })),
                    )
                    .child(
                        Button::new(("keymap-reset", index))
                            .debug_selector(move || format!("keymap-reset-{index}"))
                            .small()
                            .ghost()
                            .label("Reset")
                            .disabled(!row.changed || self.saving || self.pending.is_some())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.reset_row(reset.clone(), window, cx)
                            })),
                    ),
            )
            .into_any_element()
    }
}

fn same_row(a: &Row, b: &Row) -> bool {
    a.action == b.action && a.context == b.context && a.args == b.args
}

/// Replace `old` rows with `new` ones, keeping the row at the top of the
/// viewport in place even when rows are added or removed above it.
fn update_list(list: &ListState, old: &[Row], new: &[Row]) {
    let top = list.logical_scroll_top();
    let prefix = old
        .iter()
        .zip(new)
        .take_while(|(a, b)| same_row(a, b))
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| same_row(a, b))
        .count();
    let (old_end, new_end) = (old.len() - suffix, new.len() - suffix);
    if prefix < old_end || prefix < new_end {
        list.splice(prefix..old_end, new_end - prefix);
        if top.item_ix > 0 || top.offset_in_item > px(0.) {
            // If the top row is gone, continue from the next remaining one.
            let anchor = (top.item_ix..old.len()).find_map(|index| {
                let item_ix = new.iter().position(|row| same_row(row, &old[index]))?;
                Some(ListOffset {
                    item_ix,
                    offset_in_item: if index == top.item_ix {
                        top.offset_in_item
                    } else {
                        px(0.)
                    },
                })
            });
            list.scroll_to(anchor.unwrap_or(ListOffset {
                item_ix: new.len(),
                offset_in_item: px(0.),
            }));
        }
    }
    // Chips may wrap differently now, so every row height is stale.
    list.remeasure_items(0..new.len());
}

pub fn matches_query(row: &Row, query: &str) -> bool {
    let text = format!(
        "{} {} {} {}",
        row.label,
        row.action,
        row.context,
        row.keys
            .iter()
            .map(|key| format!("{key} {}", key_label(key)))
            .collect::<Vec<_>>()
            .join(" ")
    )
    .to_lowercase();
    text.contains(query)
        || normalize_key(&query.replace('+', "-"))
            .ok()
            .is_some_and(|key| row.keys.contains(&key))
}

impl Render for KeyboardSettings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pending.is_some() && !is_recording(window, cx) {
            self.pending = None;
        }
        let query = self.search.read(cx).value().to_string().to_lowercase();
        let keymap = cx.global::<Keymap>();
        let generation = keymap.generation;
        let visible = keymap
            .rows
            .iter()
            .filter(|row| matches_query(row, query.trim()))
            .cloned()
            .collect();
        let previous = std::mem::replace(&mut self.visible, visible);
        let next_key = (query, generation);
        if self.list_key.as_ref() != Some(&next_key) {
            let same_query = self
                .list_key
                .as_ref()
                .is_some_and(|(query, _)| *query == next_key.0);
            if same_query {
                update_list(&self.list, &previous, &self.visible);
            } else {
                self.list.reset(self.visible.len());
            }
            self.list_key = Some(next_key);
        }
        let error = keymap.error.clone().or_else(|| self.error.clone());
        let path = keymap.path.clone();
        let can_edit = path.is_some() && !self.saving && self.pending.is_none();
        let pending = self.pending.as_ref().map(|pending| {
            let ready = pending.key.is_some() || pending.reset.is_some();
            let label = pending
                .key
                .as_ref()
                .map(|key| key_label(key))
                .unwrap_or_else(|| "Press a shortcut…".into());
            v_flex()
                .id("keymap-recording")
                .debug_selector(|| "keymap-recording".into())
                .gap_2()
                .p_3()
                .border_1()
                .border_color(cx.theme().border)
                .rounded_md()
                .child(format!("{} · {}", pending.row.label, pending.row.context))
                .child(h_flex().gap_1().children(["Global", "ReadMode", "Editor"].into_iter().map(
                    |scope| {
                        let normalized = context(scope).unwrap().unwrap_or_else(global_context);
                        Button::new(SharedString::from(format!("keymap-context-{scope}")))
                            .small()
                            .ghost()
                            .label(scope)
                            .debug_selector(move || format!("keymap-context-{scope}"))
                            .selected(pending.row.context == normalized)
                            .disabled(pending.reset.is_some())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if let Some(pending) = &mut this.pending {
                                    pending.row.context = normalized.clone();
                                    pending.row.defaults.clear();
                                    pending.key = None;
                                    pending.conflicts.clear();
                                    pending.warnings.clear();
                                }
                                window.focus(&this.focus, cx);
                                cx.notify();
                            }))
                    },
                )))
                .child(if pending.reset.is_some() {
                    "Reset to defaults".into()
                } else {
                    label
                })
                .children((!pending.conflicts.is_empty()).then(|| {
                    div()
                        .debug_selector(|| "keymap-conflict".into())
                        .child(format!(
                            "Already assigned to {}. Reassigning removes that assignment in this context.",
                            pending.conflicts.join(", ")
                        ))
                }))
                .children(
                    pending
                        .warnings
                        .iter()
                        .map(|message| div().text_sm().child(message.clone())),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("keymap-confirm")
                                .label(if pending.conflicts.is_empty() {
                                    "Assign shortcut"
                                } else {
                                    "Reassign shortcut"
                                })
                                .debug_selector(|| "keymap-confirm".into())
                                .disabled(!ready)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.confirm(window, cx)
                                })),
                        )
                        .child(
                            Button::new("keymap-cancel")
                                .ghost()
                                .label("Cancel (Esc)")
                                .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                        ),
                )
        });
        let draft_shortcut = self.draft_shortcut.clone();
        v_flex()
            .id("keymap-settings")
            .w_full()
            .gap_3()
            .key_context("KeymapSettings")
            .track_focus(&self.focus)
            .child("Changes apply on this computer. keymap.json reloads automatically; all other defaults remain available.")
            .child(crate::shortcut_toast::settings_row(cx))
            .children(draft_shortcut)
            .child(gpui_component::input::Input::new(&self.search))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("keymap-open-file")
                            .label("Open keymap file")
                            .disabled(!can_edit)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let path = cx.global::<Keymap>().path.clone();
                                if let Some(path) = path.filter(|path| path.is_file()) {
                                    if let Ok(url) = url::Url::from_file_path(path) {
                                        cx.open_url(url.as_str());
                                    }
                                } else {
                                    this.persist(
                                        cx.global::<Keymap>().document.clone(),
                                        true,
                                        window,
                                        cx,
                                    );
                                }
                            })),
                    )
                    .child(Button::new("keymap-reload").ghost().label("Reload").on_click(
                        |_, _, cx| {
                            if let Some(path) = cx.global::<Keymap>().path.clone() {
                                adopt(read(&path), cx);
                            }
                        },
                    ))
                    .child(
                        Button::new("keymap-reset-all")
                            .ghost()
                            .label("Reset all")
                            .disabled(!can_edit)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.persist(Document::default(), false, window, cx)
                            })),
                    ),
            )
            .children(error.map(|error| {
                div()
                    .debug_selector(|| "keymap-error".into())
                    .text_color(brand::palette(cx).danger)
                    .child(error)
            }))
            .children(self.status.clone().map(|status| div().text_sm().child(status)))
            .children(pending)
            .child(div().text_sm().child(format!("{} actions / contexts", self.visible.len())))
            .child(
                list(
                    self.list.clone(),
                    cx.processor(|this, index, _, cx| this.row(index, cx)),
                )
                .w_full()
                .h(px(460.)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reader_keymap::{install_at, Hooks};
    use gpui::{point, size, Action as _, ScrollDelta, ScrollEvent, ScrollHandle, TestAppContext};
    use gpui_component::Root;
    use okilum_shell_kit::{
        reader_settings::Section,
        reader_settings_ui::{navigation_sidebar, settings_content_pane, SettingsContentPaneProps},
        ui_zoom,
    };

    struct SettingsHost {
        keyboard: Entity<KeyboardSettings>,
        scroll: ScrollHandle,
    }

    impl Render for SettingsHost {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            settings_content_pane(SettingsContentPaneProps {
                section_key: Section::Keyboard.key(),
                navigation: navigation_sidebar(
                    Section::Keyboard,
                    None,
                    window,
                    Rc::new(|_, _, _| {}),
                    cx,
                ),
                body: self.keyboard.clone().into_any_element(),
                scroll: self.scroll.clone(),
                on_key_down: Rc::new(|_, _, _| {}),
            })
        }
    }

    #[gpui::test]
    fn shortcuts_3942_four_bindings_wrap_without_clipping_at_default_settings_width(
        cx: &mut TestAppContext,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("keymap.json");
        cx.update(|cx| {
            okilum_shell_kit::test_support::init(cx);
            cx.bind_keys([
                gpui::key_binding("ctrl-)", ui_zoom::Reset, None),
                gpui::key_binding("ctrl-shift-)", ui_zoom::Reset, None),
                gpui::key_binding("ctrl-shift-0", ui_zoom::Reset, None),
                gpui::key_binding("ctrl-shift-f9", ui_zoom::Reset, None),
            ]);
            install_at(
                Some(path),
                Hooks {
                    action_label: |name| {
                        if name == ui_zoom::Reset::name_for_type() {
                            "Actual UI size".to_owned()
                        } else {
                            name.rsplit("::").next().unwrap_or(name).to_owned()
                        }
                    },
                    update_menus: |_| {},
                },
                cx,
            );
        });

        let mut panel = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let keyboard =
                cx.new(|cx| KeyboardSettings::new(Rc::new(|_| None), None, |_| {}, window, cx));
            panel = Some(keyboard.clone());
            let host = cx.new(|_| SettingsHost {
                keyboard,
                scroll: ScrollHandle::new(),
            });
            Root::new(host, window, cx)
        });
        let panel = panel.expect("KeyboardSettings created");

        // Default Settings window size is 780x640 (reader_settings::window_options).
        visual.simulate_resize(size(px(780.), px(640.)));
        panel.update_in(visual, |panel, window, cx| {
            panel.search.update(cx, |input, cx| {
                input.set_value("Actual UI size", window, cx);
            });
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));

        let row = visual
            .debug_bounds("keymap-row-0")
            .expect("Actual UI size row drawn");
        let keys = visual
            .debug_bounds("keymap-keys-0")
            .expect("Actual UI size keys container drawn");
        let record = visual
            .debug_bounds("keymap-record-0")
            .expect("Record button drawn");
        let reset = visual
            .debug_bounds("keymap-reset-0")
            .expect("Reset button drawn");

        let chips: Vec<_> = [
            "keymap-remove-0-0",
            "keymap-remove-0-1",
            "keymap-remove-0-2",
            "keymap-remove-0-3",
        ]
        .into_iter()
        .enumerate()
        .map(|(i, selector)| {
            visual
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("shortcut chip {i} drawn"))
        })
        .collect();

        assert!(
            keys.right() <= record.origin.x,
            "keys container overlaps Record button: keys={keys:?}, record={record:?}"
        );
        assert!(
            record.right() <= reset.origin.x,
            "Record overlaps Reset button: record={record:?}, reset={reset:?}"
        );
        assert!(
            reset.right() <= row.right(),
            "Reset button overflows row: reset={reset:?}, row={row:?}"
        );

        for (i, chip) in chips.iter().enumerate() {
            assert!(
                chip.size.width > px(0.) && chip.size.height > px(0.),
                "chip {i} must have non-zero size: {chip:?}"
            );
            assert!(
                chip.origin.x >= keys.origin.x && chip.right() <= keys.right(),
                "chip {i} clips horizontally outside keys container at 780px: chip={chip:?}, keys={keys:?}"
            );
            assert!(
                chip.origin.y >= keys.origin.y && chip.bottom() <= keys.bottom(),
                "chip {i} overflows keys container vertically: chip={chip:?}, keys={keys:?}"
            );
            assert!(
                chip.origin.y >= row.origin.y && chip.bottom() <= row.bottom(),
                "chip {i} overflows row vertically: chip={chip:?}, row={row:?}"
            );
        }

        for i in 0..chips.len() {
            for j in (i + 1)..chips.len() {
                let overlaps_x =
                    chips[i].origin.x < chips[j].right() && chips[j].origin.x < chips[i].right();
                let overlaps_y =
                    chips[i].origin.y < chips[j].bottom() && chips[j].origin.y < chips[i].bottom();
                assert!(
                    !(overlaps_x && overlaps_y),
                    "chips {i} and {j} overlap: {:?} vs {:?}",
                    chips[i],
                    chips[j]
                );
            }
        }
        #[cfg(not(target_os = "macos"))]
        assert!(
            chips[3].origin.y >= chips[0].bottom(),
            "4th chip should wrap onto a lower line at 780px: chip0={:?}, chip3={:?}",
            chips[0],
            chips[3]
        );
    }

    #[gpui::test]
    fn shortcuts_4626_keymap_changes_keep_the_scroll_position(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("keymap.json");
        cx.update(|cx| {
            okilum_shell_kit::test_support::init(cx);
            install_at(
                Some(path),
                Hooks {
                    action_label: |name| name.to_owned(),
                    update_menus: |_| {},
                },
                cx,
            );
        });
        let mut panel = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let keyboard =
                cx.new(|cx| KeyboardSettings::new(Rc::new(|_| None), None, |_| {}, window, cx));
            panel = Some(keyboard.clone());
            let host = cx.new(|_| SettingsHost {
                keyboard,
                scroll: ScrollHandle::new(),
            });
            Root::new(host, window, cx)
        });
        let panel = panel.expect("KeyboardSettings created");
        visual.simulate_resize(size(px(780.), px(1000.)));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));

        let position = visual
            .debug_bounds("keymap-row-1")
            .expect("second row drawn")
            .center();
        for _ in 0..6 {
            visual.simulate_event(ScrollEvent {
                position,
                delta: ScrollDelta::Pixels(point(px(0.), px(-150.))),
                ..Default::default()
            });
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        // The row at the top of the viewport and how far it is scrolled.
        let top = |visual: &mut gpui::VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            panel.read_with(visual, |panel, _| {
                let top = panel.list.logical_scroll_top();
                let row = panel.visible[top.item_ix].clone();
                (top.item_ix, top.offset_in_item, row)
            })
        };
        let (index, offset, row) = top(visual);
        assert!(index > 3, "the wheel must scroll the list: {index}");

        // Record a binding for a row that is on screen.
        let edited = panel.read_with(visual, |panel, _| {
            panel.visible[index..]
                .iter()
                .find(|row| row.args.is_none())
                .expect("row without arguments")
                .clone()
        });
        let keys = |cx: &App| {
            cx.global::<Keymap>()
                .rows
                .iter()
                .find(|row| same_row(row, &edited))
                .map(|row| row.keys.clone())
                .expect("edited row")
        };
        let generation = visual.update(|_, cx| cx.global::<Keymap>().generation);
        panel.update_in(visual, |panel, window, cx| {
            panel.record(edited.clone(), window, cx);
        });
        visual.simulate_keystrokes("ctrl-alt-shift-f9");
        visual.run_until_parked();
        panel.update_in(visual, |panel, window, cx| panel.confirm(window, cx));
        let (after, after_offset, after_row) = top(visual);
        assert!(visual.update(|_, cx| cx.global::<Keymap>().generation) > generation);
        assert!(visual
            .update(|_, cx| keys(cx))
            .iter()
            .any(|key| key.contains("f9")));
        assert_eq!((after, after_offset), (index, offset), "after recording");
        assert!(same_row(&after_row, &row));

        // Reset it again.
        panel.update_in(visual, |panel, window, cx| {
            panel.reset_row(edited.clone(), window, cx);
        });
        let (after, after_offset, after_row) = top(visual);
        assert!(!visual
            .update(|_, cx| keys(cx))
            .iter()
            .any(|key| key.contains("f9")));
        assert_eq!((after, after_offset), (index, offset), "after reset");
        assert!(same_row(&after_row, &row));

        // A binding in another context adds a row above the viewport.
        let scope = context("ReadMode").unwrap().unwrap();
        let above = panel.read_with(visual, |panel, _| {
            panel.visible[..index]
                .iter()
                .find(|row| {
                    row.args.is_none()
                        && !panel
                            .visible
                            .iter()
                            .any(|other| other.action == row.action && other.context == scope)
                })
                .expect("row without a ReadMode binding")
                .clone()
        });
        let mut document = Document::default();
        put(
            &mut document,
            Override {
                context: scope,
                key: "ctrl-alt-shift-f8".into(),
                action: Some(above.action),
                args: None,
            },
        );
        visual.update(|_, cx| adopt(Ok(Some(serde_json::to_vec(&document).unwrap())), cx));
        let (after, after_offset, after_row) = top(visual);
        assert_eq!((after, after_offset), (index + 1, offset), "after insert");
        assert!(same_row(&after_row, &row));

        // A new search still starts at the top.
        panel.update_in(visual, |panel, window, cx| {
            panel
                .search
                .update(cx, |input, cx| input.set_value("e", window, cx));
        });
        let (after, after_offset, _) = top(visual);
        assert_eq!((after, after_offset), (0, px(0.)), "after search");
    }
}
