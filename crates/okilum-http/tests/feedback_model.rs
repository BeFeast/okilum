//! Run the actual Feedback payload/transport tests without linking GPUI.
//! Rendering and diagnostic-file persistence remain shell/native acceptance.
//! Every HTTP request in this target uses an injected loopback mock endpoint.
#[macro_use]
#[path = "../../okilum-core/src/diagnostic_io.rs"]
mod diagnostic_io;

#[allow(dead_code)]
#[path = "../../okilum-shell-feedback/src/model.rs"]
mod model;

// The render-scale reading carried in feedback metadata (#3244).
#[allow(dead_code)]
#[path = "../../okilum-shell-feedback/src/render_snapshot.rs"]
mod ui_zoom_diagnostics;

#[allow(dead_code)]
#[path = "../../okilum-shell-feedback/src/identity.rs"]
mod identity;

// Use the production timing parser without linking the GPUI viewer crate.
#[path = "../../okilum-shell-viewers/src/reader_media/timing.rs"]
mod reader_media;

#[allow(dead_code)]
#[path = "../../okilum-shell-feedback/src/video.rs"]
mod video;

// Only the UI diagnostic sink and disabled Sprint mode are substituted. Payload,
// attachment reopening, endpoint policy and receipt validation are production code.
mod reader_diagnostics {
    pub fn network_failure(_operation: &str, _error: &anyhow::Error) {}
    pub fn feedback_delivery(_endpoint: &str) {}
}
#[allow(dead_code)]
mod sprint {
    pub fn enabled() -> bool {
        false
    }
    pub fn context() -> serde_json::Value {
        serde_json::json!({})
    }
    pub fn title() -> String {
        "isolated mock".into()
    }
}
