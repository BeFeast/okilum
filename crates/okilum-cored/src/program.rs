//! The command name in help and usage texts: `okilum-cored` in a source build,
//! `okilum cored` in the installed app.

use std::fmt;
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
