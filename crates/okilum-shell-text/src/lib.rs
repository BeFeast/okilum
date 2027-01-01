//! Text presentation, Markdown style/plugins, prepared link presentation, code
//! blocks, Mermaid rendering, agent imports/language/context, Obsidian syntax,
//! block embeds, remote Markdown, and non-Reader text zoom below the okilum app
//! crate (#3235, epic #3241). Nothing here knows `Reader`; the app crate
//! (`okilum-shell`, binary `okilum`) builds on it.
//!
//! Module names match their former paths in the app crate, so test names stay
//! the same (`source_presentation::tests::…`, `reader_obsidian::tests::…`, etc.).
#[macro_use]
#[path = "../../okilum-core/src/diagnostic_io.rs"]
mod diagnostic_io;

pub mod block_context;
pub mod block_entry;
pub mod code_comforts;
pub mod conflict_compare;
pub mod encoding_notice;
pub mod external_edit;
pub mod extra_blank_line_hints;
pub mod hooks;
pub mod inline_completion;
pub mod inline_completion_ui;
pub mod markdown_style;
pub mod math_layout;
pub mod note_check;
pub mod now_workbench_ui;
pub mod prepared_links;
pub mod reader_agent_imports;
pub mod reader_agent_language;
pub mod reader_agents_context;
pub mod reader_batch_ui;
pub mod reader_code;
pub mod reader_code_language;
pub mod reader_context_menu_core;
pub use okilum_shell_kit::reader_daily_notes;
pub mod reader_daily_notes_ui;
pub mod reader_document;
pub mod reader_document_decorations_ui;
pub mod reader_editor_format;
pub mod reader_embeds;
pub mod reader_empty_vault_ui;
pub mod reader_fonts;
pub mod reader_hover;
pub mod reader_hover_preview_ui;
pub mod reader_link_card;
pub mod reader_link_navigation;
pub mod reader_loading_ui;
pub mod reader_mermaid;
pub mod reader_move;
pub mod reader_move_picker;
pub mod reader_move_preview_ui;
pub mod reader_obsidian;
pub mod reader_outline;
pub mod reader_panes;
pub mod reader_properties;
pub mod reader_reminder_confirm;
pub mod reader_reminder_dates;
pub mod reader_reminder_menu;
pub mod reader_reminder_notify_ui;
pub mod reader_reminder_settings;
pub mod reader_reminder_settings_ui;
pub mod reader_remote_markdown;
pub mod reader_right_panel_ui;
pub mod reader_save;
pub mod reader_shortcuts;
pub mod reader_sidebar_actions;
pub mod reader_sidebar_folder_menu_ui;
pub mod reader_sidebar_item_menu;
pub mod reader_sidebar_menu;
pub mod reader_sidebar_name_menu_ui;
pub mod reader_sidebar_tree_body_ui;
pub mod reader_sidebar_tree_column_ui;
pub mod reader_sidebar_tree_items_ui;
pub mod reader_sidebar_tree_row_ui;
pub mod reader_spellcheck;
pub mod reader_split_ui;
pub mod reader_tasks;
pub mod reader_tasks_ui;
pub mod reader_templates;
pub mod reader_text_zoom;
pub mod reader_text_zoom_hud_ui;
pub mod reader_timeline;
pub mod reader_title_nav;
pub mod reader_tree_rules;
pub mod reader_typed_view;
pub mod reader_typed_view_ui;
pub mod reader_view_query_actions;
pub mod reader_view_query_eval;
pub mod reader_view_query_graph;
pub mod reader_view_query_index;
pub mod reader_view_query_markdown;
pub mod reader_view_query_refresh;
pub mod reader_view_query_set;
pub mod reader_view_query_set_ui;
pub mod reader_view_query_ui;
pub mod source_presentation;
pub mod table_grid;
pub mod text_ranges;
pub mod typed_preview;
pub mod web_search;
pub mod writing_modes;

#[cfg(test)]
mod gutter_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod input_anchor_tests;
#[cfg(test)]
mod input_frame_cost_tests;
#[cfg(test)]
mod input_navigation_tests;
#[cfg(test)]
mod input_newline_tests;
#[cfg(test)]
mod issue2821_tests;
#[cfg(test)]
mod issue3073_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod reader_markdown_conformance_tests;

#[cfg(test)]
use okilum_shell_kit::test_support::init as test_init;

/// Whether this build has the text crate's `test-support` feature: true
/// only in test builds. `okilum --build-info` reports it (#1043, #3235).
pub const TEST_SUPPORT: bool = cfg!(feature = "test-support");

/// Body size for the reader; the heading scale and the sidebar derive from it.
pub const BODY_FONT_SIZE: f32 = okilum_shell_kit::brand::READING_FONT_SIZE;
/// Horizontal side padding shared by Reader and remote Markdown windows.
pub const READER_SIDE_PADDING: f32 = 40.;

#[derive(Debug, PartialEq, Eq)]
pub enum ReaderLanding {
    Cancelled,
    Waiting,
    Failed,
    Ready,
}

pub fn reader_landing_state(
    current: bool,
    same_content: bool,
    count: usize,
    target: usize,
    attempt: usize,
) -> ReaderLanding {
    if !current || !same_content {
        ReaderLanding::Cancelled
    } else if target < count {
        ReaderLanding::Ready
    } else if attempt >= 99 {
        ReaderLanding::Failed
    } else {
        ReaderLanding::Waiting
    }
}

/// What text modules take from the root, as `use super::*` did in the app.
#[allow(unused_imports)]
pub(crate) mod prelude {
    pub(crate) use crate::markdown_style::{
        markdown_plugins, reader_text_style, MarkdownImage, MarkdownLinkHandler, MarkdownScope,
    };
    pub(crate) use crate::{
        prepared_links, reader_code, reader_code_language, reader_embeds, reader_landing_state,
        reader_mermaid, reader_obsidian, reader_text_zoom, source_presentation, ReaderLanding,
        BODY_FONT_SIZE, READER_SIDE_PADDING,
    };
    pub(crate) use gpui::prelude::FluentBuilder as _;
    pub(crate) use gpui::*;
    pub(crate) use gpui_component::menu::ContextMenuExt as _;
    pub(crate) use gpui_component::{
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        text::{
            markdown_ast, MarkdownNode, SelectionFormat, TextView, TextViewState, TextViewStyle,
        },
        v_flex, ActiveTheme as _, Disableable as _, Icon, IconName, Root, Selectable as _,
        Sizable as _, Theme, TitleBar,
    };
    pub(crate) use okilum_core::callout::{self, CalloutHeader, CalloutKind};
    pub(crate) use okilum_core::render::{
        split_open_url, AMBIGUOUS_SCHEME, EMBED_LANG, EMBED_MISSING, UNRESOLVED_SCHEME, WIKI_SCHEME,
    };
    pub(crate) use okilum_core::Vault;
    pub(crate) use okilum_shell_kit::appearance::AppearancePreference;
    pub(crate) use okilum_shell_kit::{brand, reader_layout, reader_ui_state, window_state};
    pub(crate) use okilum_shell_platform::reader_ssh_askpass;
    pub(crate) use std::path::{Path, PathBuf};
    pub(crate) use std::rc::Rc;
    pub(crate) use std::sync::Arc;
    pub(crate) use std::time::Duration;
}
