//! Reader editor external edit integration harness (#4113, epic #3241).
#![cfg(any(unix, windows))]

mod reader_editor {
    mod external_edit {
        mod tests;
    }
}

#[path = "support/reader_temp.rs"]
mod reader_temp;
