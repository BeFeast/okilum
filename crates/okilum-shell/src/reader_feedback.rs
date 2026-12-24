//! Explicit feedback drafts. Attachments are chosen by the user; nothing is
//! captured or transmitted until Send. Failed reports survive closing the independent Feedback window.
//!
//! The Feedback window and form live in `okilum_shell_platform::reader_feedback`
//! (epic #3241). This module wires app-level build/diagnostic/sprint hooks for the
//! window and recovery harnesses (#3977, #4098).
use super::*;
pub(crate) mod sprint;

pub(crate) use okilum_shell_platform::reader_feedback::{button, SendFeedback, SendSprintReport};

fn hooks() -> okilum_shell_platform::reader_feedback::FeedbackUiHooks {
    okilum_shell_platform::reader_feedback::FeedbackUiHooks {
        release_version: env!("OKILUM_RELEASE_VERSION"),
        build_version: env!("OKILUM_BUILD_VERSION"),
        source_commit: env!("OKILUM_SOURCE_COMMIT"),
        channel: updater::channel,
        test_build: version_info::test_build,
        os_version: version_info::os,
        network_failure: crate::reader_diagnostics::network_failure,
        feedback_delivery: crate::reader_diagnostics::feedback_delivery,
        window_close_requested: crate::reader_diagnostics::window_close_requested,
        feedback_log_path: crate::reader_diagnostics::feedback_log_path,
        reveal_folder: crate::reader_files::reveal,
        sprint_enabled: sprint::enabled,
        sprint_context: sprint::context,
        sprint_title: sprint::title,
        sprint_enrich: sprint::enrich,
    }
}

pub(crate) fn install(cx: &mut App) {
    okilum_shell_platform::reader_feedback::install(hooks(), cx);
}

/// Entry points for the Feedback window integration harness (#3977, epic #3241).
#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
