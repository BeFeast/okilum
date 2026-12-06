use super::{digest::Digest, incidents::IncidentCard, status::SourceStatus};

pub fn render_handover(digest: &Digest, incidents: &[IncidentCard]) -> String {
    let mut lines = Vec::new();
    lines.push("On-call shift handover".into());
    lines.push(format!(
        "Window: {} → {} (UTC)",
        digest.window.from, digest.window.to
    ));
    lines.push(format!(
        "Refreshed: {}",
        digest.refreshed_at.as_deref().unwrap_or("not completed")
    ));
    lines.push(String::new());
    lines.push("Source status".into());
    for k8s in &digest.kubernetes {
        lines.push(format_source(
            &k8s.label,
            &k8s.region,
            &k8s.context,
            &k8s.namespace,
            &k8s.status,
            k8s.observed_at.as_deref(),
        ));
    }
    for logs in &digest.kibana {
        lines.push(format!(
            "- Kibana source {} region={} status={} checked={}",
            logs.source_id,
            logs.region,
            logs.status.label(),
            logs.observed_at.as_deref().unwrap_or("unknown")
        ));
        if let Some(q) = &logs.quality {
            if q.partial || q.failed_shards > 0 {
                lines.push(format!(
                    "  partial/shards: {} failed shards={}",
                    q.label, q.failed_shards
                ));
            }
        }
    }
    lines.push(String::new());
    lines.push(format!("Incidents ({})", incidents.len()));
    for card in incidents {
        lines.push(format!(
            "- [{}] {} / {} — {} (×{})",
            card.id, card.service, card.region, card.impact, card.occurrences
        ));
        lines.push(format!("  Next: {}", card.next_action));
    }
    if incidents.is_empty() {
        lines.push("- No grouped incidents in this window".into());
    }
    lines.join("\n")
}

fn format_source(
    label: &str,
    region: &str,
    context: &str,
    namespace: &str,
    status: &SourceStatus,
    observed: Option<&str>,
) -> String {
    format!(
        "- Kubernetes {label} region={region} context={context} namespace={namespace} status={} checked={}",
        status.label(),
        observed.unwrap_or("unknown")
    )
}
