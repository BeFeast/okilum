//! reader_trash integration harness (#4121, epic #3241).

#![cfg(unix)]

#[path = "support/reader_temp.rs"]
mod reader_temp;

mod reader_trash {
    mod tests;
}
