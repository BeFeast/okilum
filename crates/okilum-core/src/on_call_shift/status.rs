use serde::{Deserialize, Serialize};

/// Per-source outcome after one read-only refresh.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum SourceStatus {
    Ok,
    AuthRequired,
    Unavailable { detail: String },
    Partial { detail: String },
}

impl SourceStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::AuthRequired => "Authentication required",
            Self::Unavailable { .. } => "Unavailable",
            Self::Partial { .. } => "Partial",
        }
    }

    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Unavailable { detail } | Self::Partial { detail } => Some(detail.as_str()),
            Self::Ok | Self::AuthRequired => None,
        }
    }

    pub fn from_kubernetes_failure(failure: &crate::kubernetes::Failure) -> Self {
        use crate::kubernetes::Failure;
        match failure {
            Failure::AuthExpired { .. } | Failure::InteractiveLogin { .. } => Self::AuthRequired,
            Failure::Forbidden { .. } | Failure::Cancelled | Failure::TimedOut { .. } => {
                Self::Unavailable {
                    detail: failure.summary(),
                }
            }
            _ => Self::Unavailable {
                detail: failure.summary(),
            },
        }
    }

    pub fn from_auth_error(_: &crate::remote_log::result::AuthError) -> Self {
        Self::AuthRequired
    }

    pub fn from_partial_quality(quality: &crate::remote_log::result::ResultStatus) -> Self {
        if quality.incomplete() {
            Self::Partial {
                detail: quality.window_label(),
            }
        } else {
            Self::Ok
        }
    }
}
