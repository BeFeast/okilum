//! Shared shell components below the okilum app crate (epic #3241): brand and
//! themes, offline Help sheets, reading history, recent vaults, the Projects
//! picker and its dialogs. Nothing here knows the Reader; the app crate
//! (`okilum-shell`, binary `okilum`) builds on it.
//!
//! Module names match their former paths in the app crate, so test names stay
//! the same (`reader_history::tests::…`). New code that does not need `Reader`
//! belongs in a kit (or feature) crate, not in `crates/okilum-shell/src`.
#[macro_use]
#[path = "../../okilum-core/src/diagnostic_io.rs"]
mod diagnostic_io;

pub mod actions;
pub mod agent_write_settings;
pub mod appearance;
pub mod appearance_settings;
pub mod attachment_settings;
pub mod brand;
pub mod clock;
pub mod code_operation_status;
pub mod code_view;
pub mod command_menu;
pub mod count_label;
pub mod draft_storage;
pub mod draft_title;
pub mod draft_types;
pub mod feedback_images;
pub mod feedback_live_logs;
pub mod file_glyph;
pub mod font_role;
pub mod headless_probe;
pub mod layout_search;
pub mod local_copy_dialog;
pub mod lucide;
#[cfg(target_os = "macos")]
pub mod macos_cli;
pub mod new_project_dialog;
pub mod note_paste_settings;
pub mod now_feed;
pub mod now_feed_navigation;
pub mod now_feed_widgets;
pub mod now_ideas;
pub mod now_waiting;
pub mod now_waiting_ui;
pub mod open_prompts;
pub mod platform_labels;
pub mod project_avatar;
pub mod project_icon_dialog;
pub mod projects_picker;
pub mod quick_open;
pub mod quick_open_agent_files_ui;
pub mod quick_open_model;
pub mod quick_open_palette_rows_ui;
pub mod quick_open_results_ui;
pub mod quit_watchdog;
pub mod reader_actions;
pub mod reader_agent_edit_queue;
pub mod reader_agent_search;
pub mod reader_agents_offer;
pub mod reader_archive_vault;
pub mod reader_areas_ui;
pub mod reader_chrome;
pub mod reader_create;
pub mod reader_daily_notes;
pub mod reader_deep_link;
pub mod reader_deleted_note;
pub mod reader_diagnostics;
pub mod reader_document_menu;
pub mod reader_features;
pub mod reader_file_selection;
pub mod reader_help_assets;
pub mod reader_history;
pub mod reader_hover;
pub mod reader_image_actions;
pub mod reader_inbox_action_buttons_ui;
pub mod reader_inbox_actions_ui;
pub mod reader_layout;
#[cfg(any(unix, windows))]
pub mod reader_move;
pub mod reader_navigation;
pub mod reader_offers_ui;
pub mod reader_open;
pub mod reader_open_drafts;
pub mod reader_open_drafts_ui;
pub mod reader_open_windows;
pub mod reader_panel_resize;
pub mod reader_perf_probe;
pub mod reader_project_navigation;
pub mod reader_project_sections_ui;
pub mod reader_projects_help;
pub mod reader_reading_controls;
pub mod reader_recent;
pub mod reader_recent_clear;
pub mod reader_recent_order;
pub mod reader_recent_selection;
pub mod reader_recent_vaults;
pub mod reader_recovery_rows;
pub mod reader_reminder;
pub mod reader_reminder_notify;
pub mod reader_right_panel;
pub mod reader_service_storage;
pub mod reader_session;
pub mod reader_settings;
pub mod reader_settings_body_ui;
pub mod reader_settings_ui;
pub mod reader_settings_updates_ui;
pub mod reader_settings_vaults;
pub mod reader_shortcuts;
pub mod reader_side_panel;
pub mod reader_sidebar;
pub mod reader_sidebar_header_ui;
pub mod reader_sidebar_shell_ui;
pub mod reader_startup;
pub mod reader_startup_saved_target;
pub mod reader_stignore_ui;
pub mod reader_sync_help;
pub mod reader_sync_offer_ui;
pub mod reader_task_actions;
pub mod reader_template_settings;
pub mod reader_text_zoom;
pub mod reader_timeline;
pub mod reader_timeline_ui;
pub mod reader_toast;
pub mod reader_tree;
pub mod reader_tree_breadcrumbs;
pub mod reader_tree_header_toolbar_ui;
pub mod reader_ui_state;
pub mod reader_vault_color_settings;
pub mod reader_viewer_chrome;
pub mod reader_welcome;
pub mod reader_window_chrome;
pub mod reading_density;
pub mod recent_gallery_ui;
pub mod recent_hover;
pub mod recent_switcher_ui;
pub mod restart_refusal;
pub mod search_label;
pub mod tree_typeahead;
// #2755/#2770: the Settings window caption and its macOS drag workaround.
pub mod edit_editor_spelling;
pub mod settings_caption;
pub mod settings_row;
pub mod settings_search;
pub mod shortcut_conflicts;
pub mod spellcheck_service;
pub mod spelling_settings;
// #4244: why a vault or file did not load, cause first.
pub mod load_failure;
// #4232: one notice for every state file a full or read-only disk refuses.
pub mod storage_failure;
pub mod theme_picker;
pub mod theme_picker_card;
pub mod ui_zoom;
pub mod ui_zoom_diagnostics;
pub mod vault_name;
pub mod vault_preference_storage;
pub mod vault_switcher;
pub mod window_state;
pub mod wrapped_label;

#[cfg(test)]
mod hidden_files_shortcut_tests;
#[cfg(test)]
mod issue1669_test_teardown_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(test)]
use test_support::init as test_init;

/// Whether this build has the kit's `test-support` feature: true only in test
/// builds. `okilum --build-info` reports it (#1043).
pub const TEST_SUPPORT: bool = cfg!(feature = "test-support");

/// What kit modules take from the root, as `use super::*` did in the app.
#[allow(unused_imports)]
pub(crate) mod prelude {
    pub(crate) use crate::{
        brand, reader_history, reader_layout, reader_sidebar, ui_zoom, window_state,
    };
    pub(crate) use gpui::prelude::FluentBuilder as _;
    pub(crate) use gpui::*;
    pub(crate) use gpui_component::{
        button::{Button, ButtonVariants as _},
        h_flex, v_flex, ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    };
    pub(crate) use std::path::{Path, PathBuf};
    pub(crate) use std::rc::Rc;
    pub(crate) use std::sync::Arc;
    pub(crate) use std::time::Duration;
}

// Search labels reuse the editor's glyph-cluster selection geometry. #780 owns
// editor layout and geometry refinements.
#[allow(dead_code)]
pub mod bidi_geometry;
#[allow(unused_imports)]
use bidi_geometry as vendor_bidi_geometry;
