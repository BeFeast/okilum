//! The Trash link confirmation dialog. The Reader opens it; the wording and
//! the button ids stay here so the window code does not rebuild them.
use crate::platform;
use gpui::{prelude::*, *};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex, v_flex, Icon, WindowExt,
};
use okilum_shell_kit::brand;
use okilum_shell_kit::reader_chrome::reader_icon_button;

pub struct TrashToast;

pub const TRASH_TOAST_LIFETIME: std::time::Duration = std::time::Duration::from_secs(8);

pub fn trash_progress(
    window: &mut Window,
    cx: &mut gpui::App,
    message: impl Into<gpui::SharedString>,
) {
    use gpui_component::notification::Notification;
    window.push_notification(
        Notification::new()
            .id::<TrashToast>()
            .message(message)
            .placement(gpui::Anchor::BottomRight)
            .py_2()
            .autohide(false),
        cx,
    );
}

pub fn open_link_dialog(
    window: &mut Window,
    cx: &mut App,
    name: String,
    directory: bool,
    contents: Option<String>,
    message: String,
    send: async_channel::Sender<bool>,
) {
    window.open_dialog(cx, move |dialog, _, cx| {
        let yes = send.clone();
        let no = send.clone();
        let close = send.clone();
        let p = brand::palette(cx);
        dialog
            .title(platform::labels::Os::CURRENT.move_to_trash())
            .width(px(440.))
            .child(
                v_flex()
                    .gap_2()
                    .child(div().font_weight(FontWeight::MEDIUM).child(name.clone()))
                    .when(directory, |d| {
                        d.children(
                            contents
                                .clone()
                                .map(|text| div().text_sm().text_color(p.text_muted).child(text)),
                        )
                    })
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.text_muted)
                            .child(message.clone()),
                    ),
            )
            .on_ok(move |_, _, _| {
                let _ = yes.try_send(true);
                true
            })
            .on_cancel(move |_, _, _| {
                let _ = no.try_send(false);
                true
            })
            .footer({
                let yes = send.clone();
                let no = send.clone();
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel-trash")
                            .debug_selector(|| "cancel-trash".into())
                            .ghost()
                            .label("Cancel")
                            .on_click(move |_, window, cx| {
                                let _ = no.try_send(false);
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        reader_icon_button(
                            "confirm-trash",
                            Icon::default().path("icons/trash.svg"),
                            platform::labels::Os::CURRENT.move_to_trash(),
                            cx,
                        )
                        .danger()
                        .debug_selector(|| "confirm-trash".into())
                        .on_click(move |_, window, cx| {
                            let _ = yes.try_send(true);
                            window.close_dialog(cx);
                        }),
                    )
            })
            .on_close(move |_, _, _| {
                let _ = close.try_send(false);
            })
    });
}
