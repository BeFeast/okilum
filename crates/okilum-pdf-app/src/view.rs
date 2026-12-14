//! Main GPUI view for Okilum PDF (#3378, epic #3369):
//! file list + page thumbnail strip on the left, page preview & zeroizing
//! password prompt in the center, and the v1 tool panel with output preview
//! line, job progress/cancel, and results on the right.

use self::form_panel::FormEditor;
use crate::doc_worker::{DocEvent, DocId, DocWorker, RenderKind};
use crate::jobs::{JobEvent, JobId, JobQueue};
use crate::password::{PageEntry, PasswordEntry};
use crate::tools::create::{is_image_path, CreateRequest, QueuedPage};
use crate::tools::svg::is_svg_path;
use crate::tools::{
    preview_pdf_target, PageMode, PageOptions, ToolError, ToolId, ToolInput, ToolOutcome,
    WrittenPdf,
};
use crate::APP_NAME;

mod create_panel;
mod form_panel;
mod form_text;
use gpui::{
    canvas, div, img, prelude::*, px, rgb, uniform_list, AnyElement, Bounds, Context,
    ElementInputHandler, EntityInputHandler, FocusHandle, ImageSource, KeyDownEvent,
    PathPromptOptions, Pixels, Point, RenderImage, ScrollStrategy, SharedString, Subscription,
    Task, UTF16Selection, UniformListScrollHandle, Window,
};
use okilum_pdf::pages::Rotation;
use okilum_pdf::{copy_image, ExtractedImages, OpenError, PageSize, PdfDocument, SecretString};
use secrecy::ExposeSecret;
use std::collections::VecDeque;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

const ZOOM_STEPS: [f32; 8] = [0.5, 0.75, 0.9, 1.0, 1.25, 1.5, 2.0, 2.5];
const DEFAULT_ZOOM_INDEX: usize = 3; // 100%
const BASE_PREVIEW_WIDTH: f32 = 640.0;
const THUMB_LOGICAL_WIDTH: f32 = 160.0;
const THUMB_RENDER_WIDTH: u32 = 220;
const MAX_CACHED_THUMBS: usize = 24;

enum DocState {
    Idle,
    Opening,
    Ready {
        document: Arc<PdfDocument>,
        can_replace: bool,
    },
    Locked {
        wrong: bool,
    },
    Failed(String),
}

struct OpenDoc {
    id: DocId,
    path: PathBuf,
    display_name: String,
    state: DocState,
    password: Option<SecretString>,
    worker: Option<DocWorker>,
    current_page: usize,
    preview_image: Option<(usize, u32, Arc<RenderImage>)>,
    thumbnails: VecDeque<(usize, Option<Arc<RenderImage>>)>,
}

impl OpenDoc {
    fn page_count(&self) -> Option<usize> {
        match &self.state {
            DocState::Ready { document, .. } => Some(document.sizes().len()),
            _ => None,
        }
    }

    fn is_locked(&self) -> bool {
        matches!(self.state, DocState::Locked { .. })
    }

    fn is_encrypted(&self) -> bool {
        matches!(&self.state, DocState::Ready { document, .. } if document.encryption().is_some())
    }

    fn replace_source(&self, mode: PageMode) -> Option<&Arc<PdfDocument>> {
        match &self.state {
            DocState::Ready {
                document,
                can_replace: true,
            } if mode.can_replace() => Some(document),
            _ => None,
        }
    }

    fn store_thumbnail(
        &mut self,
        page: usize,
        image: Option<Arc<RenderImage>>,
        released: &mut Vec<Arc<RenderImage>>,
    ) {
        let previous = self
            .thumbnails
            .iter()
            .position(|(cached, _)| *cached == page);
        let evicted = match previous {
            Some(index) => self.thumbnails.remove(index),
            None if self.thumbnails.len() == MAX_CACHED_THUMBS => self.thumbnails.pop_front(),
            None => None,
        };
        if let Some((_, Some(image))) = evicted {
            released.push(image);
        }
        self.thumbnails.push_back((page, image));
    }

    fn release_images(&mut self, released: &mut Vec<Arc<RenderImage>>) {
        if let Some((_, _, img)) = self.preview_image.take() {
            released.push(img);
        }
        released.extend(self.thumbnails.drain(..).filter_map(|(_, image)| image));
    }
}

struct ActiveJob {
    id: JobId,
    tool: ToolId,
    done: usize,
    total: usize,
    message: String,
    cancelling: bool,
}

enum LastResult {
    Images {
        folder: Option<PathBuf>,
        extracted: ExtractedImages,
        written_count: usize,
    },
    PagesExported {
        folder: PathBuf,
        pages: usize,
    },
    CompressNoSavings {
        original_bytes: u64,
        candidate_bytes: u64,
    },
    Pdfs {
        files: Vec<WrittenPdf>,
        incomplete: Option<String>,
    },
    Cancelled,
    Error(String),
}

struct OutputPreview {
    key: (PathBuf, ToolId, bool, PageMode),
    line: Option<String>,
    _task: Task<()>,
}

pub struct PdfAppView {
    docs: Vec<OpenDoc>,
    active_doc: Option<usize>,
    next_doc_id: u64,
    doc_tx: async_channel::Sender<DocEvent>,
    released_images: Vec<Arc<RenderImage>>,
    thumbnail_scroll: UniformListScrollHandle,
    _quit: Subscription,

    zoom_index: usize,

    password_entry: PasswordEntry,
    password_focus: FocusHandle,
    focus_password: bool,

    owner_password_entry: PasswordEntry,
    owner_password_focus: FocusHandle,

    selected_tool: ToolId,
    form_editor: Option<FormEditor>,
    page_mode: PageMode,
    page_selection: PageEntry,
    page_selection_focus: FocusHandle,
    page_rotation: Rotation,
    create_request: CreateRequest,
    create_skipped_images: bool,
    /// SVG files opened for SVG to PDF; one is converted at a time.
    svg_files: Vec<PathBuf>,
    svg_selected: usize,
    replace_original: bool,
    output_preview: Option<OutputPreview>,
    job_queue: JobQueue,
    active_job: Option<ActiveJob>,
    last_result: Option<LastResult>,
    clipboard_notice: Option<String>,
}

