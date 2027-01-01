//! The picker and hex input edit a single draft. Apply/Enter persists it,
//! while Cancel and changes to the saved accent reset both controls.
use crate::{
    brand::{self, VaultColor},
    reader_settings_ui, reader_ui_state,
};
use gpui::*;
use gpui_component::{
    color_picker::{ColorPickerEvent, ColorPickerState},
    input::{InputEvent, InputState},
};
use std::{path::PathBuf, rc::Rc};

type VaultRoot = Rc<dyn Fn(&App) -> Option<PathBuf>>;

#[derive(Default)]
struct Draft {
    // The outer option distinguishes an untouched draft from a saved "None".
    saved: Option<Option<VaultColor>>,
    rejected: Option<SharedString>,
}

impl Draft {
    fn reset(&mut self, saved: Option<VaultColor>) {
        self.saved = Some(saved);
        self.rejected = None;
    }

    fn edit(&mut self, text: &SharedString) -> Option<VaultColor> {
        if self
            .rejected
            .as_ref()
            .is_some_and(|rejected| rejected != text)
        {
            self.rejected = None;
        }
        VaultColor::from_hex(text)
    }

    fn apply(&mut self, text: SharedString) -> Option<VaultColor> {
        let color = VaultColor::from_hex(&text);
        self.rejected = color.is_none().then_some(text);
        color
    }
}

pub struct VaultColorSettings {
    root: VaultRoot,
    picker: Entity<ColorPickerState>,
    input: Entity<InputState>,
    draft: Draft,
    _picker_subscription: Subscription,
    _input_subscription: Subscription,
}

impl VaultColorSettings {
    pub fn new(root: VaultRoot, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let picker = cx.new(|cx| ColorPickerState::new(window, cx));
        let picker_subscription = cx.subscribe_in(&picker, window, |this, _, event, window, cx| {
            let ColorPickerEvent::Change(Some(color)) = event else {
                return;
            };
            // The picker supports alpha, but vault colours use opaque #RRGGBB.
            let rgb = color.to_rgb();
            let text = format!(
                "#{:02X}{:02X}{:02X}",
                (rgb.r * 255.).round() as u8,
                (rgb.g * 255.).round() as u8,
                (rgb.b * 255.).round() as u8
            );
            this.input
                .update(cx, |input, cx| input.set_value(text, window, cx));
            this.draft.rejected = None;
            cx.notify();
        });
        let saved = root(cx).and_then(|root| reader_ui_state::vault_color(&root, cx));
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("#RRGGBB")
                .default_value(saved_hex(saved))
        });
        let input_subscription = cx.subscribe_in(
            &input,
            window,
            |this, input, event, window, cx| match event {
                InputEvent::PressEnter { .. } => this.apply(cx),
                InputEvent::Change => {
                    // Enter also reports a change without editing.
                    if let Some(VaultColor::Custom([r, g, b])) =
                        this.draft.edit(&input.read(cx).value())
                    {
                        this.picker.update(cx, |picker, cx| {
                            picker.set_value(rgb(u32::from_be_bytes([0, r, g, b])), window, cx);
                        });
                    }
                    cx.notify();
                }
                _ => {}
            },
        );
        Self {
            root,
            picker,
            input,
            draft: Draft::default(),
            _picker_subscription: picker_subscription,
            _input_subscription: input_subscription,
        }
    }

    fn saved(&self, cx: &App) -> Option<VaultColor> {
        (self.root)(cx).and_then(|root| reader_ui_state::vault_color(&root, cx))
    }

    pub fn sync_saved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = self.saved(cx);
        if self.draft.saved != Some(saved) {
            self.reset(saved, window, cx);
        }
    }

    fn reset(&mut self, saved: Option<VaultColor>, window: &mut Window, cx: &mut Context<Self>) {
        let color = saved
            .map(|color| match color {
                VaultColor::Custom([r, g, b]) => rgb(u32::from_be_bytes([0, r, g, b])).into(),
                preset => preset.color(cx),
            })
            .unwrap_or_else(|| brand::palette(cx).accent);
        self.input.update(cx, |input, cx| {
            input.set_value(saved_hex(saved), window, cx)
        });
        self.picker.update(cx, |picker, cx| {
            picker.set_open(false, cx);
            picker.set_value(color, window, cx);
        });
        self.draft.reset(saved);
        cx.notify();
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        let Some(root) = (self.root)(cx) else {
            return;
        };
        if let Some(color) = self.draft.apply(self.input.read(cx).value()) {
            reader_ui_state::set_vault_color(&root, Some(color), cx);
        }
        cx.notify();
    }

    pub fn rejected(&self) -> bool {
        self.draft.rejected.is_some()
    }

    pub fn input(&self) -> &Entity<InputState> {
        &self.input
    }

    pub fn picker(&self) -> &Entity<ColorPickerState> {
        &self.picker
    }
}

impl Render for VaultColorSettings {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let apply = cx.entity().downgrade();
        let cancel = apply.clone();
        reader_settings_ui::custom_vault_color_row(
            self.saved(cx),
            self.rejected(),
            Some(&self.picker),
            Some(self.input.clone()),
            Rc::new(move |cx| {
                let _ = apply.update(cx, |this, cx| this.apply(cx));
            }),
            Rc::new(move |window, cx| {
                let _ = cancel.update(cx, |this, cx| this.reset(this.saved(cx), window, cx));
            }),
            cx,
        )
    }
}

fn saved_hex(saved: Option<VaultColor>) -> String {
    saved
        .filter(|color| matches!(color, VaultColor::Custom(_)))
        .map(|color| color.key().to_uppercase())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn reader_settings_rejected_hex_stays_rejected_until_the_text_changes() {
        let mut draft = Draft::default();
        assert_eq!(draft.apply("#123".into()), None);
        assert_eq!(draft.edit(&"#123".into()), None);
        assert!(draft.rejected.is_some());
        let color = Some(VaultColor::Custom([0x3A, 0x7B, 0xD5]));
        assert_eq!(draft.edit(&"#3a7bd5".into()), color);
        assert!(draft.rejected.is_none());
        assert_eq!(draft.saved, None);
        assert_eq!(draft.apply("#3a7bd5".into()), color);
        draft.reset(color);
        assert_eq!(draft.saved, Some(color));
        assert_eq!(saved_hex(color), "#3A7BD5");
    }

    #[test]
    fn reader_settings_reset_clears_rejected_text_for_an_unset_accent() {
        let mut draft = Draft::default();
        assert_eq!(draft.apply("bad".into()), None);
        draft.reset(None);
        assert_eq!(draft.saved, Some(None));
        assert!(draft.rejected.is_none());
        assert!(saved_hex(None).is_empty());
    }
}
