//! okilum-core — the half of Okilum that has nothing to do with a window.
//!
//! Vault scan, wikilink resolution and backlinks, Markdown rendering (HTML and
//! a block IR), and search. The desktop shell uses it in process; `okilum-cored`
//! exposes the same thing over a versioned protocol, so a second client never
//! needs a private API.

#[macro_use]
mod diagnostic_io;

pub mod agent_cli;
pub mod agent_context;
#[cfg(any(unix, windows))]
pub mod agent_edit_queue;
pub mod agent_imports;
pub mod agent_language;
pub mod agent_rules;
pub mod agent_search;
pub mod agent_skills;
pub mod agent_source;
#[cfg(any(unix, windows))]
pub mod agent_write;
pub mod ai_digest;
pub mod ai_news;
pub mod analyzer;
pub mod archive;
pub mod block_id;
pub mod callout;
pub mod canvas;
pub mod capture;
mod change_detection;
pub mod code_language;
pub mod control_plane;
#[cfg(any(unix, windows))]
pub mod daily_notes;
mod dashboard_feed;
#[cfg(all(unix, feature = "brain"))]
pub mod decision_reuse;
pub mod deep_link;
pub mod delimited;
pub mod document_links;
pub mod excalidraw;
#[cfg(all(unix, feature = "brain"))]
pub mod export;
pub mod facets;
pub mod feedback_intake;
#[cfg(any(unix, windows))]
pub mod file_editor;
pub mod folder_registration;
pub mod frontmatter_edit;
#[cfg(all(unix, feature = "brain"))]
pub mod goal_criteria;
pub mod har;
pub mod html_profile;
pub mod ideas;
pub mod ideas_ranked;
pub mod ir;
pub mod json_schema;
pub mod kubernetes;
pub mod life_today;
pub mod link_candidates;
pub mod link_registration;
#[cfg(any(unix, windows))]
pub mod link_rewrite;
pub mod local_copy;
pub mod log;
pub mod maestro_observation;
pub mod markdown_registration;
pub mod note_check;
#[cfg(any(unix, windows))]
pub mod note_files;
#[cfg(unix)]
pub mod note_move;
#[cfg(windows)]
#[path = "note_move_windows.rs"]
pub mod note_move;
pub mod note_symlink;
#[cfg(any(unix, windows))]
pub mod note_templates;
pub mod note_title;
pub mod now_actions;
pub mod now_feed;
pub mod obsidian;
pub mod open_diagnostics;
pub mod project_template;
pub mod projects;
pub mod properties;
pub mod prose;
pub mod quick_open;
pub mod records;
pub mod reminder_append;
pub mod reminder_context;
pub mod reminder_dates;
pub mod reminder_schedule;
pub mod reminder_task;
pub mod remote_log;
pub mod remote_markdown;
pub mod render;
pub mod search;
pub mod search_snippet;
pub mod shell_integration;
pub mod shell_link;
#[cfg(all(unix, feature = "brain"))]
pub mod source;
pub mod source_classifier;
pub mod source_fences;
#[cfg(any(unix, windows))]
pub mod source_history;
pub mod source_projection;
#[cfg(any(unix, windows))]
mod source_state;
pub mod spellcheck;
pub mod ssh_askpass;
pub mod syncthing_ignore;
pub mod task_edit;
pub mod tasks;
pub mod tex;
pub mod text_encoding;
pub mod typed_view;
pub mod vault;
pub mod vault_link_identity;
pub mod view;
pub mod watch;
pub mod workbench;

pub use facets::Facets;
pub use ir::{Block, Doc, Inline};
pub use render::render_html;
pub use search::{SearchHit, Searcher};
pub use vault::{Backlink, Note, Resolution, Vault};
pub use watch::{Changes, VaultWatcher};

pub mod code_operations;
pub mod json_view;
pub mod recycle_bin;
#[cfg(windows)]
pub mod windows_files;

#[cfg(unix)]
pub mod unix_publish;

/// Shared cooperative local-writer authority; never a transport-exclusive receipt.
pub use okilum_write_authority as local_writer_authority;

pub mod vault_conventions;
pub mod vault_descriptor;
pub mod vault_mutation;
