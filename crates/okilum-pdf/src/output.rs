//! Safe PDF output writer (#3372): new-file default with collision suffixes,
//! post-write PDFium verification before publish, and atomic replacement with
//! displaced `.okilum-save-*` backup following the reader save contract.

use crate::images::{ExtractedImage, ImageFormat, ImageSink};
use crate::PdfDocument;
use secrecy::SecretString;
use std::path::{Path, PathBuf};

/// Where a PDF operation publishes its verified output bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputTarget {
    /// Write a new PDF next to `source_path`, never overwriting an existing
    /// entry. When `<stem>.pdf` is occupied (including by a symlink), appends
    /// `" 2"`, `" 3"`, … before the `.pdf` extension.
    NextTo(String),
    /// Atomically replace `source_path` in place following the reader save
    /// contract: same-directory fsynced staging file, post-write PDFium
    /// verification before publish, revision check, symlink and hard-link
    /// refusal, atomic exchange (with compatible link fallback on Unix and
    /// `ReplaceFileW` fallback on Windows), and retained `.okilum-save-*`
    /// displaced backup.
    Replace,
}

impl OutputTarget {
    /// Build `NextTo("<stem> (<tag>).pdf")` from `source`'s filename stem.
    pub fn tagged_next_to(source: &Path, tag: &str) -> Result<Self, OutputError> {
        let tag = tag.trim();
        if tag.is_empty()
            || tag
                .chars()
                .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        {
            return Err(OutputError::InvalidFileName(format!(
                "invalid output tag {tag:?}"
            )));
        }
        let raw_name = source
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| OutputError::InvalidFileName("source has no UTF-8 filename".into()))?;
        let stem =
            if raw_name.len() > 4 && raw_name[raw_name.len() - 4..].eq_ignore_ascii_case(".pdf") {
                &raw_name[..raw_name.len() - 4]
            } else {
                source
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(raw_name)
            };
        let desired = format!("{stem} ({tag}).pdf");
        let _ = normalize_pdf_name(&desired)?;
        Ok(Self::NextTo(desired))
    }

    /// Resolve the destination path next to `source` without writing anything.
    pub fn preview_path(&self, source: &Path) -> Result<PathBuf, OutputError> {
        match self {
            Self::NextTo(raw_name) => {
                let (stem, ext) = normalize_pdf_name(raw_name)?;
                let (_, chosen_parent) = resolve_source_and_parent(source)?;
                let return_parent = source_parent_for_return(source, &chosen_parent);
                for index in 1u32.. {
                    let candidate = candidate_name(&stem, &ext, index);
                    validate_single_name_chars(&candidate)?;
                    match std::fs::symlink_metadata(chosen_parent.join(&candidate)) {
                        Ok(_) => continue,
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                            return Ok(return_parent.join(candidate));
                        }
                        Err(err) => return Err(OutputError::Io(err.into())),
                    }
                }
                Err(OutputError::InvalidFileName(
                    "exhausted collision suffixes".into(),
                ))
            }
            Self::Replace => {
                let _ = resolve_source_and_parent(source)?;
                Ok(source.to_path_buf())
            }
        }
    }
}

/// Readback of the staged PDF file reopened from disk before publication.
pub struct VerifiedPdf<'a> {
    pub bytes: &'a [u8],
    pub document: &'a PdfDocument,
    /// Non-white pixel counts per page in a 200 px wide PDFium render.
    pub page_ink: &'a [usize],
}

type PostCondition<'a> = Box<dyn FnOnce(&VerifiedPdf<'_>) -> Result<(), String> + 'a>;

/// Post-write verification rules checked on the flushed staging file before publish.
#[derive(Default)]
pub struct OutputCheck<'a> {
    pub(crate) expected_pages: Option<usize>,
    pub(crate) require_ink_every_page: bool,
    pub(crate) require_unencrypted: bool,
    pub(crate) password: Option<&'a SecretString>,
    pub(crate) post_condition: Option<PostCondition<'a>>,
}

impl<'a> OutputCheck<'a> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn expected_pages(mut self, pages: usize) -> Self {
        self.expected_pages = Some(pages);
        self
    }

    pub fn require_ink_every_page(mut self) -> Self {
        self.require_ink_every_page = true;
        self
    }

    pub fn require_unencrypted(mut self) -> Self {
        self.require_unencrypted = true;
        self
    }

    pub fn with_password(mut self, password: &'a SecretString) -> Self {
        self.password = Some(password);
        self
    }

    pub fn with_post_condition(
        mut self,
        f: impl FnOnce(&VerifiedPdf<'_>) -> Result<(), String> + 'a,
    ) -> Self {
        self.post_condition = Some(Box::new(f));
        self
    }
}

/// Receipt returned after verified output bytes are atomically published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedOutput {
    /// Final path of the published PDF file.
    pub path: PathBuf,
    /// Hidden `.okilum-save-*` backup holding the displaced original inode when
    /// [`OutputTarget::Replace`] was used; `None` for [`OutputTarget::NextTo`].
    pub displaced_backup: Option<PathBuf>,
    /// Number of pages verified in the published PDF.
    pub pages: usize,
}

/// Errors returned by [`write_output`].
#[derive(Debug)]
pub enum OutputError {
    InvalidFileName(String),
    SymlinkOrHardLink(String),
    RevisionConflict,
    VerificationFailed(String),
    Io(anyhow::Error),
}

impl std::fmt::Display for OutputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidFileName(reason) => write!(f, "invalid output filename: {reason}"),
            Self::SymlinkOrHardLink(reason) => write!(f, "refused unsafe target: {reason}"),
            Self::RevisionConflict => {
                f.write_str("the source PDF changed; refresh and retry before replacing it")
            }
            Self::VerificationFailed(reason) => {
                write!(f, "output PDF verification failed: {reason}")
            }
            Self::Io(error) => write!(f, "{error:#}"),
        }
    }
}

impl std::error::Error for OutputError {}

const VERIFY_RENDER_WIDTH: u32 = 200;
const VERIFY_INK_LEVEL: u8 = 240;

#[cfg(test)]
type StageHook<'a> = Box<dyn FnOnce(&Path) + 'a>;
#[cfg(test)]
type PublishHook<'a> = Box<dyn FnOnce() + 'a>;

#[derive(Default)]
struct WriteHooks<'a> {
    #[cfg(test)]
    after_stage: Option<StageHook<'a>>,
    #[cfg(test)]
    before_publish: Option<PublishHook<'a>>,
    #[cfg(not(test))]
    _marker: std::marker::PhantomData<&'a ()>,
}

#[cfg(test)]
type TestHooks<'a> = WriteHooks<'a>;

