//! PDFium library loading, document registry and the single process-wide engine thread.

use crate::doc::{EncryptionInfo, OpenError, Permissions};
use crate::render::PageSize;
use pdfium_render::prelude::{
    Pdfium, PdfiumInternalError, PdfiumLibraryBindings, PdfiumLibraryBindingsAccessor,
    FPDF_DOCUMENT, FPDF_PAGE, FPDF_TEXTPAGE, FS_SIZEF,
};
use secrecy::{ExposeSecret, SecretString};
use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, c_void, OsStr};
use std::path::{Path, PathBuf};
use std::ptr::null;
use std::sync::{mpsc, OnceLock};
use zeroize::Zeroizing;

type LoadDocument = unsafe extern "system" fn(*const c_void, usize, *const c_char) -> FPDF_DOCUMENT;

/// Per-application search rules for the bundled PDFium dynamic library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibraryLocation {
    /// Linux package subdirectory under `../lib/<app_lib_subdir>`
    /// (for example `"okilum"` or `"okilum-pdf"`).
    pub app_lib_subdir: &'static str,
}

impl LibraryLocation {
    pub const fn new(app_lib_subdir: &'static str) -> Self {
        Self { app_lib_subdir }
    }

    /// Candidate paths for the bundled PDFium library relative to `exe`.
    pub fn search_paths_for_exe(&self, exe: &Path) -> Vec<PathBuf> {
        let name = Pdfium::pdfium_platform_library_name();
        #[cfg_attr(not(any(test, feature = "test-support")), allow(unused_mut))]
        let mut paths = platform_paths_for_exe(
            exe,
            &name,
            self.app_lib_subdir,
            cfg!(target_os = "macos"),
            cfg!(target_os = "linux"),
        );
        #[cfg(any(test, feature = "test-support"))]
        if exe.parent().is_some() {
            if let Some(path) = std::env::var_os("OKILUM_PDFIUM_TEST_LIBRARY") {
                let path = PathBuf::from(path);
                if path.is_absolute() {
                    paths.push(path);
                }
            }
        }
        paths
    }

    /// Candidate paths for the bundled PDFium library relative to the current executable.
    pub fn search_paths(&self) -> Vec<PathBuf> {
        std::env::current_exe()
            .ok()
            .map(|exe| self.search_paths_for_exe(&exe))
            .unwrap_or_default()
    }
}

impl Default for LibraryLocation {
    fn default() -> Self {
        Self::new("okilum")
    }
}

pub(crate) fn platform_paths_for_exe(
    exe: &Path,
    library_name: &OsStr,
    app_lib_subdir: &str,
    is_macos: bool,
    is_linux: bool,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(parent) = exe.parent() {
        if is_macos {
            paths.push(parent.join("../Frameworks").join(library_name));
        }
        if is_linux {
            if !app_lib_subdir.is_empty() {
                paths.push(
                    parent
                        .join("../lib")
                        .join(app_lib_subdir)
                        .join(library_name),
                );
            }
            paths.push(parent.join("../lib").join(library_name));
        }
        paths.push(parent.join(library_name));
        // Cargo test binaries are in the profile's deps directory.
        if parent.ends_with("deps") {
            paths.push(parent.join("..").join(library_name));
        }
    }
    paths
}

static LIBRARY_LOCATION: OnceLock<LibraryLocation> = OnceLock::new();

/// Configure the bundled PDFium search location before the engine thread starts.
///
/// Calling again with the same location succeeds; calling with a different
/// location after one was already fixed returns `Err` with the active location.
pub fn configure_library_location(location: LibraryLocation) -> Result<(), LibraryLocation> {
    let active = *LIBRARY_LOCATION.get_or_init(|| location);
    if active == location {
        Ok(())
    } else {
        Err(active)
    }
}

/// Active bundled PDFium search location for this process.
pub fn library_location() -> LibraryLocation {
    *LIBRARY_LOCATION.get_or_init(LibraryLocation::default)
}

