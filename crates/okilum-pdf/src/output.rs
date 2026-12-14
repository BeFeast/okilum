//! Safe PDF output writer (#3372): new-file default with collision suffixes,
//! post-write PDFium verification before publish, and atomic replacement with
//! displaced `.okilum-save-*` backup following the reader save contract.

use crate::images::{ExtractedImage, ImageFormat, ImageSink};
use crate::PdfDocument;
#[cfg(unix)]
use okilum_safe_write::unix_files as safe_fs;
#[cfg(windows)]
use okilum_safe_write::windows_files as safe_fs;
use secrecy::SecretString;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Where a PDF operation publishes its verified output bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputTarget {
    /// Write a new PDF next to `source_path`, never overwriting an existing
    /// entry. When `<stem>.pdf` is occupied (including by a symlink), appends
    /// `" 2"`, `" 3"`, … before the `.pdf` extension.
    NextTo(String),
    /// Publish at the exact filename the user confirmed, or fail if occupied.
    ExactNextTo(String),
    /// Atomically replace `source_path` in place following the reader save
    /// contract: same-directory fsynced staging file, post-write PDFium
    /// verification before publish, revision check, symlink and hard-link
    /// refusal, atomic exchange (`ReplaceFileW` on Windows; a Unix volume
    /// without atomic exchange is refused before the source moves), and
    /// retained `.okilum-save-*` displaced backup.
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
        let stem = match split_ascii_suffix(raw_name, ".pdf") {
            Some((stem, _)) if !stem.is_empty() => stem,
            _ => source
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(raw_name),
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
                let (_, parent) = resolve_source_and_parent(source)?;
                let directory = open_directory(&parent)?;
                let return_parent = source_parent_for_return(source, &parent);
                for index in 1u32.. {
                    let candidate = candidate_name(&stem, &ext, index);
                    validate_single_name_chars(&candidate)?;
                    if !directory
                        .entry_exists(OsStr::new(&candidate))
                        .map_err(OutputError::Io)?
                    {
                        return Ok(return_parent.join(candidate));
                    }
                }
                Err(OutputError::InvalidFileName(
                    "exhausted collision suffixes".into(),
                ))
            }
            Self::ExactNextTo(raw_name) => {
                let (stem, ext) = normalize_pdf_name(raw_name)?;
                let (_, parent) = resolve_source_and_parent(source)?;
                open_directory(&parent)?;
                Ok(source_parent_for_return(source, &parent).join(format!("{stem}{ext}")))
            }
            Self::Replace => {
                let (_, parent) = resolve_source_and_parent(source)?;
                open_directory(&parent)?;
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
    pub(crate) cancel: Option<&'a AtomicBool>,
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

    /// Stop verification or discard the output if cancelled before publication.
    pub fn with_cancel(mut self, cancel: &'a AtomicBool) -> Self {
        self.cancel = Some(cancel);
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

/// Identity of a file, read from an open handle: device and inode on Unix,
/// volume serial number and the full 128-bit `FileIdInfo` identifier on
/// Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    #[cfg(unix)]
    dev_ino: (u64, u64),
    #[cfg(windows)]
    id: safe_fs::Identity,
}

/// One read of a source PDF bound to its path, the identity of the file
/// that was read (taken from the handle that read it), the identity of every
/// folder above it, and the exact bytes (the revision) read.
///
/// In-place Replace ([`crate::replace`]) only ever writes over this path,
/// only while the same file with these exact bytes is there, and only inside
/// the same folder chain: a newer revision, a different file renamed onto the
/// path (even with identical bytes) or a swapped folder is refused before
/// anything is staged.
#[derive(Clone)]
pub struct BoundSource {
    path: PathBuf,
    bytes: Vec<u8>,
    identity: FileIdentity,
    #[cfg(unix)]
    folders: Vec<(u64, u64)>,
    #[cfg(windows)]
    folders: Vec<safe_fs::Identity>,
}

impl std::fmt::Debug for BoundSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundSource")
            .field("path", &self.path)
            .field("bytes", &self.bytes.len())
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl BoundSource {
    /// Read `path` through its pinned folder without following a link, and
    /// record what was read. Symlinks and hard-linked files are refused.
    pub fn read(path: &Path) -> Result<Self, OutputError> {
        let (abs, parent) = resolve_source_and_parent(path)?;
        let directory = open_directory(&parent)?;
        let name = abs
            .file_name()
            .ok_or_else(|| OutputError::InvalidFileName("missing source filename".into()))?;
        #[cfg(unix)]
        let (bytes, identity, folders) = {
            use std::os::unix::fs::MetadataExt;
            let (bytes, metadata) = directory.read_bytes(name).map_err(classify_fs_error)?;
            (
                bytes,
                FileIdentity {
                    dev_ino: (metadata.dev(), metadata.ino()),
                },
                directory.ancestor_identities().to_vec(),
            )
        };
        #[cfg(windows)]
        let (bytes, identity, folders) = {
            let (_guard, bytes, info) = directory.read(name).map_err(classify_fs_error)?;
            (
                bytes,
                FileIdentity {
                    id: safe_fs::identity(&info),
                },
                directory.identities().map_err(classify_fs_error)?,
            )
        };
        Ok(Self {
            path: path.to_path_buf(),
            bytes,
            identity,
            folders,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The exact bytes read: the revision Replace is bound to.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn identity(&self) -> FileIdentity {
        self.identity
    }
}

/// Atomically replace `source`'s file with verified `proposed` bytes, bound
/// to the file identity, folder chain and revision of `source`.
pub(crate) fn replace_bound(
    source: &BoundSource,
    proposed: &[u8],
    check: OutputCheck<'_>,
) -> Result<PublishedOutput, OutputError> {
    write_output_inner(
        &source.path,
        &OutputTarget::Replace,
        Some(&source.bytes),
        proposed,
        check,
        Some(source),
        WriteHooks::default(),
    )
}

#[cfg(test)]
pub(crate) fn replace_bound_with_hooks(
    source: &BoundSource,
    proposed: &[u8],
    check: OutputCheck<'_>,
    hooks: TestHooks<'_>,
) -> Result<PublishedOutput, OutputError> {
    write_output_inner(
        &source.path,
        &OutputTarget::Replace,
        Some(&source.bytes),
        proposed,
        check,
        Some(source),
        hooks,
    )
}

/// Errors returned by [`write_output`].
#[derive(Debug)]
pub enum OutputError {
    Cancelled,
    InvalidFileName(String),
    SymlinkOrHardLink(String),
    RevisionConflict,
    RevisionConflictWithRecovery { path: PathBuf },
    VerificationFailed(String),
    Io(anyhow::Error),
}

impl std::fmt::Display for OutputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("operation cancelled"),
            Self::InvalidFileName(reason) => write!(f, "invalid output filename: {reason}"),
            Self::SymlinkOrHardLink(reason) => write!(f, "refused unsafe target: {reason}"),
            Self::RevisionConflict => {
                f.write_str("the source PDF changed; refresh and retry before replacing it")
            }
            Self::RevisionConflictWithRecovery { path } => write!(
                f,
                "the source PDF changed; refresh before retrying. A recovery copy is at {}",
                path.display()
            ),
            Self::VerificationFailed(reason) => {
                write!(f, "output PDF verification failed: {reason}")
            }
            Self::Io(error) => write!(f, "{error:#}"),
        }
    }
}

impl std::error::Error for OutputError {}

pub(crate) fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), OutputError> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(OutputError::Cancelled);
    }
    Ok(())
}

