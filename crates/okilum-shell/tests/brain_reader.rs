//! BrainView + reader_open integration harness (#4004, epic #3241).
//!
//! Compiled as its own test binary against the `reader-test-support` library
//! instead of inside the app's unit-test harness. The module path keeps every
//! test name (`brain_reader_tests::…`) identical to its former in-app path for
//! the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test brain_reader`.
#![cfg(all(unix, feature = "brain"))]

mod brain_reader_tests {
    //! Reader-integration tests for `okilum-shell-brain` that exercise `reader_open`
    //! alongside `BrainView` (#3236, epic #3241).
    use gpui::TestAppContext;
    use okilum_shell::reader_open_missing_note_fixture as open_fixture;
    use okilum_shell_brain::brain::BrainView;
    use uuid::Uuid;

    #[gpui::test]
    fn reader_file_delivery_preserves_managed_dirty_recovery(cx: &mut TestAppContext) {
        let state = tempfile::tempdir().unwrap();
        cx.update(|cx| open_fixture::init(state.path(), cx));
        let root = std::env::temp_dir().join(format!("okilum-managed-open327-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("read.md");
        std::fs::write(&file, "# Read only\n").unwrap();
        cx.add_window_view(|window, cx| {
            let mut view = BrainView::new("127.0.0.1:1".parse().unwrap(), window, cx);
            view.test_assert_dirty_recovery_preserved_across(window, cx, |cx| {
                open_fixture::dispatch_urls(
                    vec![url::Url::from_file_path(&file).unwrap().into()],
                    cx,
                );
            });
            view
        });
        std::fs::remove_dir_all(root).unwrap();
    }
}