pub(crate) struct RegisteredDocument {
    pub(crate) handle: FPDF_DOCUMENT,
    // PDFium may read this buffer at any time until FPDF_CloseDocument.
    bytes: Vec<u8>,
    pub(crate) allow_copy: bool,
}

/// Process-wide PDFium state owned exclusively by the `okilum-pdfium` thread.
pub struct Engine {
    pdfium: Pdfium,
    load_document: LoadDocument,
    _library: libloading::Library,
    documents: HashMap<u64, RegisteredDocument>,
    next_id: u64,
}

impl Engine {
    fn start(location: &LibraryLocation) -> Result<Self, OpenError> {
        for path in location.search_paths() {
            if !path.is_file() {
                continue;
            }
            // All paths are resolved relative to the installed or built executable.
            let Ok(bindings) = Pdfium::bind_to_library(&path) else {
                continue;
            };
            // pdfium-render's string adapter allocates a CString with an ordinary
            // destructor. Use the native entry point for the password buffer.
            let Ok(library) = (unsafe { libloading::Library::new(&path) }) else {
                continue;
            };
            let Ok(load_document) = (unsafe {
                library
                    .get::<LoadDocument>(b"FPDF_LoadMemDocument64\0")
                    .map(|symbol| *symbol)
            }) else {
                continue;
            };
            let pdfium = Pdfium::new(bindings);
            return Ok(Self {
                pdfium,
                load_document,
                _library: library,
                documents: HashMap::new(),
                next_id: 0,
            });
        }
        Err(OpenError::Unsupported)
    }

    /// High-level `pdfium-render` entry point bound to the loaded PDFium library.
    pub fn pdfium(&self) -> &Pdfium {
        &self.pdfium
    }

    /// Raw `pdfium-render` library bindings on the engine thread.
    pub fn bindings(&self) -> &dyn PdfiumLibraryBindings {
        self.pdfium.bindings()
    }

    /// Number of open documents currently held in the engine registry.
    pub fn document_count(&self) -> usize {
        self.documents.len()
    }

    /// Whether document `id` is currently open in the engine registry.
    pub fn contains_document(&self, id: u64) -> bool {
        self.documents.contains_key(&id)
    }

    pub(crate) fn open_document(
        &mut self,
        bytes: Vec<u8>,
        password: Option<&SecretString>,
    ) -> Result<(u64, Vec<PageSize>, Option<EncryptionInfo>), OpenError> {
        let password = password
            .map(|secret| {
                let bytes = secret.expose_secret().as_bytes();
                if bytes.contains(&0) {
                    return Err(OpenError::WrongPassword);
                }
                let mut terminated = Zeroizing::new(Vec::with_capacity(bytes.len() + 1));
                terminated.extend_from_slice(bytes);
                terminated.push(0);
                Ok(terminated)
            })
            .transpose()?;
        let api = self.pdfium.bindings();
        let handle = unsafe {
            (self.load_document)(
                bytes.as_ptr().cast(),
                bytes.len(),
                password.as_ref().map_or(null(), |p| p.as_ptr().cast()),
            )
        };
        if handle.is_null() {
            let code = unsafe { api.FPDF_GetLastError() } as isize;
            return Err(if code == PdfiumInternalError::PasswordError as isize {
                if password.is_some() {
                    OpenError::WrongPassword
                } else {
                    OpenError::NeedsPassword
                }
            } else if code == PdfiumInternalError::SecurityError as isize {
                OpenError::Unsupported
            } else {
                OpenError::Unreadable
            });
        }
        let count = unsafe { api.FPDF_GetPageCount(handle) };
        let sizes = (0..count)
            .map(|index| {
                let mut size = FS_SIZEF {
                    width: 0.,
                    height: 0.,
                };
                if unsafe { api.FPDF_GetPageSizeByIndexF(handle, index, &mut size) } == 0
                    || !size.width.is_finite()
                    || !size.height.is_finite()
                    || size.width <= 0.
                    || size.height <= 0.
                {
                    return Err(OpenError::Unreadable);
                }
                Ok(PageSize {
                    width: size.width,
                    height: size.height,
                })
            })
            .collect::<Result<Vec<_>, _>>();
        let sizes = match sizes {
            Ok(sizes) if !sizes.is_empty() => sizes,
            _ => {
                unsafe { api.FPDF_CloseDocument(handle) };
                return Err(OpenError::Unreadable);
            }
        };
        let revision = unsafe { api.FPDF_GetSecurityHandlerRevision(handle) };
        let encryption = (revision >= 0).then(|| {
            // Only an explicit nonempty credential can grant owner privileges.
            let bits = unsafe {
                if password.as_ref().is_some_and(|p| p.len() > 1) {
                    api.FPDF_GetDocPermissions(handle)
                } else {
                    api.FPDF_GetDocUserPermissions(handle)
                }
            };
            EncryptionInfo {
                revision,
                permissions: Permissions {
                    print: bits & (1 << 2) != 0,
                    modify: bits & (1 << 3) != 0,
                    copy: bits & (1 << 4) != 0,
                },
            }
        });
        let id = self.next_id;
        self.next_id += 1;
        self.documents.insert(
            id,
            RegisteredDocument {
                handle,
                bytes,
                allow_copy: encryption.is_none_or(|info| info.permissions.copy),
            },
        );
        Ok((id, sizes, encryption))
    }

