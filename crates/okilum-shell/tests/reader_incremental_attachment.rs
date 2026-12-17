//! Attachment-index incremental tests (#4000, epic #3241). Separate binary so
//! `reader_editor::work`'s global allocator does not conflict with
//! `tests/reader_incremental/work.rs` (#4001).
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_incremental_attachment`.
#[cfg(unix)]
use okilum_shell::editor_allocation_work::IntegrationAllocator;

#[cfg(unix)]
#[global_allocator]
static INTEGRATION_ALLOCATOR: IntegrationAllocator = IntegrationAllocator;

#[cfg(unix)]
#[path = "reader_incremental/attachment_index_tests.rs"]
mod attachment_index_tests;
