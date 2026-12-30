//! Test-only libc boundary (#1521): every outbound socket, name lookup and
//! process spawn of a process goes through `connect`, `getaddrinfo`,
//! `posix_spawn`/`posix_spawnp` or `fork`, whichever crate opens it
//! (reqwest/hyper/mio for MCP and the T3 session over HTTP, tungstenite and
//! std sockets for T3 streams, std `Command` for helper processes).
//!
//! The interposers are not linked into any test binary: `SHIM` is compiled
//! at test time with the system C compiler into a shared object that only
//! the re-executed child of `local_reader_flows_open_no_socket_lookup_or_process`
//! loads, through `LD_PRELOAD`. Each forwards to libc unchanged and appends
//! one line per call to the file named by `EVENTS`. Moved from
//! `okilum-shell/src/reader_project_navigation.rs` unchanged (#4008).
use std::path::{Path, PathBuf};

/// The file the preloaded shim appends its events to.
pub(super) const EVENTS: &str = "OKILUM_1521_LIBC_EVENTS";

const SHIM: &str = include_str!("libc_boundary.c");

/// Compiles the shim into `directory`. A missing C compiler fails the
/// test: without the shim, an empty event list would prove nothing.
pub(super) fn build(directory: &Path) -> PathBuf {
    let source = directory.join("okilum-1521-shim.c");
    let shim = directory.join("okilum-1521-shim.so");
    std::fs::write(&source, SHIM).unwrap();
    let compiler = std::env::var_os("CC").unwrap_or_else(|| "cc".into());
    let output = std::process::Command::new(&compiler)
        .args(["-shared", "-fPIC", "-O1", "-Wall", "-Werror", "-o"])
        .arg(&shim)
        .arg(&source)
        .arg("-ldl")
        .output()
        .unwrap_or_else(|error| panic!("cannot run the C compiler {compiler:?}: {error}"));
    assert!(
        output.status.success(),
        "the libc boundary shim does not compile\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    shim
}

fn path() -> PathBuf {
    std::env::var_os(EVENTS)
        .expect("the child runs with the libc boundary shim")
        .into()
}

/// Forgets what the child did before the flows under test.
pub(super) fn arm() {
    std::fs::write(path(), "").unwrap();
}

/// What the child attempted since `arm`, failed attempts included.
pub(super) fn events() -> Vec<String> {
    std::fs::read_to_string(path())
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

pub(super) fn spawns() -> usize {
    events()
        .iter()
        .filter(|event| event.starts_with("posix_spawn") || event.as_str() == "fork")
        .count()
}
