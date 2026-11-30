//! PDFium handles never leave one process-wide engine thread.
use pdfium_render::prelude::{
    Pdfium, PdfiumInternalError, PdfiumLibraryBindings, FPDF_DOCUMENT, FPDF_PAGE, FPDF_TEXTPAGE,
    FS_SIZEF,
};
use secrecy::ExposeSecret;
pub use secrecy::SecretString;
use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::ptr::null;
use std::sync::{mpsc, OnceLock};
use zeroize::Zeroizing;

pub const MAX_SIDE: u32 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError {
    NeedsPassword,
    WrongPassword,
    Unreadable,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permissions {
    pub print: bool,
    pub copy: bool,
    pub modify: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncryptionInfo {
    pub revision: i32,
    /// Effective permissions, including those granted by explicit owner authentication.
    pub permissions: Permissions,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageSize {
    pub width: f32,
    pub height: f32,
}

/// An opaque page bitmap in GPUI's byte order (BGRA, 8 bits per channel).
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Box in normalized displayed-page coordinates, with the origin at top left.
#[derive(Clone, Copy, Debug)]
pub struct TextBox {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

pub struct Glyph {
    pub bounds: Option<TextBox>,
    pub text: Option<char>,
}

pub struct SearchHit {
    pub page: usize,
    pub boxes: Vec<TextBox>,
}

type Command = Box<dyn FnOnce(&mut Engine) + Send>;
type LoadDocument = unsafe extern "system" fn(*const c_void, usize, *const c_char) -> FPDF_DOCUMENT;

struct Source {
    handle: FPDF_DOCUMENT,
    // PDFium may read this buffer at any time until FPDF_CloseDocument.
    _bytes: Vec<u8>,
    allow_copy: bool,
}

struct Engine {
    bindings: Box<dyn PdfiumLibraryBindings>,
    load_document: LoadDocument,
    _library: libloading::Library,
    documents: HashMap<u64, Source>,
    next_id: u64,
}

fn library_paths() -> Vec<PathBuf> {
    let name = Pdfium::pdfium_platform_library_name();
    let mut paths = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            #[cfg(target_os = "macos")]
            paths.push(parent.join("../Frameworks").join(&name));
            #[cfg(target_os = "linux")]
            {
                paths.push(parent.join("../lib/okilum").join(&name));
                paths.push(parent.join("../lib").join(&name));
            }
            paths.push(parent.join(&name));
            // Cargo test binaries are in the profile's deps directory.
            if parent.ends_with("deps") {
                paths.push(parent.join("..").join(&name));
            }
            #[cfg(any(test, feature = "test-support"))]
            if let Some(path) = std::env::var_os("OKILUM_PDFIUM_TEST_LIBRARY") {
                let path = PathBuf::from(path);
                if path.is_absolute() {
                    paths.push(path);
                }
            }
        }
    }
    paths
}

impl Engine {
    fn start() -> Result<Self, OpenError> {
        for path in library_paths() {
            if !path.is_file() {
                continue;
            }
            // All paths are resolved relative to the installed or built executable.
            let bindings = Pdfium::bind_to_library(&path).map_err(|_| OpenError::Unsupported)?;
            // pdfium-render's string adapter allocates a CString with an ordinary
            // destructor. Use the native entry point for the password buffer.
            let library =
                unsafe { libloading::Library::new(&path) }.map_err(|_| OpenError::Unsupported)?;
            let load_document = unsafe {
                *library
                    .get::<LoadDocument>(b"FPDF_LoadMemDocument64\0")
                    .map_err(|_| OpenError::Unsupported)?
            };
            unsafe { bindings.FPDF_InitLibrary() };
            return Ok(Self {
                bindings,
                load_document,
                _library: library,
                documents: HashMap::new(),
                next_id: 0,
            });
        }
        Err(OpenError::Unsupported)
    }

    fn open(
        &mut self,
        bytes: Vec<u8>,
        password: Option<&SecretString>,
    ) -> Result<PdfDocument, OpenError> {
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
        let api = &*self.bindings;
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
            Source {
                handle,
                _bytes: bytes,
                allow_copy: encryption.is_none_or(|info| info.permissions.copy),
            },
        );
        Ok(PdfDocument {
            id,
            sizes,
            encryption,
        })
    }

    fn page<R>(
        &self,
        id: u64,
        index: usize,
        f: impl FnOnce(FPDF_PAGE, &dyn PdfiumLibraryBindings, &Source) -> R,
    ) -> Option<R> {
        let source = self.documents.get(&id)?;
        let api = &*self.bindings;
        // All handles are created, used and closed here on the engine thread.
        let page = unsafe { api.FPDF_LoadPage(source.handle, index.try_into().ok()?) };
        if page.is_null() {
            return None;
        }
        let result = f(page, api, source);
        unsafe { api.FPDF_ClosePage(page) };
        Some(result)
    }

    fn text<R>(
        &self,
        id: u64,
        index: usize,
        f: impl FnOnce(FPDF_PAGE, FPDF_TEXTPAGE, &dyn PdfiumLibraryBindings, &Source) -> R,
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

fn queue() -> Result<&'static mpsc::Sender<Command>, OpenError> {
    static ENGINE: OnceLock<Result<mpsc::Sender<Command>, OpenError>> = OnceLock::new();
    ENGINE
        .get_or_init(|| {
            let (send, receive) = mpsc::channel::<Command>();
            let (started, startup) = mpsc::sync_channel(1);
            std::thread::Builder::new()
                .name("okilum-pdfium".into())
                .spawn(move || match Engine::start() {
                    Ok(mut engine) => {
                        let _ = started.send(Ok(()));
                        while let Ok(command) = receive.recv() {
                            command(&mut engine);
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

fn request<R: Send + 'static>(
    f: impl FnOnce(&mut Engine) -> R + Send + 'static,
) -> Result<R, OpenError> {
    let (send, receive) = mpsc::sync_channel(1);
    queue()?
        .send(Box::new(move |engine| {
            let _ = send.send(f(engine));
        }))
        .map_err(|_| OpenError::Unsupported)?;
    receive.recv().map_err(|_| OpenError::Unsupported)
}

pub struct PdfDocument {
    id: u64,
    sizes: Vec<PageSize>,
    encryption: Option<EncryptionInfo>,
}

impl PdfDocument {
    /// Call from a background worker. Only immutable metadata crosses threads.
    pub fn open(bytes: Vec<u8>, password: Option<&SecretString>) -> Result<Self, OpenError> {
        let password = password.cloned();
        request(move |engine| engine.open(bytes, password.as_ref()))?
    }

    pub fn sizes(&self) -> &[PageSize] {
        &self.sizes
    }

    pub fn encryption(&self) -> Option<EncryptionInfo> {
        self.encryption
    }

    pub fn render(&self, index: usize, px_width: u32) -> Option<Bitmap> {
        let size = *self.sizes.get(index)?;
        let (width, height) = bitmap_size(size, px_width);
        let id = self.id;
        request(move |engine| {
            engine
                .page(id, index, |page, api, _| {
                    let (w, h) = (width as i32, height as i32);
                    let mut bgra = vec![255; (width * height * 4) as usize];
                    // FPDFBitmap_BGRA = 4, FPDF_ANNOT = 1. The backing buffer
                    // outlives the bitmap and has an explicit four-byte stride.
                    unsafe {
                        let bitmap =
                            api.FPDFBitmap_CreateEx(w, h, 4, bgra.as_mut_ptr().cast(), w * 4);
                        if bitmap.is_null() {
                            return None;
                        }
                        api.FPDF_RenderPageBitmap(bitmap, page, 0, 0, w, h, 0, 1);
                        api.FPDFBitmap_Destroy(bitmap);
                    }
                    Some(Bitmap {
                        width,
                        height,
                        bgra,
                    })
                })
                .flatten()
        })
        .ok()
        .flatten()
    }

    pub fn glyphs(&self, index: usize) -> Option<Vec<Glyph>> {
        let id = self.id;
        request(move |engine| {
            engine.text(id, index, |page, text, api, source| unsafe {
                (0..api.FPDFText_CountChars(text))
                    .map(|index| {
                        let (mut left, mut top, mut right, mut bottom) = (0., 0., 0., 0.);
                        let bounds = (api.FPDFText_GetCharBox(
                            text,
                            index,
                            &mut left,
                            &mut right,
                            &mut bottom,
                            &mut top,
                        ) != 0)
                            .then(|| display_box(api, page, left, top, right, bottom))
                            .flatten();
                        Glyph {
                            bounds,
                            text: source
                                .allow_copy
                                .then(|| char::from_u32(api.FPDFText_GetUnicode(text, index)))
                                .flatten()
                                .filter(|&c| c != '\0'),
                        }
                    })
                    .collect()
            })
        })
        .ok()
        .flatten()
    }

    /// Search one page at a time so visible renders can interleave with a scan.
    pub fn find_on_page(&self, index: usize, term: &str, limit: usize) -> Vec<SearchHit> {
        let id = self.id;
        let term = term.to_owned();
        request(move |engine| {
            engine.text(id, index, |page, text, api, _| unsafe {
                let search = api.FPDFText_FindStart_str(text, &term, 0, 0);
                if search.is_null() {
                    return Vec::new();
                }
                let mut hits = Vec::new();
                while hits.len() < limit && api.FPDFText_FindNext(search) != 0 {
                    let start = api.FPDFText_GetSchResultIndex(search);
                    let count = api.FPDFText_GetSchCount(search);
                    let boxes = (0..api.FPDFText_CountRects(text, start, count))
                        .filter_map(|rect| {
                            let (mut left, mut top, mut right, mut bottom) = (0., 0., 0., 0.);
                            (api.FPDFText_GetRect(
                                text,
                                rect,
                                &mut left,
                                &mut top,
                                &mut right,
                                &mut bottom,
                            ) != 0)
                                .then(|| display_box(api, page, left, top, right, bottom))
                                .flatten()
                        })
                        .collect::<Vec<_>>();
                    if !boxes.is_empty() {
                        hits.push(SearchHit { page: index, boxes });
                    }
                }
                api.FPDFText_FindClose(search);
                hits
            })
        })
        .ok()
        .flatten()
        .unwrap_or_default()
    }
}

impl Drop for PdfDocument {
    fn drop(&mut self) {
        let id = self.id;
        if let Ok(queue) = queue() {
            let _ = queue.send(Box::new(move |engine| {
                if let Some(source) = engine.documents.remove(&id) {
                    unsafe { engine.bindings.FPDF_CloseDocument(source.handle) };
                }
            }));
        }
    }
}

fn display_box(
    api: &dyn PdfiumLibraryBindings,
    page: FPDF_PAGE,
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
) -> Option<TextBox> {
    const GRID: i32 = 65_536;
    let convert = |x, y| {
        let (mut dx, mut dy) = (0, 0);
        let ok =
            unsafe { api.FPDF_PageToDevice(page, 0, 0, GRID, GRID, 0, x, y, &mut dx, &mut dy) };
        (ok != 0).then(|| {
            (
                (dx as f32 / GRID as f32).clamp(0., 1.),
                (dy as f32 / GRID as f32).clamp(0., 1.),
            )
        })
    };
    let a = convert(left, top)?;
    let b = convert(right, bottom)?;
    let bounds = TextBox {
        left: a.0.min(b.0),
        top: a.1.min(b.1),
        right: a.0.max(b.0),
        bottom: a.1.max(b.1),
    };
    (bounds.left < bounds.right && bounds.top < bounds.bottom).then_some(bounds)
}

/// Render width and proportional height, both capped at MAX_SIDE.
pub fn bitmap_size(page: PageSize, px_width: u32) -> (u32, u32) {
    let width = px_width.clamp(1, MAX_SIDE);
    let height = page.height * width as f32 / page.width;
    if height <= MAX_SIDE as f32 {
        return (width, (height.round() as u32).clamp(1, MAX_SIDE));
    }
    let width = page.width * MAX_SIDE as f32 / page.height;
    ((width.round() as u32).clamp(1, MAX_SIDE), MAX_SIDE)
}

#[cfg(any(test, feature = "test-support"))]
pub mod fixture {
    //! Writes small, valid PDFs for tests, so no large binary is committed.

    /// One page per entry: (width, height, fill RGB). Each page is filled
    /// with its colour and carries a line of Helvetica text, with the standard PDF font.
    pub fn pdf(pages: &[(f32, f32, [f32; 3])]) -> Vec<u8> {
        let mut objects: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            String::new(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        ];
        let mut kids = Vec::new();
        for (index, (width, height, [r, g, b])) in pages.iter().enumerate() {
            let page_id = objects.len() + 1;
            let content_id = page_id + 1;
            kids.push(format!("{page_id} 0 R"));
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] \
                 /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>"
            ));
            let stream = format!(
                "{r} {g} {b} rg 0 0 {width} {height} re f \
                 BT /F1 24 Tf 0 0 0 rg 36 36 Td (Page {}) Tj ET",
                index + 1
            );
            objects.push(format!(
                "<< /Length {} >>\nstream\n{stream}\nendstream",
                stream.len()
            ));
        }
        objects[1] = format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.len()
        );
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn pixel(bitmap: &Bitmap, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * bitmap.width + x) * 4) as usize;
        bitmap.bgra[at..at + 4].try_into().unwrap()
    }

    #[test]
    fn renders_pages_at_the_requested_width_in_bgra() {
        let bytes = fixture::pdf(&[(600., 800., [0., 0., 1.]), (800., 400., [1., 0., 0.])]);
        let document = PdfDocument::open(bytes, None).unwrap();
        assert_eq!(
            document.sizes(),
            &[
                PageSize {
                    width: 600.,
                    height: 800.
                },
                PageSize {
                    width: 800.,
                    height: 400.
                }
            ]
        );
        let renderer = document;
        let blue = renderer.render(0, 300).unwrap();
        assert_eq!((blue.width, blue.height), (300, 400));
        assert_eq!(blue.bgra.len(), 300 * 400 * 4);
        // BGRA: blue is byte 0. A page left white would fail both pages.
        assert_eq!(pixel(&blue, 150, 100), [255, 0, 0, 255]);
        let red = renderer.render(1, 400).unwrap();
        assert_eq!((red.width, red.height), (400, 200));
        assert_eq!(pixel(&red, 200, 50), [0, 0, 255, 255]);
        // The text line is drawn: black ink near the bottom-left corner.
        let ink = (0..red.height)
            .flat_map(|y| (0..red.width).map(move |x| (x, y)))
            .filter(|&(x, y)| pixel(&red, x, y)[..3].iter().all(|&c| c < 96))
            .count();
        assert!(ink > 50, "standard-font text renders: {ink} dark pixels");
        assert!(renderer.render(2, 400).is_none());
    }

    #[test]
    fn bitmap_size_keeps_aspect_and_bounds() {
        let letter = PageSize {
            width: 612.,
            height: 792.,
        };
        assert_eq!(bitmap_size(letter, 1224), (1224, 1584));
        let (w, h) = bitmap_size(letter, 100_000);
        assert!(w <= MAX_SIDE && h == MAX_SIDE, "{w}x{h}");
        let strip = PageSize {
            width: 100.,
            height: 20_000.,
        };
        let (w, h) = bitmap_size(strip, 800);
        assert_eq!(h, MAX_SIDE);
        assert!((1..800).contains(&w));
        assert_eq!(bitmap_size(letter, 0).0, 1);
    }

    #[test]
    fn password_protected_files_are_locked() {
        let locked = include_bytes!("../../okilum-shell/tests/fixtures/pdf/locked.pdf").to_vec();
        assert_eq!(
            PdfDocument::open(locked, None).err(),
            Some(OpenError::NeedsPassword)
        );
        // Positive control: the same document without encryption opens.
        let plain = include_bytes!("../../okilum-shell/tests/fixtures/thumbnail/page.pdf").to_vec();
        assert_eq!(PdfDocument::open(plain, None).unwrap().sizes().len(), 2);
    }

    #[test]
    fn generates_and_opens_the_encrypted_matrix() {
        let files = tempfile::tempdir().unwrap();
        let generator = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/qa/make-pdf-fixture.py");
        let python = if cfg!(windows) { "python" } else { "python3" };
        assert!(std::process::Command::new(python)
            .arg(generator)
            .arg("matrix")
            .arg(files.path())
            .status()
            .unwrap()
            .success());
        let read = |variant| std::fs::read(files.path().join(format!("{variant}.pdf"))).unwrap();
        let user = SecretString::from("user123");
        let wrong = SecretString::from("wrong");
        let owner = SecretString::from("owner123");
        for (variant, revision) in [('a', 6), ('c', 4), ('d', 6), ('e', 3), ('f', 4)] {
            assert_eq!(
                PdfDocument::open(read(variant), None).err(),
                Some(OpenError::NeedsPassword),
                "{variant}"
            );
            assert_eq!(
                PdfDocument::open(read(variant), Some(&wrong)).err(),
                Some(OpenError::WrongPassword),
                "{variant}"
            );
            let pdf = PdfDocument::open(read(variant), Some(&user)).unwrap();
            assert_eq!(pdf.encryption().unwrap().revision, revision, "{variant}");
            assert_eq!(pdf.sizes().len(), 3, "{variant}");
            let bitmap = pdf.render(0, 306).unwrap();
            assert_eq!((bitmap.width, bitmap.height), (306, 396), "{variant}");
            assert_eq!(pdf.find_on_page(0, "sample", 10).len(), 1, "{variant}");
        }
        let restricted = PdfDocument::open(read('b'), None).unwrap();
        let info = restricted.encryption().unwrap();
        assert_eq!(info.revision, 3);
        assert!(!info.permissions.copy && !info.permissions.print);
        assert!(restricted
            .glyphs(0)
            .unwrap()
            .iter()
            .all(|glyph| glyph.text.is_none()));
        assert_eq!(restricted.find_on_page(0, "sample", 10).len(), 1);
        let unlocked = PdfDocument::open(read('b'), Some(&owner)).unwrap();
        assert!(unlocked.encryption().unwrap().permissions.copy);
        let glyphs = unlocked.glyphs(0).unwrap();
        let text: String = glyphs.iter().filter_map(|glyph| glyph.text).collect();
        assert!(text.contains("Okilum sample page 1"), "{text}");
    }

    #[test]
    fn broken_and_empty_files_are_unreadable() {
        assert_eq!(
            PdfDocument::open(b"not a PDF".to_vec(), None).err(),
            Some(OpenError::Unreadable)
        );
        assert_eq!(
            PdfDocument::open(Vec::new(), None).err(),
            Some(OpenError::Unreadable)
        );
        assert_eq!(
            PdfDocument::open(fixture::pdf(&[]), None).err(),
            Some(OpenError::Unreadable)
        );
        // Positive control: the same writer with one page opens.
        assert!(PdfDocument::open(fixture::pdf(&[(100., 100., [1., 1., 1.])]), None).is_ok());
    }
}
