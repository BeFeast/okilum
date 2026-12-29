//! Feedback below the okilum app crate (epic #3241): the payload, attachment
//! and bounded transport model, the installation identity and saved drafts
//! (#1575), and the local report export (#3803). Never links GPUI; the form
//! stays in okilum-shell's `reader_feedback`.
#[cfg(test)]
#[macro_use]
#[path = "../../okilum-core/src/diagnostic_io.rs"]
mod diagnostic_io;

mod export;
pub mod hooks;
pub mod identity;
pub mod images;
pub mod live_logs;
pub mod model;
pub mod sprint_bundle;
pub mod video;

pub use image;

/// The render-scale reading carried in feedback metadata (#3244).
#[path = "render_snapshot.rs"]
pub mod ui_zoom_diagnostics;

// The viewer's production timing parser, without linking the GPUI viewer
// crate (okilum-http's feedback_model test target includes it the same way).
#[path = "../../okilum-shell-viewers/src/reader_media/timing.rs"]
mod reader_media;

use hooks::{reader_diagnostics, sprint};

pub use export::{
    diagnostics_json, ensure_feedback_root, export_note, feedback_root, report_markdown,
    verify_attachment_path, verify_attachment_paths, write_bundle, write_verify_manifest,
    BundleInput, ExportResult,
};

#[cfg(test)]
mod tests;
