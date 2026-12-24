//! The command name in help and usage texts: `okilum-cored` in a source build,
//! `okilum cored` in the installed app. Also the only way to its stdout.

use std::fmt;
use std::io::{self, Write as _};
use std::sync::OnceLock;

/// How the running program is called, and what only it offers.
pub struct Program {
    pub name: &'static str,
    /// Appended to the top-level help.
    pub more_help: &'static str,
}

static PROGRAM: OnceLock<Program> = OnceLock::new();

impl Program {
    /// Call once, before the first command. The first call wins.
    pub fn select(self) {
        let _ = PROGRAM.set(self);
    }
}

pub(crate) fn name() -> &'static str {
    PROGRAM.get().map_or("okilum-cored", |program| program.name)
}

/// Writes to stdout at once. `println!` would panic when the reader has gone.
pub(crate) fn write(text: impl fmt::Display) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    write!(stdout, "{text}")?;
    stdout.flush()
}

/// A reader that closed the pipe wants no more output: that is no failure.
pub(crate) fn unless_closed(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

pub(crate) fn print(text: impl fmt::Display) -> io::Result<()> {
    unless_closed(write(text))
}

/// Prints `text` and returns `code`, or 1 when it cannot be written.
pub(crate) fn print_and_exit_with(text: impl fmt::Display, code: i32) -> i32 {
    match print(text) {
        Ok(()) => code,
        Err(error) => {
            eprintln!("cannot write the result: {error}");
            1
        }
    }
}

/// A help text written for `okilum-cored`, shown with the running program's name.
pub(crate) struct Usage {
    text: &'static str,
    top: bool,
}

impl Usage {
    pub(crate) const fn new(text: &'static str) -> Self {
        Self { text, top: false }
    }

    pub(crate) const fn top(text: &'static str) -> Self {
        Self { text, top: true }
    }
}

impl fmt::Display for Usage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text.replace("okilum-cored", name()))?;
        match PROGRAM.get() {
            Some(program) if self.top => f.write_str(program.more_help),
            _ => Ok(()),
        }
    }
}
