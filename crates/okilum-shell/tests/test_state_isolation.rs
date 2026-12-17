//! Write-authority test state isolation harness (#4004, epic #3241).
//!
//! Compiled as its own test binary against the `reader-test-support` library
//! instead of inside the app's unit-test harness. The module path keeps every
//! test name (`test_state_isolation_tests::…`) identical to its former in-app
//! path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test test_state_isolation`.

mod test_state_isolation_tests {
    //! Unit tests of this binary never touch the real per-user writer state (#3271).

    #[test]
    fn shell_tests_use_a_private_writer_state_and_temp_directory() {
        assert!(okilum_write_authority::test_isolation::active());
        let root = okilum_write_authority::test_isolation::root().unwrap();
        assert!(okilum_write_authority::account_directory()
            .unwrap()
            .starts_with(&root));
        assert!(std::env::temp_dir().starts_with(&root));
    }
}
