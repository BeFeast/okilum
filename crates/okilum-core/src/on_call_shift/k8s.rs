use super::{config::KubernetesSource, incidents::RawFinding, status::SourceStatus};
use crate::kubernetes::{
    Connection, Container, Deployment, Event, Kind, List, Observation, Pod, State, View,
};
use crate::kubernetes::{Slot, Staleness};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KubernetesDigest {
    pub source_id: uuid::Uuid,
    pub label: String,
    pub region: String,
    pub context: String,
    pub namespace: String,
    pub observed_at: Option<String>,
    pub status: SourceStatus,
    pub ready_replicas: Option<String>,
    pub restart_total: Option<u32>,
    pub oom_killed: Vec<String>,
    pub pending: Vec<String>,
    pub running_images: BTreeSet<String>,
    pub event_highlights: Vec<String>,
}

/// Minimal slot bundle for one namespace scope (same kinds as the workspace).
#[derive(Clone)]
pub struct ScopeData {
    pub connection: Connection,
    pub namespace: String,
    pub pods: Slot<List<Pod>>,
    pub deployments: Slot<List<Deployment>>,
    pub events: Slot<List<Event>>,
    pub pods_status: SourceStatus,
}

impl ScopeData {
    pub fn new(source: &KubernetesSource, connection: Connection) -> Self {
        let namespace = source.namespace.clone();
        let scope_namespace = namespace.clone();
        let scope_connection = connection.clone();
        let scope_source = move |kind: Kind| crate::kubernetes::Source {
            context: scope_connection.context.clone(),
            cluster: scope_connection.cluster.clone(),
            server: scope_connection.server.clone(),
            namespace: Some(scope_namespace.clone()),
            kind,
        };
        Self {
            connection,
            namespace,
            pods: Slot::new(scope_source(Kind::Pod)),
            deployments: Slot::new(scope_source(Kind::Deployment)),
            events: Slot::new(scope_source(Kind::Event)),
            pods_status: SourceStatus::Ok,
        }
    }
}

