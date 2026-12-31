//! Navigation owned by one document surface, never shared with sibling panes.
use crate::reader_instance::PendingFlag;
use okilum_core::deep_link::Position as LinkPosition;
use okilum_shell_kit::reader_ui_state::Position;
use std::{collections::HashMap, path::PathBuf};

type PreparingNote = (u64, String, PendingFlag, Option<LinkPosition>);

/// Keep history and in-flight landing/load generations together when moving a
/// document between pane hosts. Vault indexes and window layout do not belong here.
#[derive(Default)]
pub(super) struct State {
    pub generation: u64,
    pub pending_landing: Option<Position>,
    pub landing_generation: u64,
    pub preparation_generation: u64,
    pub preparing_note: Option<PreparingNote>,
    pub reconciliation_generation: u64,
    /// Notes opened, oldest first, and the position in it. Every `open_note`
    /// that is not itself a history move pushes onto it (#48).
    pub history: Vec<String>,
    pub history_positions: Vec<Position>,
    pub history_ix: usize,
    pub history_nav: Option<usize>,
    pub scrolling: okilum_shell_text::reader_view_query_eval::Scrolling,
    /// Latest reading place per canonical root/document, independent of the
    /// Back/Forward branch. Contents derives its active section from this viewport.
    pub places: HashMap<(PathBuf, String), Position>,
    /// A link's line landing highlights its block once it is reached (#1049).
    pub flash_pending: Option<usize>,
    /// The highlighted block and its serial (each highlight fades once).
    pub flash: Option<(usize, u64)>,
}

impl State {
    pub(super) fn push_history(&mut self, path: String) {
        let keep = self.history_ix + 1;
        self.history.truncate(keep);
        self.history_positions.truncate(keep);
        self.history.push(path);
        self.history_positions.push(Position::default());
        self.history_ix = self.history.len() - 1;
    }
}
