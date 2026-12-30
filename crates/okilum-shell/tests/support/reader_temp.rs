//! Keep the fixture on disk through GPUI teardown, including deferred Reader writes.
use gpui::{Global, TestAppContext};
use std::path::PathBuf;

struct Directory(tempfile::TempDir);
impl Global for Directory {}

pub fn directory(cx: &mut TestAppContext) -> PathBuf {
    let directory = Directory(tempfile::tempdir().unwrap());
    let path = directory.0.path().to_owned();
    cx.update(|cx| cx.set_global(directory));
    path
}
