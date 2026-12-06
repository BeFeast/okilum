//! Read-only refresh for the on-call shift window: Kubernetes scopes and one
//! bounded Kibana page per selected binding.
use crate::kubernetes_workspace::backend::{self, next_batch, Reader};
use crate::kubernetes_workspace::model::{Data, Scope};
use gpui::BackgroundExecutor;
use okilum_core::kubernetes::{choose_namespace, Cancel, Contexts, Failure};
use okilum_core::on_call_shift::{
    self, k8s, kibana, KibanaBinding, KubernetesSource, Profile, SourceStatus, TimeWindow,
};
use okilum_core::remote_log::{
    discover::TimeRange,
    transport::{ApiKey, History, Kibana},
    Source,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::SystemTime;
use time::OffsetDateTime;

pub(crate) struct K8sOutcome {
    pub digest: on_call_shift::KubernetesDigest,
    pub findings: Vec<on_call_shift::RawFinding>,
}

pub(crate) struct KibanaOutcome {
    pub digest: on_call_shift::KibanaDigest,
    pub findings: Vec<on_call_shift::RawFinding>,
}

pub(crate) fn load_contexts(
    reader: Arc<dyn Reader>,
) -> async_channel::Receiver<Result<Contexts, Failure>> {
    backend::contexts(reader)
}

pub(crate) fn reader() -> Arc<dyn Reader> {
    #[cfg(feature = "on-call-ui-harness")]
    if let Some(reader) = super::harness::reader() {
        return reader;
    }
    backend::production()
}

pub(crate) async fn refresh_kubernetes(
    reader: Arc<dyn Reader>,
    contexts: &Contexts,
    source: &KubernetesSource,
    cancel: &Cancel,
    stop: &Arc<AtomicBool>,
    executor: &BackgroundExecutor,
) -> Result<K8sOutcome, Failure> {
    if stop.load(Ordering::Acquire) || cancel.is_cancelled() {
        return Err(Failure::Cancelled);
    }
    let connection = contexts.resolve(Some(&source.context))?;
    let choice = choose_namespace(&connection, Some(&source.namespace), None)?;
    let scope = Scope {
        connection: connection.clone(),
        namespace: choice.namespace,
    };
    let mut data = Data::new(scope);
    let tickets = backend::Tickets::take(&data);
    let receiver = backend::load(
        reader,
        data.scope.clone(),
        tickets,
        cancel.clone(),
        !source.namespace.is_empty(),
    );
    let now = SystemTime::now();
    let mut pods_status = SourceStatus::Ok;
    while let Some(batch) = next_batch(&receiver, executor).await {
        if stop.load(Ordering::Acquire) || cancel.is_cancelled() {
            return Err(Failure::Cancelled);
        }
        for loaded in batch {
            match loaded {
                backend::Loaded::Pods(ticket, result) => {
                    if data.pods.record(ticket, result.clone(), now) {
                        if let Err(failure) = result {
                            pods_status = SourceStatus::from_kubernetes_failure(&failure);
                        }
                    }
                }
                backend::Loaded::Deployments(ticket, result) => {
                    data.deployments.record(ticket, result, now);
                }
                backend::Loaded::Events(ticket, result) => {
                    data.events.record(ticket, result, now);
                }
                backend::Loaded::Done | backend::Loaded::Namespaces(_) => {}
                _ => {}
            }
        }
    }
    if stop.load(Ordering::Acquire) || cancel.is_cancelled() {
        return Err(Failure::Cancelled);
    }
    let (digest, findings) = k8s::digest_from_slots(
        source,
        &data.scope.connection,
        &data.scope.namespace,
        &data.pods,
        &data.deployments,
        &data.events,
        pods_status,
        now,
    );
    Ok(K8sOutcome { digest, findings })
}

pub(crate) async fn refresh_kibana(
    saved: &Source,
    binding: &KibanaBinding,
    profile: &Profile,
    key: ApiKey,
    window: &TimeWindow,
    stop: Arc<AtomicBool>,
    executor: &BackgroundExecutor,
) -> Result<KibanaOutcome, anyhow::Error> {
    if stop.load(Ordering::Acquire) {
        anyhow::bail!("cancelled");
    }
    #[cfg(feature = "on-call-ui-harness")]
    if super::harness::synthetic_kibana_enabled() {
        return Ok(super::harness::refresh_kibana(binding, profile, window));
    }
    if saved.id != binding.source_id {
        anyhow::bail!("Kibana binding does not match the saved source");
    }
    let mut source = saved.clone();
    source.discover.time = TimeRange {
        from: window.from.clone(),
        to: window.to.clone(),
    };
    let track_promotion = profile
        .promotion
        .as_ref()
        .is_some_and(|promo| promo.kibana_binding_id == binding.id);
    let stop_flag = stop.clone();
    let saved = saved.clone();
    let binding = binding.clone();
    let window = window.clone();
    let page = executor
        .spawn(async move {
            if stop_flag.load(Ordering::Acquire) {
                anyhow::bail!("cancelled");
            }
            let kibana = Kibana::new(&source, key, stop_flag)?;
            let mut history = History::for_source(kibana, &source)?;
            history.page()
        })
        .await?;
    if stop.load(Ordering::Acquire) {
        anyhow::bail!("cancelled");
    }
    let events: Vec<std::sync::Arc<serde_json::Value>> =
        page.events.into_iter().map(std::sync::Arc::new).collect();
    let observed = OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .ok();
    let (digest, findings) = kibana::digest_from_page(
        &binding,
        &events,
        &page.status,
        observed,
        SourceStatus::Ok,
        track_promotion,
    );
    Ok(KibanaOutcome { digest, findings })
}

pub(crate) fn production_reader() -> Arc<dyn Reader> {
    backend::production()
}

pub(crate) fn cancellation_flag() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

pub(crate) fn cancel(flag: &Arc<AtomicBool>) {
    flag.store(true, Ordering::Release);
}