    /// Whether document `id` allows copying content, or `None` when it is not open.
    pub(crate) fn allow_copy(&self, id: u64) -> Option<bool> {
        self.documents.get(&id).map(|document| document.allow_copy)
    }

    pub(crate) fn document_handle(&self, id: u64) -> Option<FPDF_DOCUMENT> {
        self.documents.get(&id).map(|document| document.handle)
    }

    pub(crate) fn matches_document_bytes(&self, id: u64, bytes: &[u8]) -> bool {
        self.documents
            .get(&id)
            .is_some_and(|doc| doc.bytes == bytes)
    }

    /// Register a new, empty PDFium document (`FPDF_CreateNewDocument`).
    pub(crate) fn create_document(&mut self) -> Option<u64> {
        let handle = unsafe { self.pdfium.bindings().FPDF_CreateNewDocument() };
        if handle.is_null() {
            return None;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.documents.insert(
            id,
            RegisteredDocument {
                handle,
                bytes: Vec::new(),
                allow_copy: true,
            },
        );
        Some(id)
    }

    /// Open a raw `FPDF_DOCUMENT` handle on the engine thread using the
    /// zeroizing password loader. The caller owns `handle` and must close it
    /// with `FPDF_CloseDocument` while `bytes` remains alive and unmoved.
    pub(crate) fn load_raw_document(
        &self,
        bytes: &[u8],
        password: Option<&SecretString>,
    ) -> Result<(FPDF_DOCUMENT, bool), OpenError> {
        let password = password
            .map(|secret| {
                let bytes = secret.expose_secret().as_bytes();
                if bytes.contains(&0) {
                    return Err(OpenError::WrongPassword);
                }
                let mut terminated = Zeroizing::new(Vec::with_capacity(bytes.len() + 1));
                terminated.extend_from_slice(bytes);
                terminated.push(0);
                Ok(terminated)
            })
            .transpose()?;
        let api = self.pdfium.bindings();
        let handle = unsafe {
            (self.load_document)(
                bytes.as_ptr().cast(),
                bytes.len(),
                password.as_ref().map_or(null(), |p| p.as_ptr().cast()),
            )
        };
        if handle.is_null() {
            let code = unsafe { api.FPDF_GetLastError() } as isize;
            return Err(if code == PdfiumInternalError::PasswordError as isize {
                if password.is_some() {
                    OpenError::WrongPassword
                } else {
                    OpenError::NeedsPassword
                }
            } else if code == PdfiumInternalError::SecurityError as isize {
                OpenError::Unsupported
            } else {
                OpenError::Unreadable
            });
        }
        let has_nonempty_password = password.as_ref().is_some_and(|p| p.len() > 1);
        Ok((handle, has_nonempty_password))
    }

    pub(crate) fn close_document(&mut self, id: u64) {
        if let Some(source) = self.documents.remove(&id) {
            unsafe { self.pdfium.bindings().FPDF_CloseDocument(source.handle) };
        }
    }

    pub(crate) fn page<R>(
        &self,
        id: u64,
        index: usize,
        f: impl FnOnce(FPDF_PAGE, &dyn PdfiumLibraryBindings, &RegisteredDocument) -> R,
    ) -> Option<R> {
        let source = self.documents.get(&id)?;
        let api = self.pdfium.bindings();
        // All handles are created, used and closed here on the engine thread.
        let page = unsafe { api.FPDF_LoadPage(source.handle, index.try_into().ok()?) };
        if page.is_null() {
            return None;
        }
        let result = f(page, api, source);
        unsafe { api.FPDF_ClosePage(page) };
        Some(result)
    }

    pub(crate) fn text<R>(
        &self,
        id: u64,
        index: usize,
        f: impl FnOnce(FPDF_PAGE, FPDF_TEXTPAGE, &dyn PdfiumLibraryBindings, &RegisteredDocument) -> R,
    ) -> Option<R> {
        self.page(id, index, |page, api, source| {
            let text = unsafe { api.FPDFText_LoadPage(page) };
            if text.is_null() {
                return None;
            }
            let result = f(page, text, api, source);
            unsafe { api.FPDFText_ClosePage(text) };
            Some(result)
        })
        .flatten()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let api = self.pdfium.bindings();
        for (_, source) in self.documents.drain() {
            unsafe { api.FPDF_CloseDocument(source.handle) };
        }
    }
}

trait EngineTask: Send {
    fn run(&mut self, engine: &mut Engine);
}

type Command = Box<dyn EngineTask>;

enum QueueEntry {
    Render(Command),
    Job(Command),
}

/// Look ahead for a render while preserving submission order within each lane.
/// The single receiver owns all queued borrows and drops them if it shuts down.
fn next_command(
    receive: &mpsc::Receiver<QueueEntry>,
    jobs: &mut VecDeque<Command>,
) -> Option<Command> {
    loop {
        let entry = match receive.try_recv() {
            Ok(entry) => entry,
            Err(_) => {
                if let Some(job) = jobs.pop_front() {
                    return Some(job);
                }
                receive.recv().ok()?
            }
        };
        match entry {
            QueueEntry::Render(render) => return Some(render),
            QueueEntry::Job(job) => jobs.push_back(job),
        }
    }
}

#[test]
fn renders_overtake_jobs_in_submission_order() {
    struct Record(u8, mpsc::Sender<u8>);

    impl EngineTask for Record {
        fn run(&mut self, _: &mut Engine) {
            self.1.send(self.0).unwrap();
        }
    }

    with_engine(|engine| {
        let (send, receive) = mpsc::channel();
        let (record, recorded) = mpsc::channel();
        send.send(QueueEntry::Job(Box::new(Record(1, record.clone()))))
            .ok()
            .unwrap();
        send.send(QueueEntry::Job(Box::new(Record(2, record.clone()))))
            .ok()
            .unwrap();
        send.send(QueueEntry::Render(Box::new(Record(3, record.clone()))))
            .ok()
            .unwrap();
        send.send(QueueEntry::Render(Box::new(Record(4, record))))
            .ok()
            .unwrap();
        drop(send);

        let mut jobs = VecDeque::new();
        while let Some(mut command) = next_command(&receive, &mut jobs) {
            command.run(engine);
        }
        assert_eq!(recorded.try_iter().collect::<Vec<_>>(), [3, 4, 1, 2]);
    })
    .unwrap();
}

struct CloseTask(u64);

impl EngineTask for CloseTask {
    fn run(&mut self, engine: &mut Engine) {
        engine.close_document(self.0);
    }
}

struct SyncJob<F, R> {
    // RFC 1857 field drop order drops `job` BEFORE `done` if `SyncJob` is ever
    // dropped without running, so borrows inside `F` end before `finished.recv()` unblocks.
    job: Option<F>,
    done: mpsc::SyncSender<std::thread::Result<R>>,
}

impl<F, R> EngineTask for SyncJob<F, R>
where
    F: FnOnce(&mut Engine) -> R + Send,
    R: Send,
{
    fn run(&mut self, engine: &mut Engine) {
        if let Some(job) = self.job.take() {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(engine)));
            let _ = self.done.send(outcome);
        }
    }
}

