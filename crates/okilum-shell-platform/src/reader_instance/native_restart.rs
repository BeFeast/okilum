//! Last step of a native update restart.
use super::stay_closed;
use gpui::App;
use std::{ffi::OsString, path::Path};

pub fn velopack(
    _cx: &mut App,
    _directory: &Path,
    args: Vec<OsString>,
    arm: impl FnOnce(Vec<OsString>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    arm(args).inspect(|()| stay_closed())
}

pub fn sparkle(
    _cx: &mut App,
    _directory: &Path,
    arm: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    arm().inspect(|()| stay_closed())
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn take(_directory: &Path) -> anyhow::Result<Vec<super::Request>> {
    Ok(Vec::new())
}
