//! A durable launch marker, separate from draft journals and disposable indexes.
//! Signal handling is in `okilum_shell_platform::termination` (#3241).
use gpui::App;
use std::path::Path;

#[cfg(test)]
use okilum_shell_platform::launch_marker::Run;
pub(crate) use okilum_shell_platform::launch_marker::{is_recovering, Prepared, RecoveryStartup};

pub(crate) fn install_prepared(prepared: Prepared, cx: &mut App) {
    // Tests install their own isolated signal handlers in subprocesses.
    #[cfg(unix)]
    if !cfg!(test) {
        okilum_shell_platform::termination::install_termination(cx);
    }
    cx.set_global(RecoveryStartup(prepared.recovering));
    let runs = prepared.runs;
    let mut saving = Some(okilum_shell_kit::quit_watchdog::saving());
    cx.on_app_quit(move |cx| {
        let _saving = saving.take();
        // A canonical conflict with a durable draft is a clean quit. Failed
        // draft persistence (or an in-flight move) must retain the safety marker.
        // Not in the returned future: a stuck window teardown would keep it from
        // running, and the next launch would take this quit for a crash (#4193).
        if super::reader_editor::protect_all_for_quit(cx) {
            for run in &runs {
                if let Err(error) = run.clean() {
                    diagnostic_error!("Cannot finish Reader launch marker: {error}");
                }
            }
        }
        async {}
    })
    .detach();
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn install(directory: &Path, config_directory: Option<&Path>, cx: &mut App) {
    install_prepared(Prepared::begin(directory, config_directory), cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[gpui::test]
    fn os_quit_cleans_both_launch_markers(cx: &mut gpui::TestAppContext) {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("bundle");
        let config = root.path().join("config");
        let ran = std::rc::Rc::new(std::cell::Cell::new(false));
        let observed = ran.clone();
        cx.update(|cx| {
            install(&state, Some(&config), cx);
            for directory in [&state, &config] {
                assert_eq!(
                    fs::read_dir(directory.join("reader-runs")).unwrap().count(),
                    1
                );
            }
            // The next observer runs before GPUI closes windows and polls futures.
            let directories = [state.clone(), config.clone()];
            cx.on_app_quit(move |_| {
                for directory in &directories {
                    let mut markers = fs::read_dir(directory.join("reader-runs")).unwrap();
                    assert!(markers.next().is_none(), "marker outlived its observer");
                }
                observed.set(true);
                async {}
            })
            .detach();
            cx.shutdown();
        });
        assert!(ran.get(), "the checking observer ran");
        for directory in [&state, &config] {
            let next = Run::begin(directory).unwrap();
            assert!(next.stale.is_empty());
            next.clean().unwrap();
        }
    }

    #[gpui::test]
    fn either_state_location_can_trigger_safe_startup(cx: &mut gpui::TestAppContext) {
        for stale_config in [false, true] {
            let root =
                std::env::temp_dir().join(format!("okilum-two-roots-{}", uuid::Uuid::new_v4()));
            let state = root.join("com.befeast.okilum");
            let config = root.join("okilum");
            drop(Run::begin(if stale_config { &config } else { &state }).unwrap());
            cx.update(|cx| {
                install(&state, Some(&config), cx);
                assert!(is_recovering(cx));
            });
            // Both locations now carry the live launch, while all other files remain untouched.
            assert!(state.join("reader-runs").is_dir());
            assert!(config.join("reader-runs").is_dir());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[gpui::test]
    fn prepared_markers_install_detect_crashes_and_clean_on_shutdown(
        cx: &mut gpui::TestAppContext,
    ) {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("bundle");
        let config = root.path().join("config");
        let crashed = Prepared::begin(&state, Some(&config));
        assert!(!crashed.recovering);
        drop(crashed);
        let prepared = Prepared::begin(&state, Some(&config));
        assert!(prepared.recovering);
        cx.update(|cx| {
            install_prepared(prepared, cx);
            assert!(is_recovering(cx));
            cx.shutdown();
        });
        let next = Prepared::begin(&state, Some(&config));
        assert!(!next.recovering);
        for run in &next.runs {
            run.clean().unwrap();
        }
    }
}
