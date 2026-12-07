use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowPreset {
    Last15m,
    Last1h,
    Last4h,
    Last24h,
}

impl WindowPreset {
    pub const ALL: [WindowPreset; 4] = [
        WindowPreset::Last15m,
        WindowPreset::Last1h,
        WindowPreset::Last4h,
        WindowPreset::Last24h,
    ];

    pub fn duration(self) -> time::Duration {
        match self {
            Self::Last15m => time::Duration::minutes(15),
            Self::Last1h => time::Duration::hours(1),
            Self::Last4h => time::Duration::hours(4),
            Self::Last24h => time::Duration::hours(24),
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Last15m => "Last 15 minutes",
            Self::Last1h => "Last 1 hour",
            Self::Last4h => "Last 4 hours",
            Self::Last24h => "Last 24 hours",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KubernetesSource {
    pub id: Uuid,
    pub label: String,
    pub region: String,
    pub context: String,
    pub namespace: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KibanaBinding {
    pub id: Uuid,
    pub region: String,
    pub source_id: Uuid,
    pub service_field: String,
    pub error_signature_field: String,
    #[serde(default)]
    pub dependency_field: Option<String>,
    #[serde(default)]
    pub correlation_field: Option<String>,
    #[serde(default)]
    pub promotion_marker_field: Option<String>,
    #[serde(default)]
    pub promotion_marker_value: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromotionBinding {
    pub kibana_binding_id: Uuid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub version: u8,
    #[serde(default = "default_window")]
    pub window: WindowPreset,
    #[serde(default)]
    pub kubernetes: Vec<KubernetesSource>,
    #[serde(default)]
    pub kibana: Vec<KibanaBinding>,
    #[serde(default)]
    pub promotion: Option<PromotionBinding>,
}

fn default_true() -> bool {
    true
}

fn default_window() -> WindowPreset {
    WindowPreset::Last4h
}

impl Profile {
    pub fn empty() -> Self {
        Self {
            version: 1,
            window: default_window(),
            kubernetes: Vec::new(),
            kibana: Vec::new(),
            promotion: None,
        }
    }

    pub fn synthetic_pilot() -> Self {
        Self {
            version: 1,
            window: WindowPreset::Last4h,
            kubernetes: vec![KubernetesSource {
                id: Uuid::from_u128(1),
                label: "alpha-apps".into(),
                region: "alpha".into(),
                context: "synth-alpha".into(),
                namespace: "apps".into(),
                enabled: true,
            }],
            kibana: vec![KibanaBinding {
                id: Uuid::from_u128(2),
                region: "alpha".into(),
                source_id: Uuid::from_u128(3),
                service_field: "service".into(),
                error_signature_field: "error_signature".into(),
                dependency_field: Some("dependency".into()),
                correlation_field: Some("request_id".into()),
                promotion_marker_field: Some("event_kind".into()),
                promotion_marker_value: Some("promotion".into()),
                enabled: true,
            }],
            promotion: Some(PromotionBinding {
                kibana_binding_id: Uuid::from_u128(2),
            }),
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(self.version == 1, "Unsupported on-call profile version");
        ensure!(
            self.kubernetes.len() <= 16,
            "At most 16 Kubernetes sources are supported"
        );
        ensure!(
            self.kibana.len() <= 16,
            "At most 16 Kibana bindings are supported"
        );
        for source in &self.kubernetes {
            ensure!(
                !source.label.trim().is_empty() && source.label.len() <= 128,
                "Each Kubernetes source needs a label of at most 128 bytes"
            );
            ensure!(
                !source.region.trim().is_empty() && source.region.len() <= 64,
                "Each Kubernetes source needs a region of at most 64 bytes"
            );
            ensure!(
                crate::kubernetes::valid_object_name(&source.context),
                "Invalid Kubernetes context name"
            );
            ensure!(
                crate::kubernetes::valid_namespace(&source.namespace),
                "Invalid Kubernetes namespace"
            );
        }
        for binding in &self.kibana {
            ensure!(
                !binding.region.trim().is_empty() && binding.region.len() <= 64,
                "Each Kibana binding needs a region of at most 64 bytes"
            );
            ensure!(
                !binding.service_field.trim().is_empty(),
                "Each Kibana binding needs a service field"
            );
            ensure!(
                !binding.error_signature_field.trim().is_empty(),
                "Each Kibana binding needs an error signature field"
            );
        }
        if let Some(promotion) = &self.promotion {
            ensure!(
                self.kibana
                    .iter()
                    .any(|b| b.id == promotion.kibana_binding_id),
                "Promotion binding must reference a configured Kibana binding"
            );
        }
        Ok(())
    }
}
