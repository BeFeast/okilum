//! Archive viewer Reader integration harness (#4047, epic #3241).
//!
//! The Reader tests of the archive viewer (`zip`, `tar.gz`, compact entry bar,
//! split resize, header Find, keyboard selection/copy), compiled as their own
//! test binary against the `reader-test-support` library instead of inside the
//! app's unit-test harness. The module path keeps every test name
//! (`reader_archive::tests::…`) identical to its former in-app path for the
//! shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_archive`.
mod reader_archive {
    mod tests;
}