pub fn digest_from_scope(
    source: &KubernetesSource,
    data: &ScopeData,
    now: SystemTime,
) -> (KubernetesDigest, Vec<RawFinding>) {
    digest_from_slots(
        source,
        &data.connection,
        &data.namespace,
        &data.pods,
        &data.deployments,
        &data.events,
        data.pods_status.clone(),
        now,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn digest_from_slots(
    source: &KubernetesSource,
    connection: &Connection,
    namespace: &str,
    pods: &Slot<List<Pod>>,
    deployments: &Slot<List<Deployment>>,
    events: &Slot<List<Event>>,
    pods_status: SourceStatus,
    now: SystemTime,
) -> (KubernetesDigest, Vec<RawFinding>) {
    let observed_at = latest_observed_at_slots(pods, deployments, now);
    let status = overall_status_slots(&pods_status, pods, deployments, now);
    let ready = deployment_ready_line(deployments, now);
    let restart_total = restart_sum(pods, now);
    let oom_killed = oom_containers(pods, now);
    let pending = pending_pods(pods, now);
    let running_images = running_images(pods, now);
    let event_highlights = event_lines(events, now);
    let digest = KubernetesDigest {
        source_id: source.id,
        label: source.label.clone(),
        region: source.region.clone(),
        context: connection.context.clone(),
        namespace: namespace.to_string(),
        observed_at: observed_at.clone(),
        status: status.clone(),
        ready_replicas: ready,
        restart_total,
        oom_killed: oom_killed.clone(),
        pending: pending.clone(),
        running_images,
        event_highlights: event_highlights.clone(),
    };
    let mut findings = Vec::new();
    if matches!(
        status,
        SourceStatus::Unavailable { .. } | SourceStatus::AuthRequired
    ) {
        findings.push(RawFinding::unknown_kubernetes(
            &source.region,
            &source.label,
            status.label(),
        ));
        return (digest, findings);
    }
    for name in &oom_killed {
        findings.push(RawFinding::kubernetes_oom(
            source,
            name,
            observed_at.as_deref(),
        ));
    }
    for name in &pending {
        findings.push(RawFinding::kubernetes_pending(
            source,
            name,
            observed_at.as_deref(),
        ));
    }
    if let Some(line) = digest.ready_replicas.as_deref() {
        if line.contains("unavailable") || line.contains("0/") {
            findings.push(RawFinding::kubernetes_replicas(
                source,
                line,
                observed_at.as_deref(),
            ));
        }
    }
    for line in event_highlights {
        findings.push(RawFinding::kubernetes_event(
            source,
            &line,
            observed_at.as_deref(),
        ));
    }
    (digest, findings)
}

fn overall_status_slots(
    pods_gate: &SourceStatus,
    pods: &Slot<List<Pod>>,
    deployments: &Slot<List<Deployment>>,
    now: SystemTime,
) -> SourceStatus {
    if !matches!(pods_gate, SourceStatus::Ok) {
        return pods_gate.clone();
    }
    if slot_partial(pods, now) || slot_partial(deployments, now) {
        return SourceStatus::Partial {
            detail: "One or more Kubernetes lists were truncated or stale".into(),
        };
    }
    SourceStatus::Ok
}

fn slot_partial<T>(slot: &Slot<List<T>>, now: SystemTime) -> bool {
    match slot.view(now, Duration::from_secs(3600)) {
        View::Failed { .. } | View::Stale { .. } => true,
        View::Fresh(obs) => !obs.value.is_complete(),
        View::Unread => false,
    }
}

fn latest_observed_at_slots(
    pods: &Slot<List<Pod>>,
    deployments: &Slot<List<Deployment>>,
    now: SystemTime,
) -> Option<String> {
    [view_observed(pods, now), view_observed(deployments, now)]
        .into_iter()
        .flatten()
        .max()
}

fn view_observed<T>(slot: &Slot<List<T>>, now: SystemTime) -> Option<String> {
    match slot.view(now, Duration::from_secs(3600)) {
        View::Fresh(obs) | View::Stale { last: obs, .. } => Some(format_rfc3339(obs.observed_at)),
        View::Unread | View::Failed { .. } => None,
    }
}

fn format_rfc3339(time: SystemTime) -> String {
    let datetime: time::OffsetDateTime = time.into();
    datetime
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "unknown".into())
}

fn items<T>(slot: &Slot<List<T>>, now: SystemTime) -> &[T] {
    match slot.view(now, Duration::from_secs(3600)) {
        View::Fresh(obs) | View::Stale { last: obs, .. } => obs.value.items.as_slice(),
        View::Unread | View::Failed { .. } => &[],
    }
}

fn deployment_ready_line(deployments: &Slot<List<Deployment>>, now: SystemTime) -> Option<String> {
    let deployments = items(deployments, now);
    if deployments.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for d in deployments {
        parts.push(format!(
            "{} {}/{} ready",
            d.meta.name,
            d.ready.unwrap_or(0),
            d.replicas.unwrap_or(0)
        ));
    }
    Some(parts.join("; "))
}

fn restart_sum(pods: &Slot<List<Pod>>, now: SystemTime) -> Option<u32> {
    let pods = items(pods, now);
    if pods.is_empty() {
        return None;
    }
    Some(
        pods.iter()
            .flat_map(|pod| pod.containers.iter())
            .map(|c| c.restart_count.unwrap_or(0))
            .sum(),
    )
}

fn oom_containers(pods: &Slot<List<Pod>>, now: SystemTime) -> Vec<String> {
    let mut out = Vec::new();
    for pod in items(pods, now) {
        for container in &pod.containers {
            if container_oom(container) {
                out.push(format!("{}/{}", pod.meta.name, container.name));
            }
        }
    }
    out
}

fn state_reason_oom(state: &State) -> bool {
    match state {
        State::Terminated { reason, .. } | State::Waiting { reason, .. } => {
            reason.as_deref() == Some("OOMKilled")
        }
        _ => false,
    }
}

fn container_oom(container: &Container) -> bool {
    container.state.as_ref().is_some_and(state_reason_oom)
        || container.last_state.as_ref().is_some_and(state_reason_oom)
}

fn pending_pods(pods: &Slot<List<Pod>>, now: SystemTime) -> Vec<String> {
    items(pods, now)
        .iter()
        .filter(|pod| pod.phase.as_deref() == Some("Pending"))
        .map(|pod| pod.meta.name.clone())
        .collect()
}

fn running_images(pods: &Slot<List<Pod>>, now: SystemTime) -> BTreeSet<String> {
    let mut images = BTreeSet::new();
    for pod in items(pods, now) {
        for container in &pod.containers {
            if let Some(image) = &container.image {
                images.insert(image.clone());
            }
        }
    }
    images
}

fn event_lines(events: &Slot<List<Event>>, now: SystemTime) -> Vec<String> {
    items(events, now)
        .iter()
        .filter(|event| event.kind.as_deref() == Some("Warning"))
        .take(8)
        .map(|event| {
            format!(
                "{} {}: {}",
                event.regarding.kind,
                event.regarding.name,
                event.reason.as_deref().unwrap_or("event")
            )
        })
        .collect()
}

pub fn record_list<T>(
    slot: &mut Slot<List<T>>,
    observation: Result<Observation<List<T>>, crate::kubernetes::Failure>,
    now: SystemTime,
) -> SourceStatus {
    match observation {
        Ok(obs) => {
            slot.record(slot.begin(), Ok(obs), now);
            SourceStatus::Ok
        }
        Err(failure) => {
            let status = SourceStatus::from_kubernetes_failure(&failure);
            slot.record(slot.begin(), Err(failure), now);
            status
        }
    }
}

pub fn stale_note<T>(slot: &Slot<List<T>>, now: SystemTime) -> Option<String> {
    match slot.view(now, Duration::from_secs(120)) {
        View::Stale {
            why: Staleness::Failed { failure, .. },
            ..
        } => Some(failure.summary()),
        _ => None,
    }
}
