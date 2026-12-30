//! Injected delays for saved-session target validation (verify and regression tests).

use std::time::Duration;

#[cfg(any(test, debug_assertions, feature = "test-support"))]
static FRONT_WINDOW_OPENED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(any(test, debug_assertions, feature = "test-support"))]
pub fn test_reset_front_window_opened() {
    FRONT_WINDOW_OPENED.store(false, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(any(test, debug_assertions, feature = "test-support"))]
pub fn test_record_front_window_opened() {
    FRONT_WINDOW_OPENED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Optional stall before validating the saved front window's vault and note.
pub fn validation_delay() {
    #[cfg(any(test, debug_assertions, feature = "test-support"))]
    assert!(
        FRONT_WINDOW_OPENED.load(std::sync::atomic::Ordering::SeqCst),
        "the saved front window must exist before target validation runs"
    );
    if let Ok(raw) = std::env::var("OKILUM_VERIFY_SLOW_SAVED_TARGET_VALIDATION_SECS") {
        if let Ok(secs) = raw.parse::<u64>() {
            std::thread::sleep(Duration::from_secs(secs));
            return;
        }
    }
    #[cfg(any(test, debug_assertions, feature = "test-support"))]
    if let Ok(raw) = std::env::var("OKILUM_TEST_SAVED_TARGET_VALIDATION_DELAY_MS") {
        if let Ok(ms) = raw.parse::<u64>() {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_delay_requires_the_front_window_first() {
        test_reset_front_window_opened();
        let panic = std::panic::catch_unwind(validation_delay);
        assert!(panic.is_err());
        test_record_front_window_opened();
        validation_delay();
    }
}