fn queue() -> Result<&'static mpsc::Sender<QueueEntry>, OpenError> {
    static ENGINE: OnceLock<Result<mpsc::Sender<QueueEntry>, OpenError>> = OnceLock::new();
    ENGINE
        .get_or_init(|| {
            let location = library_location();
            let (send, receive) = mpsc::channel::<QueueEntry>();
            let (started, startup) = mpsc::sync_channel(1);
            std::thread::Builder::new()
                .name("okilum-pdfium".into())
                .spawn(move || match Engine::start(&location) {
                    Ok(mut engine) => {
                        let _ = started.send(Ok(()));
                        let mut jobs = VecDeque::new();
                        while let Some(mut command) = next_command(&receive, &mut jobs) {
                            command.run(&mut engine);
                        }
                    }
                    Err(error) => {
                        let _ = started.send(Err(error));
                    }
                })
                .map_err(|_| OpenError::Unsupported)?;
            startup.recv().map_err(|_| OpenError::Unsupported)??;
            Ok(send)
        })
        .as_ref()
        .map_err(|error| *error)
}

pub(crate) fn close_later(id: u64) {
    if let Ok(sender) = queue() {
        let _ = sender.send(QueueEntry::Job(Box::new(CloseTask(id))));
    }
}

/// Run a synchronous job on the process-wide PDFium engine thread.
pub fn with_engine<R: Send>(f: impl FnOnce(&mut Engine) -> R + Send) -> Result<R, OpenError> {
    submit(f, QueueEntry::Job)
}

