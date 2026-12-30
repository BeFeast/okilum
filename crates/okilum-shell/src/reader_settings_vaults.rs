//! Reader wiring for Settings → Vaults management.
use super::*;
pub(super) use okilum_shell_kit::reader_settings_vaults::Vaults;
use okilum_shell_kit::reader_settings_vaults::VaultsHost;
use std::rc::Rc;

pub(super) fn new(
    directory: anyhow::Result<PathBuf>,
    reader: Option<WeakEntity<Reader>>,
    cx: &mut Context<Vaults>,
) -> Vaults {
    let host = VaultsHost {
        current_vault: Rc::new(move |cx| {
            reader
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .filter(|reader| !reader.read(cx).single_file)
                .map(|reader| reader.read(cx).vault_root.clone())
        }),
        open_in_new_window: Rc::new(|root, directory, cx| {
            reader_open::open_vault_in_new_window(root, directory, cx);
        }),
        open_folder: Rc::new(|window, cx| {
            window.dispatch_action(Box::new(reader_open::OpenFolder), cx);
        }),
    };
    Vaults::new(directory, host, cx)
}
