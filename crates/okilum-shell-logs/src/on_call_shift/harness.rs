//! Debug-only synthetic on-call data (#22). Enabled by the non-publishing
//! `on-call-ui-harness` feature and `OKILUM_ON_CALL_SYNTHETIC` environment
//! variable. No cluster, kubeconfig, or live Kibana traffic is contacted.
use super::backend::KibanaOutcome;
use crate::kubernetes_workspace::backend::Reader;
use okilum_core::kubernetes::{
    Cancel, Completeness, Connection, Contexts, Deployment, Event, Failure, Kind, KubeContext,
    List, Meta, Observation, Pod, ResourceVersion, Source, State,
};
use okilum_core::on_call_shift::{self, kibana, Profile, TimeWindow};
use okilum_core::remote_log::result::ResultStatus;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

static HARNESS_AUTOSTOP_FIRED: AtomicBool = AtomicBool::new(false);

const CONTEXT: &str = "synth-alpha";
const NAMESPACE: &str = "apps";

pub(crate) fn synthetic_kibana_enabled() -> bool {
    synthetic_mode().is_some()
}

fn synthetic_mode() -> Option<String> {
    std::env::var("OKILUM_ON_CALL_SYNTHETIC")
        .ok()
        .filter(|value| !value.is_empty())
}

pub(crate) fn reader() -> Option<Arc<dyn Reader>> {
    synthetic_mode().map(|mode| Arc::new(SyntheticReader::new(&mode)) as Arc<dyn Reader>)
}

pub(crate) fn refresh_kibana(
    binding: &on_call_shift::KibanaBinding,
    profile: &Profile,
    _window: &TimeWindow,
) -> KibanaOutcome {
    let track_promotion = profile
        .promotion
        .as_ref()
        .is_some_and(|promo| promo.kibana_binding_id == binding.id);
    let events = if synthetic_mode().as_deref() == Some("unavailable") {
        Vec::new()
    } else {
        (0..2)
            .map(|idx| {
                Arc::new(json!({
                    "_source": {
                        "service": "checkout",
                        "error_signature": "timeout_upstream",
                        "dependency": "payments",
                        "dependency_status": "failed",
                        "request_id": format!("req-{idx}"),
                        "event_kind": "promotion",
                        "detail": "release train departed",
                        "@timestamp": "2026-12-06T19:55:00Z"
                    }
                }))
            })
            .collect()
    };
    let connectivity = if synthetic_mode().as_deref() == Some("unavailable") {
        on_call_shift::SourceStatus::Unavailable {
            detail: "Synthetic unavailable".into(),
        }
    } else {
        on_call_shift::SourceStatus::Ok
    };
    let mut quality = ResultStatus::default();
    if synthetic_mode().as_deref() == Some("partial") {
        quality.partial = true;
        quality.failed_shards = 1;
    }
    let (digest, findings) = kibana::digest_from_page(
        binding,
        &events,
        &quality,
        Some("2026-12-06T20:00:00Z".into()),
        connectivity,
        track_promotion,
    );
    KibanaOutcome { digest, findings }
}

struct SyntheticReader {
    slow: bool,
}

impl SyntheticReader {
    fn new(mode: &str) -> Self {
        Self {
            slow: mode == "slow",
        }
    }
}

fn pod_source(connection: &Connection, namespace: &str) -> Source {
    Source {
        context: connection.context.clone(),
        cluster: connection.cluster.clone(),
        server: connection.server.clone(),
        namespace: Some(namespace.into()),
        kind: Kind::Pod,
    }
}

impl Reader for SyntheticReader {
    fn contexts(&self, _cancel: &Cancel) -> Result<Contexts, Failure> {
        Ok(Contexts {
            current: Some(CONTEXT.into()),
            contexts: vec![KubeContext {
                name: CONTEXT.into(),
                cluster: Some("synthetic".into()),
                server: Some("https://example.invalid".into()),
                namespace: Some(NAMESPACE.into()),
            }],
        })
    }

