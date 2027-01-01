//! Reader views used by the native preview, table and dashboard harnesses (#4123).
use super::*;
use okilum_core::tasks::Index;

impl EditorReader {
    pub fn handle_link(&self, visual: &mut VisualTestContext, url: &str) {
        let weak = self.entity.downgrade();
        visual.update(|window, cx| handle_link(&weak, url, window, cx));
    }
}

impl EditorRef<'_> {
    fn preview(&self) -> &reader_files::FilePreview {
        self.reader.pane.file_preview.as_ref().unwrap()
    }
    pub fn has_watcher(&self) -> bool {
        self.reader.watcher.is_some()
    }
    pub fn has_subscription(&self) -> bool {
        self.preview().has_subscription()
    }
    pub fn live_identity(&self) -> std::sync::Weak<()> {
        self.preview().live_identity()
    }
    pub fn unavailable(&self) -> bool {
        self.preview().unavailable.is_some()
    }
    #[cfg(unix)]
    pub fn has_thumbnail(&self) -> bool {
        self.preview().thumbnail.is_some()
    }
    pub fn image_cache(&self) -> Entity<RetainAllImageCache> {
        self.preview().image_cache.clone().unwrap()
    }
    pub fn pdf_viewer(&self) -> Option<&Entity<reader_pdf::PdfViewer>> {
        self.reader.pdf_viewer()
    }
    pub fn history(&self) -> &[String] {
        self.reader.pane.navigation.history.paths()
    }
    pub fn file_menu_open(&self) -> bool {
        self.reader.file_menu.is_some()
    }
    pub fn content(&self) -> &TextViewState {
        self.reader.pane.content.read(self.cx)
    }
    pub fn tasks_index(&self) -> Option<&Arc<Index>> {
        self.reader.tasks_index.as_ref()
    }
    pub fn find_open(&self) -> bool {
        self.reader.pane.find_open
    }
    pub fn landing_complete(&self) -> bool {
        self.reader.pane.navigation.landing.position().is_none()
    }
    pub fn quick_open(&self) -> bool {
        self.reader.quick_open.open
    }
    pub fn scroll_y(&self) -> Pixels {
        self.reader.pane.typed_navigation.scroll.offset().y
    }
}

impl EditorMut<'_, '_> {
    pub fn preview_file(&mut self, rel: &str, window: &mut Window) {
        self.reader.preview_file(rel, window, self.cx);
    }
    pub fn update_content<R>(
        &mut self,
        f: impl FnOnce(&mut TextViewState, &mut Context<TextViewState>) -> R,
    ) -> R {
        self.reader.pane.content.update(self.cx, f)
    }
    pub fn focus_content(&mut self, window: &mut Window) {
        self.reader
            .pane
            .content
            .read(self.cx)
            .focus_handle()
            .clone()
            .focus(window, self.cx);
    }
    pub fn focus_reader(&mut self, window: &mut Window) {
        self.reader.focus_handle.focus(window, self.cx);
    }
    pub fn set_tasks_index(&mut self, index: Option<Arc<Index>>) {
        self.reader.tasks_index = index;
    }
    pub fn scroll_reader_key(&mut self, direction: f32, page: bool, window: &mut Window) {
        self.reader
            .scroll_reader_key(direction, page, window, self.cx);
    }
    pub fn scroll_to_heading(&mut self, text: &str) {
        let block = self
            .reader
            .pane
            .outline
            .iter()
            .find(|heading| heading.text == text)
            .unwrap()
            .target
            .block;
        self.reader.scroll_to_block(block, self.cx);
    }
    pub fn find(&mut self, query: &'static str, window: &mut Window) {
        self.reader.open_find(window, self.cx);
        self.reader
            .pane
            .find_input
            .update(self.cx, |input, cx| input.set_value(query, window, cx));
        self.reader.run_find(window, self.cx);
    }
    pub fn close_find(&mut self, window: &mut Window) {
        self.reader.close_find(window, self.cx);
    }
    pub fn set_note_source(&mut self, source: String) {
        self.reader.pane.note_canonical_source = Some(Arc::from(source));
    }
    #[cfg(unix)]
    pub fn apply_task_change(
        &mut self,
        index: Arc<Index>,
        task: okilum_core::tasks::Task,
        change: okilum_core::task_edit::Change,
        window: &mut Window,
    ) {
        self.reader
            .apply_task_change(index, task, change, window, self.cx);
    }
    pub fn start_incremental(&mut self, changes: okilum_core::Changes, window: &mut Window) {
        self.reader.start_incremental(changes, window, self.cx);
    }
    pub fn loading_active(&self) -> bool {
        self.reader.loading.as_ref().unwrap().active
    }
    pub fn incremental_initializing(&self) -> bool {
        self.reader.incremental_initializing
    }
    pub fn set_link_notice(&mut self, notice: &str) {
        self.reader.link_notice = Some(notice.into());
    }
    pub fn land_task_text(&mut self, text: &str) {
        self.reader.land_task_text(text.into(), self.cx);
    }
}
