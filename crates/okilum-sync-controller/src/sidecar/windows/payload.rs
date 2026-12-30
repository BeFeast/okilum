//! Pin executable sections independently of the Authenticode certificate table.
//! Re-signing the exact upstream v2.1.6 PE cannot substitute another signed app.
//! The pins live in `windows_transition`: after a runtime bump the outgoing
//! body stays listed for one transition, so a retained runtime still verifies
//! through its receipt until helper refresh has stopped the old task (#3317).
use super::{
    super::supervisor::ipc::windows_discovery::ImagePolicy, signature::AuthenticodePolicy,
};
use crate::sidecar::windows_transition::{
    pinned_runtime, smallest_runtime_body, MAX_RUNTIME_BYTES, RUNTIME_PINS,
};
use anyhow::{ensure, Result};
use std::{fs::OpenOptions, io::Read, os::windows::fs::OpenOptionsExt, path::Path};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
pub const ARCHIVE_HASH: &str = "589098269cabb9a5a1703a934305b4153609d7623e978e1c94f0f49d77ae5e9f";
pub const UPSTREAM_HASH: &str = "e33d934db704c9a3c7c46488d34ba655d676ac17234f01f3025740ffa4655dae";

pub fn verify(path: &Path, policy: &AuthenticodePolicy) -> Result<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    okilum_write_authority::filesystem_identity::from_file(&file)?;
    ensure!(
        (smallest_runtime_body(RUNTIME_PINS) as u64..=MAX_RUNTIME_BYTES as u64)
            .contains(&file.metadata()?.len()),
        "unsupported Windows Sync payload size"
    );
    policy.verify_image(path)?;
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_RUNTIME_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(pinned_runtime(bytes, RUNTIME_PINS)?.1)
}
