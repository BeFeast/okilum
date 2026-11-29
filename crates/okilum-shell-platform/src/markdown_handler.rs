//! Per-user Open With registration, owned by the Velopack install lifecycle.
//! Never set .md's default value or modify Explorer UserChoice.
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
const PROG_ID: &str = "BeFeast.Okilum.Markdown";

fn registry(args: &[&str]) {
    match Command::new("reg.exe")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW: also runs after every update.
        .status()
    {
        Ok(status) if status.success() => {}
        result => diagnostic_error!("Markdown handler registration: {result:?}"),
    }
}

pub fn install() {
    // Same commands as startup repair (#3318). The hook stays the install path.
    let Ok(executable) = std::env::current_exe() else {
        return;
    };
    okilum_core::markdown_registration::install(&executable);
}

pub fn uninstall() {
    registry(&[
        "delete",
        "HKCU\\Software\\Classes\\.md\\OpenWithProgids",
        "/v",
        PROG_ID,
        "/f",
    ]);
    registry(&[
        "delete",
        &format!("HKCU\\Software\\Classes\\{PROG_ID}"),
        "/f",
    ]);
}
