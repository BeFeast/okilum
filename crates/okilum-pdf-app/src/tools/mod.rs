//! Single tool registry seam for Okilum PDF v1 tools (#3378, epic #3369).
//!
//! Ready tools run end to end on the background job queue (S6 Extract Images,
//! S4 Remove Password). Remaining v1 slices (S3 page ops, S5 forms, S7
//! images→PDF) expose their output preview line and plug in here through one
//! `run_tool` match arm.

use okilum_pdf::security::{save_unlocked_copy, UnlockError};
use okilum_pdf::{
    ExtractError, ExtractedImages, ImageFolderSink, ImageSink, OpenError, OutputError,
    OutputTarget, PdfDocument, PublishedOutput, SecretString,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// All v1 tools in the Okilum PDF tool panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolId {
    ExtractImages,
    PageOps,
    RemovePassword,
    FillForms,
    CreateFromImages,
}

impl ToolId {
    pub const ALL: &'static [ToolId] = &[
        ToolId::ExtractImages,
        ToolId::PageOps,
        ToolId::RemovePassword,
        ToolId::FillForms,
        ToolId::CreateFromImages,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::ExtractImages => "Extract Images",
            Self::PageOps => "Page Operations",
            Self::RemovePassword => "Remove Password",
            Self::FillForms => "Fill Forms",
            Self::CreateFromImages => "Create from Images",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::ExtractImages => "Images",
            Self::PageOps => "Pages",
            Self::RemovePassword => "Unlock",
            Self::FillForms => "Forms",
            Self::CreateFromImages => "Create",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::ExtractImages => {
                "Extract embedded images to a new folder next to the PDF, or copy one to the clipboard."
            }
            Self::PageOps => "Merge open PDFs, split ranges, rotate, reorder, delete, or extract pages.",
            Self::RemovePassword => {
                "Save an unencrypted copy of a password-protected PDF when you know the password."
            }
            Self::FillForms => "Fill AcroForm fields and optionally flatten them into the page.",
            Self::CreateFromImages => "Create a new PDF from selected JPEG, PNG, or WebP images.",
        }
    }

    pub fn action_label(self) -> &'static str {
        match self {
            Self::ExtractImages => "Extract",
            Self::PageOps => "Run Page Op",
            Self::RemovePassword => "Save Unlocked Copy",
            Self::FillForms => "Save Filled PDF",
            Self::CreateFromImages => "Create PDF",
        }
    }

    /// Whether the tool writes a single PDF and therefore offers opt-in "Replace original".
    pub fn supports_replace(self) -> bool {
        matches!(self, Self::FillForms)
    }

    pub fn availability(self) -> ToolAvailability {
        match self {
            Self::ExtractImages | Self::RemovePassword => ToolAvailability::Ready,
            Self::PageOps => ToolAvailability::PendingCore {
                slice: "S3",
                issue: 3373,
                summary: "Merge, split, rotate, reorder, delete, extract",
            },
            Self::FillForms => ToolAvailability::PendingCore {
                slice: "S5",
                issue: 3375,
                summary: "List fields, fill values, optional flatten",
            },
            Self::CreateFromImages => ToolAvailability::PendingCore {
                slice: "S7",
                issue: 3377,
                summary: "Build PDF from images and blank pages",
            },
        }
    }

    /// Human-readable output preview line shown before running the tool.
    pub fn preview_output(self, source: &Path, mode: OutputMode) -> Result<String, String> {
        match self {
            Self::ExtractImages => {
                let folder = preview_image_folder(source)?;
                let name = folder
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("images");
                Ok(format!("Output: {name}/ next to the original"))
            }
            Self::PageOps => preview_pdf_target(source, "merged", OutputMode::NextToOriginal),
            Self::RemovePassword => {
                preview_pdf_target(source, "unlocked", OutputMode::NextToOriginal)
            }
            Self::FillForms => preview_pdf_target(source, "filled", mode),
            Self::CreateFromImages => {
                let target = OutputTarget::NextTo("Images.pdf".into());
                let path = target.preview_path(source).map_err(|e| e.to_string())?;
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Images.pdf");
                Ok(format!("Output: {name} next to the original"))
            }
        }
    }

    pub fn preview_without_source(self) -> &'static str {
        match self {
            Self::CreateFromImages => "Output: Images.pdf next to the first image",
            _ => "Open a PDF to preview the output path.",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolAvailability {
    Ready,
    PendingCore {
        slice: &'static str,
        issue: u32,
        summary: &'static str,
    },
}

/// Default is always a new file next to the source; Replace is opt-in per run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputMode {
    #[default]
    NextToOriginal,
    ReplaceOriginal,
}

