//! Pure file-action, deep-link copy, preview error, HEIC image source, and
//! file metadata helpers below the okilum app crate (epic #3241).
use chrono::{DateTime, FixedOffset, Local};
use gpui::{App, ImageCacheError, ImageSource, Window};
use okilum_core::Vault;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use okilum_shell_platform::heic;
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use std::sync::Arc;

#[derive(Clone, Copy)]
pub enum FileAction {
    Reveal,
    Absolute,
    Relative,
    Wiki,
    Open,
    QuickLook,
    /// The system terminal in the item's folder, or its file's folder (#2837).
    Terminal,
}

/// The menu and catalog label of [`FileAction::Terminal`].
pub const TERMINAL_LABEL: &str = "Open in terminal";

pub const UNREADABLE_IMAGE: &str = "This image couldn’t be read.";

pub fn checked_path(root: &Path, rel: &str) -> anyhow::Result<PathBuf> {
    okilum_shell_text::reader_document::checked_path(root, rel)
}

pub(crate) fn run(action: FileAction, root: &Path, rel: &str, window: &mut Window, cx: &mut App) {
    if matches!(action, FileAction::Open) {
        crate::hooks::open_file(root, rel, window, cx);
    }
}

pub(crate) fn image_source(path: PathBuf, cx: &App) -> ImageSource {
    crate::hooks::image_source(path, cx)
}

/// What a «Copy …» action puts on the clipboard; `path` is the checked, canonical
/// file. The absolute path is the plain one the user knows, not `\\?\C:\…` (#1391).
pub fn copied_text(action: FileAction, rel: &str, path: &Path) -> Option<String> {
    match action {
        FileAction::Absolute => Some(okilum_core::vault::display_path(path)),
        FileAction::Relative => Some(rel.to_owned()),
        FileAction::Wiki => Some(format!("[[{rel}|{}]]", Vault::title_of(rel))),
        FileAction::Reveal | FileAction::Open | FileAction::QuickLook | FileAction::Terminal => {
            None
        }
    }
}

/// How a copied `okilum:` link names its document (#1414, #1439). Every
/// «Copy … link» passes the scope of the window it was pressed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkScope {
    /// A vault window: `okilum://v/<folder>/<path>?vault_id=…`.
    Vault,
    /// A single-file view: `okilum://file/<absolute path>`. Its folder is
    /// not a vault, so the link never names it as one.
    SingleFile,
}

impl LinkScope {
    pub fn of(single_file: bool) -> Self {
        if single_file {
            Self::SingleFile
        } else {
            Self::Vault
        }
    }
}

/// The copied link to `rel` (in the window's `root`) at `position`: the one
/// builder behind every «Copy … link» (docs/deep-links.md). Call it from the
/// Copy action itself, never while building a menu: in a vault, the first
/// Copy creates the vault's link identity (`.okilum/link-identity.json`).
/// A path that cannot be written losslessly is refused before anything is
/// written; on any error the clipboard and the vault stay as they were.
pub fn copy_link(
    root: &Path,
    rel: &str,
    scope: LinkScope,
    position: &okilum_core::deep_link::Position,
) -> anyhow::Result<String> {
    use okilum_core::deep_link::{build_file_copy, build_vault_copy, NotEncodable};
    match scope {
        LinkScope::SingleFile => Ok(build_file_copy(&checked_path(root, rel)?, position)?),
        LinkScope::Vault => {
            let vault = root
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or(NotEncodable::Path)?;
            // Refuse an unencodable link before the identity is written.
            build_vault_copy(vault, &uuid::Uuid::nil().to_string(), rel, position)?;
            let id = okilum_core::vault_link_identity::for_copy(root)?;
            Ok(build_vault_copy(vault, &id, rel, position)?)
        }
    }
}

/// HEIC uses a platform decoder off the UI thread; the temporary PNG is
/// derived data and never lives beside the user's files.
pub fn direct_image_source(path: PathBuf) -> ImageSource {
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    if is_heic(&path) {
        return ImageSource::Custom(Arc::new(move |window, cx| {
            window.use_asset::<heic::HeicImage>(&path, cx)
        }));
    }
    ImageSource::from(path)
}

pub fn is_heic(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("heic") || ext.eq_ignore_ascii_case("heif"))
}

pub fn image_error_message(error: &ImageCacheError) -> &'static str {
    match error {
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        ImageCacheError::Other(error) => {
            heic::preview_error_message(error).unwrap_or(UNREADABLE_IMAGE)
        }
        _ => UNREADABLE_IMAGE,
    }
}

