use gpui::{prelude::FluentBuilder as _, App, InteractiveElement as _};
use gpui_component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_component::Selectable as _;
use serde::{Deserialize, Serialize};

use crate::reader_ui_state;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadingDensity {
    Compact,
    Comfortable,
    #[default]
    #[serde(other)]
    Spacious,
}

pub fn control(cx: &App) -> ButtonGroup {
    use ReadingDensity::*;

    let current = reader_ui_state::reading_density(cx);
    ButtonGroup::new("reading-density").children(
        [
            (Compact, "reading-density-compact", "Compact"),
            (Comfortable, "reading-density-comfortable", "Comfortable"),
            (Spacious, "reading-density-spacious", "Spacious"),
        ]
        .map(|(density, id, label)| {
            let selected = density == current;
            Button::new(id)
                .ghost()
                .debug_selector(move || id.into())
                .label(label)
                .selected(selected)
                .when(selected, |button| button.primary())
                .on_click(move |_, _, cx| reader_ui_state::set_reading_density(density, cx))
        }),
    )
}