/// Write `proposed` PDF bytes, re-open and verify them on disk before publish,
/// and publish them according to `target`.
pub fn write_output(
    source_path: &Path,
    target: &OutputTarget,
    expected_source: Option<&[u8]>,
    proposed: &[u8],
    check: OutputCheck<'_>,
) -> Result<PublishedOutput, OutputError> {
    write_output_inner(
        source_path,
        target,
        expected_source,
        proposed,
        check,
        WriteHooks::default(),
    )
}

#[cfg(test)]
fn write_output_with_hooks(
    source_path: &Path,
    target: &OutputTarget,
    expected_source: Option<&[u8]>,
    proposed: &[u8],
    check: OutputCheck<'_>,
    hooks: TestHooks<'_>,
) -> Result<PublishedOutput, OutputError> {
    write_output_inner(source_path, target, expected_source, proposed, check, hooks)
}

fn validate_single_name_chars(text: &str) -> Result<(), OutputError> {
    if text.is_empty() || text == "." || text == ".." {
        return Err(OutputError::InvalidFileName(
            "filename must not be empty, '.' or '..'".into(),
        ));
    }
    if text
        .chars()
        .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        || text.ends_with([' ', '.'])
    {
        return Err(OutputError::InvalidFileName(format!(
            "unsupported character or trailing space/dot in {text:?}"
        )));
    }
    let mut components = Path::new(text).components();
    if !matches!(components.next(), Some(std::path::Component::Normal(_)))
        || components.next().is_some()
    {
        return Err(OutputError::InvalidFileName(format!(
            "expected a single filename, got {text:?}"
        )));
    }
    let stem = text
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let reserved_port = (stem.starts_with("COM") || stem.starts_with("LPT"))
        && ["1", "2", "3", "4", "5", "6", "7", "8", "9", "¹", "²", "³"].contains(&&stem[3..]);
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) || reserved_port {
        return Err(OutputError::InvalidFileName(format!(
            "reserved device filename {text:?}"
        )));
    }
    Ok(())
}

fn normalize_pdf_name(raw: &str) -> Result<(String, String), OutputError> {
    validate_single_name_chars(raw)?;
    let (stem, ext) = if raw.len() >= 4 && raw[raw.len() - 4..].eq_ignore_ascii_case(".pdf") {
        (&raw[..raw.len() - 4], &raw[raw.len() - 4..])
    } else {
        (raw, ".pdf")
    };
    if stem.is_empty() || stem.ends_with([' ', '.']) {
        return Err(OutputError::InvalidFileName(format!(
            "empty or invalid PDF filename stem in {raw:?}"
        )));
    }
    validate_single_name_chars(&format!("{stem}{ext}"))?;
    Ok((stem.to_string(), ext.to_string()))
}

fn candidate_name(stem: &str, ext: &str, index: u32) -> String {
    if index <= 1 {
        format!("{stem}{ext}")
    } else {
        format!("{stem} {index}{ext}")
    }
}

fn source_parent_for_return(source_path: &Path, chosen_parent: &Path) -> PathBuf {
    source_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| chosen_parent.to_path_buf(), Path::to_path_buf)
}

fn resolve_source_and_parent(source_path: &Path) -> Result<(PathBuf, PathBuf), OutputError> {
    let abs = if source_path.is_absolute() {
        source_path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| OutputError::Io(e.into()))?
            .join(source_path)
    };
    let parent = abs
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| OutputError::Io(anyhow::anyhow!("source path has no parent directory")))?
        .to_path_buf();
    let parent_meta = std::fs::symlink_metadata(&parent).map_err(|e| OutputError::Io(e.into()))?;
    if parent_meta.file_type().is_symlink() {
        return Err(OutputError::SymlinkOrHardLink(format!(
            "parent directory is a symbolic link: {}",
            parent.display()
        )));
    }
    if !parent_meta.is_dir() {
        return Err(OutputError::Io(anyhow::anyhow!(
            "parent path is not a directory: {}",
            parent.display()
        )));
    }
    Ok((abs, parent))
}

fn classify_fs_error(error: anyhow::Error) -> OutputError {
    let text = format!("{error:#}");
    if text.contains("symlinks or hard links")
        || text.contains("reparse")
        || text.contains("Hard-linked")
    {
        return OutputError::SymlinkOrHardLink(text);
    }
    #[cfg(unix)]
    if error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.raw_os_error() == Some(libc_eloop()))
    }) {
        return OutputError::SymlinkOrHardLink(text);
    }
    OutputError::Io(error)
}

#[cfg(unix)]
const fn libc_eloop() -> i32 {
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        62
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    )))]
    {
        40
    }
}

fn verify_staged_pdf(
    staged_bytes: Vec<u8>,
    expected_proposed: &[u8],
    check: OutputCheck<'_>,
) -> Result<usize, OutputError> {
    if staged_bytes != expected_proposed {
        return Err(OutputError::VerificationFailed(
            "staged file read back from disk differs from proposed bytes".into(),
        ));
    }
    if !staged_bytes.starts_with(b"%PDF-") {
        return Err(OutputError::VerificationFailed(
            "output does not start with a %PDF- header".into(),
        ));
    }
    let tail_start = staged_bytes.len().saturating_sub(64);
    if !staged_bytes[tail_start..]
        .windows(5)
        .any(|window| window == b"%%EOF")
    {
        return Err(OutputError::VerificationFailed(
            "output is missing its %%EOF trailer".into(),
        ));
    }
    let document = PdfDocument::open(staged_bytes.clone(), check.password).map_err(|error| {
        OutputError::VerificationFailed(format!("PDFium could not reopen staged PDF: {error:?}"))
    })?;
    let pages = document.sizes().len();
    if pages == 0 {
        return Err(OutputError::VerificationFailed(
            "output PDF contains zero pages".into(),
        ));
    }
    if let Some(expected_pages) = check.expected_pages {
        if pages != expected_pages {
            return Err(OutputError::VerificationFailed(format!(
                "expected {expected_pages} pages, reopened {pages}"
            )));
        }
    }
    let mut page_ink = Vec::with_capacity(pages);
    for index in 0..pages {
        let bitmap = document.render(index, VERIFY_RENDER_WIDTH).ok_or_else(|| {
            OutputError::VerificationFailed(format!("PDFium could not render page {}", index + 1))
        })?;
        if bitmap.width == 0 || bitmap.height == 0 {
            return Err(OutputError::VerificationFailed(format!(
                "page {} rendered with empty dimensions",
                index + 1
            )));
        }
        let ink = bitmap
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[..3].iter().any(|&c| c < VERIFY_INK_LEVEL))
            .count();
        if check.require_ink_every_page && ink == 0 {
            return Err(OutputError::VerificationFailed(format!(
                "page {} rendered with zero ink pixels",
                index + 1
            )));
        }
        page_ink.push(ink);
    }
    if check.require_unencrypted
        && (document.encryption().is_some()
            || staged_bytes.windows(8).any(|window| window == b"/Encrypt"))
    {
        return Err(OutputError::VerificationFailed(
            "output PDF still carries encryption metadata".into(),
        ));
    }
    if let Some(post_condition) = check.post_condition {
        let verified = VerifiedPdf {
            bytes: &staged_bytes,
            document: &document,
            page_ink: &page_ink,
        };
        post_condition(&verified).map_err(OutputError::VerificationFailed)?;
    }
    Ok(pages)
}