impl PdfAppView {
    pub fn new(initial_paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (doc_tx, doc_rx) = async_channel::unbounded::<DocEvent>();
        let (job_queue, job_rx) = JobQueue::start();

        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = doc_rx.recv().await {
                if this
                    .update(cx, |view, cx| view.handle_doc_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = job_rx.recv().await {
                if this
                    .update(cx, |view, cx| view.handle_job_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        let handle = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            let _ = handle.update(cx, |view, _| view.shutdown());
            true
        });
        let quit = cx.on_app_quit(|view, _| {
            view.shutdown();
            std::future::ready(())
        });

        let mut view = Self {
            docs: Vec::new(),
            active_doc: None,
            next_doc_id: 1,
            doc_tx,
            released_images: Vec::new(),
            thumbnail_scroll: UniformListScrollHandle::default(),
            _quit: quit,
            zoom_index: DEFAULT_ZOOM_INDEX,
            password_entry: PasswordEntry::default(),
            password_focus: cx.focus_handle(),
            focus_password: false,
            owner_password_entry: PasswordEntry::default(),
            owner_password_focus: cx.focus_handle(),
            selected_tool: ToolId::ExtractImages,
            form_editor: None,
            page_mode: PageMode::default(),
            page_selection: PageEntry::default(),
            page_selection_focus: cx.focus_handle(),
            page_rotation: Rotation::Clockwise90,
            create_request: CreateRequest::default(),
            create_skipped_images: false,
            svg_files: Vec::new(),
            svg_selected: 0,
            replace_original: false,
            output_preview: None,
            job_queue,
            active_job: None,
            last_result: None,
            clipboard_notice: None,
        };

        for path in initial_paths {
            if is_image_path(&path) {
                view.create_request.pages.push(QueuedPage::Image(path));
            } else if is_svg_path(&path) {
                view.add_svg(path);
            } else {
                view.add_path(path);
            }
        }
        if !view.create_request.pages.is_empty() {
            view.selected_tool = ToolId::CreateFromImages;
        } else if !view.svg_files.is_empty() {
            view.selected_tool = ToolId::SvgToPdf;
        }
        view.open_active_doc();
        view
    }

    fn shutdown(&mut self) {
        self.job_queue.shutdown();
        if let Some(doc) = self.active_doc.and_then(|index| self.docs.get_mut(index)) {
            doc.worker.take();
        }
    }

    fn add_svg(&mut self, path: PathBuf) {
        self.svg_selected = match self.svg_files.iter().position(|known| *known == path) {
            Some(index) => index,
            None => {
                self.svg_files.push(path);
                self.svg_files.len() - 1
            }
        };
    }

    fn add_path(&mut self, path: PathBuf) {
        if let Some(existing) = self.docs.iter().position(|d| d.path == path) {
            self.activate_doc(existing);
            return;
        }
        let display_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_string)
            .unwrap_or_else(|| path.display().to_string());
        let index = self.docs.len();
        self.docs.push(OpenDoc {
            id: DocId(0),
            path,
            display_name,
            state: DocState::Idle,
            password: None,
            worker: None,
            current_page: 0,
            preview_image: None,
            thumbnails: VecDeque::new(),
        });
        if self.active_doc.is_none() {
            self.active_doc = Some(index);
        }
    }

    fn open_active_doc(&mut self) {
        let Some(doc) = self.active_doc.and_then(|index| self.docs.get_mut(index)) else {
            return;
        };
        if !matches!(doc.state, DocState::Idle) {
            return;
        }
        let password = doc
            .password
            .as_ref()
            .map(|secret| SecretString::from(secret.expose_secret()));
        doc.id = DocId(self.next_doc_id);
        self.next_doc_id += 1;
        doc.state = DocState::Opening;
        doc.worker = Some(DocWorker::spawn(
            doc.id,
            doc.path.clone(),
            password,
            self.doc_tx.clone(),
        ));
    }

    fn activate_doc(&mut self, index: usize) {
        if self.active_doc != Some(index) {
            self.replace_original = false;
            self.form_editor = None;
            self.page_selection.edit.clear();
            if let Some(previous) = self.active_doc.and_then(|i| self.docs.get_mut(i)) {
                previous.worker.take();
                previous.release_images(&mut self.released_images);
                if matches!(previous.state, DocState::Ready { .. } | DocState::Opening) {
                    previous.state = DocState::Idle;
                    previous.id = DocId(0);
                }
            }
            self.active_doc = Some(index);
            self.thumbnail_scroll = UniformListScrollHandle::default();
        }
        self.open_active_doc();
    }

    fn select_doc(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.docs.len() {
            return;
        }
        self.activate_doc(index);
        self.password_entry.clear();
        self.owner_password_entry.clear();
        self.last_result = None;
        self.clipboard_notice = None;
        if self.docs[index].is_locked() {
            self.focus_password = true;
        } else {
            self.request_active_renders();
        }
        cx.notify();
    }

    fn close_doc(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.docs.len() {
            return;
        }
        self.replace_original = false;
        let mut removed = self.docs.remove(index);
        removed.worker.take();
        removed.release_images(&mut self.released_images);
        if self.docs.is_empty() {
            self.active_doc = None;
        } else if let Some(active) = self.active_doc {
            if active == index {
                self.active_doc = Some(index.min(self.docs.len() - 1));
                self.thumbnail_scroll = UniformListScrollHandle::default();
            } else if active > index {
                self.active_doc = Some(active - 1);
            }
        }
        self.password_entry.clear();
        self.owner_password_entry.clear();
        self.page_selection.edit.clear();
        self.last_result = None;
        self.clipboard_notice = None;
        self.open_active_doc();
        if self
            .form_editor
            .as_ref()
            .is_some_and(|form| self.active_doc.map(|i| self.docs[i].id) != Some(form.doc_id))
        {
            self.form_editor = None;
        }
        self.request_active_renders();
        cx.notify();
    }

    fn prompt_open_files(&mut self, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(SharedString::from("Open PDF files")),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = prompt.await {
                let _ = this.update(cx, |view, cx| {
                    for path in paths {
                        if is_svg_path(&path) {
                            view.add_svg(path);
                            view.selected_tool = ToolId::SvgToPdf;
                            view.last_result = None;
                        } else {
                            view.add_path(path);
                        }
                    }
                    view.open_active_doc();
                    view.request_active_renders();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn handle_doc_event(&mut self, event: DocEvent, cx: &mut Context<Self>) {
        match event {
            DocEvent::Opened {
                doc_id,
                document,
                can_replace,
            } => {
                let Some(index) = self.docs.iter().position(|d| d.id == doc_id) else {
                    return;
                };
                let doc = &mut self.docs[index];
                doc.state = DocState::Ready {
                    document,
                    can_replace,
                };
                if self.active_doc == Some(index) {
                    self.request_active_renders();
                    if self.docs[index].current_page > 0 {
                        self.thumbnail_scroll
                            .scroll_to_item(self.docs[index].current_page, ScrollStrategy::Nearest);
                    }
                }
                cx.notify();
            }
            DocEvent::OpenFailed { doc_id, error } => {
                let Some(index) = self.docs.iter().position(|d| d.id == doc_id) else {
                    return;
                };
                let doc = &mut self.docs[index];
                doc.worker = None;
                match error {
                    OpenError::NeedsPassword => {
                        doc.password = None;
                        doc.state = DocState::Locked { wrong: false };
                        if self.active_doc == Some(index) {
                            self.focus_password = true;
                        }
                    }
                    OpenError::WrongPassword => {
                        doc.password = None;
                        doc.state = DocState::Locked { wrong: true };
                        if self.active_doc == Some(index) {
                            self.focus_password = true;
                        }
                    }
                    OpenError::Unreadable => {
                        doc.state = DocState::Failed("Could not read this PDF.".into());
                    }
                    OpenError::Unsupported => {
                        doc.state = DocState::Failed(
                            "This PDF uses unsupported features or PDFium is unavailable.".into(),
                        );
                    }
                }
                cx.notify();
            }
            DocEvent::IoFailed { doc_id, message } => {
                if let Some(doc) = self.docs.iter_mut().find(|d| d.id == doc_id) {
                    doc.worker = None;
                    doc.state = DocState::Failed(message);
                    cx.notify();
                }
            }
            DocEvent::Rendered {
                doc_id,
                kind,
                page,
                width,
                image,
            } => {
                let Some(doc) = self.docs.iter_mut().find(|d| d.id == doc_id) else {
                    if let Some(img) = image {
                        self.released_images.push(img);
                    }
                    return;
                };
                match kind {
                    RenderKind::Preview => {
                        let Some(image) = image else {
                            return;
                        };
                        if let Some((_, _, old)) = doc.preview_image.replace((page, width, image)) {
                            self.released_images.push(old);
                        }
                    }
                    RenderKind::Thumbnail => {
                        doc.store_thumbnail(page, image, &mut self.released_images);
                    }
                }
                cx.notify();
            }
        }
    }

    fn handle_job_event(&mut self, event: JobEvent, cx: &mut Context<Self>) {
        match event {
            JobEvent::Started { id, tool } => {
                if let Some(job) = self
                    .active_job
                    .as_mut()
                    .filter(|j| j.id == id && !j.cancelling)
                {
                    job.message = format!("Running {}…", tool.title());
                    cx.notify();
                }
            }
            JobEvent::Progress {
                id,
                done,
                total,
                message,
            } => {
                if let Some(job) = self.active_job.as_mut().filter(|j| j.id == id) {
                    job.done = done;
                    job.total = total.max(1);
                    if !job.cancelling {
                        job.message = message;
                    }
                    cx.notify();
                }
            }
            JobEvent::Finished { id, result, .. } => {
                if self.active_job.as_ref().is_some_and(|j| j.id == id) {
                    self.active_job = None;
                }
                // A publication may have claimed the previewed filename.
                self.output_preview = None;
                self.last_result = Some(match result {
                    Ok(ToolOutcome::ImagesExtracted {
                        folder,
                        extracted,
                        written,
                    }) => LastResult::Images {
                        folder,
                        extracted,
                        written_count: written.len(),
                    },
                    Ok(ToolOutcome::PagesExported { folder, pages }) => {
                        LastResult::PagesExported { folder, pages }
                    }
                    Ok(ToolOutcome::CompressNoSavings {
                        original_bytes,
                        candidate_bytes,
                    }) => LastResult::CompressNoSavings {
                        original_bytes,
                        candidate_bytes,
                    },
                    Ok(ToolOutcome::PdfWritten { published, summary }) => LastResult::Pdfs {
                        files: vec![WrittenPdf {
                            published,
                            summary,
                            dropped: None,
                        }],
                        incomplete: None,
                    },
                    Ok(ToolOutcome::PdfsWritten { files, incomplete }) => {
                        if let Some(file) = files
                            .iter()
                            .find(|file| file.published.displaced_backup.is_some())
                        {
                            self.reload_document(&file.published.path);
                        }
                        LastResult::Pdfs { files, incomplete }
                    }
                    Err(ToolError::Cancelled) => LastResult::Cancelled,
                    Err(error) => LastResult::Error(error.to_string()),
                });
                cx.notify();
            }
        }
    }

    fn reload_document(&mut self, path: &std::path::Path) {
        let Some(index) = self.docs.iter().position(|doc| doc.path == path) else {
            return;
        };
        let doc = &mut self.docs[index];
        doc.worker.take();
        doc.release_images(&mut self.released_images);
        doc.state = DocState::Idle;
        doc.id = DocId(0);
        if self.active_doc == Some(index) {
            self.form_editor = None;
            self.thumbnail_scroll = UniformListScrollHandle::default();
            self.open_active_doc();
        }
    }

    fn preview_pixel_width(&self) -> u32 {
        ((BASE_PREVIEW_WIDTH * ZOOM_STEPS[self.zoom_index]).round() as u32).clamp(200, 2400)
    }

    fn request_active_renders(&mut self) {
        let Some(index) = self.active_doc else {
            return;
        };
        let preview_width = self.preview_pixel_width();
        let Some(doc) = self.docs.get_mut(index) else {
            return;
        };
        let DocState::Ready { document, .. } = &doc.state else {
            return;
        };
        let page_count = document.sizes().len();
        if page_count == 0 {
            return;
        }
        let page = doc.current_page.min(page_count - 1);
        doc.current_page = page;
        let Some(worker) = doc.worker.as_ref() else {
            return;
        };
        let needs_preview = match &doc.preview_image {
            Some((cached_page, cached_w, _)) => *cached_page != page || *cached_w != preview_width,
            None => true,
        };
        if needs_preview {
            worker.request_preview(page, preview_width);
        }
    }

    fn select_page(&mut self, page: usize, cx: &mut Context<Self>) {
        if let Some(doc) = self.active_doc.and_then(|i| self.docs.get_mut(i)) {
            if let Some(count) = doc.page_count() {
                doc.current_page = page.min(count.saturating_sub(1));
                self.thumbnail_scroll
                    .scroll_to_item(doc.current_page, ScrollStrategy::Nearest);
                self.request_active_renders();
                cx.notify();
            }
        }
    }

    fn step_page(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(doc) = self.active_doc.and_then(|i| self.docs.get(i)) {
            if let Some(count) = doc.page_count() {
                if count == 0 {
                    return;
                }
                let next = (doc.current_page as isize + delta).clamp(0, (count - 1) as isize);
                self.select_page(next as usize, cx);
            }
        }
    }

    fn set_zoom(&mut self, index: usize, cx: &mut Context<Self>) {
        let clamped = index.min(ZOOM_STEPS.len() - 1);
        if self.zoom_index != clamped {
            self.zoom_index = clamped;
            self.request_active_renders();
            cx.notify();
        }
    }

    fn submit_password(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.active_doc else {
            return;
        };
        if !self.docs[index].is_locked() {
            return;
        }
        let secret = self.password_entry.submit();
        let doc = &mut self.docs[index];
        doc.release_images(&mut self.released_images);
        doc.password = Some(secret);
        doc.state = DocState::Idle;
        self.open_active_doc();
        cx.notify();
    }

    fn run_selected_tool(&mut self, cx: &mut Context<Self>) {
        if self.active_job.is_some() {
            return;
        }
        let active = self.active_doc.and_then(|i| self.docs.get(i));
        let source_path = if self.selected_tool == ToolId::SvgToPdf {
            self.svg_files.get(self.svg_selected).cloned()
        } else {
            active.map(|d| d.path.clone())
        };
        let all_paths = self.docs.iter().map(|d| d.path.clone()).collect();
        let tool = self.selected_tool;
        if tool == ToolId::PageOps && self.page_block_reason().is_some() {
            return;
        }
        let page_options = PageOptions {
            mode: self.page_mode,
            selection: self.page_selection.text().to_owned(),
            selected_page: active.map_or(0, |d| d.current_page),
            rotation: self.page_rotation,
            replace_original: if self.replace_original {
                let Some(preview) = active.and_then(|doc| doc.replace_source(self.page_mode))
                else {
                    self.replace_original = false;
                    cx.notify();
                    return;
                };
                Some(Arc::clone(preview))
            } else {
                None
            },
        };
        let password = if tool == ToolId::PageOps {
            None
        } else if tool == ToolId::RemovePassword && !self.owner_password_entry.is_empty() {
            Some(self.owner_password_entry.submit())
        } else {
            active
                .and_then(|d| d.password.as_ref())
                .map(|pw| SecretString::from(pw.expose_secret()))
        };
        let form = if tool == ToolId::FillForms {
            let Some(request) = self.form_editor.as_ref().and_then(|form| form.request(cx)) else {
                return;
            };
            request
        } else {
            Default::default()
        };
        if let Some(editor) = &mut self.form_editor {
            editor.confirmed = false;
        }
        let create = if tool == ToolId::CreateFromImages {
            self.create_request.clone()
        } else {
            CreateRequest::default()
        };
        self.replace_original = false;
        self.last_result = None;
        self.clipboard_notice = None;
        let id = self.job_queue.submit(ToolInput {
            tool,
            source_path,
            all_paths,
            page_options,
            password,
            form,
            create,
            write_images_to_folder: true,
        });
        self.active_job = Some(ActiveJob {
            id,
            tool,
            done: 0,
            total: 1,
            message: format!("Queued {}…", tool.title()),
            cancelling: false,
        });
        cx.notify();
    }

    fn cancel_active_job(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self.active_job.as_mut() {
            job.cancelling = true;
            job.message = "Cancelling…".into();
            self.job_queue.cancel(job.id);
            cx.notify();
        }
    }

    fn copy_extracted_image(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(LastResult::Images { extracted, .. }) = &self.last_result else {
            return;
        };
        let Some(image) = extracted.images.get(index) else {
            return;
        };
        match copy_image(image) {
            Ok(()) => self.clipboard_notice = Some(format!("Copied {} to clipboard", image.name)),
            Err(error) => self.clipboard_notice = Some(format!("Copy failed: {error}")),
        }
        cx.notify();
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.active_doc.and_then(|i| self.docs.get(i));
        let page_info = active.and_then(|d| {
            d.page_count()
                .map(|total| (d.display_name.clone(), d.current_page + 1, total))
        });
        let zoom_pct = format!("{}%", (ZOOM_STEPS[self.zoom_index] * 100.0).round() as i32);

        div()
            .h(px(44.))
            .w_full()
            .px(px(12.))
            .bg(rgb(0xffffff))
            .border_b_1()
            .border_color(rgb(0xe2e5ea))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(0x1f2328))
                            .child(APP_NAME),
                    )
                    .child(
                        div()
                            .id("open-pdf-btn")
                            .px(px(10.))
                            .py(px(4.))
                            .rounded(px(6.))
                            .bg(rgb(0xf0f3f7))
                            .border_1()
                            .border_color(rgb(0xd0d7de))
                            .text_xs()
                            .text_color(rgb(0x1f2328))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.prompt_open_files(cx)))
                            .child("+ Open PDF"),
                    ),
            )
            .child(if let Some((name, page, total)) = page_info {
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x57606a))
                            .child(format!("{name}  —  Page {page} of {total}")),
                    )
                    .child(
                        div()
                            .id("prev-page-btn")
                            .px(px(8.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .bg(rgb(0xf0f3f7))
                            .border_1()
                            .border_color(rgb(0xd0d7de))
                            .text_xs()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.step_page(-1, cx)))
                            .child("Prev"),
                    )
                    .child(
                        div()
                            .id("next-page-btn")
                            .px(px(8.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .bg(rgb(0xf0f3f7))
                            .border_1()
                            .border_color(rgb(0xd0d7de))
                            .text_xs()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.step_page(1, cx)))
                            .child("Next"),
                    )
                    .into_any_element()
            } else {
                div()
                    .text_xs()
                    .text_color(rgb(0x57606a))
                    .child(
                        active
                            .map(|d| d.display_name.clone())
                            .unwrap_or_else(|| "No PDF open".into()),
                    )
                    .into_any_element()
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .id("zoom-out-btn")
                            .px(px(8.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .bg(rgb(0xf0f3f7))
                            .border_1()
                            .border_color(rgb(0xd0d7de))
                            .text_xs()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_zoom(this.zoom_index.saturating_sub(1), cx);
                            }))
                            .child("-"),
                    )
                    .child(
                        div()
                            .w(px(44.))
                            .text_center()
                            .text_xs()
                            .text_color(rgb(0x1f2328))
                            .child(zoom_pct),
                    )
                    .child(
                        div()
                            .id("zoom-in-btn")
                            .px(px(8.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .bg(rgb(0xf0f3f7))
                            .border_1()
                            .border_color(rgb(0xd0d7de))
                            .text_xs()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_zoom(this.zoom_index + 1, cx);
                            }))
                            .child("+"),
                    )
                    .child(
                        div()
                            .id("zoom-fit-btn")
                            .px(px(8.))
                            .py(px(3.))
                            .rounded(px(5.))
                            .bg(rgb(0xf0f3f7))
                            .border_1()
                            .border_color(rgb(0xd0d7de))
                            .text_xs()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_zoom(DEFAULT_ZOOM_INDEX, cx);
                            }))
                            .child("Fit"),
                    ),
            )
            .into_any_element()
    }

    fn render_left_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut files_col = div().flex().flex_col().gap(px(4.));
        if self.docs.is_empty() {
            files_col = files_col.child(
                div()
                    .text_xs()
                    .text_color(rgb(0x57606a))
                    .py(px(6.))
                    .child("No files opened."),
            );
        } else {
            for (ix, doc) in self.docs.iter().enumerate() {
                let selected = self.active_doc == Some(ix);
                let badge = match &doc.state {
                    DocState::Idle => String::new(),
                    DocState::Opening => "…".to_string(),
                    DocState::Ready { document, .. } => format!("{}p", document.sizes().len()),
                    DocState::Locked { .. } => "Locked".to_string(),
                    DocState::Failed(_) => "Error".to_string(),
                };
                files_col = files_col.child(
                    div()
                        .id(("file-row", ix))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(if selected {
                            rgb(0xe8f0fe)
                        } else {
                            rgb(0xf8f9fb)
                        })
                        .border_1()
                        .border_color(if selected {
                            rgb(0x2563eb)
                        } else {
                            rgb(0xe2e5ea)
                        })
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| this.select_doc(ix, cx)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(rgb(0x1f2328))
                                .child(doc.display_name.clone()),
                        )
                        .child(div().text_xs().text_color(rgb(0x57606a)).child(badge))
                        .child(
                            div()
                                .id(("close-doc", ix))
                                .px(px(4.))
                                .text_xs()
                                .text_color(rgb(0x57606a))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.close_doc(ix, cx);
                                }))
                                .child("×"),
                        ),
                );
            }
        }

        let pages = self
            .active_doc
            .and_then(|i| self.docs.get(i))
            .and_then(OpenDoc::page_count)
            .unwrap_or(0);
        let thumbs = uniform_list(
            (
                "thumbnails-list",
                self.active_doc
                    .and_then(|i| self.docs.get(i))
                    .map_or(0, |doc| doc.id.0),
            ),
            pages,
            cx.processor(|this, range: Range<usize>, _, cx| this.thumbnail_rows(range, cx)),
        )
        .track_scroll(&self.thumbnail_scroll)
        .size_full();

        div()
            .w(px(240.))
            .h_full()
            .bg(rgb(0xffffff))
            .border_r_1()
            .border_color(rgb(0xe2e5ea))
            .flex()
            .flex_col()
            .child(
                div()
                    .p(px(10.))
                    .border_b_1()
                    .border_color(rgb(0xe2e5ea))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .max_h(px(210.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(0x57606a))
                            .child(format!("Files ({})", self.docs.len())),
                    )
                    .child(
                        div()
                            .id("files-list")
                            .flex_1()
                            .overflow_y_scroll()
                            .child(files_col),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(0x57606a))
                            .child("Thumbnails"),
                    )
                    .child(div().flex_1().min_h_0().child(thumbs)),
            )
            .into_any_element()
    }

    fn thumbnail_rows(&mut self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(doc) = self.active_doc.and_then(|index| self.docs.get(index)) else {
            return Vec::new();
        };
        let DocState::Ready { document, .. } = &doc.state else {
            return Vec::new();
        };
        if let Some(worker) = &doc.worker {
            worker.request_thumbnails(
                range
                    .clone()
                    .filter(|page| !doc.thumbnails.iter().any(|(cached, _)| cached == page)),
                THUMB_RENDER_WIDTH,
            );
        }
        range
            .filter_map(|page| {
                let size = document.sizes().get(page)?;
                let ratio = if size.width > 0.0 {
                    size.height / size.width
                } else {
                    1.3
                };
                let height = (THUMB_LOGICAL_WIDTH * ratio).clamp(70.0, 220.0);
                let selected = doc.current_page == page;
                let thumb = match doc.thumbnails.iter().find(|(cached, _)| *cached == page) {
                    Some((_, Some(image))) => img(ImageSource::Render(image.clone()))
                        .w(px(THUMB_LOGICAL_WIDTH))
                        .h(px(height))
                        .into_any_element(),
                    _ => div()
                        .w(px(THUMB_LOGICAL_WIDTH))
                        .h(px(height))
                        .bg(rgb(0xf0f3f7))
                        .into_any_element(),
                };
                Some(
                    div()
                        .h(px(260.))
                        .pb(px(8.))
                        .flex()
                        .justify_center()
                        .items_center()
                        .child(
                            div()
                                .id(("thumb", page))
                                .p(px(6.))
                                .rounded(px(6.))
                                .bg(rgb(if selected { 0xe8f0fe } else { 0xffffff }))
                                .border_1()
                                .border_color(rgb(if selected { 0x2563eb } else { 0xd0d7de }))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(4.))
                                .cursor_pointer()
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.select_page(page, cx)),
                                )
                                .child(thumb)
                                .child(div().text_xs().child(format!("Page {}", page + 1))),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }

    fn render_password_prompt(
        &mut self,
        wrong: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if std::mem::take(&mut self.focus_password) {
            window.focus(&self.password_focus, cx);
        }
        let focus = self.password_focus.clone();
        let view = cx.entity();
        let register_input = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                window.handle_input(&focus, ElementInputHandler::new(bounds, view), cx);
            },
        )
        .absolute()
        .size_full();

        let bullets = self.password_entry.display();
        let empty = bullets.is_empty();
        let focused = self.password_focus.is_focused(window);

        div()
            .id("password-prompt-card")
            .w(px(380.))
            .p(px(24.))
            .rounded(px(10.))
            .bg(rgb(0xffffff))
            .border_1()
            .border_color(rgb(0xd0d7de))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(0x1f2328))
                    .child("This PDF is password-protected."),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x57606a))
                    .child("Enter the password to view or run tools on this file."),
            )
            .when(wrong, |card| {
                card.child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(0xcf222e))
                        .child("Incorrect password"),
                )
            })
            .child(
                div()
                    .id("pdf-password-input")
                    .relative()
                    .track_focus(&self.password_focus)
                    .h(px(36.))
                    .w_full()
                    .px(px(10.))
                    .rounded(px(6.))
                    .bg(rgb(0xf8f9fb))
                    .border_1()
                    .border_color(if focused {
                        rgb(0x2563eb)
                    } else {
                        rgb(0xd0d7de)
                    })
                    .flex()
                    .items_center()
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                        let key = event.keystroke.key.as_str();
                        let mods = event.keystroke.modifiers;
                        let primary = if cfg!(target_os = "macos") {
                            mods.platform
                        } else {
                            mods.control
                        };
                        match key {
                            "enter" => {
                                this.submit_password(cx);
                                cx.stop_propagation();
                            }
                            "backspace" => {
                                this.password_entry.backspace();
                                cx.notify();
                                cx.stop_propagation();
                            }
                            "escape" => {
                                this.password_entry.clear();
                                cx.notify();
                                cx.stop_propagation();
                            }
                            "a" if primary => {
                                this.password_entry.select_all();
                                cx.notify();
                                cx.stop_propagation();
                            }
                            _ => {}
                        }
                    }))
                    .child(register_input)
                    .child(
                        div()
                            .text_sm()
                            .text_color(if empty { rgb(0x8c959f) } else { rgb(0x1f2328) })
                            .child(if empty {
                                "Enter password".to_string()
                            } else {
                                bullets
                            }),
                    ),
            )
            .child(
                div()
                    .id("unlock-submit-btn")
                    .w(px(100.))
                    .py(px(7.))
                    .rounded(px(6.))
                    .bg(rgb(0x2563eb))
                    .text_center()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(0xffffff))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| this.submit_password(cx)))
                    .child("Unlock"),
            )
            .into_any_element()
    }

    fn render_preview_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let content = match self.active_doc.and_then(|i| self.docs.get(i)) {
            None => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(12.))
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(0x57606a))
                        .child("Open one or more PDF files to preview and run tools."),
                )
                .child(
                    div()
                        .id("empty-open-btn")
                        .px(px(14.))
                        .py(px(8.))
                        .rounded(px(6.))
                        .bg(rgb(0x2563eb))
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(0xffffff))
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| this.prompt_open_files(cx)))
                        .child("Open PDF…"),
                )
                .into_any_element(),
            Some(doc) => match &doc.state {
                DocState::Idle | DocState::Opening => div()
                    .text_sm()
                    .text_color(rgb(0x57606a))
                    .child(format!("Opening {}…", doc.display_name))
                    .into_any_element(),
                DocState::Locked { wrong } => {
                    let wrong = *wrong;
                    self.render_password_prompt(wrong, window, cx)
                }
                DocState::Failed(message) => div()
                    .p(px(16.))
                    .rounded(px(8.))
                    .bg(rgb(0xffffff))
                    .border_1()
                    .border_color(rgb(0xf85149))
                    .text_sm()
                    .text_color(rgb(0xcf222e))
                    .child(message.clone())
                    .into_any_element(),
                DocState::Ready { document, .. } => {
                    let page_size =
                        document
                            .sizes()
                            .get(doc.current_page)
                            .copied()
                            .unwrap_or(PageSize {
                                width: 612.0,
                                height: 792.0,
                            });
                    let logical_w = (BASE_PREVIEW_WIDTH * ZOOM_STEPS[self.zoom_index]).round();
                    let logical_h = if page_size.width > 0.0 {
                        (logical_w * page_size.height / page_size.width).round()
                    } else {
                        792.0
                    };
                    if let Some((_, _, image)) = &doc.preview_image {
                        div()
                            .p(px(4.))
                            .bg(rgb(0xffffff))
                            .border_1()
                            .border_color(rgb(0xd0d7de))
                            .child(
                                img(ImageSource::Render(image.clone()))
                                    .w(px(logical_w))
                                    .h(px(logical_h)),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .w(px(logical_w))
                            .h(px(logical_h))
                            .bg(rgb(0xffffff))
                            .border_1()
                            .border_color(rgb(0xd0d7de))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_sm()
                            .text_color(rgb(0x57606a))
                            .child(format!("Rendering page {}…", doc.current_page + 1))
                            .into_any_element()
                    }
                }
            },
        };

        div()
            .id("preview-pane")
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(rgb(0xeceef2))
            .overflow_y_scroll()
            .p(px(20.))
            .flex()
            .flex_col()
            .items_center()
            .child(content)
            .into_any_element()
    }

    fn refresh_output_preview(&mut self, cx: &mut Context<Self>) {
        let tool = self.selected_tool;
        let page_mode = self.page_mode;
        let active_path = self
            .active_doc
            .and_then(|i| self.docs.get(i))
            .map(|doc| doc.path.as_path());
        let source = match tool {
            ToolId::CreateFromImages => self.create_request.output_anchor(active_path),
            ToolId::SvgToPdf => self.svg_files.get(self.svg_selected).cloned(),
            ToolId::PageOps if page_mode == PageMode::Merge => {
                self.docs.first().map(|doc| doc.path.clone())
            }
            _ => active_path.map(ToOwned::to_owned),
        };
        let Some(source) = source else {
            self.output_preview = None;
            return;
        };
        let flatten =
            tool == ToolId::FillForms && self.form_editor.as_ref().is_some_and(|form| form.flatten);
        let key = (source.clone(), tool, flatten, page_mode);
        if self
            .output_preview
            .as_ref()
            .is_some_and(|preview| preview.key == key)
        {
            return;
        }
        let lookup = cx.background_executor().spawn(async move {
            let line = if tool == ToolId::PageOps {
                preview_pdf_target(&source, page_mode.preview_tag())
            } else {
                tool.preview_output(&source, flatten)
            };
            line.unwrap_or_else(|message| message)
        });
        let task = cx.spawn(async move |this, cx| {
            let line = lookup.await;
            let _ = this.update(cx, |view, cx| {
                if let Some(preview) = &mut view.output_preview {
                    preview.line = Some(line);
                    cx.notify();
                }
            });
        });
        // Dropping the previous UI task discards stale results even if a
        // filesystem call has already started on the background executor.
        self.output_preview = Some(OutputPreview {
            key,
            line: None,
            _task: task,
        });
    }

    fn render_tool_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let active_doc = self.active_doc.and_then(|i| self.docs.get(i));
        let tool = self.selected_tool;
        let replacing = tool == ToolId::PageOps && self.replace_original;
        let output_line = if replacing {
            "Replaces the original PDF and keeps a backup next to it."
        } else {
            match &self.output_preview {
                Some(preview) => preview.line.as_deref().unwrap_or("Checking output folder…"),
                None => tool.preview_without_source(),
            }
        };
        let active_ready = active_doc.is_some_and(|d| matches!(d.state, DocState::Ready { .. }));
        let has_pdf = active_doc.is_some();
        let active_encrypted = active_doc.is_some_and(OpenDoc::is_encrypted);
        let needs_owner_password = tool == ToolId::RemovePassword
            && active_encrypted
            && active_doc.is_some_and(|d| d.password.is_none());
        let has_inputs = match tool {
            ToolId::PageOps => self.page_block_reason().is_none(),
            ToolId::CreateFromImages => {
                !self.create_request.pages.is_empty() && self.output_preview.is_some()
            }
            ToolId::SvgToPdf => !self.svg_files.is_empty() && self.output_preview.is_some(),
            ToolId::FillForms => {
                active_ready
                    && self
                        .form_editor
                        .as_ref()
                        .is_some_and(|form| form.can_save(cx))
            }
            _ => active_ready,
        };
        let can_run = self.active_job.is_none() && has_inputs;

        let mut tabs = div().flex().flex_wrap().gap(px(6.));
        for &candidate in ToolId::TABS {
            let selected = candidate == tool
                || (tool == ToolId::ExportPng && candidate == ToolId::ExtractImages)
                || (tool == ToolId::SvgToPdf && candidate == ToolId::CreateFromImages);
            tabs = tabs.child(
                div()
                    .id(("tool-tab", candidate as usize))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(6.))
                    .bg(if selected {
                        rgb(0x2563eb)
                    } else {
                        rgb(0xf0f3f7)
                    })
                    .text_xs()
                    .text_color(if selected {
                        rgb(0xffffff)
                    } else {
                        rgb(0x1f2328)
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.selected_tool != candidate {
                            this.owner_password_entry.clear();
                            this.replace_original = false;
                        }
                        this.selected_tool = candidate;
                        cx.notify();
                    }))
                    .child(candidate.short_label()),
            );
        }

        let mut panel = div()
            .id("pdf-tools")
            .overflow_y_scroll()
            .w(px(340.))
            .h_full()
            .bg(rgb(0xffffff))
            .border_l_1()
            .border_color(rgb(0xe2e5ea))
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(0x57606a))
                            .child("Tools"),
                    )
                    .child(
                        div()
                            .id("tool-tab-compress")
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(
                                if matches!(tool, ToolId::Compress | ToolId::CompressScan) {
                                    rgb(0x2563eb)
                                } else {
                                    rgb(0x57606a)
                                },
                            )
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !matches!(
                                    this.selected_tool,
                                    ToolId::Compress | ToolId::CompressScan
                                ) {
                                    this.owner_password_entry.clear();
                                    this.replace_original = false;
                                }
                                this.selected_tool = ToolId::Compress;
                                cx.notify();
                            }))
                            .child("Compress"),
                    ),
            )
            .child(tabs)
            .child(
                div()
                    .border_t_1()
                    .border_color(rgb(0xe2e5ea))
                    .pt(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(0x1f2328))
                            .child(tool.title()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0x57606a))
                            .child(tool.description()),
                    ),
            );

        if tool == ToolId::PageOps {
            panel = panel.child(self.render_page_controls(active_doc, window, cx));
        }

        if tool == ToolId::CompressScan {
            panel = panel.child(
                div()
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(rgb(0xfff8c5))
                    .border_1()
                    .border_color(rgb(0xd4a72c))
                    .text_xs()
                    .text_color(rgb(0x1f2328))
                    .child(format!(
                        "Tradeoff: image quality is reduced (JPEG quality {}, ~{} dpi). Searchable text, page sizes, and layout are kept.",
                        okilum_pdf::ops::compress::SCAN_JPEG_QUALITY,
                        okilum_pdf::ops::compress::SCAN_TARGET_DPI as u32,
                    )),
            );
        }

        // Output preview line (always visible before running).
        panel = panel.child(
            div()
                .p(px(10.))
                .rounded(px(6.))
                .bg(rgb(0xf6f8fa))
                .border_1()
                .border_color(rgb(0xd0d7de))
                .text_xs()
                .text_color(rgb(0x1f2328))
                .child(output_line.to_owned()),
        );

        if needs_owner_password {
            let focus = self.owner_password_focus.clone();
            let view = cx.entity();
            let register_input = canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    window.handle_input(&focus, ElementInputHandler::new(bounds, view), cx);
                },
            )
            .absolute()
            .size_full();
            let bullets = self.owner_password_entry.display();
            let empty = bullets.is_empty();
            let focused = self.owner_password_focus.is_focused(window);
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .id("owner-password-label")
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(0x1f2328))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                window.focus(&this.owner_password_focus, cx);
                                cx.notify();
                            }))
                            .child("Owner password"),
                    )
                    .child(
                        div()
                            .id("owner-password-input")
                            .relative()
                            .track_focus(&self.owner_password_focus)
                            .h(px(32.))
                            .w_full()
                            .px(px(10.))
                            .rounded(px(6.))
                            .bg(rgb(0xf8f9fb))
                            .border_1()
                            .border_color(if focused {
                                rgb(0x2563eb)
                            } else {
                                rgb(0xd0d7de)
                            })
                            .flex()
                            .items_center()
                            .cursor_text()
                            .on_click(cx.listener(|this, _, window, cx| {
                                window.focus(&this.owner_password_focus, cx);
                                cx.notify();
                            }))
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                                let key = event.keystroke.key.as_str();
                                let mods = event.keystroke.modifiers;
                                let primary = if cfg!(target_os = "macos") {
                                    mods.platform
                                } else {
                                    mods.control
                                };
                                match key {
                                    "enter" => {
                                        this.run_selected_tool(cx);
                                        cx.stop_propagation();
                                    }
                                    "backspace" => {
                                        this.owner_password_entry.backspace();
                                        cx.notify();
                                        cx.stop_propagation();
                                    }
                                    "escape" => {
                                        this.owner_password_entry.clear();
                                        cx.notify();
                                        cx.stop_propagation();
                                    }
                                    "a" if primary => {
                                        this.owner_password_entry.select_all();
                                        cx.notify();
                                        cx.stop_propagation();
                                    }
                                    _ => {}
                                }
                            }))
                            .child(register_input)
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if empty { rgb(0x8c959f) } else { rgb(0x1f2328) })
                                    .child(if empty {
                                        "Enter owner password".to_string()
                                    } else {
                                        bullets
                                    }),
                            ),
                    ),
            );
        } else if tool == ToolId::RemovePassword && active_ready && !active_encrypted {
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(rgb(0x57606a))
                    .child("This PDF is not encrypted."),
            );
        }

        if tool == ToolId::FillForms && active_ready {
            panel = panel.child(self.render_form_panel(cx));
        } else if tool == ToolId::CreateFromImages {
            panel = panel.child(self.render_create_panel(has_pdf, cx));
        } else if tool == ToolId::SvgToPdf {
            panel = panel.child(self.render_svg_panel(cx));
        }

        panel = panel.child(
            div()
                .id("run-tool-btn")
                .w_full()
                .py(px(8.))
                .rounded(px(6.))
                .bg(if can_run {
                    rgb(0x2563eb)
                } else {
                    rgb(0xd0d7de)
                })
                .text_center()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(if can_run {
                    rgb(0xffffff)
                } else {
                    rgb(0x57606a)
                })
                .when(can_run, |btn| {
                    btn.cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| this.run_selected_tool(cx)))
                })
                .child(if tool == ToolId::PageOps {
                    if replacing {
                        format!("{} and Replace Original", self.page_mode.label())
                    } else {
                        format!("Run {}", self.page_mode.label())
                    }
                } else if tool == ToolId::FillForms
                    && self.form_editor.as_ref().is_some_and(|form| form.flatten)
                {
                    "Save Flattened PDF".to_owned()
                } else {
                    tool.action_label().to_owned()
                }),
        );

        let other_tool = match tool {
            ToolId::ExtractImages => Some(ToolId::ExportPng),
            ToolId::ExportPng => Some(ToolId::ExtractImages),
            ToolId::CreateFromImages if !self.svg_files.is_empty() => Some(ToolId::SvgToPdf),
            ToolId::SvgToPdf => Some(ToolId::CreateFromImages),
            ToolId::Compress => Some(ToolId::CompressScan),
            ToolId::CompressScan => Some(ToolId::Compress),
            _ => None,
        };
        if let Some(other) = other_tool {
            panel = panel.child(
                div()
                    .id("other-image-tool")
                    .text_center()
                    .text_xs()
                    .text_color(rgb(0x2563eb))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_tool = other;
                        cx.notify();
                    }))
                    .child(other.title()),
            );
        }

        // Progress & Cancel bar while a job is running.
        if let Some(job) = &self.active_job {
            let pct = ((job.done as f32 / job.total.max(1) as f32) * 100.0).clamp(0.0, 100.0);
            panel = panel.child(
                div()
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(rgb(0xf0f6ff))
                    .border_1()
                    .border_color(rgb(0x93c5fd))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(rgb(0x1f2328)).child(format!(
                                "{}: {} ({}/{})",
                                job.tool.short_label(),
                                job.message,
                                job.done,
                                job.total
                            )))
                            .child(
                                div()
                                    .id("cancel-job-btn")
                                    .px(px(8.))
                                    .py(px(3.))
                                    .rounded(px(5.))
                                    .bg(rgb(0xffffff))
                                    .border_1()
                                    .border_color(rgb(0xd0d7de))
                                    .text_xs()
                                    .text_color(rgb(0xcf222e))
                                    .cursor_pointer()
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.cancel_active_job(cx)),
                                    )
                                    .child(if job.cancelling {
                                        "Cancelling…"
                                    } else {
                                        "Cancel"
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .h(px(6.))
                            .w_full()
                            .rounded(px(3.))
                            .bg(rgb(0xdbeafe))
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(pct / 100.0))
                                    .rounded(px(3.))
                                    .bg(rgb(0x2563eb)),
                            ),
                    ),
            );
        }

        // Result / extracted images list.
        if let Some(result) = &self.last_result {
            let result_el = match result {
                LastResult::Images {
                    folder,
                    extracted,
                    written_count,
                } => {
                    let header = if extracted.images.is_empty() {
                        "0 images found".to_string()
                    } else if let Some(dir) = folder {
                        let dir_name = dir.file_name().and_then(|s| s.to_str()).unwrap_or("images");
                        format!("{written_count} images saved to {dir_name}/")
                    } else {
                        format!("{} images found", extracted.images.len())
                    };
                    let mut list = div()
                        .id("extracted-images-list")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(0x1a7f37))
                                .child(header),
                        );
                    if !extracted.skipped.is_empty() {
                        list = list.child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x9a6700))
                                .child(format!("{} image(s) skipped", extracted.skipped.len())),
                        );
                    }
                    if let Some(notice) = &self.clipboard_notice {
                        list = list.child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x2563eb))
                                .child(notice.clone()),
                        );
                    }
                    for (ix, image) in extracted.images.iter().enumerate() {
                        list = list.child(
                            div()
                                .p(px(6.))
                                .rounded(px(5.))
                                .bg(rgb(0xf8f9fb))
                                .border_1()
                                .border_color(rgb(0xe2e5ea))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(rgb(0x1f2328))
                                        .child(format!(
                                            "{} ({}×{})",
                                            image.name, image.width, image.height
                                        )),
                                )
                                .child(
                                    div()
                                        .id(("copy-img", ix))
                                        .px(px(8.))
                                        .py(px(3.))
                                        .rounded(px(4.))
                                        .bg(rgb(0xffffff))
                                        .border_1()
                                        .border_color(rgb(0xd0d7de))
                                        .text_xs()
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.copy_extracted_image(ix, cx);
                                        }))
                                        .child("Copy"),
                                ),
                        );
                    }
                    list.into_any_element()
                }
                LastResult::PagesExported { folder, pages } => {
                    let name = folder.file_name().unwrap_or(folder.as_os_str());
                    let unit = if *pages == 1 { "page" } else { "pages" };
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(0x1a7f37))
                        .child(format!(
                            "{pages} {unit} saved to {}/",
                            name.to_string_lossy()
                        ))
                        .into_any_element()
                }
                LastResult::CompressNoSavings {
                    original_bytes,
                    candidate_bytes,
                } => div()
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(rgb(0xf6f8fa))
                    .border_1()
                    .border_color(rgb(0xd0d7de))
                    .text_xs()
                    .text_color(rgb(0x1f2328))
                    .child(format!(
                        "No savings: already optimized ({} → {}). No copy created.",
                        crate::tools::compress::format_bytes(*original_bytes),
                        crate::tools::compress::format_bytes(*candidate_bytes),
                    ))
                    .into_any_element(),
                LastResult::Pdfs { files, incomplete } => {
                    let mut results = div().flex().flex_col().gap(px(8.));
                    if let Some(message) = incomplete {
                        results = results.child(
                            div()
                                .text_xs()
                                .text_color(rgb(0x9a3412))
                                .child(message.clone()),
                        );
                    }
                    for (index, file) in files.iter().enumerate() {
                        results = results.child(Self::render_written_pdf(index, file, cx));
                    }
                    results.into_any_element()
                }
                LastResult::Cancelled => div()
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(rgb(0xfff8c5))
                    .border_1()
                    .border_color(rgb(0xd4a72c))
                    .text_xs()
                    .text_color(rgb(0x4d2d00))
                    .child("Cancelled")
                    .into_any_element(),
                LastResult::Error(message) => div()
                    .p(px(10.))
                    .rounded(px(6.))
                    .bg(rgb(0xffebe9))
                    .border_1()
                    .border_color(rgb(0xff8182))
                    .text_xs()
                    .text_color(rgb(0xcf222e))
                    .child(message.clone())
                    .into_any_element(),
            };
            panel = panel.child(result_el);
        }

        panel.into_any_element()
    }
    fn render_svg_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut list = div().flex().flex_col().gap(px(4.));
        if self.svg_files.is_empty() {
            list = list.child(
                div()
                    .text_xs()
                    .text_color(rgb(0x57606a))
                    .child(ToolId::SvgToPdf.preview_without_source()),
            );
        }
        for (index, path) in self.svg_files.iter().enumerate() {
            let selected = index == self.svg_selected;
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            list = list.child(
                div()
                    .id(("svg-file", index))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(if selected {
                        rgb(0x2563eb)
                    } else {
                        rgb(0xd0d7de)
                    })
                    .bg(if selected {
                        rgb(0xeef4ff)
                    } else {
                        rgb(0xffffff)
                    })
                    .text_xs()
                    .text_color(rgb(0x1f2328))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.svg_selected != index {
                            this.svg_selected = index;
                            this.last_result = None;
                        }
                        cx.notify();
                    }))
                    .child(name),
            );
        }
        list.into_any_element()
    }

    fn render_written_pdf(index: usize, file: &WrittenPdf, cx: &mut Context<Self>) -> AnyElement {
        let path = file.published.path.clone();
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("output.pdf");
        div()
            .p(px(10.))
            .rounded(px(6.))
            .bg(rgb(0xdafbe1))
            .border_1()
            .border_color(rgb(0x4ac26b))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0x116329))
                    .child(format!(
                        "{}: {name} ({} {})",
                        file.summary,
                        file.published.pages,
                        if file.published.pages == 1 { "page" } else { "pages" },
                    )),
            )
            .children(file.published.displaced_backup.iter().map(|backup| {
                div()
                    .text_xs()
                    .text_color(rgb(0x116329))
                    .child(format!("Backup: {}", backup.display()))
            }))
            .children(file.dropped.iter().map(|summary| {
                div().text_xs().text_color(rgb(0x694210)).child(summary.clone())
            }))
            .child(
                div()
                    .id(("open-output-pdf", index))
                    .w(px(110.))
                    .py(px(4.))
                    .rounded(px(5.))
                    .bg(rgb(0xffffff))
                    .border_1()
                    .border_color(rgb(0x4ac26b))
                    .text_center()
                    .text_xs()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.add_path(path.clone());
                        if let Some(ix) = this.docs.iter().position(|d| d.path == path) {
                            let result = this.last_result.take();
                            this.select_doc(ix, cx);
                            // Keep the other split outputs available.
                            if matches!(&result, Some(LastResult::Pdfs { files, .. }) if files.len() > 1) {
                                this.last_result = result;
                            }
                        }
                    }))
                    .child("Open output"),
            )
            .into_any_element()
    }

    fn page_block_reason(&self) -> Option<&'static str> {
        if self.page_mode == PageMode::Merge {
            return (self.docs.len() < 2).then_some("Open at least two PDFs to merge.");
        }
        match self.active_doc.and_then(|i| self.docs.get(i)) {
            Some(doc) if doc.is_locked() || doc.is_encrypted() => {
                Some("This PDF is encrypted. Run Unlock first and use the unlocked copy.")
            }
            Some(doc) if matches!(doc.state, DocState::Ready { .. }) => None,
            _ => Some("Open a PDF to edit its pages."),
        }
    }

    fn render_page_controls(
        &self,
        active: Option<&OpenDoc>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut modes = div().flex().flex_wrap().gap(px(4.));
        for mode in PageMode::ALL {
            modes = modes.child(
                page_option(
                    "page-mode",
                    mode as usize,
                    mode.label(),
                    mode == self.page_mode,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.page_mode != mode {
                        this.page_mode = mode;
                        this.replace_original = false;
                        this.page_selection.edit.clear();
                    }
                    cx.notify();
                })),
            );
        }
        let mut controls = div().flex().flex_col().gap(px(6.)).child(modes);
        if let Some(reason) = self.page_block_reason() {
            return controls
                .child(div().text_xs().child(reason))
                .into_any_element();
        }
        if self.page_mode == PageMode::Merge {
            return controls
                .child(
                    div()
                        .text_xs()
                        .child(format!("{} PDFs in sidebar order", self.docs.len())),
                )
                .into_any_element();
        }

        let label = match self.page_mode {
            PageMode::Reorder => "Page order (e.g. 3, 1, 2)".to_owned(),
            PageMode::Split => "One PDF per range (e.g. 1-2, 4)".to_owned(),
            PageMode::Rotate => format!(
                "Pages (blank uses selected page {})",
                active.map_or(1, |doc| doc.current_page + 1)
            ),
            _ => "Pages (e.g. 1-2, 4)".to_owned(),
        };
        let focus = self.page_selection_focus.clone();
        let view = cx.entity();
        let register_input = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                window.handle_input(&focus, ElementInputHandler::new(bounds, view), cx);
            },
        )
        .absolute()
        .size_full();
        controls = controls.child(div().text_xs().child(label)).child(
            div()
                .id("page-selection")
                .relative()
                .track_focus(&self.page_selection_focus)
                .h(px(32.))
                .px(px(10.))
                .rounded(px(6.))
                .bg(rgb(0xf8f9fb))
                .border_1()
                .border_color(rgb(if self.page_selection_focus.is_focused(window) {
                    0x2563eb
                } else {
                    0xd0d7de
                }))
                .flex()
                .items_center()
                .overflow_hidden()
                .cursor_text()
                .on_click(cx.listener(|this, _, window, cx| {
                    window.focus(&this.page_selection_focus, cx);
                    cx.notify();
                }))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    let mods = event.keystroke.modifiers;
                    let primary = if cfg!(target_os = "macos") {
                        mods.platform
                    } else {
                        mods.control
                    };
                    match event.keystroke.key.as_str() {
                        "enter" => this.run_selected_tool(cx),
                        "backspace" => this.page_selection.edit.backspace(),
                        "a" if primary => this.page_selection.edit.select_all(),
                        "v" if primary => {
                            if let Some(text) =
                                cx.read_from_clipboard().and_then(|item| item.text())
                            {
                                this.page_selection.edit.replace(None, &text);
                            }
                        }
                        _ => return,
                    }
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(register_input)
                .child(div().text_xs().child(self.page_selection.text().to_owned())),
        );
        if self.page_mode == PageMode::Rotate {
            let mut rotations = div().flex().gap(px(4.));
            for (index, (rotation, label)) in [
                (Rotation::Clockwise90, "90°"),
                (Rotation::Rotate180, "180°"),
                (Rotation::CounterClockwise90, "270°"),
            ]
            .into_iter()
            .enumerate()
            {
                rotations = rotations.child(
                    page_option(
                        "page-rotation",
                        index,
                        label,
                        rotation == self.page_rotation,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.page_rotation = rotation;
                        cx.notify();
                    })),
                );
            }
            controls = controls.child(rotations);
        }
        if active
            .and_then(|doc| doc.replace_source(self.page_mode))
            .is_some()
        {
            let mut destinations = div().flex().gap(px(4.));
            for (index, (replace, label)) in [(false, "New file"), (true, "Replace original")]
                .into_iter()
                .enumerate()
            {
                destinations = destinations.child(
                    page_option(
                        "page-destination",
                        index,
                        label,
                        self.replace_original == replace,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.active_job.is_none() {
                            this.replace_original = replace;
                            cx.notify();
                        }
                    })),
                );
            }
            controls = controls.child(destinations);
        }
        controls.into_any_element()
    }

    fn focused_line_entry_mut(&mut self, window: &Window) -> Option<&mut PasswordEntry> {
        if self.page_selection_focus.is_focused(window) {
            return Some(&mut self.page_selection.edit);
        }
        if self
            .active_doc
            .and_then(|i| self.docs.get(i))
            .is_some_and(OpenDoc::is_locked)
        {
            Some(&mut self.password_entry)
        } else if self.owner_password_focus.is_focused(window) {
            Some(&mut self.owner_password_entry)
        } else {
            None
        }
    }

    fn focused_line_entry(&self, window: &Window) -> Option<&PasswordEntry> {
        if self.page_selection_focus.is_focused(window) {
            return Some(&self.page_selection.edit);
        }
        if self
            .active_doc
            .and_then(|i| self.docs.get(i))
            .is_some_and(OpenDoc::is_locked)
        {
            Some(&self.password_entry)
        } else if self.owner_password_focus.is_focused(window) {
            Some(&self.owner_password_entry)
        } else {
            None
        }
    }
}

