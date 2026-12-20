//! Daily note dialog and recovery state for the Reader harness.
use super::*;

impl ReaderView<'_> {
    pub fn daily_setup(&self) -> Option<crate::reader_daily_notes::SetupSnapshot> {
        Some(
            self.reader
                .daily_setup
                .as_ref()?
                .read(self.cx)
                .snapshot(self.cx),
        )
    }
    pub fn recovery_offer(&self) -> bool {
        self.reader.pane.recovery_offer
    }
    pub fn session_directory(&self) -> Option<PathBuf> {
        self.reader.session_directory.clone()
    }
    pub fn source_text(&self) -> Option<String> {
        self.reader.source_text(self.cx)
    }
    pub fn source_cursor(&self) -> Option<usize> {
        Some(
            self.reader
                .pane
                .editing
                .as_ref()?
                .input()
                .read(self.cx)
                .cursor(),
        )
    }
}

impl ReaderMut<'_, '_> {
    pub fn confirm_daily_folder(&mut self, value: &str) {
        let folder = self
            .reader
            .daily_setup
            .as_ref()
            .unwrap()
            .read(self.cx)
            .folder_input();
        folder.update(self.cx, |input, cx| input.set_value(value, self.window, cx));
        self.reader.confirm_daily_setup(self.window, self.cx);
    }
    pub fn start_fresh_daily_note(&mut self, root: &Path, rel: &str) {
        self.reader
            .start_fresh_daily_note(root, rel, self.window, self.cx);
    }
}