#[cfg(unix)]
fn write_output_inner(
    source_path: &Path,
    target: &OutputTarget,
    expected_source: Option<&[u8]>,
    proposed: &[u8],
    check: OutputCheck<'_>,
    #[cfg_attr(not(test), allow(unused_mut, unused_variables))] mut hooks: WriteHooks<'_>,
) -> Result<PublishedOutput, OutputError> {
    use okilum_safe_write::unix_files::{Directory, PublishCreateError, Replacement};
    use std::ffi::OsStr;
    use std::os::unix::fs::MetadataExt;

    match target {
        OutputTarget::NextTo(raw_name) => {
            let (stem, ext) = normalize_pdf_name(raw_name)?;
            let (_, chosen_parent) = resolve_source_and_parent(source_path)?;
            let canonical_parent = chosen_parent
                .canonicalize()
                .map_err(|e| OutputError::Io(e.into()))?;
            let directory = Directory::open(&canonical_parent).map_err(classify_fs_error)?;
            let mut prepared = directory
                .prepare_create(&canonical_parent, proposed)
                .map_err(OutputError::Io)?;
            #[cfg(test)]
            if let Some(after_stage) = hooks.after_stage.take() {
                after_stage(prepared.staged_path());
            }
            let staged_bytes = prepared.read_staged().map_err(|err| {
                OutputError::VerificationFailed(format!("could not reopen staged file: {err:#}"))
            })?;
            let pages = verify_staged_pdf(staged_bytes, proposed, check)?;
            #[cfg(test)]
            if let Some(before_publish) = hooks.before_publish.take() {
                before_publish();
            }
            if chosen_parent
                .canonicalize()
                .map_err(|e| OutputError::Io(e.into()))?
                != canonical_parent
            {
                return Err(OutputError::SymlinkOrHardLink(
                    "destination directory changed before publish".into(),
                ));
            }
            let return_parent = source_parent_for_return(source_path, &chosen_parent);
            for index in 1u32.. {
                let candidate = candidate_name(&stem, &ext, index);
                validate_single_name_chars(&candidate)?;
                if directory
                    .entry_exists(OsStr::new(&candidate))
                    .map_err(OutputError::Io)?
                {
                    continue;
                }
                match prepared.publish_no_replace(OsStr::new(&candidate)) {
                    Ok(()) => {
                        return Ok(PublishedOutput {
                            path: return_parent.join(candidate),
                            displaced_backup: None,
                            pages,
                        });
                    }
                    Err(PublishCreateError::AlreadyExists(still_prepared)) => {
                        prepared = still_prepared;
                    }
                    Err(PublishCreateError::Other(err)) => return Err(classify_fs_error(err)),
                }
            }
            Err(OutputError::InvalidFileName(
                "exhausted collision suffixes".into(),
            ))
        }
        OutputTarget::Replace => {
            let Some(expected) = expected_source else {
                return Err(OutputError::RevisionConflict);
            };
            let (abs_source, chosen_parent) = resolve_source_and_parent(source_path)?;
            let source_meta =
                std::fs::symlink_metadata(&abs_source).map_err(|e| OutputError::Io(e.into()))?;
            if source_meta.file_type().is_symlink() || !source_meta.is_file() {
                return Err(OutputError::SymlinkOrHardLink(format!(
                    "target is not a regular file: {}",
                    abs_source.display()
                )));
            }
            if source_meta.nlink() != 1 {
                return Err(OutputError::SymlinkOrHardLink(format!(
                    "target has {} hard links: {}",
                    source_meta.nlink(),
                    abs_source.display()
                )));
            }
            let file_name = abs_source
                .file_name()
                .ok_or_else(|| OutputError::InvalidFileName("missing target filename".into()))?;
            let canonical_parent = chosen_parent
                .canonicalize()
                .map_err(|e| OutputError::Io(e.into()))?;
            let directory = Directory::open(&canonical_parent).map_err(classify_fs_error)?;
            let expected_identity = (source_meta.dev(), source_meta.ino());
            let Some(plan) = directory
                .prepare_replace(
                    &canonical_parent,
                    file_name,
                    expected_identity,
                    expected,
                    proposed,
                )
                .map_err(classify_fs_error)?
            else {
                return Err(OutputError::RevisionConflict);
            };
            #[cfg(test)]
            if let Some(after_stage) = hooks.after_stage.take() {
                after_stage(plan.prepared_path());
            }
            let staged_bytes = match plan.read_staged() {
                Ok(bytes) => bytes,
                Err(err) => {
                    let _ = plan.discard();
                    return Err(OutputError::VerificationFailed(format!(
                        "could not reopen staged file: {err:#}"
                    )));
                }
            };
            let pages = match verify_staged_pdf(staged_bytes, proposed, check) {
                Ok(pages) => pages,
                Err(err) => {
                    let _ = plan.discard();
                    return Err(err);
                }
            };
            let outcome = plan
                .commit_before(|| {
                    #[cfg(test)]
                    if let Some(before_publish) = hooks.before_publish.take() {
                        before_publish();
                    }
                })
                .map_err(classify_fs_error)?;
            match outcome {
                Replacement::Conflict => Err(OutputError::RevisionConflict),
                Replacement::Saved { preimage } => {
                    let backup_name = preimage
                        .file_name()
                        .ok_or_else(|| OutputError::Io(anyhow::anyhow!("missing backup name")))?;
                    let return_parent = source_parent_for_return(source_path, &chosen_parent);
                    Ok(PublishedOutput {
                        path: source_path.to_path_buf(),
                        displaced_backup: Some(return_parent.join(backup_name)),
                        pages,
                    })
                }
            }
        }
    }
}

