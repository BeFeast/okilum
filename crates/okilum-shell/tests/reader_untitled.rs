//! Untitled draft Reader integration harness (#4008, epic #3241).
//!
//! The Reader tests of untitled drafts (#1528, #3474, #3458): typing into a
//! draft, surviving a kill, Recent, Save beside the source, Change type and
//! single-file New note, compiled as their own test binary against the
//! `reader-test-support` library instead of inside the app's unit-test
//! harness. The module path keeps every test name (`reader_untitled::tests::…`)
//! identical to its former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_untitled`.
mod reader_untitled {
    mod tests;
}
