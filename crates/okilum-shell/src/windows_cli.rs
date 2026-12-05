//! Console entry point packaged as current/cli/okilum.exe on Windows.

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
    let mut args = std::env::args_os().skip(1).peekable();
    let print_and_exit = args
        .peek()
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

#[cfg(not(windows))]
fn main() {}
