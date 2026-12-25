//! Failed vault reads of an open dashboard are tried again (#4269): a share
//! that returns unchanged sends no file change.
use super::*;
use linked::{discovery_retry as next_pause, REFRESH_INTERVAL};

/// The vault sources to read again although no file change named them.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Reread {
    /// Item logs, questions, notes, rules: [`Sources::load`].
    pub(super) blocks: bool,
    pub(super) queue: bool,
    pub(super) rollup: bool,
    /// The day plan, news, ideas, the project template and folder offer.
    pub(super) feeds: bool,
}

impl Reread {
    const NONE: Self = Self {
        blocks: false,
        queue: false,
        rollup: false,
        feeds: false,
    };
    const ALL: Self = Self {
        blocks: true,
        queue: true,
        rollup: true,
        feeds: true,
    };
    /// Once the blocks are readable again: what else the outage may have hit.
    const REST: Self = Self {
        blocks: false,
        ..Self::ALL
    };
}

impl Dashboard {
    pub(super) fn blocks_failed(&self) -> bool {
        let fold = self.vault_blocks.control_plane.as_ref();
        self.vault_blocks.questions_unread || fold.is_some_and(|fold| fold.has_unread_logs())
    }

    fn failed_reads(&self) -> Reread {
        let blocks = self.blocks_failed();
        if self.vault_lost {
            // A missing vault reads as «no file» elsewhere: wait for its folder.
            return Reread {
                blocks,
                ..Reread::NONE
            };
        }
        Reread {
            blocks,
            queue: self.launch_queue_error.is_some(),
            rollup: matches!(
                self.rollup,
                Some(okilum_core::control_plane::RollupOutcome::Invalid { .. })
            ),
            feeds: false,
        }
    }
}

/// The user asked for a retry: read the vault again too.
pub(in crate::reader_project_navigation::t3_picker) fn retry_vault<H: Host>(
    host: &mut H,
    cx: &mut Context<H>,
) {
    let dashboard = &host.navigation().t3.dashboard;
    if dashboard.vault_load.is_some() {
        return;
    }
    let reread = if dashboard.vault_lost {
        dashboard.failed_reads()
    } else {
        Reread::ALL
    };
    read_vault(host, None, reread, cx);
}

/// After every vault read: the first good one after a failure reads the rest,
/// and a failed one is tried again after a pause that grows up to a minute.
/// Nothing is read while the dashboard is closed or the same read still runs.
pub(super) fn after_read<H: Host>(host: &mut H, recovered: bool, cx: &mut Context<H>) {
    if recovered {
        read_vault(host, None, Reread::REST, cx);
    }
    let dashboard = &mut host.navigation_mut().t3.dashboard;
    if dashboard.failed_reads() == Reread::NONE {
        dashboard.vault_retry = None;
        return;
    }
    if dashboard.vault_retry.is_some() {
        return;
    }
    dashboard.vault_retry = Some(cx.spawn(async move |this, cx| {
        let (mut pause, mut backoff) = next_pause(REFRESH_INTERVAL);
        loop {
            cx.background_executor().timer(pause).await;
            let Ok(open) = this.update(cx, |host, cx| {
                let open = viewing_t3_dashboard(host);
                if open {
                    let dashboard = &host.navigation().t3.dashboard;
                    let mut due = dashboard.failed_reads();
                    due.blocks &= dashboard.vault_load.is_none();
                    due.queue &= dashboard.launch_queue_load.is_none();
                    due.rollup &= dashboard.rollup_load.is_none();
                    read_vault(host, None, due, cx);
                }
                open
            }) else {
                return;
            };
            (pause, backoff) = next_pause(if open { backoff } else { REFRESH_INTERVAL });
        }
    }));
}
