//! Per-document background open and page-rendering worker (#3378).

use gpui::RenderImage;
use okilum_pdf::{OpenError, PdfDocument, SecretString};
use std::collections::VecDeque;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};

/// Larger files are refused up front to protect memory.
const MAX_FILE_BYTES: u64 = 512 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DocId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderKind {
    Preview,
    Thumbnail,
}

pub enum DocEvent {
    Opened {
        doc_id: DocId,
        document: Arc<PdfDocument>,
        can_replace: bool,
    },
    OpenFailed {
        doc_id: DocId,
        error: OpenError,
    },
    IoFailed {
        doc_id: DocId,
        message: String,
    },
    Rendered {
        doc_id: DocId,
        kind: RenderKind,
        page: usize,
        width: u32,
        image: Option<Arc<RenderImage>>,
    },
}

#[derive(Default)]
struct SharedQueue {
    preview: VecDeque<(usize, u32)>,
    thumbnails: VecDeque<(usize, u32)>,
    rendering_thumbnail: Option<(usize, u32)>,
    closed: bool,
}

struct Shared {
    queue: Mutex<SharedQueue>,
    changed: Condvar,
}

pub struct DocWorker {
    shared: Arc<Shared>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl DocWorker {
    pub fn spawn(
        doc_id: DocId,
        path: PathBuf,
        password: Option<SecretString>,
        events: async_channel::Sender<DocEvent>,
    ) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(SharedQueue::default()),
            changed: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = std::thread::Builder::new()
            .name(format!("okilum-pdf-doc-{}", doc_id.0))
            .spawn(move || worker_loop(doc_id, path, password, worker_shared, events))
            .expect("spawn PDF render worker");
        Self {
            shared,
            worker: Some(worker),
        }
    }

    pub fn request_preview(&self, page: usize, width: u32) {
        let mut queue = self.shared.queue.lock().unwrap();
        queue.preview.clear();
        queue.preview.push_back((page, width));
        self.shared.changed.notify_one();
    }

    pub fn request_thumbnails(&self, pages: impl Iterator<Item = usize>, width: u32) {
        let mut queue = self.shared.queue.lock().unwrap();
        let rendering = queue.rendering_thumbnail;
        queue.thumbnails.clear();
        queue.thumbnails.extend(
            pages
                .map(|page| (page, width))
                .filter(|item| Some(*item) != rendering),
        );
        self.shared.changed.notify_one();
    }
}

impl Drop for DocWorker {
    fn drop(&mut self) {
        {
            let mut queue = self
                .shared
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue.closed = true;
            queue.preview.clear();
            queue.thumbnails.clear();
            self.shared.changed.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn worker_loop(
    doc_id: DocId,
    path: PathBuf,
    password: Option<SecretString>,
    shared: Arc<Shared>,
    events: async_channel::Sender<DocEvent>,
) {
    let bytes = match read_pdf(&path) {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = events.send_blocking(DocEvent::IoFailed {
                doc_id,
                message: format!("Cannot read {}: {error}", path.display()),
            });
            return;
        }
    };

    let document = Arc::new(match PdfDocument::open(bytes, password.as_ref()) {
        Ok(doc) => doc,
        Err(error) => {
            let _ = events.send_blocking(DocEvent::OpenFailed { doc_id, error });
            return;
        }
    });
    let can_replace = document.encryption().is_none() && matches!(document.has_form(), Ok(false));

    if events
        .send_blocking(DocEvent::Opened {
            doc_id,
            document: Arc::clone(&document),
            can_replace,
        })
        .is_err()
    {
        return;
    }

    loop {
        let (kind, page, width) = {
            let mut queue = shared
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            loop {
                if queue.closed {
                    return;
                }
                if let Some((page, width)) = queue.preview.pop_front() {
                    break (RenderKind::Preview, page, width);
                }
                if let Some((page, width)) = queue.thumbnails.pop_front() {
                    queue.rendering_thumbnail = Some((page, width));
                    break (RenderKind::Thumbnail, page, width);
                }
                queue = shared
                    .changed
                    .wait(queue)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };

        let image = document.render(page, width).and_then(|bitmap| {
            let buffer = image::RgbaImage::from_raw(bitmap.width, bitmap.height, bitmap.bgra)?;
            Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
        });

        if kind == RenderKind::Thumbnail {
            shared.queue.lock().unwrap().rendering_thumbnail = None;
        }
        if events
            .send_blocking(DocEvent::Rendered {
                doc_id,
                kind,
                page,
                width,
                image,
            })
            .is_err()
        {
            return;
        }
    }
}

pub(crate) fn check_pdf_size(path: &std::path::Path) -> std::io::Result<u64> {
    use std::io::{Error, ErrorKind};

    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(Error::new(ErrorKind::InvalidInput, "Expected a PDF file"));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "File exceeds 512 MiB limit",
        ));
    }
    Ok(metadata.len())
}

pub(crate) fn read_pdf(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(check_pdf_size(path)? as usize);
    std::fs::File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "File exceeds 512 MiB limit",
        ));
    }
    Ok(bytes)
}
