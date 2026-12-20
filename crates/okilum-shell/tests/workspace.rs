//! workspace integration harness (#4110, epic #3241).

#![cfg(all(unix, feature = "brain"))]

#[path = "support/reader_temp.rs"]
mod reader_temp;

mod workspace {
    mod tests;
}