#[cfg(windows)]
fn write_output_inner(
    source_path: &Path,
    target: &OutputTarget,
    expected_source: Option<&[u8]>,
    proposed: &[u8],
    check: OutputCheck<'_>,
    #[cfg_attr(not(test), allow(unused_mut, unused_variables))] mut hooks: WriteHooks<'_>,
) -> Result<PublishedOutput, OutputError> {
    use okilum_safe_write::windows_files::{Directory, PublishCreateError, Replacement};
    use std::ffi::OsStr;

    match target {
        OutputTarget::NextTo(raw_name) => {
            let (stem, ext) = normalize_pdf_name(raw_name)?;
            let (_, chosen_parent) = resolve_source_and_parent(source_path)?;
            let directory = Directory::open(&chosen_parent).map_err(classify_fs_error)?;
            let mut prepared = directory
                .prepare_create(proposed)
                .map_err(OutputError::Io)?;
            #[cfg(test)]
            if let Some(after_stage) = hooks.after_stage.take() {
                after_stage(prepared.staged_path());
            }
            let staged_bytes = prepared.read_staged().map_err(|err| {
                OutputError::VerificationFailed(format!("could not reopen staged file: {err:#}"))
            })?;
            let pages = verify_staged_pdf(staged_bytes, proposed, check)?;
            #[cfg(test)]
            if let Some(before_publish) = hooks.before_publish.take() {
                before_publish();
            }
            let return_parent = source_parent_for_return(source_path, &chosen_parent);
            for index in 1u32.. {
                let candidate = candidate_name(&stem, &ext, index);
                validate_single_name_chars(&candidate)?;
                if directory
                    .entry_exists(OsStr::new(&candidate))
                    .map_err(OutputError::Io)?
                {
                    continue;
                }
                match prepared.publish_no_replace(OsStr::new(&candidate)) {
                    Ok(()) => {
                        return Ok(PublishedOutput {
                            path: return_parent.join(candidate),
                            displaced_backup: None,
                            pages,
                        });
                    }
                    Err(PublishCreateError::AlreadyExists(still_prepared)) => {
                        prepared = still_prepared;
                    }
                    Err(PublishCreateError::Other(err)) => return Err(classify_fs_error(err)),
                }
            }
            Err(OutputError::InvalidFileName(
                "exhausted collision suffixes".into(),
            ))
        }
        OutputTarget::Replace => {
            let Some(expected) = expected_source else {
                return Err(OutputError::RevisionConflict);
            };
            let (abs_source, chosen_parent) = resolve_source_and_parent(source_path)?;
            let source_meta =
                std::fs::symlink_metadata(&abs_source).map_err(|e| OutputError::Io(e.into()))?;
            if source_meta.file_type().is_symlink() || !source_meta.is_file() {
                return Err(OutputError::SymlinkOrHardLink(format!(
                    "target is not a regular file: {}",
                    abs_source.display()
                )));
            }
            let file_name = abs_source
                .file_name()
                .ok_or_else(|| OutputError::InvalidFileName("missing target filename".into()))?;
            let directory = Directory::open(&chosen_parent).map_err(classify_fs_error)?;
            let Some(plan) = directory
                .prepare_replace(file_name, expected, proposed)
                .map_err(classify_fs_error)?
            else {
                return Err(OutputError::RevisionConflict);
            };
            #[cfg(test)]
            if let Some(after_stage) = hooks.after_stage.take() {
                after_stage(plan.prepared_path());
            }
            let staged_bytes = match plan.read_staged() {
                Ok(bytes) => bytes,
                Err(err) => {
                    let _ = plan.discard();
                    return Err(OutputError::VerificationFailed(format!(
                        "could not reopen staged file: {err:#}"
                    )));
                }
            };
            let pages = match verify_staged_pdf(staged_bytes, proposed, check) {
                Ok(pages) => pages,
                Err(err) => {
                    let _ = plan.discard();
                    return Err(err);
                }
            };
            let outcome = plan
                .commit_before(|| {
                    #[cfg(test)]
                    if let Some(before_publish) = hooks.before_publish.take() {
                        before_publish();
                    }
                })
                .map_err(classify_fs_error)?;
            match outcome {
                Replacement::Conflict => Err(OutputError::RevisionConflict),
                Replacement::Saved { preimage } => {
                    let backup_name = preimage
                        .file_name()
                        .ok_or_else(|| OutputError::Io(anyhow::anyhow!("missing backup name")))?;
                    let return_parent = source_parent_for_return(source_path, &chosen_parent);
                    Ok(PublishedOutput {
                        path: source_path.to_path_buf(),
                        displaced_backup: Some(return_parent.join(backup_name)),
                        pages,
                    })
                }
            }
        }
    }
}

/// Safe directory sink implementing [`ImageSink`] (#3376) with create-only
/// publication, staged disk verification, and `" 2"` collision suffixes.
pub struct ImageFolderSink {
    return_folder: PathBuf,
    abs_folder: PathBuf,
    written: Vec<PathBuf>,
}

impl ImageFolderSink {
    pub fn new(folder: &Path) -> Result<Self, OutputError> {
        let abs_folder = if folder.is_absolute() {
            folder.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|e| OutputError::Io(e.into()))?
                .join(folder)
        };
        let meta = std::fs::symlink_metadata(&abs_folder).map_err(|e| OutputError::Io(e.into()))?;
        if meta.file_type().is_symlink() {
            return Err(OutputError::SymlinkOrHardLink(format!(
                "destination directory is a symbolic link: {}",
                abs_folder.display()
            )));
        }
        if !meta.is_dir() {
            return Err(OutputError::Io(anyhow::anyhow!(
                "destination path is not a directory: {}",
                abs_folder.display()
            )));
        }
        #[cfg(windows)]
        {
            let _ = okilum_safe_write::windows_files::Directory::open(&abs_folder)
                .map_err(classify_fs_error)?;
        }
        Ok(Self {
            return_folder: folder.to_path_buf(),
            abs_folder,
            written: Vec::new(),
        })
    }

    pub fn written(&self) -> &[PathBuf] {
        &self.written
    }

    pub fn into_written(self) -> Vec<PathBuf> {
        self.written
    }
}

fn normalize_image_name(raw: &str, format: ImageFormat) -> Result<(String, String), OutputError> {
    validate_single_name_chars(raw)?;
    let expected_dot_ext = format!(".{}", format.extension());
    let (stem, ext) = if raw.len() > expected_dot_ext.len()
        && raw[raw.len() - expected_dot_ext.len()..].eq_ignore_ascii_case(&expected_dot_ext)
    {
        (
            &raw[..raw.len() - expected_dot_ext.len()],
            &raw[raw.len() - expected_dot_ext.len()..],
        )
    } else {
        (raw, expected_dot_ext.as_str())
    };
    if stem.is_empty() || stem.ends_with([' ', '.']) {
        return Err(OutputError::InvalidFileName(format!(
            "empty or invalid image filename stem in {raw:?}"
        )));
    }
    validate_single_name_chars(&format!("{stem}{ext}"))?;
    Ok((stem.to_string(), ext.to_string()))
}

