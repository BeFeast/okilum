use super::{
    config::{KibanaBinding, KubernetesSource},
    kibana::{DependencyFailure, PromotionEvidence},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum EvidenceLink {
    Kubernetes {
        context: String,
        namespace: String,
        resource: String,
    },
    KibanaSource {
        source_id: uuid::Uuid,
    },
    Correlation {
        field: String,
        value: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawFinding {
    pub dedupe_key: String,
    pub service: String,
    pub region: String,
    pub impact: String,
    pub evidence: Vec<EvidenceLink>,
    pub next_action: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncidentCard {
    pub id: String,
    pub service: String,
    pub region: String,
    pub impact: String,
    pub evidence: Vec<EvidenceLink>,
    pub next_action: String,
    pub occurrences: usize,
}

impl RawFinding {
    pub fn unknown_kubernetes(region: &str, label: &str, status: &str) -> Self {
        Self {
            dedupe_key: format!("k8s-unknown:{region}:{label}"),
            service: label.into(),
            region: region.into(),
            impact: format!("Kubernetes attention {status}; cluster facts are unknown"),
            evidence: Vec::new(),
            next_action: "Open Kubernetes workspace, confirm context and namespace, then Refresh"
                .into(),
        }
    }

    pub fn unknown_kibana(region: &str, status: &str) -> Self {
        Self {
            dedupe_key: format!("kibana-unknown:{region}"),
            service: "logs".into(),
            region: region.into(),
            impact: format!("Kibana digest {status}; error signatures are unknown"),
            evidence: Vec::new(),
            next_action: "Open Kibana sources, authenticate, then Refresh this shift".into(),
        }
    }

    pub fn kubernetes_oom(source: &KubernetesSource, target: &str, at: Option<&str>) -> Self {
        let impact = match at {
            Some(stamp) => format!("Container {target} reported OOMKilled (observed {stamp})"),
            None => format!("Container {target} reported OOMKilled"),
        };
        Self {
            dedupe_key: format!("k8s-oom:{}:{target}", source.id),
            service: source.label.clone(),
            region: source.region.clone(),
            impact,
            evidence: vec![EvidenceLink::Kubernetes {
                context: source.context.clone(),
                namespace: source.namespace.clone(),
                resource: target.into(),
            }],
            next_action:
                "Inspect container limits and recent logs; after any human restart, Refresh".into(),
        }
    }

    pub fn kubernetes_pending(source: &KubernetesSource, pod: &str, at: Option<&str>) -> Self {
        let impact = match at {
            Some(stamp) => format!("Pod {pod} is Pending (observed {stamp})"),
            None => format!("Pod {pod} is Pending"),
        };
        Self {
            dedupe_key: format!("k8s-pending:{}:{pod}", source.id),
            service: source.label.clone(),
            region: source.region.clone(),
            impact,
            evidence: vec![EvidenceLink::Kubernetes {
                context: source.context.clone(),
                namespace: source.namespace.clone(),
                resource: pod.into(),
            }],
            next_action: "Review scheduling events; confirm capacity and image pulls".into(),
        }
    }

    pub fn kubernetes_replicas(source: &KubernetesSource, line: &str, at: Option<&str>) -> Self {
        let impact = match at {
            Some(stamp) => format!("Replica readiness: {line} (observed {stamp})"),
            None => format!("Replica readiness: {line}"),
        };
        Self {
            dedupe_key: format!("k8s-ready:{}:{line}", source.id),
            service: source.label.clone(),
            region: source.region.clone(),
            impact,
            evidence: vec![EvidenceLink::Kubernetes {
                context: source.context.clone(),
                namespace: source.namespace.clone(),
                resource: "deployments".into(),
            }],
            next_action:
                "Confirm rollout and failing Pods; any scale/restart stays a manual kubectl step"
                    .into(),
        }
    }

    pub fn kubernetes_event(source: &KubernetesSource, line: &str, at: Option<&str>) -> Self {
        let impact = match at {
            Some(stamp) => format!("{line} (observed {stamp})"),
            None => line.into(),
        };
        Self {
            dedupe_key: format!("k8s-event:{}:{line}", source.id),
            service: source.label.clone(),
            region: source.region.clone(),
            impact,
            evidence: vec![EvidenceLink::Kubernetes {
                context: source.context.clone(),
                namespace: source.namespace.clone(),
                resource: "events".into(),
            }],
            next_action: "Open Events in Kubernetes workspace for the involved object".into(),
        }
    }

    pub fn kibana_signature(
        binding: &KibanaBinding,
        service_field: &str,
        events: &[std::sync::Arc<serde_json::Value>],
        signature: &str,
        count: usize,
        at: Option<&str>,
    ) -> Self {
        let service = dominant_service(events, service_field).unwrap_or_else(|| "unknown".into());
        let impact = match at {
            Some(stamp) => {
                format!("Error signature {signature} ×{count} in window (observed {stamp})")
            }
            None => format!("Error signature {signature} ×{count} in window"),
        };
        Self {
            dedupe_key: format!("kibana-sig:{}:{signature}", binding.id),
            service,
            region: binding.region.clone(),
            impact,
            evidence: vec![EvidenceLink::KibanaSource {
                source_id: binding.source_id,
            }],
            next_action: "Filter Kibana by this signature and follow correlation IDs".into(),
        }
    }

    pub fn kibana_dependency(
        binding: &KibanaBinding,
        dep: &DependencyFailure,
        at: Option<&str>,
    ) -> Self {
        let impact = match at {
            Some(stamp) => format!(
                "Dependency {} failed: {} ×{} (observed {stamp})",
                dep.dependency, dep.detail, dep.count
            ),
            None => format!(
                "Dependency {} failed: {} ×{}",
                dep.dependency, dep.detail, dep.count
            ),
        };
        Self {
            dedupe_key: format!("kibana-dep:{}:{}", binding.id, dep.dependency),
            service: dep.dependency.clone(),
            region: binding.region.clone(),
            impact,
            evidence: vec![EvidenceLink::KibanaSource {
                source_id: binding.source_id,
            }],
            next_action: "Check downstream health and owners before any production change".into(),
        }
    }

    pub fn promotion(binding: &KibanaBinding, promo: &PromotionEvidence, at: Option<&str>) -> Self {
        let impact = match at {
            Some(stamp) => format!("Promotion evidence: {} (observed {stamp})", promo.detail),
            None => format!("Promotion evidence: {}", promo.detail),
        };
        Self {
            dedupe_key: format!("promotion:{}", binding.id),
            service: "release".into(),
            region: binding.region.clone(),
            impact,
            evidence: vec![EvidenceLink::KibanaSource {
                source_id: binding.source_id,
            }],
            next_action: "Confirm promotion completed and re-run Refresh after verification".into(),
        }
    }
}

fn dominant_service(events: &[std::sync::Arc<serde_json::Value>], field: &str) -> Option<String> {
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    for event in events {
        let source = event.get("_source").and_then(|v| v.as_object())?;
        let value = source.get(field)?;
        let text = value.as_str()?.to_string();
        *counts.entry(text).or_default() += 1;
    }
    counts
        .into_iter()
        .max_by_key(|(_, count)| *count)
        .map(|(service, _)| service)
}

pub fn dedupe(findings: Vec<RawFinding>) -> Vec<IncidentCard> {
    let mut cards = std::collections::BTreeMap::<String, IncidentCard>::new();
    for finding in findings {
        cards
            .entry(finding.dedupe_key.clone())
            .and_modify(|card| card.occurrences += 1)
            .or_insert(IncidentCard {
                id: finding.dedupe_key.clone(),
                service: finding.service,
                region: finding.region,
                impact: finding.impact,
                evidence: finding.evidence,
                next_action: finding.next_action,
                occurrences: 1,
            });
    }
    cards.into_values().collect()
}
