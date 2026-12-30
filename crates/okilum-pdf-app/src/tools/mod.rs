//! Single tool registry seam for Okilum PDF v1 tools (#3378, epic #3369).
//!
//! Ready tools run end to end on the background job queue.

pub mod compress;
pub mod create;
pub mod forms;
pub mod svg;

mod export_png;
mod page_ops;

use okilum_pdf::pages::PageOpError;
use okilum_pdf::security::{save_unlocked_copy_with_cancel, UnlockError};
use okilum_pdf::{
    ExtractError, ExtractedImages, ImageFolderSink, ImageSink, OpenError, OutputError,
    OutputTarget, PdfDocument, PublishedOutput, SecretString,
};
pub use page_ops::{PageMode, PageOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Operations available in the Okilum PDF tool panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolId {
    ExtractImages,
    PageOps,
    RemovePassword,
    FillForms,
    CreateFromImages,
    ExportPng,
    SvgToPdf,
    Compress,
    CompressScan,
}

impl ToolId {
    pub const TABS: &'static [ToolId] = &[
        ToolId::ExtractImages,
        ToolId::PageOps,
        ToolId::RemovePassword,
        ToolId::FillForms,
        ToolId::CreateFromImages,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::ExtractImages => "Extract Images",
            Self::ExportPng => "Export pages as PNG",
            Self::PageOps => "Page Operations",
            Self::RemovePassword => "Remove Password",
            Self::FillForms => "Fill Forms",
            Self::CreateFromImages => "Create from Images",
            Self::SvgToPdf => "SVG to PDF",
            Self::Compress => "Compress PDF",
            Self::CompressScan => "Compress scan (lossy)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::ExtractImages | Self::ExportPng => "Images",
            Self::PageOps => "Pages",
            Self::RemovePassword => "Unlock",
            Self::FillForms => "Forms",
            Self::CreateFromImages | Self::SvgToPdf => "Create",
            Self::Compress | Self::CompressScan => "Compress",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::ExtractImages => {
                "Extract embedded images to a new folder next to the PDF, or copy one to the clipboard."
            }
            Self::ExportPng => "Save each page as a PNG at up to 144 pixels per inch.",
            Self::PageOps => "Merge open PDFs, split ranges, rotate, reorder, delete, or extract pages.",
            Self::RemovePassword => {
                "Save an unencrypted copy of a password-protected PDF when you know the password."
            }
            Self::FillForms => "Fill AcroForm fields and optionally flatten them into the page.",
            Self::CreateFromImages => "Combine JPEG, PNG, or WebP images and blank pages.",
            Self::SvgToPdf => {
                "Turn one local SVG into a one-page vector PDF sized to its viewBox. Links to other files or URLs are not fetched."
            }
            Self::Compress => {
                "Losslessly compress streams into a smaller sibling copy without altering structure."
            }
            Self::CompressScan => {
                "Downsample opaque scan images to ~150 dpi and re-encode as JPEG (quality 75)."
            }
        }
    }

    pub fn action_label(self) -> &'static str {
        match self {
            Self::ExtractImages => "Extract",
            Self::ExportPng => "Export PNG",
            Self::PageOps => "Run Page Op",
            Self::RemovePassword => "Save Unlocked Copy",
            Self::FillForms => "Save Filled PDF",
            Self::CreateFromImages => "Create PDF",
            Self::SvgToPdf => "Convert to PDF",
            Self::Compress => "Compress Copy",
            Self::CompressScan => "Compress Scan (Lossy)",
        }
    }

    /// Human-readable output preview line shown before running the tool.
    pub fn preview_output(self, source: &Path, flatten: bool) -> Result<String, String> {
        match self {
            Self::ExtractImages | Self::ExportPng => {
                let tag = if self == Self::ExtractImages {
                    "images"
                } else {
                    "pages"
                };
                let folder = preview_image_folder(source, tag)?;
                let name = folder.file_name().and_then(|s| s.to_str()).unwrap_or(tag);
                Ok(format!("Output: {name}/ next to the original"))
            }
            Self::PageOps => preview_pdf_target(source, "merged"),
            Self::RemovePassword => preview_pdf_target(source, "unlocked"),
            Self::Compress | Self::CompressScan => preview_pdf_target(source, "compressed"),
            Self::FillForms => preview_pdf_target(source, forms::output_tag(flatten)),
            Self::SvgToPdf => svg::preview(source),
            Self::CreateFromImages => {
                let target = create::output_target();
                let path = target.preview_path(source).map_err(|e| e.to_string())?;
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Images.pdf");
                let directory = path.parent().expect("NextTo resolved an output directory");
                let folder = directory.file_name().unwrap_or(directory.as_os_str());
                Ok(format!("Output: {name} in {}", folder.to_string_lossy()))
            }
        }
    }

    pub fn preview_without_source(self) -> &'static str {
        match self {
            Self::CreateFromImages => "Add images, or choose an output folder for blank pages.",
            Self::SvgToPdf => "Open an SVG file to convert it.",
            _ => "Open a PDF to preview the output path.",
        }
    }
}