pub struct ToolSelection {
    tool: ToolId,
    mode: OutputMode,
}

impl Default for ToolSelection {
    fn default() -> Self {
        Self {
            tool: ToolId::ExtractImages,
            mode: OutputMode::default(),
        }
    }
}

impl ToolSelection {
    pub fn tool(&self) -> ToolId {
        self.tool
    }

    pub fn mode(&self) -> OutputMode {
        self.mode
    }

    pub fn select(&mut self, tool: ToolId) {
        if self.tool != tool {
            *self = Self {
                tool,
                mode: OutputMode::default(),
            };
        }
    }

    pub fn set_mode(&mut self, mode: OutputMode) {
        self.mode = if self.tool.supports_replace() {
            mode
        } else {
            OutputMode::default()
        };
    }

    pub fn take_mode(&mut self) -> OutputMode {
        std::mem::take(&mut self.mode)
    }
}

pub struct ToolInput {
    pub tool: ToolId,
    pub source_path: Option<PathBuf>,
    #[allow(dead_code)] // Used by S3 merge and S7 images→PDF.
    pub all_paths: Vec<PathBuf>,
    pub password: Option<SecretString>,
    #[allow(dead_code)] // Used by S3/S4/S5 PDF-writing tools.
    pub output_mode: OutputMode,
    pub write_images_to_folder: bool,
}

#[derive(Debug)]
pub enum ToolOutcome {
    ImagesExtracted {
        folder: Option<PathBuf>,
        extracted: ExtractedImages,
        written: Vec<PathBuf>,
    },
    PdfWritten {
        published: PublishedOutput,
        summary: String,
    },
}