/// Prepare found a different file than the bound read at the path.
#[derive(Debug)]
#[cfg_attr(windows, allow(dead_code))]
struct IdentityChanged;

impl std::fmt::Display for IdentityChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a different file is at the source path")
    }
}

impl std::error::Error for IdentityChanged {}

pub(crate) const VERIFY_RENDER_WIDTH: u32 = 200;
const VERIFY_INK_LEVEL: u8 = 240;

/// Non-white pixels of a BGRA render, as counted for [`VerifiedPdf::page_ink`].
pub(crate) fn ink_pixels(bgra: &[u8]) -> usize {
    bgra.as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel[..3].iter().any(|&c| c < VERIFY_INK_LEVEL))
        .count()
}

#[cfg(test)]
type StageHook<'a> = Box<dyn FnOnce(&Path) + 'a>;
#[cfg(test)]
type PublishHook<'a> = Box<dyn FnOnce() + 'a>;
#[cfg(test)]
type CandidateHook<'a> = Box<dyn FnMut(&str) + 'a>;

#[derive(Default)]
pub(crate) struct WriteHooks<'a> {
    #[cfg(test)]
    pub(crate) after_stage: Option<StageHook<'a>>,
    #[cfg(test)]
    pub(crate) before_publish: Option<PublishHook<'a>>,
    /// Runs after the bound-identity pre-check, just before prepare.
    #[cfg(test)]
    pub(crate) before_prepare: Option<PublishHook<'a>>,
    /// Runs after a candidate name was seen free, just before publishing.
    #[cfg(test)]
    pub(crate) before_candidate: Option<CandidateHook<'a>>,
    #[cfg(not(test))]
    _marker: std::marker::PhantomData<&'a ()>,
}

impl WriteHooks<'_> {
    #[cfg_attr(not(test), allow(unused_variables))]
    fn candidate(&mut self, name: &str) {
        #[cfg(test)]
        if let Some(hook) = self.before_candidate.as_mut() {
            hook(name);
        }
    }
}

#[cfg(test)]
pub(crate) type TestHooks<'a> = WriteHooks<'a>;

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
        None,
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
    write_output_inner(
        source_path,
        target,
        expected_source,
        proposed,
        check,
        None,
        hooks,
    )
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

/// Split a case-insensitive ASCII suffix such as `.pdf` off `raw`. Compares
/// bytes, so a name ending inside a multi-byte character never slices it.
fn split_ascii_suffix<'s>(raw: &'s str, suffix: &str) -> Option<(&'s str, &'s str)> {
    let at = raw.len().checked_sub(suffix.len())?;
    if !raw.as_bytes()[at..].eq_ignore_ascii_case(suffix.as_bytes()) {
        return None;
    }
    // A matched ASCII suffix starts on a character boundary.
    Some((raw.get(..at)?, raw.get(at..)?))
}

fn normalize_pdf_name(raw: &str) -> Result<(String, String), OutputError> {
    validate_single_name_chars(raw)?;
    let (stem, ext) = split_ascii_suffix(raw, ".pdf").unwrap_or((raw, ".pdf"));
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

/// The absolute source path and its parent exactly as supplied. Nothing is
/// resolved here: [`safe_fs::Directory::open`] walks that chain component by
/// component without following a link and pins what it opened (#3372 r1).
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
    Ok((abs, parent))
}