pub type Progress<'a> = dyn Fn(usize, usize, String) + Sync + 'a;

pub struct ToolInput {
    pub tool: ToolId,
    pub source_path: Option<PathBuf>,
    pub all_paths: Vec<PathBuf>,
    pub page_options: PageOptions,
    pub password: Option<SecretString>,
    pub form: forms::FormRequest,
    pub create: create::CreateRequest,
    pub write_images_to_folder: bool,
}

#[derive(Debug)]
pub enum ToolOutcome {
    ImagesExtracted {
        folder: Option<PathBuf>,
        extracted: ExtractedImages,
        written: Vec<PathBuf>,
    },
    PagesExported {
        folder: PathBuf,
        pages: usize,
    },
    CompressNoSavings {
        original_bytes: u64,
        candidate_bytes: u64,
    },
    PdfWritten {
        published: PublishedOutput,
        summary: String,
    },
    PdfsWritten {
        files: Vec<WrittenPdf>,
        incomplete: Option<String>,
    },
}

#[derive(Debug)]
pub struct WrittenPdf {
    pub published: PublishedOutput,
    pub summary: String,
    pub dropped: Option<String>,
}

#[derive(Debug)]
pub enum ToolError {
    Cancelled,
    NoDocument,
    Open(OpenError),
    Extract(ExtractError),
    Unlock(UnlockError),
    Form(okilum_pdf::FormWriteError),
    Create(okilum_pdf::ops::create::CreateError),
    Svg(okilum_pdf::ops::svg::SvgError),
    NoSvg,
    Compress(okilum_pdf::ops::compress::CompressError),
    Output(OutputError),
    PageOp(PageOpError),
    Replace(okilum_pdf::replace::ReplaceError),
    PageSelection(&'static str),
    Io(String),
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled | Self::Extract(ExtractError::Cancelled) => {
                f.write_str("Operation cancelled.")
            }
            Self::NoDocument => f.write_str("Open a PDF file first."),
            Self::Open(OpenError::NeedsPassword) => {
                f.write_str("Unlock this PDF before running the tool.")
            }
            Self::Open(OpenError::WrongPassword) => f.write_str("Incorrect password."),
            Self::Open(OpenError::Unreadable) => f.write_str("Could not read this PDF."),
            Self::Open(OpenError::Unsupported) => f.write_str("Unsupported PDF format."),
            Self::Extract(ExtractError::CopyNotAllowed) => {
                f.write_str("This PDF restricts copying content. Unlock with the owner password.")
            }
            Self::Extract(ExtractError::Engine) => f.write_str("PDF engine is unavailable."),
            Self::Extract(ExtractError::Image(reason)) => {
                write!(f, "Could not extract image: {reason:?}.")
            }
            Self::Unlock(UnlockError::Open(OpenError::NeedsPassword)) => {
                f.write_str("Enter the password before saving an unlocked copy.")
            }
            Self::Unlock(UnlockError::Open(OpenError::WrongPassword)) => {
                f.write_str("Incorrect password.")
            }
            Self::Unlock(UnlockError::Open(OpenError::Unreadable)) => {
                f.write_str("Could not read this PDF.")
            }
            Self::Unlock(UnlockError::Open(OpenError::Unsupported)) => {
                f.write_str("Unsupported PDF format.")
            }
            Self::Unlock(UnlockError::AlreadyUnencrypted) => {
                f.write_str("This PDF is already unencrypted.")
            }
            Self::Unlock(UnlockError::OwnerPasswordRequired) => {
                f.write_str("This PDF requires its owner password to remove restrictions.")
            }
            Self::Unlock(UnlockError::SaveFailed) => {
                f.write_str("Could not save an unlocked copy.")
            }
            Self::Unlock(UnlockError::Output(error)) => write!(f, "{error}"),
            Self::Form(error) => write!(f, "{error}"),
            Self::PageOp(PageOpError::Encrypted { source }) => {
                write!(
                    f,
                    "File {} is encrypted. Run Unlock first and use the unlocked copy.",
                    source + 1
                )
            }
            Self::PageOp(error) => write!(f, "{error}."),
            Self::Replace(error) => write!(f, "Could not replace original: {error}"),
            Self::PageSelection(message) => f.write_str(message),
            Self::Create(error) => write!(f, "{error}"),
            Self::Svg(error) => write!(f, "{error} No PDF was written."),
            Self::NoSvg => f.write_str("Open an SVG file first."),
            Self::Compress(okilum_pdf::ops::compress::CompressError::Cancelled) => {
                f.write_str("Operation cancelled.")
            }
            Self::Compress(okilum_pdf::ops::compress::CompressError::Encrypted) => f.write_str(
                "Cannot compress an encrypted PDF. Run Unlock first and compress the unlocked copy.",
            ),
            Self::Compress(okilum_pdf::ops::compress::CompressError::Signed) => f.write_str(
                "Cannot compress a signed PDF because rewriting it would invalidate its signature.",
            ),
            Self::Compress(okilum_pdf::ops::compress::CompressError::HasRevisionHistory) => {
                f.write_str("This PDF has revision history; not compressed.")
            }
            Self::Compress(okilum_pdf::ops::compress::CompressError::UnsupportedXref) => {
                f.write_str(
                    "This PDF uses cross-reference streams or multiple xref sections; not compressed.",
                )
            }
            Self::Compress(okilum_pdf::ops::compress::CompressError::DamagedStructure(reason)) => {
                write!(
                    f,
                    "This PDF has damaged structure ({reason}); not compressed."
                )
            }
            Self::Compress(okilum_pdf::ops::compress::CompressError::TooLarge {
                bytes,
                max_bytes,
            }) => write!(
                f,
                "This PDF is too large to compress losslessly ({} > {} limit).",
                compress::format_bytes(*bytes),
                compress::format_bytes(*max_bytes),
            ),
            Self::Compress(error) => write!(f, "{error}"),
            Self::Output(error) => write!(f, "{error}"),
            Self::Io(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ToolError {}

impl From<OutputError> for ToolError {
    fn from(error: OutputError) -> Self {
        match error {
            OutputError::Cancelled => Self::Cancelled,
            other => Self::Output(other),
        }
    }
}

/// Execute a tool synchronously on the background job thread.
pub fn run_tool(
    input: ToolInput,
    progress: &Progress<'_>,
    cancel: &AtomicBool,
) -> Result<ToolOutcome, ToolError> {
    if cancel.load(Ordering::Acquire) {
        return Err(ToolError::Cancelled);
    }
    match input.tool {
        ToolId::PageOps => page_ops::run_pages(input, progress, cancel),
        ToolId::ExtractImages => run_extract_images(input, progress, cancel),
        ToolId::ExportPng => export_png::run(input, progress, cancel),
        ToolId::RemovePassword => run_remove_password(input, progress, cancel),
        ToolId::FillForms => forms::run(input, progress, cancel),
        ToolId::CreateFromImages => create::run(input, progress, cancel),
        ToolId::SvgToPdf => svg::run(input, progress, cancel),
        ToolId::Compress => compress::run(input, progress, cancel),
        ToolId::CompressScan => compress::run_scan(input, progress, cancel),
    }
}

fn run_remove_password(
    input: ToolInput,
    progress: &dyn Fn(usize, usize, String),
    cancel: &AtomicBool,
) -> Result<ToolOutcome, ToolError> {
    let source = input.source_path.ok_or(ToolError::NoDocument)?;
    progress(0, 2, "Reading PDF…".into());
    let bytes = crate::doc_worker::read_pdf(&source)
        .map_err(|e| ToolError::Io(format!("{}: {e}", source.display())))?;
    if cancel.load(Ordering::Acquire) {
        return Err(ToolError::Cancelled);
    }
    progress(1, 2, "Saving unlocked copy…".into());
    let published =
        save_unlocked_copy_with_cancel(&source, &bytes, input.password.as_ref(), cancel).map_err(
            |error| match error {
                UnlockError::Output(OutputError::Cancelled) => ToolError::Cancelled,
                other => ToolError::Unlock(other),
            },
        )?;
    progress(2, 2, "Unlocked copy verified".into());
    Ok(ToolOutcome::PdfWritten {
        published,
        summary: "Unlocked copy saved".into(),
    })
}

fn run_extract_images(
    input: ToolInput,
    progress: &dyn Fn(usize, usize, String),
    cancel: &AtomicBool,
) -> Result<ToolOutcome, ToolError> {
    let source = input.source_path.ok_or(ToolError::NoDocument)?;
    progress(0, 1, "Reading PDF…".into());
    let bytes = crate::doc_worker::read_pdf(&source)
        .map_err(|e| ToolError::Io(format!("{}: {e}", source.display())))?;
    if cancel.load(Ordering::Acquire) {
        return Err(ToolError::Cancelled);
    }
    progress(0, 1, "Scanning images…".into());
    let document = PdfDocument::open(bytes, input.password.as_ref()).map_err(ToolError::Open)?;
    if cancel.load(Ordering::Acquire) {
        return Err(ToolError::Cancelled);
    }
    let extracted = document
        .extract_images_until(|| cancel.load(Ordering::Acquire))
        .map_err(|error| match error {
            ExtractError::Cancelled => ToolError::Cancelled,
            other => ToolError::Extract(other),
        })?;
    drop(document);
    let total = extracted.images.len();
    if total == 0 || !input.write_images_to_folder {
        progress(total, total.max(1), format!("{total} images found"));
        return Ok(ToolOutcome::ImagesExtracted {
            folder: None,
            extracted,
            written: Vec::new(),
        });
    }
    let (folder, written) = write_image_folder(&source, "images", cancel, |sink| {
        for (index, image) in extracted.images.iter().enumerate() {
            if cancel.load(Ordering::Acquire) {
                return Err(ToolError::Cancelled);
            }
            progress(index, total, format!("Preparing {}…", image.name));
            sink.write_image(image)?;
            progress(index + 1, total, format!("Prepared {}", image.name));
        }
        Ok(())
    })?;
    Ok(ToolOutcome::ImagesExtracted {
        folder: Some(folder),
        extracted,
        written,
    })
}

fn write_image_folder(
    source: &Path,
    tag: &str,
    cancel: &AtomicBool,
    write: impl FnOnce(&mut ImageFolderSink) -> Result<(), ToolError>,
) -> Result<(PathBuf, Vec<PathBuf>), ToolError> {
    if cancel.load(Ordering::Acquire) {
        return Err(ToolError::Cancelled);
    }
    let (parent, base) = image_folder_base(source, tag).map_err(ToolError::Io)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".okilum-images-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let staging = builder.tempdir_in(&parent).map_err(image_folder_io)?;
    let prepared = staging.path().join("images");
    std::fs::create_dir(&prepared).map_err(image_folder_io)?;
    let mut sink = ImageFolderSink::new(&prepared)?;
    write(&mut sink)?;
    // Release S2 directory handles before moving the folder on Windows.
    let staged_files = sink.into_written();
    let folder = publish_image_folder(&prepared, &parent, &base, cancel, rename_folder_exclusive)?;
    let written = staged_files
        .iter()
        .map(|path| folder.join(path.file_name().expect("S2 wrote a named file")))
        .collect();
    Ok((folder, written))
}

pub(super) fn preview_pdf_target(source: &Path, tag: &str) -> Result<String, String> {
    let target = OutputTarget::tagged_next_to(source, tag).map_err(|e| e.to_string())?;
    let path = target.preview_path(source).map_err(|e| e.to_string())?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("output.pdf");
    Ok(format!("Output: {name} next to the original"))
}

fn image_folder_base(source: &Path, tag: &str) -> Result<(PathBuf, String), String> {
    let parent = source
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "Source PDF has no parent folder.".to_string())?;
    let raw_name = source
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "Source PDF has no UTF-8 filename.".to_string())?;
    let stem = raw_name
        .strip_suffix(".pdf")
        .or_else(|| raw_name.strip_suffix(".PDF"))
        .filter(|s| !s.is_empty())
        .unwrap_or(raw_name);
    Ok((parent.to_path_buf(), format!("{stem} ({tag})")))
}

fn preview_image_folder(source: &Path, tag: &str) -> Result<PathBuf, String> {
    let (parent, base) = image_folder_base(source, tag)?;
    for candidate in image_folder_candidates(&parent, &base) {
        match std::fs::symlink_metadata(&candidate) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(candidate),
            Err(error) => return Err(format!("Cannot check the image output folder: {error}")),
        }
    }
    Err("Exhausted folder collision suffixes.".into())
}

