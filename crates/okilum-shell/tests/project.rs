//! Project Reader integration harness (#3981, #3985, #3988, epic #3241).
//!
//! The Project/Manager, Agent Skills and Manager panel GPUI Reader tests,
//! compiled as their own test binary against the `reader-test-support` library
//! instead of inside the app's unit-test harness. The module paths keep every
//! test name (`project::tests::…`, `project::agent_skills::tests::…` and
//! `project::panel_tests::…`) identical to their former in-app paths for the
//! shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test project`.
mod project {
    mod agent_skills {
        mod tests;
    }
    #[cfg(target_os = "linux")]
    mod performance {
        mod tests;
    }
    #[cfg(native_manager)]
    mod panel_tests;
    mod tests;
}
