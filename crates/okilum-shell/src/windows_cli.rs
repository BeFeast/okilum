//! Console entry point packaged as current/cli/okilum.exe on Windows.

#[cfg(windows)]
use std::{ffi::OsString, path::Path};

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    match launch() {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("okilum: {error}");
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
    let args = vault_arguments(std::env::args_os().skip(1).collect());
    let print_and_exit = args
        .first()
        .is_some_and(|arg| arg == "--help" || arg == "-h" || arg == "--build-info");
    // Keep the caller's working directory so relative vault paths reach the GUI intact.
    let mut command = Command::new(current.join("okilum.exe"));
    command.args(args);
    if print_and_exit {
        // Use pipes explicitly: a GUI-subsystem child may have no console
        // handles. Forward the bytes even when this launcher is redirected.
        let output = command.output()?;
        let mut stdout = io::stdout().lock();
        stdout.write_all(&output.stdout)?;
        stdout.flush()?;
        io::stderr().write_all(&output.stderr)?;
        return Ok(output.status.code().unwrap_or(1));
    }
    // Release shell pipelines and the prompt while the GUI runs.
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(0)
}

#[cfg(windows)]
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

#[cfg(all(windows, test))]
mod tests {
    use super::*;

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
