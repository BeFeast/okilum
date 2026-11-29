//! Per-user Markdown Open With registration.
//! The Velopack hook calls [`install`]; startup repair issues the same commands
//! (#3318). Never sets `.md`'s default value or Explorer UserChoice.
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::Path;

pub const PROG_ID: &str = "BeFeast.Okilum.Markdown";

fn add(key: &str, value: &[&str], data: &str) -> Vec<String> {
    let mut args = vec!["add".to_owned(), key.to_owned()];
    args.extend(value.iter().map(|part| (*part).to_owned()));
    args.extend(["/t", "REG_SZ", "/d", data, "/f"].map(str::to_owned));
    args
}

/// `reg.exe` arguments that register Open With for `executable`.
pub fn install_commands(executable: &Path) -> Vec<Vec<String>> {
    let key = format!(r"HKCU\Software\Classes\{PROG_ID}");
    let command = format!("\"{}\" \"%1\"", executable.display());
    vec![
        add(&key, &["/ve"], "Markdown document"),
        add(&format!(r"{key}\shell\open\command"), &["/ve"], &command),
        add(
            r"HKCU\Software\Classes\.md\OpenWithProgids",
            &["/v", PROG_ID],
            "",
        ),
    ]
}

#[cfg(windows)]
fn registry(args: &[String]) {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    match std::process::Command::new("reg.exe")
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

/// Register Open With for `executable`.
#[cfg(windows)]
pub fn install(executable: &Path) {
    for args in install_commands(executable) {
        registry(&args);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_with_sets_only_the_okilum_progid_value() {
        let exe = Path::new(r"C:\Program Files\Okilum\current\okilum.exe");
        let commands = install_commands(exe);
        assert_eq!(commands.len(), 3);
        assert!(commands.iter().all(|command| command[0] == "add"));
        assert_eq!(commands[2][1], r"HKCU\Software\Classes\.md\OpenWithProgids");
        assert!(
            commands[2]
                .windows(2)
                .any(|pair| pair[0] == "/v" && pair[1] == PROG_ID),
            "the shared OpenWithProgids key gains one value; its default is untouched"
        );
        assert_eq!(
            commands[1][commands[1].len() - 2],
            format!("\"{}\" \"%1\"", exe.display())
        );
    }
}
