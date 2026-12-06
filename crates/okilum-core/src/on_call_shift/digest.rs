use super::{
    actions::suggest_for_incident,
    actions::SuggestedAction,
    config::Profile,
    incidents::{dedupe, IncidentCard, RawFinding},
    k8s::KubernetesDigest,
    kibana::KibanaDigest,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeWindow {
    pub from: String,
    pub to: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Digest {
    pub window: TimeWindow,
    pub refreshed_at: Option<String>,
    pub kubernetes: Vec<KubernetesDigest>,
    pub kibana: Vec<KibanaDigest>,
}

#[derive(Clone, Debug, Default)]
pub struct RefreshSnapshot {
    pub kubernetes: Vec<KubernetesDigest>,
    pub kibana: Vec<KibanaDigest>,
    pub findings: Vec<RawFinding>,
}

pub fn window_for_profile(profile: &Profile, now: OffsetDateTime) -> TimeWindow {
    let duration = profile.window.duration();
    let from = now
        .checked_sub(duration)
        .unwrap_or(now)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "unknown".into());
    let to = now
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "unknown".into());
    TimeWindow { from, to }
}

pub fn assemble(
    profile: &Profile,
    snapshot: RefreshSnapshot,
    now: OffsetDateTime,
) -> (Digest, Vec<IncidentCard>, Vec<SuggestedAction>) {
    let digest = Digest {
        window: window_for_profile(profile, now),
        refreshed_at: Some(
            now.format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_else(|_| "unknown".into()),
        ),
        kubernetes: snapshot.kubernetes,
        kibana: snapshot.kibana,
    };
    let incidents = dedupe(snapshot.findings);
    let actions = incidents.iter().filter_map(suggest_for_incident).collect();
    (digest, incidents, actions)
}
