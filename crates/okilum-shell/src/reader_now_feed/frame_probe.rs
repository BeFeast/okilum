//! #3667 layout-vault cold start: one post-frame diagnostic for the first
//! painted Now feed in the pane. Inert unless `OKILUM_NOW_FEED_DIAGNOSTICS=1`
//! (Linux only, like the #1639 editor latency stamps);
//! `scripts/perf/layout-cold-start/probe.py` reads it.
use super::*;

pub(super) const ENV: &str = "OKILUM_NOW_FEED_DIAGNOSTICS";

impl Reader {
    /// Called from `render_now_feed` with the feed it is about to draw. The
    /// first call per vault root arms a nested next-frame callback: GPUI runs
    /// next-frame callbacks before draw/present, so the inner one runs after
    /// the frame holding the feed was drawn and presented (software post-frame,
    /// never scanout). Its stamp is Linux `CLOCK_MONOTONIC`, shared with
    /// Python's `monotonic_ns`.
    pub(super) fn trace_first_now_feed_frame(
        &mut self,
        rows: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !cfg!(target_os = "linux") || self.now_feed.frame_traced == Some(self.vault_root.clone())
        {
            return;
        }
        if std::env::var(ENV).as_deref() != Ok("1") {
            return;
        }
        let Some(trace) = reader_diagnostics::trace(cx) else {
            return;
        };
        self.now_feed.frame_traced = Some(self.vault_root.clone());
        let root = self.vault_root.clone();
        let sidebar = format!("{:?}", self.sidebar.left_mode);
        cx.on_next_frame(window, move |_, window, cx| {
            let frame_ns = monotonic_ns();
            cx.on_next_frame(window, move |this, _, _| {
                let painted = this.vault_root == root
                    && this.showing_now_feed()
                    && this.now_feed_ready()
                    && !this.now_feed.ideas.open;
                trace.event(
                    "now_feed_frame",
                    serde_json::json!({
                        "outcome": if painted { "painted" } else { "superseded" },
                        "rows": rows, "sidebar": sidebar,
                        "frame_start_ns": frame_ns, "monotonic_ns": monotonic_ns(),
                    }),
                );
            });
        });
    }
}

#[cfg(target_os = "linux")]
fn monotonic_ns() -> u64 {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime initializes the correctly sized writable timespec.
    let result = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, time.as_mut_ptr()) };
    assert_eq!(result, 0, "Now feed diagnostic monotonic clock failed");
    // SAFETY: successful clock_gettime initialized time.
    let time = unsafe { time.assume_init() };
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

#[cfg(not(target_os = "linux"))]
fn monotonic_ns() -> u64 {
    0
}
