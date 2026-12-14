use super::*;
#[cfg(test)]
pub(super) use okilum_shell_platform::reader_keymap_panel::matches_query;
pub(crate) use okilum_shell_platform::reader_keymap_panel::KeyboardSettings;
use std::rc::Rc;

pub(crate) fn new(
    reader: Option<WeakEntity<Reader>>,
    window: &mut Window,
    cx: &mut Context<KeyboardSettings>,
) -> KeyboardSettings {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let draft_shortcut = crate::draft_shortcut::panel(window, cx).map(Into::into);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let draft_shortcut = None;
    KeyboardSettings::new(
        Rc::new(move |cx| {
            reader
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .map(|reader| reader.read(cx).vault_root.clone())
        }),
        draft_shortcut,
        |cx| install_at(None, cx),
        window,
        cx,
    )
}
