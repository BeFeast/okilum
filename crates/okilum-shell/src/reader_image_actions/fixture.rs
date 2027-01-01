//! Fixture entry points for `tests/reader.rs` (`reader_image_actions`) (epic
//! #3241). Compiled only into the `reader-test-support` library; the Reader is
//! reached through `reader_editor_fixture::EditorReader`.
use super::TargetExt as _;
use crate::reader_editor::fixture::{EditorMut, EditorRef};
use gpui::Window;
use gpui_component::{input::EditorState, native_menu::NativeMenu};
use okilum_core::render::image_reference::ImageReference;
pub use okilum_shell_viewers::reader_image_actions::{Command, ImageCommand, Target};

/// The source editor's image under the caret, as its context menu reads it.
#[derive(Clone, Default)]
pub struct SourceFacts(super::SourceFacts);

impl SourceFacts {
    pub fn refresh(&self, reader: &EditorRef<'_>, input: &EditorState, markdown: bool) {
        self.0.refresh(reader.reader, input, markdown);
    }
    pub fn selected(&self) -> Option<Target> {
        self.0 .0.borrow().selected().cloned()
    }
    pub fn menu(&self, menu: NativeMenu) -> NativeMenu {
        self.0.menu(menu)
    }
}

impl EditorRef<'_> {
    pub fn image_reference(&self, image: &ImageReference) -> Target {
        Target::reference(self.reader, image)
    }
    pub fn image_target_matches(&self, target: &Target) -> bool {
        target.matches(self.reader)
    }
}

impl EditorMut<'_, '_> {
    pub fn open_source_image_at(
        &mut self,
        source: &str,
        offset: usize,
        window: &mut Window,
    ) -> bool {
        self.reader
            .open_source_image_at(source, offset, window, self.cx)
    }
    pub fn open_source_find(&mut self) {
        self.reader.open_source_find(self.cx);
    }
}
