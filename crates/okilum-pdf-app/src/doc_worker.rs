//! Per-document background open and page-rendering worker (#3378).

use gpui::RenderImage;
use okilum_pdf::{EncryptionInfo, OpenError, PageSize, PdfDocument, SecretString};
use std::collections::VecDeque;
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

#[derive(Debug)]
pub enum DocEvent {
    Opened {
        doc_id: DocId,
        sizes: Vec<PageSize>,
        encryption: Option<EncryptionInfo>,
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
    closed: bool,
}

struct Shared {
    queue: Mutex<SharedQueue>,
    changed: Condvar,
}

pub struct DocWorker {
    shared: Arc<Shared>,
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
        let _ = std::thread::Builder::new()
            .name(format!("okilum-pdf-doc-{}", doc_id.0))
            .spawn(move || worker_loop(doc_id, path, password, worker_shared, events));
        Self { shared }
    }

    pub fn request(&self, kind: RenderKind, page: usize, px_width: u32) {
        let mut queue = self
            .shared
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if queue.closed {
            return;
        }
        let target = match kind {
            RenderKind::Preview => {
                // Keep only the latest preview request so rapid page/zoom changes stay crisp.
                queue.preview.clear();
                &mut queue.preview
            }
            RenderKind::Thumbnail => &mut queue.thumbnails,
        };
        let item = (page, px_width);
        if !target.contains(&item) {
            target.push_back(item);
        }
        self.shared.changed.notify_one();
    }
}

impl Drop for DocWorker {
    fn drop(&mut self) {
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
}

fn worker_loop(
    doc_id: DocId,
    path: PathBuf,
    password: Option<SecretString>,
    shared: Arc<Shared>,
    events: async_channel::Sender<DocEvent>,
) {
    let bytes = match std::fs::metadata(&path) {
        Ok(meta) if meta.len() > MAX_FILE_BYTES => {
            let _ = events.send_blocking(DocEvent::IoFailed {
                doc_id,
                message: format!("File exceeds 512 MiB limit: {}", path.display()),
            });
            return;
        }
        Ok(_) => match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                let _ = events.send_blocking(DocEvent::IoFailed {
                    doc_id,
                    message: format!("Cannot read {}: {error}", path.display()),
                });
                return;
            }
        },
        Err(error) => {
            let _ = events.send_blocking(DocEvent::IoFailed {
                doc_id,
                message: format!("Cannot access {}: {error}", path.display()),
            });
            return;
        }
    };

    let document = match PdfDocument::open(bytes, password.as_ref()) {
        Ok(doc) => doc,
        Err(error) => {
            let _ = events.send_blocking(DocEvent::OpenFailed { doc_id, error });
            return;
        }
    };

    if events
        .send_blocking(DocEvent::Opened {
            doc_id,
            sizes: document.sizes().to_vec(),
            encryption: document.encryption(),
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