fn classify_fs_error(error: anyhow::Error) -> OutputError {
    let error = match error.downcast::<OutputError>() {
        Ok(output_error) => return output_error,
        Err(error) => error,
    };
    let text = format!("{error:#}");
    if error
        .chain()
        .any(|cause| cause.is::<okilum_safe_write::StagingChanged>())
    {
        return OutputError::VerificationFailed(text);
    }
    if text.contains("symlinks or hard links")
        || text.contains("reparse")
        || text.contains("Hard-linked")
    {
        return OutputError::SymlinkOrHardLink(text);
    }
    #[cfg(unix)]
    if safe_fs::is_symlink_refusal(&error) {
        return OutputError::SymlinkOrHardLink(text);
    }
    OutputError::Io(error)
}

/// Open and pin `path` without following a link anywhere in it. Linux
/// reports a refused link as `ENOTDIR` here, like a file in the chain, so a
/// refusal is classified by looking for the link afterwards (diagnosis only;
/// the refusal itself already happened).
fn open_directory(path: &Path) -> Result<safe_fs::Directory, OutputError> {
    safe_fs::Directory::open(path).map_err(|error| {
        let linked = path.ancestors().any(|ancestor| {
            std::fs::symlink_metadata(ancestor).is_ok_and(|meta| meta.file_type().is_symlink())
        });
        if linked {
            OutputError::SymlinkOrHardLink(format!(
                "the folder path contains a symbolic link: {error:#}"
            ))
        } else {
            classify_fs_error(error)
        }
    })
}

/// Publish a verified staged file under the first free collision name,
/// create-only. A creator racing between the check and the publication only
/// moves the output to the next suffix.
fn publish_create<'d>(
    directory: &'d safe_fs::Directory,
    mut prepared: safe_fs::PreparedCreation<'d>,
    stem: &str,
    ext: &str,
    cancel: Option<&AtomicBool>,
    mut before_candidate: impl FnMut(&str),
) -> Result<String, OutputError> {
    for index in 1u32.. {
        check_cancel(cancel)?;
        let candidate = candidate_name(stem, ext, index);
        validate_single_name_chars(&candidate)?;
        if directory
            .entry_exists(OsStr::new(&candidate))
            .map_err(OutputError::Io)?
        {
            continue;
        }
        before_candidate(&candidate);
        match prepared.publish_no_replace_with(OsStr::new(&candidate), || {
            check_cancel(cancel).map_err(Into::into)
        }) {
            Ok(()) => return Ok(candidate),
            Err(safe_fs::PublishCreateError::AlreadyExists(still_prepared)) => {
                prepared = still_prepared;
            }
            Err(safe_fs::PublishCreateError::Other(err)) => return Err(classify_fs_error(err)),
        }
    }
    Err(OutputError::InvalidFileName(
        "exhausted collision suffixes".into(),
    ))
}

fn verify_staged_pdf(
    staged_bytes: Vec<u8>,
    expected_proposed: &[u8],
    check: OutputCheck<'_>,
) -> Result<usize, OutputError> {
    check_cancel(check.cancel)?;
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
        check_cancel(check.cancel)?;
        let ink = verification_ink(&document, index)?;
        if check.require_ink_every_page && ink == 0 {
            return Err(OutputError::VerificationFailed(format!(
                "page {} rendered with zero ink pixels",
                index + 1
            )));
        }
        page_ink.push(ink);
    }
    if check.require_unencrypted {
        if document.encryption().is_some() {
            return Err(OutputError::VerificationFailed(
                "output PDF still carries encryption metadata".into(),
            ));
        }
        let parsed = lopdf::Document::load_mem(&staged_bytes).map_err(|error| {
            OutputError::VerificationFailed(format!(
                "lopdf could not verify unencrypted trailer: {error}"
            ))
        })?;
        if parsed.was_encrypted() || parsed.trailer.has(b"Encrypt") {
            return Err(OutputError::VerificationFailed(
                "output PDF still carries encryption metadata".into(),
            ));
        }
    }
    if let Some(post_condition) = check.post_condition {
        check_cancel(check.cancel)?;
        let verified = VerifiedPdf {
            bytes: &staged_bytes,
            document: &document,
            page_ink: &page_ink,
        };
        post_condition(&verified).map_err(OutputError::VerificationFailed)?;
    }
    Ok(pages)
}

pub(crate) fn verification_ink(document: &PdfDocument, index: usize) -> Result<usize, OutputError> {
    let bitmap = document
        .render_for_verification(index, VERIFY_RENDER_WIDTH)
        .ok_or_else(|| {
            OutputError::VerificationFailed(format!("PDFium could not render page {}", index + 1))
        })?;
    if bitmap.width == 0 || bitmap.height == 0 {
        return Err(OutputError::VerificationFailed(format!(
            "page {} rendered with empty dimensions",
            index + 1
        )));
    }
    Ok(ink_pixels(&bitmap.bgra))
}

