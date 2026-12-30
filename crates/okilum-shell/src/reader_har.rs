//! Reader glue for the HAR viewer (#2836, #3238). Its Reader-hosted tests
//! run from `tests/reader.rs` (`reader_har`) (#3977, epic #3241).
use super::*;
pub(crate) use okilum_shell_viewers::reader_har::bind_keys;
pub(crate) use okilum_shell_viewers::reader_har::*;

/// Entry points for the HAR viewer integration harness (#3977, epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

impl Reader {
    /// Switches the open HAR file between its request list and the JSON
    /// viewer. The JSON viewer is the ordinary code preview, so Find, Copy,
    /// folding and its own views work as for any JSON file.
    pub(crate) fn show_har_source(
        &mut self,
        source: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(preview) = self.pane.file_preview.as_mut() else {
            return;
        };
        let Some(har) = preview.har.clone() else {
            return;
        };
        if source == preview.code.is_some() {
            return;
        }
        preview.code = if source {
            Some(har.update(cx, |har, cx| har.source_view(window, cx)))
        } else {
            None
        };
        self.focus_handle.focus(window, cx);
        cx.notify();
    }
}
