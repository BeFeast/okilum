//! Editor autosave and edit error integration harness (#4093, epic #3241).
//!
//! The Reader tests of autosave, recovery drafts and save conflicts (#1353,
//! #1376, #2404, #2405, #2803, #2805) and of edit and paste failure text
//! (#1602), compiled as their own test binary against the
//! `reader-test-support` library instead of inside the app's unit-test
//! harness. The module paths keep every test name
//! (`reader_editor::autosave_tests::…`, `reader_editor::edit_error_tests::…`)
//! identical to the former in-app paths for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_editor_autosave`.

use okilum_shell::editor_allocation_work::IntegrationAllocator;

#[global_allocator]
static INTEGRATION_ALLOCATOR: IntegrationAllocator = IntegrationAllocator;

mod reader_editor {
    mod autosave_tests;
    mod edit_error_tests;
}
