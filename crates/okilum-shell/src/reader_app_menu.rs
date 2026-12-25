//! Application menu for builds without the managed workspace.
use gpui::{App, KeyBinding, Menu, MenuItem};

gpui::actions!(okilum, [Quit]);

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn install(cx: &mut App) {
    install_without_menus(cx);
    set_menus(cx);
}

pub(crate) fn install_without_menus(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| {
        // Defer until the dispatching Reader releases its entity borrow.
        cx.defer(request_quit);
    });
    cx.bind_keys([gpui::key_binding("secondary-q", Quit, None)]);
}

fn request_quit(cx: &mut App) {
    if !crate::reader_editor::confirm_deleted_for_quit(request_quit, cx) {
        return;
    }
    // A failed canonical save must not trap Quit when every latest
    // edit is already durable in application draft state.
    if crate::reader_editor::save_all_for_quit(cx) {
        okilum_shell_platform::reader_instance::quit(cx);
    }
}
pub(crate) fn set_menus(cx: &mut App) {
    cx.set_menus(vec![
        Menu {
            name: "Okilum".into(),
            items: crate::updater::menu_items(MenuItem::action("Quit Okilum", Quit)),
            disabled: false,
        },
        crate::reader_open::file_menu(),
        crate::note_paste::edit_menu(),
        crate::reader_editor::format::format_menu(),
        crate::view_menu(cx),
        crate::version_info::help_menu(),
    ]);
}
