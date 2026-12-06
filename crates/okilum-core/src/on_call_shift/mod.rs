//! One-shift on-call digest over configured Kubernetes scopes and saved Kibana
//! sources (#22). Pure model and storage; no UI and no cluster mutations.

mod actions;
mod config;
mod digest;
mod handover;
mod incidents;
pub mod k8s;
pub mod kibana;
mod status;
mod storage;
#[cfg(test)]
mod tests;

pub use actions::SuggestedAction;
pub use config::{KibanaBinding, KubernetesSource, Profile, PromotionBinding, WindowPreset};
pub use digest::{assemble, window_for_profile, Digest, RefreshSnapshot, TimeWindow};
pub use handover::render_handover;
pub use incidents::{EvidenceLink, IncidentCard, RawFinding};
pub use k8s::KubernetesDigest;
pub use kibana::KibanaDigest;
pub use status::SourceStatus;
pub use storage::{load_profile, save_profile};
