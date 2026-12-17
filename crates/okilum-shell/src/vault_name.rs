//! Reader wiring for vault display names.
use gpui::{App, Context, Window};
use okilum_shell_kit::vault_name as names;
use std::path::{Path, PathBuf};

pub(crate) use names::{
    clean, folder_name, path_tooltip, read, remember, shown, stored, window_title,
};
#[cfg(test)]
pub(crate) use names::{Names, DIRECTORY};

pub(crate) fn watch(root: PathBuf, cx: &mut App) {
    names::watch(
        root,
        |root, cx| {
            crate::reader_open::readers(cx)
                .iter()
                .any(|reader| reader.read(cx).vault_root == root)
        },
        name_changed,
        cx,
    );
}

fn name_changed(root: &Path, cx: &mut App) {
    retitle(root, cx);
    for reader in crate::reader_open::readers(cx) {
        if reader.read(cx).vault_root == root {
            reader.update(cx, |reader, cx| reader.refresh_archive_state(false, cx));
        }
    }
}

pub(crate) fn remember_sync(known: Vec<(PathBuf, String)>, cx: &mut App) {
    names::remember_sync(known, retitle, cx);
}

pub(crate) fn open_rename(root: PathBuf, window: &mut Window, cx: &mut App) {
    names::open_rename(root, name_changed, window, cx);
}

#[cfg(any(test, feature = "reader-test-support"))]
pub(crate) fn set(root: &Path, name: &str, cx: &mut App) {
    if let Err(message) = names::try_set(root, name, name_changed, cx) {
        diagnostic_error!("{message}");
    }
}

/// Read only the local durable display projection; never enables Sync.
pub(crate) fn read_sync_names(profile: &Path) -> Vec<(PathBuf, String)> {
    #[cfg(target_os = "linux")]
    {
        okilum_sync_controller::direct::received_vault_names(&profile.join("sync/direct"))
            .unwrap_or_default()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = profile;
        vec![]
    }
}

impl crate::Reader {
    /// Title this window for `note`, with its vault's current name.
    pub(crate) fn show_window_title(
        &mut self,
        note: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.title_note = note;
        let vault = (!self.single_file).then(|| shown(&self.vault_root, cx));
        window.set_window_title(&window_title(self.title_note.as_deref(), vault.as_deref()));
    }
}

/// Retitle every window of this vault, each through its own window handle.
fn retitle(root: &Path, cx: &mut App) {
    for reader in crate::reader_open::readers(cx) {
        let (handle, mine) = {
            let r = reader.read(cx);
            (r.reader_window, r.vault_root == root && !r.single_file)
        };
        if !mine {
            continue;
        }
        let _ = handle.update(cx, |_, window, cx| {
            reader.update(cx, |r, cx| {
                let note = r.title_note.clone();
                r.show_window_title(note, window, cx);
            })
        });
    }
}
