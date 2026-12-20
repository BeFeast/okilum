//! Native transport and local recovery for the pomoi Feedback intake.

mod outbox;
mod transport;

pub use outbox::{discover, DeliveryState, Discovered, Draft, Outbox, RetryAfter};
pub use transport::{
    AttemptFailure, Kind, Receipt, Report, ReportId, Target, Video, MAX_IMAGE, MAX_LOG, MAX_VIDEO,
};

#[cfg(test)]
mod tests;
