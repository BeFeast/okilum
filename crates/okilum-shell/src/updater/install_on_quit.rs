//! macOS Sparkle install-on-quit copy (#3805). Windows and Velopack/Linux
//! AppImage still require an explicit Restart now; only the macOS bridge arms
//! Sparkle's deferred install after a verified Ready `Dismiss` reply.

/// User-visible ready copy; the notice still offers an optional Restart now.
pub(super) const READY_MESSAGE: &str = "Update ready. The update installs when you quit Okilum.";
