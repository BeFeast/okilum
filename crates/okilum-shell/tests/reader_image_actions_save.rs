//! Image Save As Reader integration harness (#3999, epic #3241).
//!
//! The Reader tests of image context-menu Copy address, Save As original bytes,
//! cancel/conflict preservation, stale picker/prepared discard, and remote
//! identity policy, compiled as their own test binary against the
//! `reader-test-support` library instead of inside the app's unit-test
//! harness. The module path keeps every test name
//! (`reader_image_actions::save::tests::…`) identical to its former in-app
//! path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_image_actions_save`.
mod reader_image_actions {
    mod save {
        mod tests;
    }
}
