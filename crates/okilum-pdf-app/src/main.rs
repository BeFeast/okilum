#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

//! Okilum PDF standalone desktop app (#3378, epic #3369).

mod doc_worker;
mod jobs;
mod password;
mod tools;
mod view;

use gpui::{
    prelude::*, px, size, App, Bounds, Menu, MenuItem, Window, WindowBounds, WindowKind,
    WindowOptions,
};
use okilum_pdf::{configure_library_location, LibraryLocation};
use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use view::PdfAppView;

pub const APP_NAME: &str = "Okilum PDF";
pub const APP_ID: &str = "com.befeast.okilum.pdf";

gpui::actions!(okilum_pdf_app, [Quit]);

fn install_app_menu(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| {
        // Let action dispatch release its view borrow before shutdown callbacks run.
        cx.defer(|cx| cx.quit());
    });
    cx.bind_keys([gpui::key_binding("secondary-q", Quit, None)]);
    cx.set_menus([Menu {
        name: APP_NAME.into(),
        items: vec![MenuItem::action("Quit Okilum PDF", Quit)],
        disabled: false,
    }]);
}

const USAGE: &str = "\
Okilum PDF — local-first PDF tool

Usage: okilum-pdf [OPTIONS] [FILE ...]

JPEG, PNG, and WebP files are queued in Create.
SVG and SVGZ files open in SVG to PDF.

Options:
    --build-info         Print build facts for QA tooling, then exit
    -h, --help           Print this help
";

/// Whether GPUI was compiled with its `test-support` feature (#1043).
fn gpui_test_support() -> bool {
    use gpui::HitboxId;

    struct Absent;
    #[allow(dead_code)]
    trait Fallback {
        fn placeholder() -> Absent;
    }
    impl Fallback for HitboxId {
        fn placeholder() -> Absent {
            Absent
        }
    }
    trait Probe {
        const PRESENT: bool;
    }
    impl Probe for HitboxId {
        const PRESENT: bool = true;
    }
    impl Probe for Absent {
        const PRESENT: bool = false;
    }
    fn present<T: Probe>(_: T) -> bool {
        T::PRESENT
    }
    present(HitboxId::placeholder())
}

fn log_first_frame(window: &Window) {
    let Some(state_dir) = std::env::var_os("OKILUM_STATE_DIR") else {
        return;
    };
    let path = PathBuf::from(state_dir).join("reader-diagnostic.log");
    let scale = window.scale_factor() as f64;
    let zoom = window.ui_scale() as f64;
    let line = serde_json::json!({
        "phase": "ui_scale",
        "details": {
            "reason": "first_frame",
            "scale": {
                "ui_zoom": zoom,
                "render_scale": scale,
            }
        }
    });
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

/// GPUI with the text repairs of the Okilum app, and nothing else of it.
fn application() -> gpui::Application {
    okilum_text_platform::application(Default::default(), |platform| {
        okilum_text_platform::shaper(platform, ".SystemUIFont")
    })
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{USAGE}");
        return;
    }
    if args.iter().any(|arg| arg == "--build-info") {
        println!("app: okilum-pdf");
        println!(
            "gpui-test-support: {}",
            if gpui_test_support() { "yes" } else { "no" }
        );
        println!(
            "okilum-pdf-test-support: {}",
            if okilum_pdf::TEST_SUPPORT {
                "yes"
            } else {
                "no"
            }
        );
        return;
    }

    let initial_paths = initial_paths(args);

    let _ = configure_library_location(LibraryLocation::new("okilum-pdf"));

    application().run(move |cx: &mut App| {
        install_app_menu(cx);
        let bounds = Bounds::centered(None, size(px(1366.), px(768.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(800.), px(520.))),
            kind: WindowKind::Normal,
            app_id: Some(APP_ID.into()),
            ..Default::default()
        };
        cx.open_window(options, move |window, cx| {
            window.set_window_title(APP_NAME);
            window.on_next_frame(|window, _| {
                log_first_frame(window);
            });
            cx.new(|cx| PdfAppView::new(initial_paths, window, cx))
        })
        .detach();
        cx.activate(true);
    });
}

fn initial_paths(args: Vec<OsString>) -> Vec<PathBuf> {
    args.into_iter()
        .filter(|arg| !arg.as_encoded_bytes().starts_with(b"-"))
        .map(PathBuf::from)
        // Keep the opened filename for sibling outputs and preserve the link
        // identity for tools whose writers reject replacing a symlink.
        .map(|path| std::path::absolute(&path).unwrap_or(path))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn quit_action_has_an_unscoped_shortcut(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            install_app_menu(cx);
            assert!(cx.is_action_available(&Quit), "Quit must dispatch globally");
            let keymap = cx.key_bindings();
            let keymap = keymap.borrow();
            let shortcut = gpui::Keystroke::parse(if cfg!(target_os = "macos") {
                "cmd-q"
            } else {
                "ctrl-q"
            })
            .unwrap();
            assert!(keymap.bindings_for_action(&Quit).any(|binding| {
                binding.predicate().is_none()
                    && binding.match_keystrokes(std::slice::from_ref(&shortcut)) == Some(false)
            }));
        });
    }

    #[test]
    fn bare_cli_filename_has_an_output_parent() {
        let name = "Report.pdf";
        let paths = super::initial_paths(vec![name.into()]);
        crate::tools::ToolId::ExtractImages
            .preview_output(&paths[0], Default::default())
            .unwrap();
        assert_eq!(paths, [std::env::current_dir().unwrap().join(name)]);
    }
}