fn write_output_inner(
    source_path: &Path,
    target: &OutputTarget,
    expected_source: Option<&[u8]>,
    proposed: &[u8],
    check: OutputCheck<'_>,
    bound: Option<&BoundSource>,
    #[cfg_attr(not(test), allow(unused_mut))] mut hooks: WriteHooks<'_>,
) -> Result<PublishedOutput, OutputError> {
    let cancel = check.cancel;
    check_cancel(cancel)?;
    let (abs_source, parent) = resolve_source_and_parent(source_path)?;
    let return_parent = source_parent_for_return(source_path, &parent);
    // Every later step, including the final publication, revalidates this
    // pinned chain against the supplied path.
    let directory = open_directory(&parent)?;
    if let Some(bound) = bound {
        // The folder chain must be the one the bound read went through.
        #[cfg(unix)]
        let folders = directory.ancestor_identities().to_vec();
        #[cfg(windows)]
        let folders = directory.identities().map_err(classify_fs_error)?;
        if folders != bound.folders {
            return Err(OutputError::RevisionConflict);
        }
    }

    match target {
        OutputTarget::NextTo(raw_name) | OutputTarget::ExactNextTo(raw_name) => {
            let (stem, ext) = normalize_pdf_name(raw_name)?;
            #[cfg(unix)]
            let prepared = directory.prepare_create(&parent, proposed);
            #[cfg(windows)]
            let prepared = directory.prepare_create(proposed);
            let prepared = prepared.map_err(classify_fs_error)?;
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
            let name = if matches!(target, OutputTarget::ExactNextTo(_)) {
                let name = format!("{stem}{ext}");
                check_cancel(cancel)?;
                match prepared.publish_no_replace_with(OsStr::new(&name), || {
                    check_cancel(cancel).map_err(Into::into)
                }) {
                    Ok(()) => name,
                    Err(safe_fs::PublishCreateError::AlreadyExists(_)) => {
                        return Err(OutputError::Io(anyhow::anyhow!(
                            "The confirmed output {name} already exists."
                        )));
                    }
                    Err(safe_fs::PublishCreateError::Other(err)) => {
                        return Err(classify_fs_error(err));
                    }
                }
            } else {
                publish_create(&directory, prepared, &stem, &ext, cancel, |candidate| {
                    hooks.candidate(candidate);
                })?
            };
            Ok(PublishedOutput {
                path: return_parent.join(name),
                displaced_backup: None,
                pages,
            })
        }
        OutputTarget::Replace => {
            let Some(expected) = expected_source else {
                return Err(OutputError::RevisionConflict);
            };
            let file_name = abs_source
                .file_name()
                .ok_or_else(|| OutputError::InvalidFileName("missing target filename".into()))?;
            #[cfg(unix)]
            let plan = {
                // Identity through the pinned folder, never following a link.
                let identity = directory
                    .regular_file_identity(file_name)
                    .map_err(classify_fs_error)?;
                let identity = match bound {
                    // Refuse a different file at the path before staging,
                    // and make prepare check the handle it reads against the
                    // handle of the bound read.
                    Some(bound) if bound.identity.dev_ino != identity => {
                        return Err(OutputError::RevisionConflict);
                    }
                    Some(bound) => bound.identity.dev_ino,
                    None => identity,
                };
                #[cfg(test)]
                if let Some(before_prepare) = hooks.before_prepare.take() {
                    before_prepare();
                }
                directory
                    .prepare_replace(&parent, file_name, identity, expected, proposed)
                    .map_err(|error| {
                        if bound.is_some()
                            && format!("{error:#}")
                                .contains("The source file changed while opening")
                        {
                            anyhow::Error::new(IdentityChanged)
                        } else {
                            error
                        }
                    })
            };
            #[cfg(windows)]
            let plan = {
                let source_meta = std::fs::symlink_metadata(&abs_source)
                    .map_err(|e| OutputError::Io(e.into()))?;
                if source_meta.file_type().is_symlink() || !source_meta.is_file() {
                    return Err(OutputError::SymlinkOrHardLink(format!(
                        "target is not a regular file: {}",
                        abs_source.display()
                    )));
                }
                if let Some(bound) = bound {
                    let (_guard, _, info) = directory.read(file_name).map_err(classify_fs_error)?;
                    if safe_fs::identity(&info) != bound.identity.id {
                        return Err(OutputError::RevisionConflict);
                    }
                }
                #[cfg(test)]
                if let Some(before_prepare) = hooks.before_prepare.take() {
                    before_prepare();
                }
                directory.prepare_replace(file_name, expected, proposed)
            };
            let plan = match plan {
                Err(error) if error.is::<IdentityChanged>() => {
                    return Err(OutputError::RevisionConflict);
                }
                plan => plan,
            };
            let Some(plan) = plan.map_err(classify_fs_error)? else {
                return Err(OutputError::RevisionConflict);
            };
            // The handle prepare read the source through must be the file of
            // the bound read (Windows; Unix prepare checks it itself).
            #[cfg(windows)]
            if bound.is_some_and(|bound| plan.preimage_identity() != bound.identity.id) {
                let _ = plan.discard();
                return Err(OutputError::RevisionConflict);
            }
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
            let pages = match verify_staged_pdf(staged_bytes, proposed, check).and_then(|pages| {
                check_cancel(cancel)?;
                Ok(pages)
            }) {
                Ok(pages) => pages,
                Err(err) => {
                    let _ = plan.discard();
                    return Err(err);
                }
            };
            let outcome = plan
                .commit_before_with_cancel(
                    || {
                        #[cfg(test)]
                        if let Some(before_publish) = hooks.before_publish.take() {
                            before_publish();
                        }
                    },
                    cancel,
                )
                .map_err(|error| {
                    if error.is::<okilum_safe_write::ReplacementCancelled>() {
                        OutputError::Cancelled
                    } else {
                        classify_fs_error(error)
                    }
                })?;
            match outcome {
                safe_fs::Replacement::Conflict => Err(OutputError::RevisionConflict),
                safe_fs::Replacement::ConflictWithBackup { preimage } => {
                    Err(OutputError::RevisionConflictWithRecovery { path: preimage })
                }
                #[cfg(windows)]
                safe_fs::Replacement::ConflictAfterRestore { recovery }
                | safe_fs::Replacement::ForeignFileRecovered { recovery } => {
                    Err(OutputError::RevisionConflictWithRecovery { path: recovery })
                }
                safe_fs::Replacement::Saved { preimage } => {
                    #[cfg(unix)]
                    let backup_relative = preimage.strip_prefix(&parent).map_err(|err| {
                        OutputError::Io(
                            anyhow::Error::new(err)
                                .context("the backup is outside the source folder"),
                        )
                    })?;
                    #[cfg(windows)]
                    let backup_relative = preimage
                        .file_name()
                        .ok_or_else(|| OutputError::Io(anyhow::anyhow!("missing backup name")))?;
                    Ok(PublishedOutput {
                        path: source_path.to_path_buf(),
                        displaced_backup: Some(return_parent.join(backup_relative)),
                        pages,
                    })
                }
            }
        }
    }
}

