//! One desktop Reader process per application state directory. The lock is OS
//! owned (a crash releases it); the authenticated loopback endpoint only carries
//! open intents. Canonical path selection remains in reader_open.
use super::*;
pub(crate) use okilum_shell_platform::reader_instance::{
    drop_window_flight_handle, hold_for_window, hold_serve, parse_reopen, pass_window_flight,
    pending_flag, pending_window_target, set_in_flight, take_in_flight, take_window_flight,
    with_in_flight, InFlight, Instance, LaunchIntent, PendingFlag, PendingGuard, Queue, Request,
    StartupReservation,
};

/// Parse only to choose the same IPC profile as the later normal launch. Fast
/// Velopack hooks and non-Reader commands still reach the SDK, without auto-apply.
#[cfg(windows)]
pub(crate) fn reserve_windows_launch() -> Option<StartupReservation> {
    let Ok(reader_open::Command::Launch(opts)) =
        reader_open::parse_args(std::env::args_os().skip(1), Opts::default())
    else {
        return None;
    };
    if opts.brain_endpoint.is_some() || opts.managed_workspace {
        return None;
    }
    let result = (|| {
        let directory = opts
            .session_directory
            .map(Ok)
            .unwrap_or_else(reader_history::state_directory)?;
        StartupReservation::reserve(directory)
    })();
    match result {
        Ok(reservation) => Some(reservation),
        Err(error) => {
            diagnostic_error!("Cannot reserve Reader startup; auto-apply disabled: {error:#}");
            None
        }
    }
}

#[cfg(any(not(windows), all(feature = "reader-test-support", not(test))))]
pub(crate) fn connect(opts: &Opts) -> anyhow::Result<Instance> {
    connect_reserved(opts, None)
}

pub(crate) fn connect_reserved(
    opts: &Opts,
    reservation: Option<StartupReservation>,
) -> anyhow::Result<Instance> {
    let directory = opts
        .session_directory
        .clone()
        .map(Ok)
        .unwrap_or_else(reader_history::state_directory)?;
    okilum_shell_platform::reader_instance::connect_reopening(
        directory,
        LaunchIntent {
            vault: opts.vault.clone(),
            open_path: opts.open_path.clone(),
            note: opts.note.clone(),
            index_dir: opts.index_dir.clone(),
            query: opts.query.clone(),
            use_html: opts.use_html,
            copy_source: opts.copy_source,
            jump: opts.jump,
            link: opts.link.clone(),
            single_file: opts.single_file,
            new_draft: opts.new_draft,
            #[cfg(target_os = "linux")]
            update_refused: updater::appimage::refused_code(),
            #[cfg(not(target_os = "linux"))]
            update_refused: None,
            #[cfg(target_os = "linux")]
            update_rolled_back: updater::appimage::rolled_back_at_launch(),
            #[cfg(not(target_os = "linux"))]
            update_rolled_back: false,
            #[cfg(target_os = "linux")]
            update_rolled_back_stage: updater::appimage::rolled_back_stage(),
            #[cfg(not(target_os = "linux"))]
            update_rolled_back_stage: None,
            #[cfg(target_os = "linux")]
            update_restored_manually: updater::appimage::rolled_back_manually(),
            #[cfg(not(target_os = "linux"))]
            update_restored_manually: false,
        },
        reservation,
        opts.reopen.clone(),
    )
}

pub(crate) fn open(request: Request, cx: &mut App) {
    #[cfg(target_os = "linux")]
    if let Some(code) = request.update_refused.as_deref() {
        updater::appimage::start_refused(okilum_appimage::Refusal::from_code(code));
    }
    #[cfg(target_os = "linux")]
    if request.update_rolled_back {
        updater::appimage::start_rolled_back_forwarded(
            request.update_rolled_back_stage.as_deref(),
            request.update_restored_manually,
        );
    }
    if let Some(link) = &request.link {
        return reader_open::open_deep_link(link, cx);
    }
    let opts = Opts {
        vault: request.vault,
        open_path: request.path,
        note: request.note,
        index_dir: request.index_dir,
        session_directory: request.session_directory,
        query: request.query,
        use_html: request.use_html,
        copy_source: request.copy_source,
        jump: request.jump,
        single_file: request.single_file,
        prefer_quick_viewer: request.single_file,
        draft_activation_token: request.draft_activation_token,
        ..Default::default()
    };
    if request.new_draft.is_some() {
        reader_startup::open_new_draft(opts, cx);
    } else if opts.vault.is_some() || opts.open_path.is_some() {
        if let Err(error) = reader_open::open_window(opts, cx) {
            diagnostic_error!("Cannot open requested document: {error:#}");
        }
    } else {
        cx.activate(true);
        if let Some(window) = cx.active_window().or_else(|| cx.windows().first().copied()) {
            let _ = window.update(cx, |_, window, _| window.activate_window());
        }
    }
}

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture {
    use super::{Instance, StartupReservation};
    use crate::reader_open_fixture::Opts;

    pub fn connect(opts: &Opts) -> anyhow::Result<Instance> {
        super::connect(&opts.clone().into())
    }

    pub fn connect_reserved(
        opts: &Opts,
        reservation: Option<StartupReservation>,
    ) -> anyhow::Result<Instance> {
        super::connect_reserved(&opts.clone().into(), reservation)
    }
}