/// Queue a viewer render ahead of waiting tool jobs.
pub(crate) fn with_render_engine<R: Send>(
    f: impl FnOnce(&mut Engine) -> R + Send,
) -> Result<R, OpenError> {
    submit(f, QueueEntry::Render)
}

fn submit<R: Send>(
    f: impl FnOnce(&mut Engine) -> R + Send,
    entry: fn(Command) -> QueueEntry,
) -> Result<R, OpenError> {
    let sender = queue()?;
    let (done, finished) = mpsc::sync_channel::<std::thread::Result<R>>(1);
    let task: Box<dyn EngineTask + '_> = Box::new(SyncJob { job: Some(f), done });
    // SAFETY: `task` is either:
    // 1. Dropped immediately in `SendError` if `sender.send` fails, before returning;
    // 2. Executed on the `okilum-pdfium` thread inside `SyncJob::run`, which consumes
    //    and drops `job` (including across an unwind via `catch_unwind`) before sending
    //    on `done`; or
    // 3. Dropped without running if the receiver disconnects, where RFC 1857 field order
    //    drops `job` before `done`, unblocking `finished.recv()` only afterwards.
    // Therefore `finished.recv()` blocks this stack frame until `job` and every borrow
    // captured by `f` have already been dropped.
    let task = unsafe { std::mem::transmute::<Box<dyn EngineTask + '_>, Command>(task) };
    sender
        .send(entry(task))
        .map_err(|_| OpenError::Unsupported)?;
    match finished.recv().map_err(|_| OpenError::Unsupported)? {
        Ok(value) => Ok(value),
        Err(payload) => std::panic::resume_unwind(payload),
    }
}