fn verify_staged_image(staged_bytes: Vec<u8>, image: &ExtractedImage) -> Result<(), OutputError> {
    if staged_bytes != image.bytes {
        return Err(OutputError::VerificationFailed(
            "staged image read back from disk differs from extracted bytes".into(),
        ));
    }
    let format = match image.format {
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Png => image::ImageFormat::Png,
    };
    let decoded = image::load_from_memory_with_format(&staged_bytes, format).map_err(|error| {
        OutputError::VerificationFailed(format!("staged image could not be decoded: {error}"))
    })?;
    if decoded.width() != image.width || decoded.height() != image.height {
        return Err(OutputError::VerificationFailed(format!(
            "expected {}x{} image, decoded {}x{}",
            image.width,
            image.height,
            decoded.width(),
            decoded.height()
        )));
    }
    Ok(())
}

impl ImageSink for ImageFolderSink {
    type Error = OutputError;

    fn write_image(&mut self, image: &ExtractedImage) -> Result<(), Self::Error> {
        use std::ffi::OsStr;

        let (stem, ext) = normalize_image_name(&image.name, image.format)?;
        let meta =
            std::fs::symlink_metadata(&self.abs_folder).map_err(|e| OutputError::Io(e.into()))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(OutputError::SymlinkOrHardLink(format!(
                "destination directory changed or became a link: {}",
                self.abs_folder.display()
            )));
        }

        #[cfg(unix)]
        {
            use okilum_safe_write::unix_files::{Directory, PublishCreateError};

            let canonical = self
                .abs_folder
                .canonicalize()
                .map_err(|e| OutputError::Io(e.into()))?;
            let directory = Directory::open(&canonical).map_err(classify_fs_error)?;
            let mut prepared = directory
                .prepare_create(&canonical, &image.bytes)
                .map_err(OutputError::Io)?;
            let staged_bytes = prepared.read_staged().map_err(|err| {
                OutputError::VerificationFailed(format!("could not reopen staged image: {err:#}"))
            })?;
            verify_staged_image(staged_bytes, image)?;
            if self
                .abs_folder
                .canonicalize()
                .map_err(|e| OutputError::Io(e.into()))?
                != canonical
            {
                return Err(OutputError::SymlinkOrHardLink(
                    "destination directory changed before publish".into(),
                ));
            }
            for index in 1u32.. {
                let candidate = candidate_name(&stem, &ext, index);
                validate_single_name_chars(&candidate)?;
                if directory
                    .entry_exists(OsStr::new(&candidate))
                    .map_err(OutputError::Io)?
                {
                    continue;
                }
                match prepared.publish_no_replace(OsStr::new(&candidate)) {
                    Ok(()) => {
                        self.written.push(self.return_folder.join(candidate));
                        return Ok(());
                    }
                    Err(PublishCreateError::AlreadyExists(still_prepared)) => {
                        prepared = still_prepared;
                    }
                    Err(PublishCreateError::Other(err)) => return Err(classify_fs_error(err)),
                }
            }
            Err(OutputError::InvalidFileName(
                "exhausted collision suffixes".into(),
            ))
        }

        #[cfg(windows)]
        {
            use okilum_safe_write::windows_files::{Directory, PublishCreateError};

            let directory = Directory::open(&self.abs_folder).map_err(classify_fs_error)?;
            let mut prepared = directory
                .prepare_create(&image.bytes)
                .map_err(OutputError::Io)?;
            let staged_bytes = prepared.read_staged().map_err(|err| {
                OutputError::VerificationFailed(format!("could not reopen staged image: {err:#}"))
            })?;
            verify_staged_image(staged_bytes, image)?;
            for index in 1u32.. {
                let candidate = candidate_name(&stem, &ext, index);
                validate_single_name_chars(&candidate)?;
                if directory
                    .entry_exists(OsStr::new(&candidate))
                    .map_err(OutputError::Io)?
                {
                    continue;
                }
                match prepared.publish_no_replace(OsStr::new(&candidate)) {
                    Ok(()) => {
                        self.written.push(self.return_folder.join(candidate));
                        return Ok(());
                    }
                    Err(PublishCreateError::AlreadyExists(still_prepared)) => {
                        prepared = still_prepared;
                    }
                    Err(PublishCreateError::Other(err)) => return Err(classify_fs_error(err)),
                }
            }
            Err(OutputError::InvalidFileName(
                "exhausted collision suffixes".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;
    use ::core::prelude::v1::test;
    use std::fs;

    fn one_page_blue() -> Vec<u8> {
        fixture::pdf(&[(612., 792., [0.1, 0.2, 0.85])])
    }

    fn two_page_green_red() -> Vec<u8> {
        fixture::pdf(&[
            (612., 792., [0.1, 0.75, 0.2]),
            (595., 842., [0.85, 0.15, 0.15]),
        ])
    }

    fn service_entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".okilum-"))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn next_to_writes_new_file_and_appends_collision_suffixes_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("report.pdf");
        let original = one_page_blue();
        let v1 = two_page_green_red();
        let v2 = fixture::pdf(&[(400., 500., [0.7, 0.5, 0.1])]);
        let v3 = fixture::pdf(&[(500., 400., [0.4, 0.1, 0.7])]);
        fs::write(&source, &original).unwrap();

        let target = OutputTarget::tagged_next_to(&source, "unlocked").unwrap();
        assert_eq!(
            target,
            OutputTarget::NextTo("report (unlocked).pdf".to_string())
        );
        assert_eq!(
            target.preview_path(&source).unwrap(),
            dir.path().join("report (unlocked).pdf")
        );

        let first = write_output(
            &source,
            &target,
            None,
            &v1,
            OutputCheck::new()
                .expected_pages(2)
                .require_ink_every_page(),
        )
        .unwrap();
        assert_eq!(first.path, dir.path().join("report (unlocked).pdf"));
        assert_eq!(first.displaced_backup, None);
        assert_eq!(first.pages, 2);
        assert_eq!(fs::read(&first.path).unwrap(), v1);
        assert_eq!(fs::read(&source).unwrap(), original);
        fixture::assert_readable_everywhere(&fs::read(&first.path).unwrap());

        assert_eq!(
            target.preview_path(&source).unwrap(),
            dir.path().join("report (unlocked) 2.pdf")
        );

        let second = write_output(&source, &target, None, &v2, OutputCheck::new()).unwrap();
        assert_eq!(second.path, dir.path().join("report (unlocked) 2.pdf"));
        assert_eq!(second.displaced_backup, None);
        assert_eq!(second.pages, 1);
        assert_eq!(fs::read(&first.path).unwrap(), v1, "first output untouched");
        assert_eq!(fs::read(&second.path).unwrap(), v2);

        // Missing `.pdf` extension is normalized and continues collision numbering.
        let bare = OutputTarget::NextTo("report (unlocked)".into());
        let third = write_output(&source, &bare, None, &v3, OutputCheck::new()).unwrap();
        assert_eq!(third.path, dir.path().join("report (unlocked) 3.pdf"));
        assert_eq!(fs::read(&third.path).unwrap(), v3);

        // Uppercase `.PDF` extension is preserved across collisions.
        let upper = OutputTarget::NextTo("SCAN.PDF".into());
        let u1 = write_output(&source, &upper, None, &original, OutputCheck::new()).unwrap();
        let u2 = write_output(&source, &upper, None, &v2, OutputCheck::new()).unwrap();
        assert_eq!(u1.path, dir.path().join("SCAN.PDF"));
        assert_eq!(u2.path, dir.path().join("SCAN 2.PDF"));
        assert!(service_entries(dir.path()).is_empty());
    }