fn image_folder_io(error: std::io::Error) -> ToolError {
    ToolError::Io(format!("Cannot save images: {error}"))
}

fn image_folder_candidates<'a>(
    parent: &'a Path,
    base: &'a str,
) -> impl Iterator<Item = PathBuf> + 'a {
    std::iter::once(parent.join(base))
        .chain((2..=u32::MAX).map(move |index| parent.join(format!("{base} {index}"))))
}

fn publish_image_folder(
    prepared: &Path,
    parent: &Path,
    base: &str,
    cancel: &AtomicBool,
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<PathBuf, ToolError> {
    use std::io::ErrorKind;

    for candidate in image_folder_candidates(parent, base) {
        // The rename is the commit point. Until then only our staging tree exists.
        if cancel.load(Ordering::Acquire) {
            return Err(ToolError::Cancelled);
        }
        match rename(prepared, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::InvalidInput | ErrorKind::Unsupported
                ) =>
            {
                return Err(ToolError::Io(format!(
                    "Cannot publish images without overwriting on this filesystem ({error}). Copy the PDF to a local folder and try again."
                )));
            }
            Err(error) => return Err(image_folder_io(error)),
        }
    }
    Err(ToolError::Io("Exhausted folder collision suffixes.".into()))
}

#[cfg(unix)]
fn rename_folder_exclusive(source: &Path, target: &Path) -> std::io::Result<()> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};

    // A plain rename can replace an existing empty directory on Unix.
    renameat_with(CWD, source, CWD, target, RenameFlags::NOREPLACE)?;
    Ok(())
}

