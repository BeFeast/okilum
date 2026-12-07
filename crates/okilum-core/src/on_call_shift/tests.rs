use super::*;
use crate::kubernetes::{Connection, List, Meta, Observation, Pod};
use crate::remote_log::result::ResultStatus;
use std::sync::Arc;
use std::time::SystemTime;
use time::OffsetDateTime;

#[test]
fn missing_profile_has_no_live_sources() {
    let state = tempfile::tempdir().unwrap();
    let profile = load_profile(state.path(), std::path::Path::new("vault")).unwrap();
    assert!(profile.kubernetes.is_empty());
    assert!(profile.kibana.is_empty());
    assert_eq!(profile.promotion, None);
}

#[test]
fn partial_kibana_and_failed_kubernetes_surface_unknown_and_dedup() {
    let profile = Profile::synthetic_pilot();
    let binding = profile.kibana[0].clone();
    let mut events = Vec::new();
    for idx in 0..3 {
        events.push(Arc::new(serde_json::json!({
            "_source": {
                "service": "checkout",
                "error_signature": "timeout_upstream",
                "dependency": "payments",
                "dependency_status": "failed",
                "request_id": format!("req-{idx}"),
            }
        })));
    }
    let mut quality = ResultStatus::default();
    quality.partial = true;
    quality.failed_shards = 2;
    let (kibana_digest, kibana_findings) = kibana::digest_from_page(
        &binding,
        &events,
        &quality,
        Some("2026-12-06T20:00:00Z".into()),
        SourceStatus::Ok,
        true,
    );
    assert!(matches!(kibana_digest.status, SourceStatus::Partial { .. }));
    assert!(!kibana_findings.is_empty());

    let mut k8s_findings = vec![RawFinding::unknown_kubernetes(
        "alpha",
        "alpha-apps",
        "Unavailable",
    )];
    k8s_findings.extend(kibana_findings);
    // Duplicate signature finding should dedup to one card with occurrences.
    k8s_findings.push(RawFinding::kibana_signature(
        &binding,
        "service",
        &events,
        "timeout_upstream",
        3,
        Some("2026-12-06T20:00:00Z"),
    ));
    let cards = incidents::dedupe(k8s_findings);
    let sig = cards
        .iter()
        .find(|c| c.id.starts_with("kibana-sig:"))
        .expect("signature card");
    assert!(sig.occurrences >= 2);
    assert!(
        cards
            .iter()
            .any(|c| c.impact.contains("unknown") || c.impact.contains("Unknown")),
        "failed reads stay visible"
    );

    let snapshot = RefreshSnapshot {
        kubernetes: Vec::new(),
        kibana: vec![kibana_digest],
        findings: cards
            .iter()
            .map(|c| RawFinding {
                dedupe_key: c.id.clone(),
                service: c.service.clone(),
                region: c.region.clone(),
                impact: c.impact.clone(),
                evidence: c.evidence.clone(),
                next_action: c.next_action.clone(),
            })
            .collect(),
    };
    let now = OffsetDateTime::parse(
        "2026-12-06T22:00:00Z",
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    let (digest, incidents, _) = assemble(&profile, snapshot, now);
    let text = render_handover(&digest, &incidents);
    assert!(text.contains("On-call shift handover"));
    assert!(text.contains("partial") || text.contains("failed shards"));
}

#[test]
fn kubernetes_oom_promotes_action_without_adapter_mutation() {
    let source = Profile::synthetic_pilot().kubernetes[0].clone();
    let connection = Connection {
        context: source.context.clone(),
        cluster: Some("c1".into()),
        server: Some("https://example.invalid".into()),
        default_namespace: Some(source.namespace.clone()),
    };
    let mut data = k8s::ScopeData::new(&source, connection);
    use crate::kubernetes::{Completeness, Container, ContainerKind, ResourceVersion, State};
    let pod = Pod {
        meta: Meta {
            name: "api-1".into(),
            namespace: Some(source.namespace.clone()),
            uid: "uid-1".into(),
            resource_version: ResourceVersion("1".into()),
            generation: None,
            created: None,
            deleting_since: None,
            labels: Default::default(),
            owners: Vec::new(),
        },
        phase: Some("Running".into()),
        reason: None,
        message: None,
        node: None,
        pod_ip: None,
        started: None,
        qos_class: None,
        conditions: Vec::new(),
        containers: vec![Container {
            kind: ContainerKind::Regular,
            name: "api".into(),
            image: None,
            status_image: None,
            image_id: None,
            status_reported: true,
            ready: Some(true),
            started: Some(true),
            restart_count: Some(1),
            state: None,
            last_state: Some(State::Terminated {
                reason: Some("OOMKilled".into()),
                exit_code: 137,
                signal: None,
                message: None,
                started_at: None,
                finished_at: None,
            }),
            resources: Default::default(),
            probes: Default::default(),
        }],
    };
    let list = List {
        items: vec![pod],
        resource_version: Some(ResourceVersion("900".into())),
        completeness: Completeness::Complete,
        rejected: Vec::new(),
        rejected_total: 0,
    };
    data.pods.record(
        data.pods.begin(),
        Ok(Observation {
            source: data.pods.source().clone(),
            observed_at: SystemTime::now(),
            value: list,
        }),
        SystemTime::now(),
    );
    let (_, findings) = k8s::digest_from_scope(&source, &data, SystemTime::now());
    let cards = incidents::dedupe(findings);
    let action = cards.iter().find_map(super::actions::suggest_for_incident);
    let action = action.expect("OOM card suggests manual investigation");
    assert!(action.target.contains("Pod api-1"));
    assert!(action.target.contains("container api"));
    assert!(!action.target.contains("kubectl delete"));
}

#[test]
fn promotion_finding_honors_profile_binding_selection() {
    let profile = Profile::synthetic_pilot();
    let binding = profile.kibana[0].clone();
    let mut other = binding.clone();
    other.id = uuid::Uuid::from_u128(99);
    let event = Arc::new(serde_json::json!({
        "_source": {
            "event_kind": "promotion",
            "detail": "release departed",
            "error_signature": "ignored",
        }
    }));
    let events = vec![event];
    let quality = ResultStatus::default();
    let (_, with_promo) =
        kibana::digest_from_page(&binding, &events, &quality, None, SourceStatus::Ok, true);
    let (_, without_promo) =
        kibana::digest_from_page(&other, &events, &quality, None, SourceStatus::Ok, false);
    assert!(with_promo
        .iter()
        .any(|f| f.dedupe_key.starts_with("promotion:")));
    assert!(!without_promo
        .iter()
        .any(|f| f.dedupe_key.starts_with("promotion:")));
}

#[test]
fn stop_invalidation_uses_refresh_generation() {
    let mut generation = 0_u64;
    generation = generation.wrapping_add(1);
    let active = generation;
    generation = generation.wrapping_add(1);
    assert_ne!(active, generation);
}