/// Safe directory sink implementing [`ImageSink`] (#3376) with create-only
/// publication, staged disk verification, and `" 2"` collision suffixes.
/// The folder is opened and pinned at construction; every write is bound to
/// that folder and refused if the supplied path stops naming it.
pub struct ImageFolderSink {
    return_folder: PathBuf,
    /// Revalidated against the pinned ancestors on every Unix write; Windows
    /// pins them without delete sharing, so they cannot move meanwhile.
    #[cfg(unix)]
    abs_folder: PathBuf,
    directory: safe_fs::Directory,
    written: Vec<PathBuf>,
    #[cfg(test)]
    after_verify: Option<ImageHook>,
}

/// Runs on the staged image after its read-back verification passed.
#[cfg(test)]
type ImageHook = Box<dyn FnMut(&Path)>;

impl ImageFolderSink {
    pub fn new(folder: &Path) -> Result<Self, OutputError> {
        let abs_folder = if folder.is_absolute() {
            folder.to_path_buf()
        } else {
            std::env::current_dir()
                .map_err(|e| OutputError::Io(e.into()))?
                .join(folder)
        };
        let directory = open_directory(&abs_folder)?;
        Ok(Self {
            return_folder: folder.to_path_buf(),
            #[cfg(unix)]
            abs_folder,
            directory,
            written: Vec::new(),
            #[cfg(test)]
            after_verify: None,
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
    let (stem, ext) = split_ascii_suffix(raw, &expected_dot_ext)
        .filter(|(stem, _)| !stem.is_empty())
        .unwrap_or((raw, expected_dot_ext.as_str()));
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
        let (stem, ext) = normalize_image_name(&image.name, image.format)?;
        #[cfg(unix)]
        let prepared = self
            .directory
            .prepare_create(&self.abs_folder, &image.bytes);
        #[cfg(windows)]
        let prepared = self.directory.prepare_create(&image.bytes);
        let prepared = prepared.map_err(classify_fs_error)?;
        let staged_bytes = prepared.read_staged().map_err(|err| {
            OutputError::VerificationFailed(format!("could not reopen staged image: {err:#}"))
        })?;
        verify_staged_image(staged_bytes, image)?;
        #[cfg(test)]
        if let Some(after_verify) = self.after_verify.as_mut() {
            after_verify(prepared.staged_path());
        }
        let name = publish_create(&self.directory, prepared, &stem, &ext, None, |_| {})?;
        self.written.push(self.return_folder.join(name));
        Ok(())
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
    fn cancellation_after_verification_discards_staged_copy() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.pdf");
        let pdf = one_page_blue();
        fs::write(&source, &pdf).unwrap();
        for target in [
            OutputTarget::NextTo("copy.pdf".into()),
            OutputTarget::ExactNextTo("copy.pdf".into()),
        ] {
            let cancel = AtomicBool::new(false);
            let check = OutputCheck::new()
                .with_cancel(&cancel)
                .with_post_condition(|_| {
                    cancel.store(true, Ordering::Release);
                    Ok(())
                });
            let result = write_output(&source, &target, None, &pdf, check);
            assert!(matches!(result, Err(OutputError::Cancelled)), "{result:?}");
            assert!(cancel.load(Ordering::Acquire));
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
            assert_eq!(fs::read(&source).unwrap(), pdf);
        }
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
        let relative_backup = backup.strip_prefix(dir.path()).unwrap();
        assert!(relative_backup
            .components()
            .next()
            .unwrap()
            .as_os_str()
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
    fn replace_platform_fallback_is_refused_and_next_to_still_publishes() {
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

                // r1 finding 4: Replace under unsupported EXCHANGE is refused
                // before the source moves. The link fallback would leave the
                // canonical name empty, without a recovery record, across a crash.
                let refused = write_output(
                    &source,
                    &OutputTarget::Replace,
                    Some(&original),
                    &updated,
                    OutputCheck::new().expected_pages(2),
                )
                .unwrap_err();
                assert!(
                    matches!(&refused, OutputError::Io(error) if format!("{error:#}").contains("atomically")),
                    "{error:?}: expected the atomic-replace refusal, got {refused:?}"
                );
                assert_eq!(fs::read(&source).unwrap(), original);
                let source_meta = fs::symlink_metadata(&source).unwrap();
                assert_eq!(
                    source_meta.ino(),
                    original_ino,
                    "{error:?}: source never moved"
                );
                assert_eq!(source_meta.nlink(), 1);
                assert!(
                    service_entries(dir.path()).is_empty(),
                    "{error:?}: {:?}",
                    service_entries(dir.path())
                );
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
                before_publish: Some(Box::new(move || {
                    let moved = race_dir.join("external-old.pdf");
                    fs::rename(&race_source, &moved).unwrap();
                    fs::write(&race_source, &race_external).unwrap();
                    fs::remove_file(&moved).unwrap();
                })),
                ..Default::default()
            },
        )
        .unwrap_err();
        #[cfg(unix)]
        assert!(matches!(raced, OutputError::RevisionConflict), "{raced:?}");
        #[cfg(windows)]
        {
            let OutputError::RevisionConflictWithRecovery { path } = raced else {
                panic!("expected a revision conflict with recovery, got {raced:?}");
            };
            assert_eq!(fs::read(path).unwrap(), proposed);
        }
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
        // README beside the fixture: user password `okilum`. With it the file
        // opens, so only the explicit unencrypted policy can refuse it.
        let locked_password = SecretString::from("okilum");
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
                OutputCheck::new()
                    .with_password(&locked_password)
                    .expected_pages(2)
                    .require_unencrypted(),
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
        // Windows NextTo locks the staged file before verification; the refused
        // write is the stronger outcome, and then only the proposed bytes publish.
        for target in [
            OutputTarget::Replace,
            OutputTarget::NextTo("staged (copy).pdf".into()),
        ] {
            let truncated = std::rc::Rc::new(std::cell::Cell::new(false));
            let flag = truncated.clone();
            let result = write_output_with_hooks(
                &source,
                &target,
                Some(&original),
                &valid_proposed,
                OutputCheck::new().expected_pages(2),
                TestHooks {
                    after_stage: Some(Box::new(move |staged_path| {
                        let bytes = fs::read(staged_path).unwrap();
                        flag.set(fs::write(staged_path, &bytes[..bytes.len() / 2]).is_ok());
                    })),
                    ..Default::default()
                },
            );
            if cfg!(unix) || truncated.get() {
                let err = result.unwrap_err();
                assert!(
                    matches!(err, OutputError::VerificationFailed(_)),
                    "expected VerificationFailed for {target:?}, got {err:?}"
                );
                assert_eq!(fs::read(&source).unwrap(), original);
                assert!(!dir.path().join("staged (copy).pdf").exists());
            } else {
                let published = result.unwrap();
                assert_eq!(fs::read(&published.path).unwrap(), valid_proposed);
                fs::remove_file(&published.path).unwrap();
            }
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

    /// Every entry in `dir` a reader could open as output (not a service file).
    fn public_entries(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| !entry.file_name().to_string_lossy().starts_with(".okilum-"))
            .filter(|entry| entry.file_type().unwrap().is_file())
            .map(|entry| {
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    fs::read(entry.path()).unwrap(),
                )
            })
            .collect();
        entries.sort();
        entries
    }

    /// r1 finding 1: bytes changed after the PDFium readback (inside a passing
    /// post-condition or just before publication), or a staging entry swapped
    /// for another valid PDF, are never published. Unix cannot lock the staged
    /// file, so it must refuse; Windows refuses the change itself.
    #[test]
    fn staging_changed_after_verification_is_never_published() {
        use std::{cell::RefCell, rc::Rc};

        #[derive(Clone, Copy, Debug)]
        enum Change {
            InPostCondition,
            BeforePublish,
            SwapEntry,
        }

        let original = one_page_blue();
        let proposed = two_page_green_red();
        let impostor =
            fixture::pdf(&[(300., 300., [0.9, 0.1, 0.9]), (300., 300., [0.1, 0.9, 0.9])]);
        for change in [
            Change::InPostCondition,
            Change::BeforePublish,
            Change::SwapEntry,
        ] {
            for replace in [true, false] {
                let dir = tempfile::tempdir().unwrap();
                let source = dir.path().join("doc.pdf");
                fs::write(&source, &original).unwrap();
                let target = if replace {
                    OutputTarget::Replace
                } else {
                    OutputTarget::NextTo("doc (copy).pdf".into())
                };
                let label = format!("{change:?}/{target:?}");
                let staged: Rc<RefCell<Option<PathBuf>>> = Rc::default();
                let changed = Rc::new(std::cell::Cell::new(false));
                let mutate = {
                    let staged = staged.clone();
                    let changed = changed.clone();
                    let impostor = impostor.clone();
                    move |swap: bool| {
                        let path = staged.borrow().clone().expect("staged path");
                        let done = if swap {
                            let aside = path.with_extension("aside");
                            fs::rename(&path, &aside).is_ok() && fs::write(&path, &impostor).is_ok()
                        } else {
                            fs::write(&path, &impostor).is_ok()
                        };
                        changed.set(changed.get() || done);
                    }
                };
                let mut check = OutputCheck::new().expected_pages(2);
                let mut hooks = TestHooks {
                    after_stage: Some(Box::new({
                        let staged = staged.clone();
                        move |path| *staged.borrow_mut() = Some(path.to_path_buf())
                    })),
                    ..Default::default()
                };
                match change {
                    Change::InPostCondition => {
                        let mutate = mutate.clone();
                        check = check.with_post_condition(move |verified| {
                            assert_eq!(verified.page_ink.len(), 2);
                            mutate(false);
                            Ok(())
                        });
                    }
                    Change::BeforePublish => {
                        let mutate = mutate.clone();
                        hooks.before_publish = Some(Box::new(move || mutate(false)));
                    }
                    Change::SwapEntry => {
                        hooks.before_publish = Some(Box::new(move || mutate(true)));
                    }
                }
                let result = write_output_with_hooks(
                    &source,
                    &target,
                    Some(&original),
                    &proposed,
                    check,
                    hooks,
                );
                for (name, bytes) in public_entries(dir.path()) {
                    assert_ne!(
                        bytes, impostor,
                        "{label}: unverified bytes published as {name}"
                    );
                }
                #[cfg(unix)]
                assert!(
                    changed.get(),
                    "{label}: the probe must change the staging file"
                );
                if changed.get() {
                    let err = result.expect_err(&label);
                    assert!(
                        matches!(err, OutputError::VerificationFailed(_)),
                        "{label}: expected VerificationFailed, got {err:?}"
                    );
                    assert_eq!(fs::read(&source).unwrap(), original, "{label}");
                    assert!(!dir.path().join("doc (copy).pdf").exists(), "{label}");
                } else {
                    let published = result.expect(&label);
                    assert_eq!(fs::read(&published.path).unwrap(), proposed, "{label}");
                }
            }
        }
    }

    fn symlink_dir(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(target, link).unwrap();
    }

    /// The temp root without links of its own (macOS `/var` is one); the
    /// writer refuses every link in the supplied chain.
    fn link_free_root(dir: &tempfile::TempDir) -> PathBuf {
        #[cfg(unix)]
        {
            dir.path().canonicalize().unwrap()
        }
        #[cfg(windows)]
        {
            dir.path().to_path_buf()
        }
    }

    /// r1 finding 2: a symlink anywhere in the supplied folder chain is refused
    /// (it used to be resolved away by canonicalize before the no-follow walk),
    /// and the image sink stays bound to the folder it opened.
    #[test]
    fn linked_ancestor_is_refused_and_image_sink_stays_bound() {
        let dir = tempfile::tempdir().unwrap();
        let root = link_free_root(&dir);
        let real = root.join("real");
        fs::create_dir_all(real.join("sub")).unwrap();
        let original = one_page_blue();
        let proposed = two_page_green_red();
        fs::write(real.join("sub/source.pdf"), &original).unwrap();
        let link = root.join("link");
        symlink_dir(&real, &link);
        let via_link = link.join("sub/source.pdf");

        for target in [
            OutputTarget::Replace,
            OutputTarget::NextTo("copy.pdf".into()),
        ] {
            let preview = target.preview_path(&via_link).unwrap_err();
            assert!(
                matches!(preview, OutputError::SymlinkOrHardLink(_)),
                "preview {target:?}: {preview:?}"
            );
            let err = write_output(
                &via_link,
                &target,
                Some(&original),
                &proposed,
                OutputCheck::new(),
            )
            .unwrap_err();
            assert!(
                matches!(err, OutputError::SymlinkOrHardLink(_)),
                "{target:?}: expected SymlinkOrHardLink, got {err:?}"
            );
        }
        assert_eq!(fs::read(real.join("sub/source.pdf")).unwrap(), original);
        assert_eq!(fs::read_dir(real.join("sub")).unwrap().count(), 1);
        assert!(matches!(
            ImageFolderSink::new(&link.join("sub")),
            Err(OutputError::SymlinkOrHardLink(_))
        ));

        let document = PdfDocument::open(fixture::images(), None).unwrap();
        let image = document.extract_images().unwrap().images.remove(0);
        let mut sink = ImageFolderSink::new(&real.join("sub")).unwrap();
        sink.write_image(&image).unwrap();
        assert_eq!(sink.written().len(), 1);
        let outside = root.join("outside");
        fs::create_dir_all(outside.join("sub")).unwrap();
        let moved = root.join("real-moved");
        // Windows pins the sink's folders without delete sharing: the move
        // itself is refused. Unix cannot refuse it, so the next write must.
        if fs::rename(&real, &moved).is_ok() {
            symlink_dir(&outside, &real);
            let err = sink.write_image(&image).unwrap_err();
            assert!(
                matches!(err, OutputError::Io(_) | OutputError::SymlinkOrHardLink(_)),
                "{err:?}"
            );
            assert_eq!(fs::read_dir(outside.join("sub")).unwrap().count(), 0);
            assert_eq!(fs::read_dir(moved.join("sub")).unwrap().count(), 2);
        } else {
            #[cfg(unix)]
            panic!("Unix allows the folder move");
        }
    }

    /// r1 finding 3: a source swapped during verification for another inode
    /// with identical bytes and stricter permissions is not replaced; and a
    /// permission change on the checked inode is carried to the replacement.
    #[cfg(unix)]
    #[test]
    fn replace_binds_the_checked_source_identity_and_keeps_its_mode() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("mode.pdf");
        let original = one_page_blue();
        let proposed = two_page_green_red();
        fs::write(&source, &original).unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o644)).unwrap();