fn page_option(
    id: &'static str,
    index: usize,
    label: &'static str,
    selected: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id((id, index))
        .px(px(8.))
        .py(px(4.))
        .rounded(px(5.))
        .bg(rgb(if selected { 0x2563eb } else { 0xf0f3f7 }))
        .text_color(rgb(if selected { 0xffffff } else { 0x1f2328 }))
        .text_xs()
        .cursor_pointer()
        .child(label)
}

impl EntityInputHandler for PdfAppView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        self.focused_line_entry(window).map(|entry| UTF16Selection {
            range: entry.selected.clone(),
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.focused_line_entry(window)
            .and_then(|entry| entry.marked.clone())
    }

    fn unmark_text(&mut self, window: &mut Window, _: &mut Context<Self>) {
        if let Some(entry) = self.focused_line_entry_mut(window) {
            entry.marked = None;
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.focused_line_entry_mut(window) {
            entry.replace(range, text);
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.focused_line_entry_mut(window) {
            if let Some(inserted) = entry.replace(range, text) {
                if let Some(selected) = selected {
                    let len = inserted.len();
                    entry.selected = (inserted.start + selected.start.min(len))
                        ..(inserted.start + selected.end.min(len));
                }
                entry.marked = Some(inserted);
                cx.notify();
            }
        }
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for PdfAppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_form_editor(cx);
        self.refresh_output_preview(cx);
        for image in self.released_images.drain(..) {
            let _ = window.drop_image(image);
        }
        div()
            .size_full()
            .bg(rgb(0xf6f7f9))
            .text_color(rgb(0x1f2328))
            .flex()
            .flex_col()
            .child(self.render_top_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_row()
                    .child(self.render_left_sidebar(cx))
                    .child(self.render_preview_pane(window, cx))
                    .child(self.render_tool_panel(window, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_cache_bounds_bitmaps_and_releases_evictions_to_atlas() {
        let mut doc = OpenDoc {
            id: DocId(0),
            path: "test.pdf".into(),
            display_name: "test.pdf".into(),
            state: DocState::Opening,
            password: None,
            worker: None,
            current_page: 0,
            preview_image: None,
            thumbnails: Default::default(),
        };
        let mut released = Vec::new();
        for page in 0..MAX_CACHED_THUMBS + 10 {
            let image = Arc::new(RenderImage::new(vec![image::Frame::new(
                image::RgbaImage::new(1, 1),
            )]));
            doc.store_thumbnail(page, Some(image), &mut released);
        }
        assert_eq!(doc.thumbnails.len(), MAX_CACHED_THUMBS);
        assert_eq!(released.len(), 10);
    }
}
