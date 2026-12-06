use super::{config::KibanaBinding, incidents::RawFinding, status::SourceStatus};
use crate::remote_log::result::ResultStatus;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignatureCount {
    pub signature: String,
    pub count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyFailure {
    pub dependency: String,
    pub detail: String,
    pub count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorrelationRef {
    pub id: String,
    pub count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromotionEvidence {
    pub detail: String,
    pub observed_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KibanaDigest {
    pub binding_id: uuid::Uuid,
    pub region: String,
    pub source_id: uuid::Uuid,
    pub observed_at: Option<String>,
    pub status: SourceStatus,
    pub loaded_rows: usize,
    pub quality: Option<ResultQuality>,
    pub signatures: Vec<SignatureCount>,
    pub dependencies: Vec<DependencyFailure>,
    pub correlations: Vec<CorrelationRef>,
    pub promotion: Option<PromotionEvidence>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultQuality {
    pub partial: bool,
    pub failed_shards: u64,
    pub label: String,
}

impl From<&ResultStatus> for ResultQuality {
    fn from(status: &ResultStatus) -> Self {
        Self {
            partial: status.incomplete(),
            failed_shards: status.failed_shards,
            label: status.window_label(),
        }
    }
}

pub fn digest_from_page(
    binding: &KibanaBinding,
    events: &[Arc<serde_json::Value>],
    quality: &ResultStatus,
    observed_at: Option<String>,
    connectivity: SourceStatus,
    track_promotion: bool,
) -> (KibanaDigest, Vec<RawFinding>) {
    let loaded_rows = events.len();
    let mut signatures: BTreeMap<String, usize> = BTreeMap::new();
    let mut dependencies: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut correlations: BTreeMap<String, usize> = BTreeMap::new();
    let mut promotion = None;
    for event in events {
        let source = event_pointer(event, "_source").or_else(|| event.as_object());
        let Some(source) = source else {
            continue;
        };
        if let Some(signature) = field_string(source, &binding.error_signature_field) {
            *signatures.entry(signature).or_default() += 1;
        }
        if let Some(dep_field) = &binding.dependency_field {
            if let (Some(dep), Some(detail)) = (
                field_string(source, dep_field),
                field_string(source, "dependency_status"),
            ) {
                if detail.to_ascii_lowercase().contains("fail") {
                    *dependencies.entry((dep, detail)).or_default() += 1;
                }
            }
        }
        if let Some(field) = &binding.correlation_field {
            if let Some(id) = field_string(source, field) {
                *correlations.entry(id).or_default() += 1;
            }
        }
        if track_promotion && promotion.is_none() {
            if let (Some(field), Some(value)) = (
                binding.promotion_marker_field.as_deref(),
                binding.promotion_marker_value.as_deref(),
            ) {
                if field_string(source, field).as_deref() == Some(value) {
                    promotion = Some(PromotionEvidence {
                        detail: field_string(source, "detail")
                            .or_else(|| field_string(source, &binding.error_signature_field))
                            .unwrap_or_else(|| "promotion event".into()),
                        observed_at: field_string(source, "@timestamp"),
                    });
                }
            }
        }
    }
    let status = if matches!(connectivity, SourceStatus::Ok) {
        SourceStatus::from_partial_quality(quality)
    } else {
        connectivity
    };
    let digest = KibanaDigest {
        binding_id: binding.id,
        region: binding.region.clone(),
        source_id: binding.source_id,
        observed_at: observed_at.clone(),
        status: status.clone(),
        loaded_rows,
        quality: Some(ResultQuality::from(quality)),
        signatures: signatures
            .into_iter()
            .map(|(signature, count)| SignatureCount { signature, count })
            .collect(),
        dependencies: dependencies
            .into_iter()
            .map(|((dependency, detail), count)| DependencyFailure {
                dependency,
                detail,
                count,
            })
            .collect(),
        correlations: correlations
            .into_iter()
            .map(|(id, count)| CorrelationRef { id, count })
            .collect(),
        promotion: promotion.clone(),
    };
    let service_field = &binding.service_field;
    let mut findings = Vec::new();
    if matches!(
        status,
        SourceStatus::Unavailable { .. } | SourceStatus::AuthRequired
    ) {
        findings.push(RawFinding::unknown_kibana(&binding.region, status.label()));
        return (digest, findings);
    }
    for sig in &digest.signatures {
        findings.push(RawFinding::kibana_signature(
            binding,
            service_field,
            events,
            &sig.signature,
            sig.count,
            observed_at.as_deref(),
        ));
    }
    for dep in &digest.dependencies {
        findings.push(RawFinding::kibana_dependency(
            binding,
            dep,
            observed_at.as_deref(),
        ));
    }
    if let Some(p) = &promotion {
        findings.push(RawFinding::promotion(binding, p, observed_at.as_deref()));
    }
    (digest, findings)
}

fn event_pointer<'a>(
    event: &'a serde_json::Value,
    key: &str,
) -> Option<&'a serde_json::Map<String, serde_json::Value>> {
    event.get(key).and_then(|v| v.as_object())
}

fn field_string(map: &serde_json::Map<String, serde_json::Value>, field: &str) -> Option<String> {
    let mut value = map.get(field)?;
    if value.is_null() {
        return None;
    }
    if let Some(array) = value.as_array() {
        value = array.first()?;
    }
    match value {
        serde_json::Value::String(text) => Some(text.clone()),
        serde_json::Value::Number(num) => Some(num.to_string()),
        serde_json::Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}
