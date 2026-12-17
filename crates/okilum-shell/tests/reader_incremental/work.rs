//! Foreground allocation accounting for this test binary, as the app's
//! unit-test `reader_editor::work` meter counts it: every allocation on the
//! measuring thread while a scope is open, including the old copy path, rather
//! than annotations on the replacement path. The meter must be this binary's
//! global allocator, so it lives here and not in the `reader-test-support`
//! library (the app binary links that library with its own allocator).
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Work {
    pub bytes: usize,
    pub frees: usize,
}

thread_local! {
    static WORK: Cell<Option<Work>> = const { Cell::new(None) };
    static DEPTH: Cell<usize> = const { Cell::new(0) };
}

pub(crate) struct Scope(());

pub(crate) fn scope() -> Scope {
    DEPTH.with(|d| d.set(d.get() + 1));
    Scope(())
}

impl Drop for Scope {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(d.get() - 1));
    }
}

pub(crate) fn reset() {
    WORK.with(|s| s.set(Some(Work::default())));
}

pub(crate) fn take() -> Work {
    WORK.with(|s| s.replace(None).unwrap())
}

fn scoped() -> bool {
    DEPTH.try_with(|d| d.get() > 0).unwrap_or(false)
}

fn record(f: impl FnOnce(&mut Work)) {
    let _ = WORK.try_with(|slot| {
        if let Some(mut work) = slot.get() {
            f(&mut work);
            slot.set(Some(work));
        }
    });
}

struct Meter;

#[global_allocator]
static ALLOCATOR: Meter = Meter;

unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if scoped() {
            record(|work| work.bytes += layout.size());
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if scoped() {
            record(|work| work.bytes += layout.size());
        }
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if scoped() {
            record(|work| work.frees += 1);
        }
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if scoped() {
            record(|work| work.bytes += size);
        }
        unsafe { System.realloc(ptr, layout, size) }
    }
}
