//! Large code operation Reader integration harness (#3982, epic #3241).
//!
//! The #2804 multi-MB code operation and editor allocation GPUI Reader tests,
//! compiled as their own test binary against the `reader-test-support` library
//! instead of inside the app's unit-test harness. The module path keeps every
//! test name (`reader_editor::code_operations::large_tests::…`) identical to
//! its former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_editor_code_operations_large`.

use okilum_shell::editor_allocation_work::IntegrationAllocator;

#[global_allocator]
static INTEGRATION_ALLOCATOR: IntegrationAllocator = IntegrationAllocator;

mod work {
    pub use okilum_shell::editor_allocation_work::*;
}

mod reader_editor {
    mod code_operations {
        mod large_tests;
    }
}