#[cfg(windows)]
fn rename_folder_exclusive(source: &Path, target: &Path) -> std::io::Result<()> {
    okilum_safe_write::windows_files::move_no_replace(source, target).map_err(|error| {
        error
            .downcast::<std::io::Error>()
            .unwrap_or_else(std::io::Error::other)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn output_preview_shows_next_to_original_and_collision_suffixes() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("Report.pdf");
        std::fs::write(&pdf, b"%PDF-1.4").unwrap();

        assert_eq!(
            ToolId::ExtractImages.preview_output(&pdf, false).unwrap(),
            "Output: Report (images)/ next to the original"
        );
        std::fs::create_dir(dir.path().join("Report (images)")).unwrap();
        assert_eq!(
            ToolId::ExtractImages.preview_output(&pdf, false).unwrap(),
            "Output: Report (images) 2/ next to the original"
        );

        assert_eq!(
            ToolId::RemovePassword.preview_output(&pdf, false).unwrap(),
            "Output: Report (unlocked).pdf next to the original"
        );
        assert_eq!(
            ToolId::RemovePassword.preview_output(&pdf, true).unwrap(),
            "Output: Report (unlocked).pdf next to the original"
        );
        assert_eq!(
            ToolId::FillForms.preview_output(&pdf, true).unwrap(),
            "Output: Report (flattened).pdf next to the original"
        );
        assert_eq!(
            ToolId::PageOps.preview_output(&pdf, true).unwrap(),
            "Output: Report (merged).pdf next to the original"
        );
    }

    #[test]
    fn unsupported_exclusive_rename_preserves_existing_folder_and_gives_recovery_steps() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        let staging = tempfile::tempdir_in(parent).unwrap();
        let prepared = staging.path().join("images");
        std::fs::create_dir(&prepared).unwrap();
        std::fs::write(prepared.join("new.png"), b"new").unwrap();
        let existing = parent.join("Report (images)");
        std::fs::create_dir(&existing).unwrap();
        std::fs::write(existing.join("existing.png"), b"original").unwrap();

        let failure = publish_image_folder(
            &prepared,
            parent,
            "Report (images)",
            &AtomicBool::new(false),
            |source, destination| {
                assert_eq!(source, prepared);
                assert_eq!(destination, existing);
                Err(std::io::ErrorKind::InvalidInput.into())
            },
        )
        .unwrap_err();
        assert!(failure
            .to_string()
            .contains("Copy the PDF to a local folder"));
        assert_eq!(
            std::fs::read(existing.join("existing.png")).unwrap(),
            b"original"
        );
        assert!(!parent.join("Report (images) 2").exists());
        drop(staging);
        assert!(!prepared.exists());
    }

    #[test]
    fn cancelled_image_extraction_leaves_no_partial_output() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("Report.pdf");
        std::fs::write(&pdf, okilum_pdf::fixture::images()).unwrap();
        let input = || ToolInput {
            tool: ToolId::ExtractImages,
            source_path: Some(pdf.clone()),
            page_options: PageOptions::default(),
            all_paths: vec![],
            password: None,
            form: Default::default(),
            create: Default::default(),
            write_images_to_folder: true,
        };
        let public_name = dir.path().join("Report (images)");
        assert!(!public_name.exists());
        let existing_stage = dir.path().join(".okilum-images-existing/images");
        std::fs::create_dir_all(&existing_stage).unwrap();
        let unowned_file = existing_stage.join("keep.png");
        std::fs::write(&unowned_file, b"do not sweep").unwrap();
        for after_last_write in [false, true] {
            let cancel = AtomicBool::new(false);
            let outcome = run_tool(
                input(),
                &|done, total, _| {
                    if total > 1 && done == if after_last_write { total } else { 1 } {
                        cancel.store(true, Ordering::Release);
                    }
                },
                &cancel,
            );
            assert!(matches!(outcome, Err(ToolError::Cancelled)), "{outcome:?}");
            let mut remaining: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            remaining.sort();
            assert_eq!(remaining, [".okilum-images-existing", "Report.pdf"]);
        }

        // A different writer can claim even an empty folder during staging.
        let outcome = run_tool(
            input(),
            &|done, total, _| {
                if total > 1 && done == total {
                    std::fs::create_dir(&public_name).unwrap();
                }
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        let ToolOutcome::ImagesExtracted {
            folder: Some(folder),
            extracted,
            written,
        } = outcome
        else {
            panic!("expected extracted images");
        };
        assert_eq!(folder, dir.path().join("Report (images) 2"));
        assert_eq!(std::fs::read_dir(public_name).unwrap().count(), 0);
        assert_eq!(written.len(), extracted.images.len());
        assert!(written.len() > 1);
        assert!(written
            .iter()
            .all(|path| path.parent() == Some(&folder) && path.is_file()));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 4);
        assert_eq!(std::fs::read(unowned_file).unwrap(), b"do not sweep");
    }

    #[test]
    fn extract_images_honours_cancel_flag() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("Sample.pdf");
        std::fs::write(
            &pdf,
            okilum_pdf::fixture::pdf(&[(612.0, 792.0, [1.0, 1.0, 1.0])]),
        )
        .unwrap();

        let cancel = AtomicBool::new(true);
        let err = run_tool(
            ToolInput {
                tool: ToolId::ExtractImages,
                source_path: Some(pdf),
                page_options: PageOptions::default(),
                all_paths: vec![],
                password: None,
                form: Default::default(),
                create: Default::default(),
                write_images_to_folder: true,
            },
            &|_, _, _| {},
            &cancel,
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::Cancelled));
    }

    #[test]
    fn extract_images_on_text_only_pdf_writes_no_empty_folder() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("TextOnly.pdf");
        std::fs::write(
            &pdf,
            okilum_pdf::fixture::pdf(&[
                (612.0, 792.0, [1.0, 1.0, 1.0]),
                (612.0, 792.0, [0.95, 0.95, 1.0]),
            ]),
        )
        .unwrap();

        let cancel = AtomicBool::new(false);
        let events = Mutex::new(Vec::new());
        let outcome = run_tool(
            ToolInput {
                tool: ToolId::ExtractImages,
                source_path: Some(pdf.clone()),
                page_options: PageOptions::default(),
                all_paths: vec![pdf],
                password: None,
                form: Default::default(),
                create: Default::default(),
                write_images_to_folder: true,
            },
            &|done, total, msg| events.lock().unwrap().push((done, total, msg)),
            &cancel,
        );
        // On a host without bundled PDFium, open fails with Engine/Unsupported;
        // when PDFium is present, 0 images are found and no empty folder is created.
        if let Ok(ToolOutcome::ImagesExtracted {
            folder,
            extracted,
            written,
        }) = outcome
        {
            assert!(folder.is_none());
            assert!(extracted.images.is_empty());
            assert!(written.is_empty());
            assert!(!dir.path().join("TextOnly (images)").exists());
            assert!(!events.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn remove_password_requires_source_and_honours_cancel() {
        let cancel = AtomicBool::new(false);
        let err = run_tool(
            ToolInput {
                tool: ToolId::RemovePassword,
                source_path: None,
                page_options: PageOptions::default(),
                all_paths: vec![],
                password: None,
                form: Default::default(),
                create: Default::default(),
                write_images_to_folder: false,
            },
            &|_, _, _| {},
            &cancel,
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::NoDocument));

        let cancelled = AtomicBool::new(true);
        let err = run_tool(
            ToolInput {
                tool: ToolId::RemovePassword,
                source_path: Some(PathBuf::from("ignored.pdf")),
                page_options: PageOptions::default(),
                all_paths: vec![],
                password: None,
                form: Default::default(),
                create: Default::default(),
                write_images_to_folder: false,
            },
            &|_, _, _| {},
            &cancelled,
        )
        .unwrap_err();
        assert!(matches!(err, ToolError::Cancelled));
    }

    #[test]
    fn remove_password_on_unencrypted_pdf_writes_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("Plain.pdf");
        std::fs::write(
            &pdf,
            okilum_pdf::fixture::pdf(&[(612.0, 792.0, [1.0, 1.0, 1.0])]),
        )
        .unwrap();

        let err = run_tool(
            ToolInput {
                tool: ToolId::RemovePassword,
                source_path: Some(pdf),
                page_options: PageOptions::default(),
                all_paths: vec![],
                password: Some(SecretString::from("user123")),
                form: Default::default(),
                create: Default::default(),
                write_images_to_folder: false,
            },
            &|_, _, _| {},
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(
            matches!(
                err,
                ToolError::Unlock(
                    UnlockError::AlreadyUnencrypted | UnlockError::Open(OpenError::Unsupported)
                )
            ),
            "unexpected error: {err:?}"
        );
        assert!(!dir.path().join("Plain (unlocked).pdf").exists());
    }
}