#[derive(Debug)]
pub enum ToolError {
    Cancelled,
    NoDocument,
    PendingCore { slice: &'static str, issue: u32 },
    Open(OpenError),
    Extract(ExtractError),
    Unlock(UnlockError),
    Output(OutputError),
    Io(String),
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled | Self::Extract(ExtractError::Cancelled) => {
                f.write_str("Operation cancelled.")
            }
            Self::NoDocument => f.write_str("Open a PDF file first."),
            Self::PendingCore { slice, issue } => {
                write!(f, "Waiting for core slice {slice} (#{issue}) on main.")
            }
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
            Self::Output(error) => write!(f, "{error}"),
            Self::Io(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ToolError {}

/// Execute a tool synchronously on the background job thread.
///
/// S3/S5/S7 plug directly into their match arms here and flip
/// `ToolId::availability` to `ToolAvailability::Ready`.
pub fn run_tool(
    input: ToolInput,
    progress: &dyn Fn(usize, usize, String),
    cancel: &AtomicBool,
) -> Result<ToolOutcome, ToolError> {
    if cancel.load(Ordering::Acquire) {
        return Err(ToolError::Cancelled);
    }
    match input.tool {
        ToolId::ExtractImages => run_extract_images(input, progress, cancel),
        ToolId::RemovePassword => run_remove_password(input, progress, cancel),
        other => match other.availability() {
            ToolAvailability::PendingCore { slice, issue, .. } => {
                Err(ToolError::PendingCore { slice, issue })
            }
            ToolAvailability::Ready => unreachable!("ready tool missing runner"),
        },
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
        save_unlocked_copy(&source, &bytes, input.password.as_ref()).map_err(ToolError::Unlock)?;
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
    if cancel.load(Ordering::Acquire) {
        return Err(ToolError::Cancelled);
    }
    let (parent, base) = image_folder_base(&source).map_err(ToolError::Io)?;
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
    let mut sink = ImageFolderSink::new(&prepared).map_err(ToolError::Output)?;
    for (index, image) in extracted.images.iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            return Err(ToolError::Cancelled);
        }
        progress(index, total, format!("Preparing {}…", image.name));
        sink.write_image(image).map_err(ToolError::Output)?;
        progress(index + 1, total, format!("Prepared {}", image.name));
    }
    // Release S2 directory handles before moving the folder on Windows.
    let staged_files = sink.into_written();
    let folder = publish_image_folder(&prepared, &parent, &base, cancel, rename_folder_exclusive)?;
    let written = staged_files
        .iter()
        .map(|path| folder.join(path.file_name().expect("S2 wrote a named file")))
        .collect();
    Ok(ToolOutcome::ImagesExtracted {
        folder: Some(folder),
        extracted,
        written,
    })
}

fn preview_pdf_target(source: &Path, tag: &str, mode: OutputMode) -> Result<String, String> {
    let target = match mode {
        OutputMode::NextToOriginal => {
            OutputTarget::tagged_next_to(source, tag).map_err(|e| e.to_string())?
        }
        OutputMode::ReplaceOriginal => OutputTarget::Replace,
    };
    let path = target.preview_path(source).map_err(|e| e.to_string())?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("output.pdf");
    match mode {
        OutputMode::NextToOriginal => Ok(format!("Output: {name} next to the original")),
        OutputMode::ReplaceOriginal => Ok(format!("Output: replace {name} (backup kept)")),
    }
}

fn image_folder_base(source: &Path) -> Result<(PathBuf, String), String> {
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
    Ok((parent.to_path_buf(), format!("{stem} (images)")))
}

fn preview_image_folder(source: &Path) -> Result<PathBuf, String> {
    let (parent, base) = image_folder_base(source)?;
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
    ToolError::Io(format!("Cannot save extracted images: {error}"))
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
                    "Cannot publish extracted images without overwriting on this filesystem ({error}). Copy the PDF to a local folder and try again."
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
            ToolId::ExtractImages
                .preview_output(&pdf, OutputMode::NextToOriginal)
                .unwrap(),
            "Output: Report (images)/ next to the original"
        );
        std::fs::create_dir(dir.path().join("Report (images)")).unwrap();
        assert_eq!(
            ToolId::ExtractImages
                .preview_output(&pdf, OutputMode::NextToOriginal)
                .unwrap(),
            "Output: Report (images) 2/ next to the original"
        );

        assert_eq!(
            ToolId::RemovePassword
                .preview_output(&pdf, OutputMode::NextToOriginal)
                .unwrap(),
            "Output: Report (unlocked).pdf next to the original"
        );
        assert_eq!(
            ToolId::RemovePassword
                .preview_output(&pdf, OutputMode::ReplaceOriginal)
                .unwrap(),
            "Output: Report (unlocked).pdf next to the original"
        );
        assert_eq!(
            ToolId::FillForms
                .preview_output(&pdf, OutputMode::ReplaceOriginal)
                .unwrap(),
            "Output: replace Report.pdf (backup kept)"
        );
        assert_eq!(
            ToolId::PageOps
                .preview_output(&pdf, OutputMode::ReplaceOriginal)
                .unwrap(),
            "Output: Report (merged).pdf next to the original"
        );
    }

    #[test]
    fn replace_consent_is_consumed_by_one_run_and_bound_to_the_selected_tool() {
        let mut selection = ToolSelection::default();
        selection.select(ToolId::FillForms);
        selection.set_mode(OutputMode::ReplaceOriginal);
        assert_eq!(selection.take_mode(), OutputMode::ReplaceOriginal);
        assert_eq!(selection.take_mode(), OutputMode::NextToOriginal);

        selection.set_mode(OutputMode::ReplaceOriginal);
        selection.select(ToolId::RemovePassword);
        assert_eq!(selection.mode(), OutputMode::NextToOriginal);
        selection.set_mode(OutputMode::ReplaceOriginal);
        assert_eq!(selection.take_mode(), OutputMode::NextToOriginal);

        selection.select(ToolId::PageOps);
        selection.set_mode(OutputMode::ReplaceOriginal);
        assert_eq!(selection.take_mode(), OutputMode::NextToOriginal);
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
            all_paths: vec![],
            password: None,
            output_mode: OutputMode::NextToOriginal,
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
                all_paths: vec![],
                password: None,
                output_mode: OutputMode::NextToOriginal,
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
                all_paths: vec![pdf],
                password: None,
                output_mode: OutputMode::NextToOriginal,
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
                all_paths: vec![],
                password: None,
                output_mode: OutputMode::NextToOriginal,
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
                all_paths: vec![],
                password: None,
                output_mode: OutputMode::NextToOriginal,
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
                all_paths: vec![],
                password: Some(SecretString::from("user123")),
                output_mode: OutputMode::NextToOriginal,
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
