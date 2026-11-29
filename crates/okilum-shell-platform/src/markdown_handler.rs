//! Per-user Open With registration, owned by the Velopack install lifecycle.
//! Never set .md's default value or modify Explorer UserChoice.
use std::os::windows::process::CommandExt;
use std::process::Command;
const PROG_ID: &str = "BeFeast.Okilum.Markdown";

fn registry(args: &[&str]) {
    match Command::new("reg.exe")
        .args(args)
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
    for args in okilum_core::markdown_registration::install_commands(&executable) {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        registry(&refs);
    }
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
