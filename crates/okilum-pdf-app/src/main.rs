#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

//! Okilum PDF standalone desktop app (#3378, epic #3369).

mod doc_worker;
mod jobs;
mod password;
mod tools;
mod view;

use gpui::{prelude::*, px, size, App, Bounds, Window, WindowBounds, WindowKind, WindowOptions};
use okilum_pdf::{configure_library_location, LibraryLocation};
use std::io::Write;
use std::path::PathBuf;
use view::PdfAppView;

pub const APP_NAME: &str = "Okilum PDF";
pub const APP_ID: &str = "com.befeast.okilum.pdf";

const USAGE: &str = "\
Okilum PDF — local-first PDF tool

Usage: okilum-pdf [OPTIONS] [FILE.pdf ...]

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
    let scale = f32::from(window.scale_factor()) as f64;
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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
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

    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1366.), px(768.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(800.), px(520.))),
            kind: WindowKind::Normal,
            app_id: Some(APP_ID.into()),
            ..Default::default()
        };
        let _ = cx.open_window(options, move |window, cx| {
            window.set_window_title(APP_NAME);
            window.on_next_frame(|window, _| {
                log_first_frame(window);
            });
            cx.new(|cx| PdfAppView::new(initial_paths, window, cx))
        });
        cx.activate(true);
    });
}

fn initial_paths(args: Vec<String>) -> Vec<PathBuf> {
    args.into_iter()
        .filter(|arg| !arg.starts_with('-'))
        .map(PathBuf::from)
        .map(|path| {
            path.canonicalize()
                .or_else(|_| std::path::absolute(&path))
                .unwrap_or(path)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn bare_cli_filename_has_an_output_parent() {
        let file = tempfile::Builder::new()
            .suffix(".pdf")
            .tempfile_in(".")
            .unwrap();
        let name = file.path().file_name().unwrap().to_str().unwrap();
        let paths = super::initial_paths(vec![name.into()]);
        crate::tools::ToolId::ExtractImages
            .preview_output(paths.first().map(|path| path.as_path()), Default::default())
            .unwrap();
        assert_eq!(paths, [file.path().canonicalize().unwrap()]);
    }
}
