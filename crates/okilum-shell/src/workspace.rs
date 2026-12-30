//! App-crate adapter wiring `Reader` into `okilum_shell_brain::workspace::Workspace` (epic #3241).
use super::{Opts, Reader};
use gpui::*;
pub use okilum_shell_brain::workspace::Workspace;
use okilum_shell_brain::workspace::{OpenControlsPresentation, WorkspaceHost, WorkspaceLaunch};
use std::path::PathBuf;

pub fn host() -> WorkspaceHost {
    WorkspaceHost {
        open_reader: |slot, root, window, cx| {
            let opts = Opts {
                vault: Some(root),
                ..Opts::default()
            };
            if let Some(reader) = slot
                .as_ref()
                .and_then(|view| view.clone().downcast::<Reader>().ok())
            {
                reader.update(cx, |reader, cx| reader.start_loading(opts, window, cx));
            } else {
                let reader = cx.new(|cx| Reader::new(opts, window, cx).embedded_in_workspace());
                *slot = Some(reader.into());
            }
        },
        focus_reader_document: |view, window, cx| {
            if let Ok(reader) = view.clone().downcast::<Reader>() {
                reader.update(cx, |reader, cx| reader.focus_document(window, cx));
            }
        },
        open_controls: |presentation| match presentation {
            OpenControlsPresentation::Entry => {
                super::reader_open::controls(super::reader_open::ControlsPresentation::Entry)
                    .into_any_element()
            }
            OpenControlsPresentation::Toolbar => {
                super::reader_open::controls(super::reader_open::ControlsPresentation::Toolbar)
                    .into_any_element()
            }
        },
        appearance_label: super::appearance_label,
        cycle_appearance: super::cycle_appearance,
        reveal_file: super::reader_files::reveal,
    }
}

fn launch(opts: Opts, window: &mut Window, cx: &mut App) -> WorkspaceLaunch {
    let initial_reader = opts.vault.as_ref().or(opts.open_path.as_ref()).map(|_| {
        cx.new(|cx| Reader::new(opts.clone(), window, cx).embedded_in_workspace())
            .into()
    });
    WorkspaceLaunch {
        initial_reader,
        vault: opts.vault,
        defer_saved_connection: opts.defer_saved_connection,
    }
}

pub fn new(mut opts: Opts, window: &mut Window, cx: &mut Context<Workspace>) -> Workspace {
    if super::reader_recovery::is_recovering(cx) {
        opts.defer_saved_connection = true;
    }
    let launch = launch(opts, window, cx);
    Workspace::new(launch, host(), window, cx)
}

pub(crate) fn for_inbox(
    root: PathBuf,
    path: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Workspace {
    Workspace::for_inbox(root, path, host(), window, cx)
}
