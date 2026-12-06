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
        let target = card
            .evidence
            .iter()
            .find_map(|link| match link {
                super::incidents::EvidenceLink::Kubernetes {
                    context,
                    namespace,
                    resource,
                } => Some(format!(
                    "kubectl --context={context} -n {namespace} delete pod {resource}"
                )),
                _ => None,
            })
            .unwrap_or_else(|| "Select the Pod in Kubernetes workspace first".into());
        return Some(SuggestedAction {
            label: "Restart OOMKilled Pod (manual)".into(),
            target,
            post_check: "Refresh shift digest and confirm the container is Ready".into(),
        });
    }
    if card.id.starts_with("k8s-ready:") {
        return Some(SuggestedAction {
            label: "Scale Deployment up (manual)".into(),
            target:
                "kubectl --context=<context> -n <namespace> scale deployment/<name> --replicas=<n>"
                    .into(),
            post_check: "Refresh and confirm ready replica count matches desired".into(),
        });
    }
    None
}
