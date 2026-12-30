//! Native launcher: preserve Cargo's arguments without cmd.exe re-parsing.
use std::{
    env,
    ffi::OsStr,
    process::{Command, ExitCode},
};

fn portable_shaders() -> bool {
    // This wrapper is used only for native Windows packaging. Cargo identifies
    // each target in the environment even when it passes rustc an argument file.
    env::var_os("CARGO_PKG_NAME").as_deref() == Some(OsStr::new("gpui_renderer_d3d11"))
        && env::var_os("CARGO_CRATE_NAME").as_deref() == Some(OsStr::new("gpui_renderer_d3d11"))
}

fn main() -> ExitCode {
    let mut arguments = env::args_os().skip(1);
    let Some(compiler) = arguments.next() else {
        eprintln!("windows-rustc: missing compiler");
        return ExitCode::FAILURE;
    };
    let mut command = Command::new(compiler);
    command.args(arguments);
    if portable_shaders() {
        command.env("CARGO_MANIFEST_DIR", "gpui-shaders");
    }
    match command.status() {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => {
            eprintln!("windows-rustc: compiler exited with {status}");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("windows-rustc: {error}");
            ExitCode::FAILURE
        }
    }
}
