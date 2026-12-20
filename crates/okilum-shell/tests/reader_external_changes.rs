//! reader_external_changes integration harness (#4125, epic #3241).

//! Files created, renamed and deleted outside Okilum reach a Reader that is
//! already running, in the same session and without a restart (#1314).
//!
//! The Reader drains its watcher from a 250 ms timer (`poll_vault`). These tests
//! drive that timer, not `poll_vault` directly: a first session that never
//! polled would pass a test that calls the poll by hand.

#![cfg(any(unix, windows))]

#[path = "support/reader_temp.rs"]
mod reader_temp;

mod reader_external_changes {
    mod tests;
}
