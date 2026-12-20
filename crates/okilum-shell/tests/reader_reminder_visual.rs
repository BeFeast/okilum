//! Reader reminder visual integration harness (#4113, epic #3241).
#![cfg(any(unix, windows))]

mod reader_reminder {
    mod visual_tests;
}

#[path = "support/reader_temp.rs"]
mod reader_temp;