    fn pods(
        &self,
        connection: &Connection,
        namespace: &str,
        cancel: &Cancel,
    ) -> Result<Observation<List<Pod>>, Failure> {
        let _ = (connection, namespace);
        if self.slow {
            let autostop_ms = std::env::var("OKILUM_ON_CALL_HARNESS_AUTOSTOP_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|_| !HARNESS_AUTOSTOP_FIRED.swap(true, Ordering::SeqCst));
            let started = Instant::now();
            for _ in 0..120 {
                if cancel.is_cancelled() {
                    return Err(Failure::Cancelled);
                }
                if autostop_ms.is_some_and(|ms| started.elapsed() >= Duration::from_millis(ms)) {
                    cancel.cancel();
                    return Err(Failure::Cancelled);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        Ok(Observation {
            source: pod_source(connection, namespace),
            observed_at: SystemTime::now(),
            value: List {
                items: vec![oom_pod()],
                resource_version: Some(ResourceVersion("1".into())),
                completeness: Completeness::Complete,
                rejected: Vec::new(),
                rejected_total: 0,
            },
        })
    }

    fn deployments(
        &self,
        connection: &Connection,
        namespace: &str,
        _cancel: &Cancel,
    ) -> Result<Observation<List<Deployment>>, Failure> {
        let _ = (connection, namespace);
        Ok(Observation {
            source: Source {
                kind: Kind::Deployment,
                ..pod_source(connection, namespace)
            },
            observed_at: SystemTime::now(),
            value: List {
                items: Vec::new(),
                resource_version: Some(ResourceVersion("1".into())),
                completeness: Completeness::Complete,
                rejected: Vec::new(),
                rejected_total: 0,
            },
        })
    }

    fn events(
        &self,
        connection: &Connection,
        namespace: &str,
        _cancel: &Cancel,
    ) -> Result<Observation<List<Event>>, Failure> {
        let _ = (connection, namespace);
        Ok(Observation {
            source: Source {
                kind: Kind::Event,
                ..pod_source(connection, namespace)
            },
            observed_at: SystemTime::now(),
            value: List {
                items: Vec::new(),
                resource_version: Some(ResourceVersion("1".into())),
                completeness: Completeness::Complete,
                rejected: Vec::new(),
                rejected_total: 0,
            },
        })
    }

    fn namespaces(
        &self,
        _connection: &Connection,
        _cancel: &Cancel,
    ) -> Result<Observation<List<okilum_core::kubernetes::Namespace>>, Failure> {
        Err(Failure::Forbidden {
            detail: "Synthetic".into(),
        })
    }

    fn replica_sets(
        &self,
        _: &Connection,
        _: &str,
        _: &Cancel,
    ) -> Result<Observation<List<okilum_core::kubernetes::ReplicaSet>>, Failure> {
        Err(Failure::Cancelled)
    }

    fn services(
        &self,
        _: &Connection,
        _: &str,
        _: &Cancel,
    ) -> Result<Observation<List<okilum_core::kubernetes::Service>>, Failure> {
        Err(Failure::Cancelled)
    }

    fn slices(
        &self,
        _: &Connection,
        _: &str,
        _: &Cancel,
    ) -> Result<Observation<List<okilum_core::kubernetes::EndpointSlice>>, Failure> {
        Err(Failure::Cancelled)
    }

    fn hpas(
        &self,
        _: &Connection,
        _: &str,
        _: &Cancel,
    ) -> Result<Observation<List<okilum_core::kubernetes::HorizontalPodAutoscaler>>, Failure> {
        Err(Failure::Cancelled)
    }

    fn pod(
        &self,
        _: &Connection,
        _: &str,
        _: &str,
        _: &Cancel,
    ) -> Result<Observation<Pod>, Failure> {
        Err(Failure::Cancelled)
    }
}

fn oom_pod() -> Pod {
    use okilum_core::kubernetes::{Container, ContainerKind};
    Pod {
        meta: Meta {
            name: "api-oom-1".into(),
            namespace: Some(NAMESPACE.into()),
            uid: "uid-oom".into(),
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
            restart_count: Some(2),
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
    }
}
