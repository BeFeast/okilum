//! The okilum-shell Reader integration harness (#4016, epic #3241).
//!
//! One test binary against the `reader-test-support` library for every suite
//! moved out of the app's unit-test harness. Each suite used to be its own
//! `[[test]]` target; every such binary links the whole shell (~1.2 GB with
//! debug info), and about 115 of them filled the GitHub runner disk (#4016).
//!
//! Module paths keep every test name identical to its former in-app path
//! (`reader_open::entry_tests::…`), so name filters select a suite:
//! `cargo test -p okilum-shell --features reader-test-support --test reader reader_open::`.
//!
//! A new moved suite adds its modules here; it does not get a new `[[test]]`
//! target. Only a suite that needs a different global allocator or other
//! process-wide setup gets its own binary (`tests/reader_incremental.rs`).

// The editor allocation meter, as the app's unit-test harness installs it
// (`reader_editor::work`): it counts only scoped allocations on the measuring
// thread, so suites that do not measure are unaffected.
use okilum_shell::editor_allocation_work::IntegrationAllocator;

#[global_allocator]
static INTEGRATION_ALLOCATOR: IntegrationAllocator = IntegrationAllocator;

#[path = "action_inventory/tests.rs"]
mod action_inventory_tests;

#[path = "agent_publication/tests.rs"]
mod agent_publication_tests;

mod app_footprint {
    mod tests;
}

#[cfg(unix)]
#[path = "reader_incremental/attachment_index_tests.rs"]
mod attachment_index_tests;

#[cfg(all(unix, feature = "brain"))]
#[path = "brain_reader/tests.rs"]
mod brain_reader_tests;

#[path = "brand_reader_style/tests.rs"]
mod brand_reader_style_tests;

mod desktop_app_menu {
    mod tests;
}

#[path = "document_link_landing/tests.rs"]
mod document_link_landing_tests;

#[path = "support/file_viewer.rs"]
#[allow(dead_code)]
mod file_viewer;

#[path = "issue2821/tests.rs"]
mod issue2821_tests;

#[path = "issue2825_stack/tests.rs"]
mod issue2825_stack_tests;

#[path = "issue2957_focus_kept/tests.rs"]
mod issue2957_focus_kept_tests;

#[path = "issue2957/tests.rs"]
mod issue2957_tests;

mod now_focus {
    mod tests;
}

mod prepared_links {
    mod tests;
}

mod project {
    mod agent_rules {
        mod tests;
    }
    mod agent_skills {
        mod tests;
    }
    #[cfg(native_manager)]
    mod links {
        mod tests;
    }
    #[cfg(native_manager)]
    mod panel_tests;
    mod performance {
        #[cfg(target_os = "linux")]
        mod tests;
    }
    mod tests;
}

mod project_terminal {
    mod tests;
}

mod quick_open {
    mod tests;
}

#[path = "reader_agent_imports/tests.rs"]
mod reader_agent_imports_tests;

#[path = "reader_agent_language/tests.rs"]
mod reader_agent_language_tests;

mod reader_archive {
    mod tests;
}

mod reader_batch {
    mod tests;
}

mod reader_capture {
    mod mounted_tests;
}

mod reader_code_file {
    mod find_review_tests;
    mod find_tests;
    mod loading_tests;
    mod native_tests;
    mod review_tests;
    mod schema_tests;
    mod support;
    mod view_tests;
}

mod reader_confirm {
    mod tests;
}

mod reader_context_menu {
    mod tests;
}

mod reader_create {
    mod tests;
}

mod reader_daily_notes {
    #[cfg(unix)]
    mod tests;
}

mod reader_deep_link {
    mod tests;
}

mod reader_agent_proposals {
    mod tests;
}

mod reader_deleted_note {
    mod close_tests;
    mod tests;
}

mod reader_delimited {
    mod toolbar_tests;
}

mod reader_diagnostics {
    mod tests;
}

mod reader_document_menu {
    mod reveal_tests;
    mod tests;
}

mod reader_editor {
    mod autosave_tests;
    mod code_comforts {
        mod tests;
    }
    mod code_operations {
        mod file_chrome {
            mod tests;
        }
        mod large_tests;
        mod registry_tests;
        #[cfg(target_os = "linux")]
        mod row_layout_tests;
        mod tests;
    }
    mod context_menu {
        mod tests;
    }
    mod edit_error_tests;
    mod external_edit {
        #[cfg(any(unix, windows))]
        mod tests;
    }
    mod format {
        mod key_tests;
    }
    mod ime_guard {
        mod tests;
    }
    mod link_complete {
        mod tests;
    }
    mod lists {
        mod key_tests;
    }
    mod live_preview {
        mod caret_in_view_tests;
        mod code_indent_tests;
        mod gutter_tests;
        mod heading_jump_tests;
        #[cfg(target_os = "linux")]
        mod hebrew_block_tests;
        #[cfg(target_os = "linux")]
        mod hebrew_code_tests;
        #[cfg(target_os = "linux")]
        mod hebrew_code_wrap_tests;
        #[cfg(target_os = "linux")]
        mod hebrew_ligature_tests;
        #[cfg(target_os = "linux")]
        mod hebrew_select_tests;
        #[cfg(target_os = "linux")]
        mod hebrew_wrap_tests;
        mod line_number_tests;
        mod panel_click_tests;
        mod scroll_frame_tests;
        mod style_overlap_tests;
        mod tests;
        mod typing_cost_tests;
        mod undo_replace_tests;
    }
    mod mode_navigation_tests;
    mod note_open_mode_tests;
    mod open_note_sync {
        mod tests;
    }
    mod paste_jobs {
        mod attachment_refresh_tests;
        mod reader_drop_tests;
    }
    mod spelling {
        mod tests;
    }
    mod tables {
        mod idle {
            mod tests;
        }
    }
    mod writing_modes {
        mod tests;
    }
}

