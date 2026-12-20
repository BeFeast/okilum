//! Paste jobs and Reader file/data drop integration harness (#4086, epic #3241).
//!
//! Compiled as its own test binary against the `reader-test-support` library
//! instead of inside the app's unit-test harness. The module paths keep every
//! test name (`reader_editor::paste_jobs::attachment_refresh_tests::…` and
//! `reader_editor::paste_jobs::reader_drop_tests::…`) identical to their former
//! in-app paths for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_editor_paste_jobs`.

mod reader_editor {
    mod paste_jobs {
        mod attachment_refresh_tests;
        mod reader_drop_tests;
    }
}
