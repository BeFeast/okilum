//! Console entry point packaged as current/cli/okilum.exe on Windows.

#[cfg(any(windows, test))]
use std::{ffi::OsString, path::Path};

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    match launch() {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            // Best effort: a closed stderr pipe must not panic (#2787).
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr().lock(), "okilum: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(windows)]
fn launch() -> std::io::Result<i32> {
    use std::io::{self, Write};
    use std::process::{Command, Stdio};

    let launcher = std::env::current_exe()?;
    let current = launcher
        .parent()
        .and_then(std::path::Path::parent)
        .ok_or_else(|| io::Error::other("Cannot locate the installed Okilum executable"))?;
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // Keep the caller's working directory so relative vault paths reach the GUI intact.
    let mut command = Command::new(current.join("okilum.exe"));
    if is_headless(&args) && !opens_cored_path(&args, Path::new("")) {
        // Use pipes explicitly: a GUI-subsystem child may have no console
        // handles. Forward the bytes even when this launcher is redirected.
        // Copy while the child runs: `cored mcp` answers before its input ends.
        command.args(args).stdin(Stdio::inherit());
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn()?;
        let mut errors = child.stderr.take().expect("piped stderr");
        let errors = std::thread::spawn(move || io::copy(&mut errors, &mut io::stderr()));
        let mut output = child.stdout.take().expect("piped stdout");
        let mut stdout = io::stdout().lock();
        io::copy(&mut output, &mut stdout)?;
        stdout.flush()?;
        errors.join().expect("stderr copy")?;
        return Ok(child.wait()?.code().unwrap_or(1));
    }
    // The app validates general launch arguments. Release shell pipelines
    // and the prompt immediately for those invocations.
    command
        .args(vault_arguments(args))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(0)
}

#[cfg(any(windows, test))]
fn is_headless(args: &[OsString]) -> bool {
    // Keep this list aligned with the Windows early commands and
    // standalone CLI options in okilum_shell::run. Sync and SSH askpass
    // enter through Unix-only handlers.
    match args.first().and_then(|arg| arg.to_str()) {
        Some(
            "-h"
            | "--help"
            | "--build-info"
            | "--uninstall-data"
            | "service-path"
            | "t3-sign-in"
            | "cored"
            | "--internal-windows-exact-clipboard-read"
            | "--internal-windows-note-clipboard-read"
            | "--internal-windows-note-flavor-read"
            | "--veloapp-install"
            | "--veloapp-updated"
            | "--veloapp-obsolete"
            | "--veloapp-uninstall",
        ) => true,
        Some("probe") => matches!(
            args.get(1).and_then(|arg| arg.to_str()),
            Some("vault" | "search" | "-h" | "--help")
        ),
        _ => false,
    }
}

/// A sole `cored` naming a file or folder opens it, as `okilum_cored::app_call`.
#[cfg(any(windows, test))]
fn opens_cored_path(args: &[OsString], folder: &Path) -> bool {
    matches!(args, [name] if name == "cored") && folder.join("cored").exists()
}

#[cfg(any(windows, test))]
fn vault_arguments(mut args: Vec<OsString>) -> Vec<OsString> {
    if let [path] = args.as_slice() {
        if !path.to_string_lossy().starts_with('-') && Path::new(path).is_dir() {
            // Bare folders normally open in Folder View until they become
            // known vaults. The terminal command opens them explicitly as vaults.
            args.insert(0, "--vault".into());
        }
    }
    args
}

#[cfg(not(windows))]
fn main() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_windows_headless_commands_and_leaves_vault_launches_detached() {
        for args in [
            &["--help"][..],
            &["-h"],
            &["--build-info"],
            &["--uninstall-data", "--yes"],
            &["probe", "vault", "."],
            &["probe", "search", ".", "golden pears"],
            &["probe", "-h"],
            &["probe", "--help"],
            &["service-path", ".", "project"],
            &["t3-sign-in", "--help"],
            &["cored", "read", "Note.md"],
            &["cored", "mcp", "--vault", "."],
            &["--internal-windows-exact-clipboard-read"],
            &["--internal-windows-note-clipboard-read"],
            &["--internal-windows-note-flavor-read", "42", "text"],
            &["--veloapp-install", "0.1.0"],
            &["--veloapp-updated", "0.1.0"],
            &["--veloapp-obsolete", "0.1.0"],
            &["--veloapp-uninstall", "0.1.0"],
        ] {
            assert!(
                is_headless(&args.iter().copied().map(OsString::from).collect::<Vec<_>>()),
                "{args:?}"
            );
        }
        for args in [
            &[][..],
            &["."],
            &["probe"],
            &["probe", "."],
            &["--", "probe", "vault", "."],
            &["--vault", "."],
            &["--vault", "--help"],
            &["--", "service-path"],
            &["--", "cored"],
            &["--new-draft"],
        ] {
            assert!(
                !is_headless(&args.iter().copied().map(OsString::from).collect::<Vec<_>>()),
                "{args:?}"
            );
        }
    }

    #[test]
    fn a_sole_cored_that_exists_is_a_path() {
        let folder = std::env::temp_dir().join(format!("okilum-cli-{}", std::process::id()));
        let sole = [OsString::from("cored")];
        assert!(!opens_cored_path(&sole, &folder));
        std::fs::create_dir_all(folder.join("cored")).unwrap();
        let found = opens_cored_path(&sole, &folder);
        let command = opens_cored_path(&["cored".into(), "mcp".into()], &folder);
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(found && !command);
    }

    #[test]
    fn positional_folder_opens_as_a_vault() {
        assert_eq!(vault_arguments(vec![".".into()]), ["--vault", "."]);
        let cwd = std::env::current_dir().unwrap().into_os_string();
        assert_eq!(
            vault_arguments(vec![cwd.clone()]),
            vec![OsString::from("--vault"), cwd]
        );
    }

    #[test]
    fn other_arguments_are_forwarded_as_given() {
        for args in [
            vec!["--help".into()],
            vec!["--vault".into(), ".".into()],
            vec![std::env::current_exe().unwrap().into_os_string()],
        ] {
            assert_eq!(vault_arguments(args.clone()), args);
        }
    }
}