mod reader_encoding {
    mod tests;
}

mod reader_external_changes {
    #[cfg(any(unix, windows))]
    mod tests;
}

mod reader_feedback {
    mod recovery_mounted_tests;
    mod report_id_tests;
    mod ui_tests;
}

mod reader_file_outline {
    mod contents_tests;
    mod panel_tests;
}

mod reader_files {
    mod live {
        mod native_tests;
    }
    mod single_folder_watch {
        mod tests;
    }
    mod tests;
}

mod reader_find_field {
    mod tests;
}

mod reader_har {
    mod tests;
}

mod reader_hover {
    #[cfg(target_os = "linux")]
    mod hebrew_label_tests;
    mod tests;
}

mod reader_image_actions {
    mod metadata {
        #[cfg(any(unix, windows))]
        mod tests;
    }
    mod save {
        mod tests;
    }
    mod source_hover {
        mod tests;
    }
    mod tests;
}

mod reader_instance {
    mod tests;
}

mod reader_keymap {
    mod tests;
}

mod reader_layout {
    mod tests;
}

mod reader_loading {
    mod failure_line_tests;
    mod quick_view_tests;
    mod tests;
}

mod reader_log {
    mod tests;
    mod virtual_sources {
        mod tests;
    }
}

#[path = "reader_markdown_conformance/tests.rs"]
mod reader_markdown_conformance_tests;

mod reader_move {
    #[cfg(any(unix, windows))]
    mod tests;
}

mod reader_move_picker {
    #[cfg(any(unix, windows))]
    mod tests;
}

mod reader_navigation {
    mod tests;
}

#[path = "reader_obsidian_reader/tests.rs"]
mod reader_obsidian_reader_tests;

mod reader_open {
    mod destination_tests;
    mod entry_tests;
    mod missing_note {
        mod tests;
    }
    mod tests;
}

mod reader_outline {
    mod tests;
}

mod reader_pane {
    #[cfg(any(unix, windows))]
    mod move_tests;
    mod tests;
    #[cfg(unix)]
    mod trash_tests;
}

mod reader_pin_row {
    mod tests;
}

mod reader_project_create {
    mod tests;
}

mod reader_project_navigation {
    mod icon_save_tests;
    #[cfg(target_os = "linux")]
    mod libc_boundary;
    mod local_reader_without_t3_tests;
    mod workspace_tests;
}

mod reader_read_menu {
    mod rich_tests;
}

mod reader_recent {
    mod gallery {
        mod mounted_tests;
    }
    mod tests;
}

mod reader_reminder {
    #[cfg(unix)]
    mod selected_tests;
    #[cfg(any(unix, windows))]
    mod visual_tests;
}

mod reader_reminder_notify {
    #[cfg(any(unix, windows))]
    mod tests;
}

mod reader_replay {
    mod tests;
}

#[path = "reader_scroll_geometry/tests.rs"]
mod reader_scroll_geometry_tests;

#[path = "reader_scroll_key/tests.rs"]
mod reader_scroll_key_tests;

mod reader_service_storage {
    mod tests;
}

mod reader_settings {
    mod tests;
}

mod reader_settings_sync {
    #[cfg(unix)]
    #[path = "reader_tests.rs"]
    mod tests;
}

mod reader_shortcuts {
    mod collisions;
    mod tests;
}

#[path = "reader_spellcheck/tests.rs"]
mod reader_spellcheck;

mod reader_split {
    mod pointer_gesture_tests;
}

mod reader_startup {
    mod tests;
}

mod reader_stignore {
    mod tests;
}

mod reader_table_copy {
    mod tests;
}

mod reader_tasks {
    #[cfg(unix)]
    mod snooze_tests;
    #[cfg(unix)]
    mod tests;
}

#[path = "support/reader_temp.rs"]
#[allow(dead_code)]
mod reader_temp;

mod reader_text_zoom {
    mod tests;
}

mod reader_timeline {
    #[cfg(unix)]
    mod tests;
}

mod reader_title_nav {
    mod tests;
}

mod reader_toast {
    mod tests;
}

mod reader_trash {
    #[cfg(unix)]
    mod tests;
}

mod reader_tree {
    mod tests;
}

mod reader_tree_breadcrumbs {
    mod compact_tests;
    mod tests;
}

mod theme_picker {
    mod tests;
}

mod version_info {
    mod tests;
}

mod reader_tree_follow {
    mod tests;
}

mod reader_tree_preview {
    mod keyboard_tests;
    mod quick_look_tests;
    mod tests;
}

mod reader_typed_view {
    mod tests;
}

mod reader_ui_state {
    mod tests;
}

mod reader_untitled {
    mod tests;
}

mod reader_vaults {
    mod tests;
}

mod reader_view_query {
    mod actions {
        #[cfg(unix)]
        mod tests;
    }
    mod set {
        #[cfg(unix)]
        mod tests;
    }
    mod place {
        mod tests;
    }
    mod queue_edit {
        mod tests;
    }
}

mod reader_viewer_chrome {
    mod tests;
}

#[path = "reader_viewer/tests.rs"]
mod reader_viewer_tests;

mod reader_workbench {
    mod start_tests;
    mod tests;
}

#[path = "test_state_isolation/tests.rs"]
mod test_state_isolation_tests;

#[path = "windows_note_clipboard_reader/tests.rs"]
mod windows_note_clipboard_reader_tests;

/// `crate::work` of the allocation tests: the meter installed below.
mod work {
    pub use okilum_shell::editor_allocation_work::*;
}

mod workspace {
    #[cfg(all(unix, feature = "brain"))]
    mod tests;
}
