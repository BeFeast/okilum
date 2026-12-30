//! Per-document background open and page-rendering worker (#3378).

use gpui::RenderImage;
use okilum_pdf::{OpenError, PdfDocument, SecretString};
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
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
    let bytes = match document_read_path(&path).and_then(|source| read_pdf(&source)) {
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

fn document_read_path(path: &Path) -> std::io::Result<PathBuf> {
    // Resolve aliases for the read worker only. The view and tools keep the
    // original path so the verified writer can still refuse linked targets.
    path.canonicalize()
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use okilum_pdf::{fixture, write_output, OutputCheck, OutputError, OutputTarget};
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::time::Duration;

    #[test]
    fn symlinked_parent_and_canonical_path_open_and_render() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let real = root.join("real");
        let alias = root.join("alias");
        fs::create_dir(&real).unwrap();
        symlink(&real, &alias).unwrap();
        let canonical_pdf = real.join("sample.pdf");
        fs::write(
            &canonical_pdf,
            fixture::pdf(&[(300., 400., [0.2, 0.3, 0.6])]),
        )
        .unwrap();

        for path in [alias.join("sample.pdf"), canonical_pdf.clone()] {
            let (tx, rx) = async_channel::unbounded();
            let worker = DocWorker::spawn(DocId(1), path.clone(), None, tx);
            let (result_tx, result_rx) = std::sync::mpsc::channel();
            let receiver = std::thread::spawn(move || {
                for _ in 0..2 {
                    if result_tx.send(rx.recv_blocking()).is_err() {
                        break;
                    }
                }
            });
            let opened = result_rx.recv_timeout(Duration::from_secs(5));
            worker.request_preview(0, 200);
            let rendered = result_rx.recv_timeout(Duration::from_secs(5));
            drop(worker);
            receiver.join().unwrap();
            assert!(
                matches!(opened, Ok(Ok(DocEvent::Opened { .. }))),
                "failed to open {}",
                path.display()
            );
            assert!(
                matches!(rendered, Ok(Ok(DocEvent::Rendered { image: Some(_), .. }))),
                "failed to render {}",
                path.display()
            );
            assert_eq!(document_read_path(&path).unwrap(), canonical_pdf);
        }
    }

    #[test]
    fn opening_linked_paths_does_not_redirect_writes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let outside = root.join("outside");
        fs::create_dir(&outside).unwrap();
        let canonical_pdf = outside.join("sample.pdf");
        let original = fixture::pdf(&[(300., 400., [0.2, 0.3, 0.6])]);
        fs::write(&canonical_pdf, &original).unwrap();
        let linked_dir = root.join("linked");
        let linked_pdf = root.join("link.pdf");
        symlink(&outside, &linked_dir).unwrap();
        symlink(&canonical_pdf, &linked_pdf).unwrap();

        for path in [linked_dir.join("sample.pdf"), linked_pdf] {
            let paths = crate::initial_paths(vec![path.clone().into_os_string()]);
            assert_eq!(paths, [path]);
            let error = write_output(
                &paths[0],
                &OutputTarget::Replace,
                Some(&original),
                &original,
                OutputCheck::new(),
            )
            .unwrap_err();
            assert!(matches!(error, OutputError::SymlinkOrHardLink(_)));
        }
        assert_eq!(fs::read(canonical_pdf).unwrap(), original);
    }
}
