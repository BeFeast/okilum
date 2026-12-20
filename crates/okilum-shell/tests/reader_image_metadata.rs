//! Reader image metadata integration harness (#4113, epic #3241).
#![cfg(any(unix, windows))]

mod reader_image_actions {
    mod metadata {
        mod tests;
    }
}

#[path = "support/reader_temp.rs"]
mod reader_temp;
