//! GPUI as okilum-shell names it (`gpui = { package = "okilum-gpui" }`).
//!
//! Everything is gpui-pre, re-exported unchanged, with one exception:
//! `#[gpui::test]` (#1669). gpui-pre 0.3.3's test macro ends each test with
//! `cx.update(|cx| cx.quit())`, which reaches `App::quit` and the test
//! platform's no-op `quit`, never `TestAppContext::quit`. That method is
//! what frees the `VisualTestContext`s that `add_window_view` and
//! `add_empty_window` leak on purpose until the test ends. Without it each
//! test app, its windows and everything they own (Readers, vault watchers,
//! index files, threads) live until the test process exits; the full shell
//! suite accumulated more than a thousand descriptors that way.
//!
//! The replacement attribute keeps gpui-pre's macro and adds, for every
//! `&mut TestAppContext` argument, a guard that settles pending work and
//! calls `TestAppContext::quit` when the test body returns. During unwinding
//! it quits without running pending test work and preserves the original panic
//! if a shutdown callback also panics. GPUI itself is not patched.
//!
//! GPUI's entity leak detector runs when a test app is dropped. Under
//! gpui-pre's teardown it therefore ran only for apps without a
//! `VisualTestContext`. Since #3039 it runs for every test app: freeing an
//! app with windows makes a handle that outlives the app (an `Rc` cycle, a
//! thread-local) fail the test that created it.

pub use gpui::*;

/// Construct a [`KeyBinding`] resolving `secondary-` for the host OS.
/// GPUI 0.3.0's `KeyBinding::new` panics on `secondary-` without an OS.
pub fn key_binding<A: gpui::Action>(
    keystrokes: &str,
    action: A,
    context: Option<&str>,
) -> gpui::KeyBinding {
    let modifier = if cfg!(target_os = "macos") {
        "cmd-"
    } else {
        "ctrl-"
    };
    let resolved: &'static str =
        Box::leak(keystrokes.replace("secondary-", modifier).into_boxed_str());
    gpui::KeyBinding::new(resolved, action, context)
}

/// `#[gpui::test]` that also ends each `TestAppContext` it hands the test.
#[cfg(feature = "test-support")]
pub use okilum_gpui_test_macro::test;

/// gpui-pre's own test macro, for controls that need its exact teardown.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use gpui::test as upstream_test;

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub mod __test_support {
    use gpui::TestAppContext;
    use std::panic::{catch_unwind, AssertUnwindSafe};

    /// Ends a test app when the test body that received it returns.
    pub struct QuitOnTestEnd(TestAppContext);

    impl QuitOnTestEnd {
        pub fn new(cx: &TestAppContext) -> Self {
            Self(cx.clone())
        }
    }

    impl Drop for QuitOnTestEnd {
        fn drop(&mut self) {
            if std::thread::panicking() {
                cleanup_during_unwind(|| self.0.quit());
                // The upstream macro drains this queue after a normal return.
                cleanup_during_unwind(|| self.0.dispatcher.drain_tasks());
                return;
            }
            // Same order as GPUI's own teardown: let queued work finish while
            // windows still exist, then free the test contexts and shut down.
            self.0.run_until_parked();
            self.0.quit();
        }
    }

    fn cleanup_during_unwind(cleanup: impl FnOnce()) {
        if let Err(payload) = catch_unwind(AssertUnwindSafe(cleanup)) {
            // A custom payload can panic in Drop too.
            std::mem::forget(payload);
        }
    }
}

/// Whether GPUI was compiled with its `test-support` feature.
///
/// GPUI defines `HitboxId::placeholder()` only with that feature. An inherent
/// associated function shadows a trait one of the same name, so the call
/// below resolves to GPUI's when it exists and to the fallback otherwise; the
/// return type then tells which.
pub fn gpui_test_support() -> bool {
    use gpui::HitboxId;

    struct Absent;
    #[allow(dead_code)] // Unused whenever GPUI's own function exists.
    trait Fallback {
        fn placeholder() -> Absent;
    }
    impl Fallback for HitboxId {
        fn placeholder() -> Absent {
            Absent
        }
    }
    trait Probe {
        const PRESENT: bool;
    }
    impl Probe for HitboxId {
        const PRESENT: bool = true;
    }
    impl Probe for Absent {
        const PRESENT: bool = false;
    }
    fn present<T: Probe>(_: T) -> bool {
        T::PRESENT
    }
    present(HitboxId::placeholder())
}
