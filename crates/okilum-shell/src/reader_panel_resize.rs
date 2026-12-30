//! Pointer-owned splitter; generic DnD forces a whole-window refresh per motion.
use super::*;
pub(super) use okilum_shell_kit::reader_panel_resize::{handle, Capture};

impl Reader {
    pub(super) fn release_panel_pointer(&mut self, window: &mut Window) {
        if let Some(id) = self.panel_capture.take() {
            if window.captured_hitbox() == Some(id) {
                window.release_pointer();
            }
        }
    }
}
