//! Navigation owned by one document surface, never shared with sibling panes.
use crate::reader_instance::PendingFlag;
use okilum_core::deep_link::Position as LinkPosition;
use okilum_shell_kit::reader_navigation::{History, PendingLanding};

type PreparingNote = (u64, String, PendingFlag, Option<LinkPosition>);

#[derive(Default)]
pub(super) struct State {
    pub generation: u64,
    pub landing: PendingLanding,
    pub preparation_generation: u64,
    pub preparing_note: Option<PreparingNote>,
    pub reconciliation_generation: u64,
    pub history: History,
    pub history_nav: Option<usize>,
    pub scrolling: okilum_shell_text::reader_view_query_eval::Scrolling,
    /// A link's line landing highlights its block once it is reached (#1049).
    pub flash_pending: Option<usize>,
    /// The highlighted block and its serial (each highlight fades once).
    pub flash: Option<(usize, u64)>,
}
