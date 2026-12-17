//! Project Reader integration harness (#3981, #3985, epic #3241).
//!
//! The Project/Manager and Agent Skills GPUI Reader tests, compiled as their
//! own test binary against the `reader-test-support` library instead of inside
//! the app's unit-test harness. The module paths keep every test name
//! (`project::tests::…` and `project::agent_skills::tests::…`) identical to
//! their former in-app paths for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test project`.
mod project {
    mod agent_skills {
        mod tests;
    }
    mod tests;
}
