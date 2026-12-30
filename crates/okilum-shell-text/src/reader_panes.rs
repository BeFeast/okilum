//! Identity of a Reader pane (#773). The panes themselves are `Reader::pane` and
//! `Reader::split` in the app crate.
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct PaneId(u64);

impl PaneId {
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(
            NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
                .expect("pane identity exhausted"),
        )
    }
}
