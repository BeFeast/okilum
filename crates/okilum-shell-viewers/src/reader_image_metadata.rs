//! Pure local image header lookup and size formatting helpers below the okilum
//! app crate (epic #3241).
use okilum_shell_text::reader_document::checked_path;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The most bytes read to find an image's dimensions. Headers sit at the
/// start of the file; a format that keeps them further in reports its
/// dimensions as unavailable instead of being read whole.
const HEADER_LIMIT: u64 = 1024 * 1024;
/// A file replaced while its header was read is read again, at most this often.
const ATTEMPTS: usize = 3;

pub const HINT: &str = "Right-click for file actions";
pub const LOADING: &str = "Reading size…";
pub const UNAVAILABLE: &str = "Size and dimensions unavailable";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Facts {
    pub bytes: u64,
    /// `None` when the header is truncated, unreadable or unsupported; never
    /// reported as zero.
    pub pixels: Option<(u32, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Loading,
    Ready(Facts),
    Unavailable,
}

/// Identifies one revision of a file at one path.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Revision {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64),
}

impl Revision {
    fn of(metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            inode: (metadata.dev(), metadata.ino()),
        }
    }
}

fn stat(root: &Path, relative: &str) -> anyhow::Result<(PathBuf, Revision)> {
    let path = checked_path(root, relative)?;
    let metadata = std::fs::metadata(&path)?;
    anyhow::ensure!(metadata.is_file(), "Image file not found");
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        // Opening a dataless iCloud file would download it.
        anyhow::ensure!(
            metadata.st_flags() & 0x4000_0000 == 0,
            "Download this image from iCloud first"
        );
    }
    Ok((path, Revision::of(&metadata)))
}

fn read_once(root: &Path, relative: &str) -> anyhow::Result<(Revision, Facts)> {
    let (path, revision) = stat(root, relative)?;
    let header = std::io::BufReader::new(std::fs::File::open(path)?.take(HEADER_LIMIT));
    let pixels = image::ImageReader::new(header)
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.into_dimensions().ok())
        .filter(|(width, height)| *width > 0 && *height > 0);
    Ok((
        revision.clone(),
        Facts {
            bytes: revision.len,
            pixels,
        },
    ))
}

/// Runs on the background executor. `hold` lets tests pause between reading a
/// revision and confirming it is still current.
pub async fn lookup(
    root: PathBuf,
    relative: String,
    mut hold: Option<futures::channel::oneshot::Receiver<()>>,
) -> State {
    for _ in 0..ATTEMPTS {
        let Ok((revision, facts)) = read_once(&root, &relative) else {
            return State::Unavailable;
        };
        if let Some(hold) = hold.take() {
            let _ = hold.await;
        }
        match stat(&root, &relative) {
            Ok((_, current)) if current == revision => return State::Ready(facts),
            Ok(_) => continue,
            Err(_) => return State::Unavailable,
        }
    }
    State::Unavailable
}

pub fn size_label(bytes: u64) -> String {
    match bytes {
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b if b >= 1_000_000 => format!("{:.1} MB", b as f64 / 1e6),
        b if b >= 1_000 => format!("{:.1} KB", b as f64 / 1e3),
        1 => "1 byte".into(),
        b => format!("{b} bytes"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn size_labels_use_decimal_units() {
        assert_eq!(size_label(1), "1 byte");
        assert_eq!(size_label(68), "68 bytes");
        assert_eq!(size_label(1_250), "1.2 KB");
        assert_eq!(size_label(3_400_000), "3.4 MB");
    }
}
