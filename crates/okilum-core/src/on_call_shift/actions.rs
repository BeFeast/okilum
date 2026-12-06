use super::incidents::IncidentCard;
use serde::{Deserialize, Serialize};

/// Human-executable production change hints. Okilum does not run these.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestedAction {
    pub label: String,
    pub target: String,
    pub post_check: String,
}

pub fn suggest_for_incident(card: &IncidentCard) -> Option<SuggestedAction> {
    if card.id.starts_with("k8s-oom:") {
        let mut pod = None;
        let mut container = None;
        if let Some(super::incidents::EvidenceLink::Kubernetes { resource, .. }) =
            card.evidence.first()
        {
            let (p, c) = resource.split_once('/').unwrap_or((resource.as_str(), ""));
            pod = Some(p);
            container = (!c.is_empty()).then_some(c);
        }
        let target = match (pod, container) {
            (Some(pod), Some(container)) => format!(
                "Pod {pod}, container {container}: inspect memory limits, recent usage, and logs in Kubernetes workspace before any manual restart"
            ),
            (Some(pod), None) => format!(
                "Pod {pod}: inspect container limits, memory use, and recent logs in Kubernetes workspace before any manual restart"
            ),
            _ => "Select the Pod in Kubernetes workspace and inspect limits, memory use, and logs before any manual restart".into(),
        };
        return Some(SuggestedAction {
            label: "Investigate OOMKilled workload (manual)".into(),
            target,
            post_check: "Refresh shift digest and confirm the container is Ready".into(),
        });
    }
    if card.id.starts_with("k8s-ready:") {
        return Some(SuggestedAction {
            label: "Investigate replica readiness (manual)".into(),
            target: "Open Kubernetes workspace, review Deployment readiness, failing Pods, and Events; scale or restart only through your own kubectl workflow".into(),
            post_check: "Refresh and confirm ready replica count matches desired".into(),
        });
    }
    None
}
