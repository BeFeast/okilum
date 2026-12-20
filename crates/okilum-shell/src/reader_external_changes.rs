//! First-session fixture for the external change integration tests (#4125).
#![cfg(all(feature = "reader-test-support", not(test)))]

use crate::reader_loading::fixture::{open_reader, Opts, Reader};
use gpui::{TestAppContext, VisualTestContext};
use std::path::Path;

pub fn open_first_session<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
    cache: &Path,
) -> (Reader, &'a mut VisualTestContext) {
    let (reader, visual) = open_reader(
        cx,
        Opts {
            vault: Some(root.to_path_buf()),
            note: Some("Start.md".into()),
            index_dir: Some(cache.to_path_buf()),
            ..Default::default()
        },
    );
    visual.run_until_parked();
    (reader, visual)
}