        let racer = dir.path().join("racer.pdf");
        let (race_source, race_racer, race_bytes) =
            (source.clone(), racer.clone(), original.clone());
        let raced = write_output_with_hooks(
            &source,
            &OutputTarget::Replace,
            Some(&original),
            &proposed,
            OutputCheck::new().expected_pages(2),
            TestHooks {
                before_publish: Some(Box::new(move || {
                    fs::write(&race_racer, &race_bytes).unwrap();
                    fs::set_permissions(&race_racer, fs::Permissions::from_mode(0o600)).unwrap();
                    fs::rename(&race_racer, &race_source).unwrap();
                })),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(matches!(raced, OutputError::RevisionConflict), "{raced:?}");
        let meta = fs::metadata(&source).unwrap();
        assert_eq!(
            meta.permissions().mode() & 0o777,
            0o600,
            "stricter mode kept"
        );
        assert_eq!(fs::read(&source).unwrap(), original);

        let chmod_source = source.clone();
        let saved = write_output_with_hooks(
            &source,
            &OutputTarget::Replace,
            Some(&original),
            &proposed,
            OutputCheck::new().expected_pages(2),
            TestHooks {
                before_publish: Some(Box::new(move || {
                    fs::set_permissions(&chmod_source, fs::Permissions::from_mode(0o640)).unwrap();
                })),
                ..Default::default()
            },
        )
        .unwrap();
        let meta = fs::metadata(&source).unwrap();
        assert_eq!(fs::read(&source).unwrap(), proposed);
        assert_eq!(
            meta.permissions().mode() & 0o777,
            0o640,
            "late chmod carried"
        );
        assert_eq!(meta.nlink(), 1);
        assert!(saved.displaced_backup.is_some());
    }

    /// r1 non-blocking: a creator racing between the free-name check and the
    /// publication keeps its file; the output moves to the next suffix, with
    /// native NOREPLACE and with the link fallback.
    #[test]
    fn racing_creator_keeps_its_file_and_output_takes_the_next_suffix() {
        fn race() {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("doc.pdf");
            let proposed = two_page_green_red();
            fs::write(&source, one_page_blue()).unwrap();
            let racer_dir = dir.path().to_path_buf();
            let mut raced = false;
            let published = write_output_with_hooks(
                &source,
                &OutputTarget::NextTo("doc (copy).pdf".into()),
                None,
                &proposed,
                OutputCheck::new().expected_pages(2),
                TestHooks {
                    before_candidate: Some(Box::new(move |candidate| {
                        if !raced {
                            raced = true;
                            fs::write(racer_dir.join(candidate), b"racer").unwrap();
                        }
                    })),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(published.path, dir.path().join("doc (copy) 2.pdf"));
            assert_eq!(
                fs::read(dir.path().join("doc (copy).pdf")).unwrap(),
                b"racer"
            );
            assert_eq!(fs::read(&published.path).unwrap(), proposed);
            assert!(service_entries(dir.path()).is_empty());
        }
        race();
        #[cfg(unix)]
        okilum_safe_write::unix_publish::inject(rustix::io::Errno::NOTSUP, race);
    }

    /// r1 finding 1, image sink: a staged image changed or swapped after its
    /// read-back verification is never published.
    #[test]
    fn image_sink_never_publishes_an_image_changed_after_verification() {
        let document = PdfDocument::open(fixture::images(), None).unwrap();
        let image = document.extract_images().unwrap().images.remove(0);
        for swap in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut sink = ImageFolderSink::new(dir.path()).unwrap();
            let changed = std::rc::Rc::new(std::cell::Cell::new(false));
            let flag = changed.clone();
            sink.after_verify = Some(Box::new(move |staged| {
                let done = if swap {
                    let aside = staged.with_extension("aside");
                    fs::rename(staged, &aside).is_ok() && fs::write(staged, b"impostor").is_ok()
                } else {
                    fs::write(staged, b"impostor").is_ok()
                };
                flag.set(done);
            }));
            let result = sink.write_image(&image);
            for (name, bytes) in public_entries(dir.path()) {
                assert_ne!(bytes, b"impostor", "swap={swap}: published as {name}");
            }
            #[cfg(unix)]
            assert!(
                changed.get(),
                "swap={swap}: the probe must change the staging file"
            );
            if changed.get() {
                let err = result.unwrap_err();
                assert!(
                    matches!(err, OutputError::VerificationFailed(_)),
                    "swap={swap}: {err:?}"
                );
                assert!(sink.written().is_empty());
            } else {
                result.unwrap();
                assert_eq!(fs::read(&sink.written()[0]).unwrap(), image.bytes);
            }
        }
    }

    /// r1 finding 6: extension detection never slices inside a UTF-8
    /// character (`NextTo("文档").preview_path` used to panic).
    #[test]
    fn extensionless_unicode_names_get_extensions_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("文档");
        let pdf = two_page_green_red();
        fs::write(&source, one_page_blue()).unwrap();

        let target = OutputTarget::NextTo("文档".into());
        assert_eq!(
            target.preview_path(&source).unwrap(),
            dir.path().join("文档.pdf")
        );
        let written = write_output(&source, &target, None, &pdf, OutputCheck::new()).unwrap();
        assert_eq!(written.path, dir.path().join("文档.pdf"));
        assert_eq!(
            OutputTarget::tagged_next_to(&source, "副本").unwrap(),
            OutputTarget::NextTo("文档 (副本).pdf".into())
        );
        assert_eq!(
            OutputTarget::tagged_next_to(&dir.path().join("报告.PDF"), "copy").unwrap(),
            OutputTarget::NextTo("报告 (copy).pdf".into())
        );
        let accented = OutputTarget::NextTo("é".into());
        assert_eq!(
            accented.preview_path(&source).unwrap(),
            dir.path().join("é.pdf")
        );

        let document = PdfDocument::open(fixture::images(), None).unwrap();
        let mut image = document.extract_images().unwrap().images.remove(0);
        image.name = "图像".into();
        let extension = image.format.extension();
        let mut sink = ImageFolderSink::new(dir.path()).unwrap();
        sink.write_image(&image).unwrap();
        assert_eq!(
            sink.written(),
            [dir.path().join(format!("图像.{extension}"))]
        );
    }
}