    #[test]
    fn next_to_rejects_traversal_and_invalid_filenames() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("vault");
        fs::create_dir(&nested).unwrap();
        let source = nested.join("report.pdf");
        let pdf = one_page_blue();
        fs::write(&source, &pdf).unwrap();

        for bad in [
            "",
            ".",
            "..",
            ".pdf",
            "../escape.pdf",
            "sub/nested.pdf",
            "sub\\nested.pdf",
            "CON.pdf",
            "NUL",
            "bad\0name.pdf",
            "trailing. ",
            "trailing.",
            "stream:ads.pdf",
        ] {
            let err = write_output(
                &source,
                &OutputTarget::NextTo(bad.to_string()),
                None,
                &pdf,
                OutputCheck::new(),
            )
            .unwrap_err();
            assert!(
                matches!(err, OutputError::InvalidFileName(_)),
                "expected InvalidFileName for {bad:?}, got {err:?}"
            );
        }
        assert!(!dir.path().join("escape.pdf").exists());
        assert_eq!(fs::read_dir(&nested).unwrap().count(), 1);
    }

    #[test]
    fn replace_atomically_exchanges_preserves_permissions_and_retains_displaced_backup() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("document.pdf");
        let original = one_page_blue();
        let replacement = two_page_green_red();
        fs::write(&source, &original).unwrap();

        #[cfg(unix)]
        let original_ino = {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            fs::set_permissions(&source, fs::Permissions::from_mode(0o640)).unwrap();
            fs::metadata(&source).unwrap().ino()
        };

        let published = write_output(
            &source,
            &OutputTarget::Replace,
            Some(&original),
            &replacement,
            OutputCheck::new()
                .expected_pages(2)
                .require_ink_every_page(),
        )
        .unwrap();

        assert_eq!(published.path, source);
        assert_eq!(published.pages, 2);
        assert_eq!(fs::read(&source).unwrap(), replacement);
        fixture::assert_readable_everywhere(&fs::read(&source).unwrap());

        let backup = published
            .displaced_backup
            .expect("Replace must retain the displaced backup");
        assert_eq!(backup.parent(), Some(dir.path()));
        assert!(backup
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".okilum-save-"));
        assert_eq!(fs::read(&backup).unwrap(), original);

        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            let source_meta = fs::symlink_metadata(&source).unwrap();
            let backup_meta = fs::symlink_metadata(&backup).unwrap();
            assert_eq!(backup_meta.ino(), original_ino, "displaced inode retained");
            assert_ne!(source_meta.ino(), original_ino, "new inode published");
            assert_eq!(source_meta.nlink(), 1);
            assert_eq!(backup_meta.nlink(), 1);
            assert_eq!(source_meta.permissions().mode() & 0o777, 0o640);
        }
    }

    #[cfg(unix)]
    #[test]
    fn replace_platform_fallback_retains_displaced_backup_and_single_links() {
        use rustix::io::Errno;
        use std::os::unix::fs::MetadataExt;

        for error in [Errno::NOTSUP, Errno::INVAL, Errno::NOSYS, Errno::OPNOTSUPP] {
            okilum_safe_write::unix_publish::inject(error, || {
                let dir = tempfile::tempdir().unwrap();
                let source = dir.path().join("network.pdf");
                let original = one_page_blue();
                let updated = two_page_green_red();
                fs::write(&source, &original).unwrap();
                let original_ino = fs::metadata(&source).unwrap().ino();

                // NextTo + collision under unsupported NOREPLACE (uses linkat fallback).
                let target = OutputTarget::tagged_next_to(&source, "copy").unwrap();
                let first =
                    write_output(&source, &target, None, &original, OutputCheck::new()).unwrap();
                let second =
                    write_output(&source, &target, None, &updated, OutputCheck::new()).unwrap();
                assert_eq!(first.path, dir.path().join("network (copy).pdf"));
                assert_eq!(second.path, dir.path().join("network (copy) 2.pdf"));
                assert_eq!(fs::read(&first.path).unwrap(), original);
                assert_eq!(fs::read(&second.path).unwrap(), updated);

                // Replace under unsupported EXCHANGE (uses compatible capture + linkat).
                let replaced = write_output(
                    &source,
                    &OutputTarget::Replace,
                    Some(&original),
                    &updated,
                    OutputCheck::new().expected_pages(2),
                )
                .unwrap();
                let backup = replaced.displaced_backup.expect("displaced backup");
                assert_eq!(fs::read(&source).unwrap(), updated);
                assert_eq!(fs::read(&backup).unwrap(), original);
                assert_eq!(fs::symlink_metadata(&backup).unwrap().ino(), original_ino);
                assert_eq!(fs::symlink_metadata(&source).unwrap().nlink(), 1);
                assert_eq!(fs::symlink_metadata(&backup).unwrap().nlink(), 1);
                assert_eq!(service_entries(dir.path()).len(), 1);
            });
        }
    }

    #[cfg(windows)]
    #[test]
    fn replace_platform_fallback_retains_displaced_backup_and_single_links() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN,
        };

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("windows.pdf");
        let original = one_page_blue();
        let updated = two_page_green_red();
        fs::write(&source, &original).unwrap();

        let wide: Vec<u16> = source
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        assert_ne!(
            unsafe {
                SetFileAttributesW(
                    wide.as_ptr(),
                    FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE,
                )
            },
            0
        );

        let replaced = write_output(
            &source,
            &OutputTarget::Replace,
            Some(&original),
            &updated,
            OutputCheck::new().expected_pages(2),
        )
        .unwrap();
        let backup = replaced
            .displaced_backup
            .expect("Windows ReplaceFileW backup");
        assert!(backup
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".okilum-save-"));
        assert_eq!(fs::read(&source).unwrap(), updated);
        assert_eq!(fs::read(&backup).unwrap(), original);
        assert_ne!(
            unsafe { GetFileAttributesW(wide.as_ptr()) } & FILE_ATTRIBUTE_HIDDEN,
            0,
            "hidden attribute preserved across ReplaceFileW"
        );
    }

    #[test]
    fn replace_refuses_revision_mismatch_before_and_during_exchange() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("revised.pdf");
        let v1 = one_page_blue();
        let external = fixture::pdf(&[(500., 500., [0.9, 0.8, 0.1])]);
        let proposed = two_page_green_red();
        fs::write(&source, &external).unwrap();

        // Missing expected_source is refused for Replace.
        let missing_rev = write_output(
            &source,
            &OutputTarget::Replace,
            None,
            &proposed,
            OutputCheck::new(),
        )
        .unwrap_err();
        assert!(matches!(missing_rev, OutputError::RevisionConflict));
        assert_eq!(fs::read(&source).unwrap(), external);
        assert!(service_entries(dir.path()).is_empty());

        // Stale expected_source before staging is refused without leaving staging files.
        let stale = write_output(
            &source,
            &OutputTarget::Replace,
            Some(&v1),
            &proposed,
            OutputCheck::new(),
        )
        .unwrap_err();
        assert!(matches!(stale, OutputError::RevisionConflict));
        assert_eq!(fs::read(&source).unwrap(), external);
        assert!(service_entries(dir.path()).is_empty());

        // Racing atomic replacement between verification and exchange is reversed and refused.
        fs::write(&source, &v1).unwrap();
        let race_source = source.clone();
        let race_dir = dir.path().to_path_buf();
        let race_external = external.clone();
        let raced = write_output_with_hooks(
            &source,
            &OutputTarget::Replace,
            Some(&v1),
            &proposed,
            OutputCheck::new().expected_pages(2),
            TestHooks {
                after_stage: None,
                before_publish: Some(Box::new(move || {
                    let moved = race_dir.join("external-old.pdf");
                    fs::rename(&race_source, &moved).unwrap();
                    fs::write(&race_source, &race_external).unwrap();
                    fs::remove_file(&moved).unwrap();
                })),
            },
        )
        .unwrap_err();
        assert!(
            matches!(raced, OutputError::RevisionConflict),
            "expected RevisionConflict on exchange race, got {raced:?}"
        );
        assert_eq!(
            fs::read(&source).unwrap(),
            external,
            "racing external revision must win and remain intact"
        );
    }

    #[test]
    fn replace_and_next_to_refuse_symlinks_and_hard_links() {
        let dir = tempfile::tempdir().unwrap();
        let real_dir = dir.path().join("real");
        let outside_dir = dir.path().join("outside");
        fs::create_dir(&real_dir).unwrap();
        fs::create_dir(&outside_dir).unwrap();

        let original = one_page_blue();
        let proposed = two_page_green_red();
        let outside_pdf = outside_dir.join("target.pdf");
        fs::write(&outside_pdf, &original).unwrap();

        // 1. Symlinked target file and dangling symlink.
        let link_pdf = real_dir.join("symlink.pdf");
        let dangling_pdf = real_dir.join("dangling.pdf");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside_pdf, &link_pdf).unwrap();
            std::os::unix::fs::symlink(outside_dir.join("absent.pdf"), &dangling_pdf).unwrap();
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(&outside_pdf, &link_pdf).unwrap();
            std::os::windows::fs::symlink_file(outside_dir.join("absent.pdf"), &dangling_pdf)
                .unwrap();
        }

        let err = write_output(
            &link_pdf,
            &OutputTarget::Replace,
            Some(&original),
            &proposed,
            OutputCheck::new(),
        )
        .unwrap_err();
        assert!(
            matches!(err, OutputError::SymlinkOrHardLink(_)),
            "expected SymlinkOrHardLink on symlink target, got {err:?}"
        );
        assert!(fs::symlink_metadata(&link_pdf)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&outside_pdf).unwrap(), original);

        assert!(write_output(
            &dangling_pdf,
            &OutputTarget::Replace,
            Some(&original),
            &proposed,
            OutputCheck::new(),
        )
        .is_err());
        assert!(!outside_dir.join("absent.pdf").exists());

        // Occupant symlink in NextTo is never followed or overwritten; collision suffix is used.
        let source_in_real = real_dir.join("base.pdf");
        fs::write(&source_in_real, &original).unwrap();
        let next_over_symlink = write_output(
            &source_in_real,
            &OutputTarget::NextTo("symlink.pdf".into()),
            None,
            &proposed,
            OutputCheck::new(),
        )
        .unwrap();
        assert_eq!(next_over_symlink.path, real_dir.join("symlink 2.pdf"));
        assert_eq!(fs::read(&outside_pdf).unwrap(), original);
        let next_over_dangling = write_output(
            &source_in_real,
            &OutputTarget::NextTo("dangling.pdf".into()),
            None,
            &proposed,
            OutputCheck::new(),
        )
        .unwrap();
        assert_eq!(next_over_dangling.path, real_dir.join("dangling 2.pdf"));
        assert!(!outside_dir.join("absent.pdf").exists());

        // 2. Hard-linked target file.
        let hard_a = real_dir.join("hard_a.pdf");
        let hard_b = real_dir.join("hard_b.pdf");
        fs::write(&hard_a, &original).unwrap();
        fs::hard_link(&hard_a, &hard_b).unwrap();
        let hard_err = write_output(
            &hard_a,
            &OutputTarget::Replace,
            Some(&original),
            &proposed,
            OutputCheck::new(),
        )
        .unwrap_err();
        assert!(
            matches!(hard_err, OutputError::SymlinkOrHardLink(_)),
            "expected SymlinkOrHardLink on hard-linked file, got {hard_err:?}"
        );
        assert_eq!(fs::read(&hard_a).unwrap(), original);
        assert_eq!(fs::read(&hard_b).unwrap(), original);

        // 3. Symlinked parent directory refused for both Replace and NextTo.
        let linked_dir = dir.path().join("linked_folder");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside_dir, &linked_dir).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&outside_dir, &linked_dir).unwrap();

        let via_linked_parent = linked_dir.join("target.pdf");
        for target in [
            OutputTarget::Replace,
            OutputTarget::NextTo("sibling.pdf".into()),
        ] {
            let parent_err = write_output(
                &via_linked_parent,
                &target,
                Some(&original),
                &proposed,
                OutputCheck::new(),
            )
            .unwrap_err();
            assert!(
                matches!(parent_err, OutputError::SymlinkOrHardLink(_)),
                "expected SymlinkOrHardLink on symlinked parent for {target:?}, got {parent_err:?}"
            );
        }
        assert_eq!(fs::read(&outside_pdf).unwrap(), original);
        assert!(!outside_dir.join("sibling.pdf").exists());
    }

    #[test]
    fn failed_verification_leaves_original_byte_identical_and_writes_no_output() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("intact.pdf");
        let original = fixture::structure();
        let valid_two_page = two_page_green_red();
        let locked = include_bytes!("../../okilum-shell/tests/fixtures/pdf/locked.pdf");
        fs::write(&source, &original).unwrap();

        #[cfg(unix)]
        let original_ino = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&source).unwrap().ino()
        };

        let two_thirds = &original[..original.len() * 2 / 3];
        let missing_eof = &valid_two_page[..valid_two_page.len() - 6];

        let bad_cases: Vec<(&str, &[u8], OutputCheck<'_>)> = vec![
            ("empty", b"", OutputCheck::new()),
            ("non-pdf", b"not a pdf at all", OutputCheck::new()),
            ("truncated-body", two_thirds, OutputCheck::new()),
            ("truncated-eof", missing_eof, OutputCheck::new()),
            (
                "wrong-page-count",
                &valid_two_page,
                OutputCheck::new().expected_pages(4),
            ),
            (
                "encrypted-when-unencrypted-required",
                locked,
                OutputCheck::new().require_unencrypted(),
            ),
            (
                "failed-post-condition",
                &valid_two_page,
                OutputCheck::new()
                    .expected_pages(2)
                    .with_post_condition(|_| Err("custom post-condition failed".into())),
            ),
        ];

        for (label, bad_bytes, check) in bad_cases {
            let err = write_output(
                &source,
                &OutputTarget::Replace,
                Some(&original),
                bad_bytes,
                check,
            )
            .unwrap_err();
            assert!(
                matches!(err, OutputError::VerificationFailed(_)),
                "{label}: expected VerificationFailed on Replace, got {err:?}"
            );
            assert_eq!(
                fs::read(&source).unwrap(),
                original,
                "{label}: original bytes must stay byte-identical"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                assert_eq!(
                    fs::metadata(&source).unwrap().ino(),
                    original_ino,
                    "{label}"
                );
            }
            assert!(
                service_entries(dir.path()).is_empty(),
                "{label}: staging must be cleaned up: {:?}",
                service_entries(dir.path())
            );
        }

        // NextTo also writes nothing and leaves no staging behind on failed verification.
        let next_err = write_output(
            &source,
            &OutputTarget::NextTo("intact (broken).pdf".into()),
            None,
            two_thirds,
            OutputCheck::new(),
        )
        .unwrap_err();
        assert!(matches!(next_err, OutputError::VerificationFailed(_)));
        assert!(!dir.path().join("intact (broken).pdf").exists());
        assert_eq!(fs::read(&source).unwrap(), original);
        assert!(service_entries(dir.path()).is_empty());
    }

    #[test]
    fn reopened_disk_verification_catches_staged_corruption_before_publish() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("staged.pdf");
        let original = one_page_blue();
        let valid_proposed = two_page_green_red();
        fs::write(&source, &original).unwrap();

        // Even when `proposed` in memory is valid, truncating the staged file on
        // disk before verification must fail verification and leave `source` untouched.
        for target in [
            OutputTarget::Replace,
            OutputTarget::NextTo("staged (copy).pdf".into()),
        ] {
            let err = write_output_with_hooks(
                &source,
                &target,
                Some(&original),
                &valid_proposed,
                OutputCheck::new().expected_pages(2),
                TestHooks {
                    after_stage: Some(Box::new(|staged_path| {
                        let bytes = fs::read(staged_path).unwrap();
                        fs::write(staged_path, &bytes[..bytes.len() / 2]).unwrap();
                    })),
                    before_publish: None,
                },
            )
            .unwrap_err();
            assert!(
                matches!(err, OutputError::VerificationFailed(_)),
                "expected VerificationFailed for {target:?}, got {err:?}"
            );
            assert_eq!(fs::read(&source).unwrap(), original);
            assert!(!dir.path().join("staged (copy).pdf").exists());
            assert!(service_entries(dir.path()).is_empty());
        }
    }

    #[test]
    fn image_folder_sink_writes_extracted_images_with_collision_suffixes_and_refuses_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let out_dir = dir.path().join("extracted");
        let outside = dir.path().join("outside");
        fs::create_dir(&out_dir).unwrap();
        fs::create_dir(&outside).unwrap();

        let linked = dir.path().join("linked");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &linked).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&outside, &linked).unwrap();
        assert!(matches!(
            ImageFolderSink::new(&linked),
            Err(OutputError::SymlinkOrHardLink(_))
        ));

        let document = PdfDocument::open(fixture::images(), None).unwrap();
        let extracted = document.extract_images().unwrap();
        assert_eq!(extracted.images.len(), 7);

        let mut first_sink = ImageFolderSink::new(&out_dir).unwrap();
        assert_eq!(extracted.write_to(&mut first_sink).unwrap(), 7);
        let first_paths = first_sink.into_written();
        assert_eq!(first_paths.len(), 7);
        assert_eq!(first_paths[0], out_dir.join("page-1-image-1.jpg"));
        assert_eq!(
            fs::read(&first_paths[0]).unwrap(),
            extracted.images[0].bytes
        );

        // Second extraction into the same folder appends `" 2"` before the extension
        // without overwriting the first batch.
        fs::write(&first_paths[0], b"sentinel-first-batch").unwrap();
        let mut second_sink = ImageFolderSink::new(&out_dir).unwrap();
        assert_eq!(extracted.write_to(&mut second_sink).unwrap(), 7);
        let second_paths = second_sink.into_written();
        assert_eq!(second_paths[0], out_dir.join("page-1-image-1 2.jpg"));
        assert_eq!(
            fs::read(&first_paths[0]).unwrap(),
            b"sentinel-first-batch",
            "first extraction untouched"
        );
        assert_eq!(
            fs::read(&second_paths[0]).unwrap(),
            extracted.images[0].bytes
        );

        // Corrupt image bytes fail post-write verification without leaving files behind.
        let mut bad_sink = ImageFolderSink::new(&out_dir).unwrap();
        let broken = ExtractedImage {
            name: "broken.png".into(),
            format: crate::ImageFormat::Png,
            width: 8,
            height: 8,
            has_alpha: false,
            bytes: b"not-a-valid-png".to_vec(),
            pages: vec![0],
        };
        assert!(matches!(
            bad_sink.write_image(&broken),
            Err(OutputError::VerificationFailed(_))
        ));
        assert!(!out_dir.join("broken.png").exists());
        assert!(service_entries(&out_dir).is_empty());
    }
}
