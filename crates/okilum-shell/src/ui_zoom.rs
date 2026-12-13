//! Wire whole-UI zoom events into the app trace.
use super::*;

pub(crate) use okilum_shell_kit::ui_zoom::{Reset, ZoomIn, ZoomOut, STEPS};

pub(crate) fn init(cx: &mut App) {
    okilum_shell_kit::ui_zoom::init(
        |reason, id, snapshot, cx| {
            if let Some(trace) = reader_diagnostics::trace(cx) {
                trace.event_now(
                    "ui_scale",
                    serde_json::json!({
                        "reason": reason,
                        "window": format!("{id:?}"),
                        "scale": snapshot,
                    }),
                );
            }
        },
        cx,
    );
}
