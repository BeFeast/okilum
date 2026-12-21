//! Native transport and local recovery for the pomoi Feedback intake.

mod outbox;
mod transport;

pub use oklabs_feedback_wire::{
    DeliveryState, Kind, Receipt, ReportId, RetryAfter, Target, MAX_IMAGE, MAX_LOG, MAX_VIDEO,
};
pub use outbox::{discover, Discovered, Draft, Outbox};
pub use transport::{AttemptFailure, Report, Video};

#[cfg(test)]
mod tests;
