//! Large code operation Reader integration harness (#3982, epic #3241).
//!
//! The #2804 multi-MB code operation and editor allocation GPUI Reader tests,
//! compiled as their own test binary against the `reader-test-support` library
//! instead of inside the app's unit-test harness. The module path keeps every
//! test name (`reader_editor::code_operations::large_tests::…`) identical to
//! its former in-app path for the shell test inventory.
//!
//! Run: `cargo test -p okilum-shell --features reader-test-support --test reader_editor_code_operations_large`.

#[cfg(target_os = "linux")]
const NATIVE_ALLOCATION: mimalloc::MiMalloc = mimalloc::MiMalloc;
#[cfg(not(target_os = "linux"))]
const NATIVE_ALLOCATION: std::alloc::System = std::alloc::System;

mod work {
    use super::NATIVE_ALLOCATION;
    use std::alloc::{GlobalAlloc, Layout};
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct Work {
        pub largest: usize,
    }

    thread_local! {
        static WORK: Cell<Option<Work>> = const { Cell::new(None) };
        static DEPTH: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) struct Scope;

    pub(crate) fn scope() -> Scope {
        DEPTH.with(|d| d.set(d.get() + 1));
        Scope
    }

    impl Drop for Scope {
        fn drop(&mut self) {
            DEPTH.with(|d| d.set(d.get() - 1));
        }
    }

    struct Meter;

    #[global_allocator]
    static ALLOCATOR: Meter = Meter;

    fn charge(bytes: usize) {
        if !DEPTH.try_with(|d| d.get() > 0).unwrap_or(false) {
            return;
        }
        let _ = WORK.try_with(|slot| {
            if let Some(mut work) = slot.get() {
                work.largest = work.largest.max(bytes);
                slot.set(Some(work));
            }
        });
    }

    unsafe impl GlobalAlloc for Meter {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            charge(layout.size());
            unsafe { NATIVE_ALLOCATION.alloc(layout) }
        }
        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            charge(layout.size());
            unsafe { NATIVE_ALLOCATION.alloc_zeroed(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { NATIVE_ALLOCATION.dealloc(ptr, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            charge(size);
            unsafe { NATIVE_ALLOCATION.realloc(ptr, layout, size) }
        }
    }

    pub(crate) fn reset() {
        WORK.with(|s| s.set(Some(Work::default())));
    }

    pub(crate) fn take() -> Work {
        WORK.with(|s| s.replace(None).unwrap())
    }
}

mod reader_editor {
    mod code_operations {
        mod large_tests;
    }
}
