//! What the Feedback model takes from the app crate: the diagnostic log sink
//! and Sprint report mode. Until the app installs them, nothing is logged and
//! Sprint mode is off.
use std::sync::OnceLock;

#[derive(Clone, Copy)]
pub struct FeedbackHooks {
    /// Records a failed Feedback request in the app diagnostic log.
    pub network_failure: fn(&str, &anyhow::Error),
    /// Records the endpoint that accepted a report.
    pub feedback_delivery: fn(&str),
    /// Sprint builds title reports and add their branch context.
    pub sprint_enabled: fn() -> bool,
    pub sprint_context: fn() -> serde_json::Value,
    pub sprint_title: fn() -> String,
}

static HOOKS: OnceLock<FeedbackHooks> = OnceLock::new();

/// Installs the app's hooks once per process; later calls are ignored.
pub fn install(hooks: FeedbackHooks) {
    let _ = HOOKS.set(hooks);
}

pub(crate) mod reader_diagnostics {
    pub fn network_failure(operation: &str, error: &anyhow::Error) {
        if let Some(hooks) = super::HOOKS.get() {
            (hooks.network_failure)(operation, error);
        }
    }
    pub fn feedback_delivery(endpoint: &str) {
        if let Some(hooks) = super::HOOKS.get() {
            (hooks.feedback_delivery)(endpoint);
        }
    }
}

pub(crate) mod sprint {
    pub fn enabled() -> bool {
        super::HOOKS
            .get()
            .is_some_and(|hooks| (hooks.sprint_enabled)())
    }
    pub fn context() -> serde_json::Value {
        super::HOOKS
            .get()
            .map_or_else(|| serde_json::json!({}), |hooks| (hooks.sprint_context)())
    }
    pub fn title() -> String {
        super::HOOKS
            .get()
            .map_or_else(String::new, |hooks| (hooks.sprint_title)())
    }
}