/// What a failed preview tells the reader: the authored reason, or plain
/// words for an OS error with no authored context. The chain goes to stderr.
pub fn preview_error_text(error: &anyhow::Error) -> String {
    use std::io::ErrorKind;
    // `downcast_ref` looks through context, so inspect only the outermost layer.
    let outermost = error.chain().next();
    let Some(io) = outermost.and_then(|e| e.downcast_ref::<std::io::Error>()) else {
        return format!("Cannot preview file: {error}");
    };
    match io.kind() {
        ErrorKind::NotFound => "This file no longer exists. It may have been moved or deleted.",
        ErrorKind::PermissionDenied => "Okilum doesn’t have permission to read this file.",
        _ => "This file couldn’t be opened.",
    }
    .into()
}

pub fn metadata_label(extension: &str, metadata: &std::fs::Metadata) -> String {
    let modified = metadata
        .modified()
        .ok()
        .map(|t| DateTime::<Local>::from(t).fixed_offset());
    details(
        extension,
        metadata.len(),
        modified,
        Local::now().fixed_offset(),
    )
}

pub fn details(
    extension: &str,
    bytes: u64,
    modified: Option<DateTime<FixedOffset>>,
    now: DateTime<FixedOffset>,
) -> String {
    let size = match bytes {
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b if b >= 1_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        b if b >= 1_000 => format!("{:.1} KB", b as f64 / 1e3),
        1 => "1 byte".into(),
        b => format!("{b} bytes"),
    };
    let mut label = format!("{} · {size}", extension.to_uppercase());
    if let Some(modified) = modified {
        let days = (now.date_naive() - modified.date_naive()).num_days();
        let date = match days {
            0 => format!("today {}", modified.format("%H:%M")),
            1 => format!("yesterday {}", modified.format("%H:%M")),
            _ => modified.format("%-d %b %Y %H:%M").to_string(),
        };
        label.push_str(" · ");
        label.push_str(&date);
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_failures_show_plain_words_without_os_errors() {
        use std::io::{Error as Io, ErrorKind};
        for (kind, expected) in [
            (ErrorKind::NotFound, "This file no longer exists"),
            (
                ErrorKind::PermissionDenied,
                "Okilum doesn’t have permission",
            ),
            (ErrorKind::Other, "This file couldn’t be opened."),
        ] {
            let raw = anyhow::Error::from(Io::new(kind, "No such file or directory (os error 2)"));
            let text = preview_error_text(&raw);
            assert!(text.starts_with(expected), "{text}");
            assert!(!text.contains("os error"), "{text}");
            // Positive control: stderr keeps the OS detail.
            assert!(format!("{raw:#}").contains("os error 2"));
        }
        let authored = anyhow::anyhow!("Choose a file to preview");
        assert_eq!(
            preview_error_text(&authored),
            "Cannot preview file: Choose a file to preview"
        );
    }

    /// #1391: on Windows the checked path is verbatim (`\\?\C:\…`); «Copy absolute
    /// path» must copy the plain form, which still names the same file.
    #[test]
    fn copy_absolute_path_is_the_plain_path_of_the_file() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("Notes");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("a.md"), "# A\n").unwrap();
        let path = checked_path(&root, "sub/a.md").unwrap();
        let copied = copied_text(FileAction::Absolute, "sub/a.md", &path).unwrap();
        assert!(!copied.starts_with(r"\\?\"), "{copied}");
        let pasted = Path::new(&copied);
        assert!(pasted.is_absolute() && pasted.is_file(), "{copied}");
        assert_eq!(pasted.canonicalize().unwrap(), path);
        #[cfg(windows)]
        {
            // Positive control: the canonical path this used to copy is verbatim.
            assert!(
                path.to_str().unwrap().starts_with(r"\\?\"),
                "{}",
                path.display()
            );
            assert!(copied.as_bytes()[1] == b':', "{copied}");
        }
        #[cfg(not(windows))]
        assert_eq!(copied, path.to_string_lossy());
    }

    #[test]
    fn metadata_uses_human_size_and_local_calendar_days() {
        let now = DateTime::parse_from_rfc3339("2026-10-08T09:41:00+03:00").unwrap();
        assert_eq!(
            details("png", 1_200_000, Some(now), now),
            "PNG · 1.2 MB · today 09:41"
        );
        let yesterday = DateTime::parse_from_rfc3339("2026-10-07T23:59:00+03:00").unwrap();
        assert_eq!(
            details("svg", 1200, Some(yesterday), now),
            "SVG · 1.2 KB · yesterday 23:59"
        );
        assert_eq!(details("pdf", 12, None, now), "PDF · 12 bytes");
    }
}
