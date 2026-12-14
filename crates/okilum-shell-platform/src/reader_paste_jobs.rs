//! Pure smart-paste drop placement, leftover cleanup, and background remote-image
//! download helpers below the okilum app crate (#1611, #1615, epic #3241).
use crate::note_paste::anchor::Anchor;
use crate::note_paste::download::{self, DownloadError};
use crate::note_paste::files;
use crate::note_paste::router::{FollowUp, RemoteImage};
use crate::prelude::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// What was dropped onto a note: files, or (#1615) text, rich text, a URL or
/// image data from another application.
pub enum Dropped {
    Files(Vec<PathBuf>),
    Data(gpui::ExternalData),
}

impl From<&ExternalPaths> for Dropped {
    fn from(paths: &ExternalPaths) -> Self {
        Self::Files(paths.0.to_vec())
    }
}

impl From<&gpui::ExternalData> for Dropped {
    fn from(data: &gpui::ExternalData) -> Self {
        Self::Data(data.clone())
    }
}

impl Dropped {
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Files(paths) => paths.is_empty(),
            Self::Data(data) => data.types().is_empty(),
        }
    }
}

/// Where a drop goes in the note's source.
#[derive(Clone, Copy, Debug)]
pub enum DropAt {
    /// At this offset, as a paste there (a drop onto the editor).
    Inline(usize),
    /// Before the block starting at this offset, as its own paragraph (a
    /// drop onto the rendered note, #1615).
    Block(usize),
}

/// Point a background result at `anchor` (#1615: a block drop's result
/// goes before the block in the note as it is, not into a slot).
pub fn retarget(follow_up: &mut FollowUp, anchor: Anchor) {
    match follow_up {
        FollowUp::Files { anchor: at, .. }
        | FollowUp::Title { anchor: at, .. }
        | FollowUp::Image { anchor: at, .. }
        | FollowUp::Rich { anchor: at, .. } => *at = anchor,
        // Remote images replace text inserted now; they never come alone.
        FollowUp::RemoteImages { .. } => {}
    }
}

/// Where a drop onto rendered block `block` goes in the editor's text
/// `opened`: placed in the revision the Reader showed (`shown`), then found
/// in `opened` by the block's unique text. `None` when the block cannot be
/// placed, or is not in the opened text as it was shown (a recovered draft
/// that changed it).
pub fn shown_block_offset(
    shown: Option<&str>,
    opened: &str,
    rendered: &str,
    block: Option<usize>,
) -> Option<usize> {
    let Some(shown) = shown.filter(|shown| *shown != opened) else {
        return block_drop_offset(opened, rendered, block);
    };
    if block.is_none() {
        // Below the last block: the end of the note.
        return Some(opened.len());
    }
    let at = block_drop_offset(shown, rendered, block)?;
    Anchor::at_block(shown, at).locate_block(opened)
}

/// Where a drop onto rendered block `block` goes in the editor's `source`:
/// the start of the block's first line, the end of the note below the last
/// block (`block == None`), or `None` when the Reader's blocks and the
/// note's do not match and the block cannot be placed.
pub fn block_drop_offset(source: &str, rendered: &str, block: Option<usize>) -> Option<usize> {
    match block {
        None => Some(source.len()),
        Some(block) => okilum_core::deep_link::block_line(source, rendered, block)
            .and_then(|line| line_start(source, line)),
    }
}

/// The byte offset where 1-based `line` starts in `text`; `None` past its
/// last line.
pub fn line_start(text: &str, line: u32) -> Option<usize> {
    let skip = usize::try_from(line.checked_sub(1)?).ok()?;
    if skip == 0 {
        return Some(0);
    }
    text.match_indices('\n').nth(skip - 1).map(|(at, _)| at + 1)
}

/// Files saved for text that may never go in (#1615): a background paste's
/// or drop's `data:`, `file://` and downloaded images. When the text does
/// not go in they are removed under their writer lease, also when the
/// window is gone; the ones that cannot be (the lease is held by a writer
/// drain, or the removal failed) are named instead of left unnamed.
#[derive(Default)]
pub struct Leftovers(Vec<(Option<okilum_write_authority::WriterLease>, Vec<PathBuf>)>);

impl Leftovers {
    pub fn new(lease: Option<okilum_write_authority::WriterLease>, files: Vec<PathBuf>) -> Self {
        let mut leftovers = Self::default();
        leftovers.add(lease, files);
        leftovers
    }

    pub fn add(&mut self, lease: Option<okilum_write_authority::WriterLease>, files: Vec<PathBuf>) {
        if !files.is_empty() {
            self.0.push((lease, files));
        }
    }

    /// Every file held, in order.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.0
            .iter()
            .flat_map(|(_, files)| files.iter().cloned())
            .collect()
    }

    /// Remove the files; the names of those still there.
    pub fn remove(self) -> String {
        let mut kept = Vec::new();
        for (lease, files) in self.0 {
            let entered = match &lease {
                Some(lease) => lease.enter().map(Some),
                None => Ok(None),
            };
            match entered {
                Ok(_guard) => {
                    for file in files {
                        if std::fs::remove_file(&file).is_err() && file.exists() {
                            kept.push(file);
                        }
                    }
                }
                Err(error) => {
                    diagnostic_error!("Paste: saved files not removed ({error:#})");
                    kept.extend(files);
                }
            }
        }
        kept.iter()
            .filter_map(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("  ")
    }
}

/// What a background result's window update leaves to clean up: taken by
/// the update when it runs, else by the task itself (the window is gone).
pub type PendingLeftovers = std::rc::Rc<std::cell::RefCell<Option<Leftovers>>>;

/// The window is gone: no editor took the text and no toast can name what
/// is left, so remove it here and log what could not be.
pub fn window_gone(leftovers: &PendingLeftovers) {
    if let Some(leftovers) = leftovers.borrow_mut().take() {
        let kept = leftovers.remove();
        diagnostic_error!("Paste: the window closed before the result went in; kept: {kept:?}");
    }
}

/// Where and how remote images are saved.
pub struct Downloads {
    pub folder: PathBuf,
    pub vault_root: PathBuf,
    pub stamp: String,
    pub image_options: crate::note_paste::image_import::Options,
}

pub type DownloadResult =
    Result<(String, crate::note_paste::image_import::Imported), DownloadError>;

/// Download `images` in the background, [`download::PARALLEL`] at a time;
/// each result (its index, its link target and saved file) as it is done.
pub fn spawn_downloads(
    images: Arc<Vec<RemoteImage>>,
    downloads: Downloads,
    cx: &App,
) -> async_channel::Receiver<(usize, DownloadResult)> {
    let Downloads {
        folder,
        vault_root,
        stamp,
        image_options,
    } = downloads;
    let total = images.len();
    let next = Arc::new(AtomicUsize::new(0));
    // The vault's names before any download (every worker waits for this
    // scan before its first download): a name also found elsewhere is
    // linked by its path.
    let existing = Arc::new(std::sync::OnceLock::new());
    let folder_rel = folder
        .strip_prefix(&vault_root)
        .map(|rel| {
            rel.components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default();
    let (sender, receiver) = async_channel::unbounded::<(usize, DownloadResult)>();
    for _ in 0..total.min(download::PARALLEL) {
        let images = images.clone();
        let next = next.clone();
        let sender = sender.clone();
        let folder = folder.clone();
        let stamp = stamp.clone();
        let existing = existing.clone();
        let vault_root = vault_root.clone();
        let folder_rel = folder_rel.clone();
        cx.background_executor()
            .spawn(async move {
                let existing: &std::collections::HashSet<String> =
                    existing.get_or_init(|| files::vault_names(&vault_root));
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(image) = images.get(index) else {
                        break;
                    };
                    let result = download::save_remote_image_with(
                        &image.url,
                        &vault_root,
                        &folder,
                        &stamp,
                        image_options,
                    )
                    .map(|saved| {
                        (
                            files::link_target(&saved.name, &folder_rel, existing),
                            saved,
                        )
                    });
                    if sender.send((index, result)).await.is_err() {
                        break;
                    }
                }
            })
            .detach();
    }
    drop(sender);
    receiver
}

/// A drop's text waiting for its remote images (#1615).
pub enum Pending {
    /// Already fitted where it goes (routed at the drop point).
    Prepared(String),
    /// Converted in the background; fitted when it goes in.
    Fit {
        text: String,
        block: bool,
        markdown: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    /// Review of #3074: the editor opened a recovered draft with the two
    /// sections swapped (same block count). A drop onto heading B as the
    /// Reader showed it goes before heading B in the draft, not before the
    /// block at the same ordinal (heading A).
    #[test]
    fn a_drop_follows_the_shown_block_into_a_reordered_draft() {
        let shown = "# A\n\nParagraph A.\n\n# B\n\nParagraph B.\n";
        let draft = "# B\n\nParagraph B.\n\n# A\n\nParagraph A.\n";
        assert_eq!(
            block_drop_offset(draft, shown, Some(2)),
            draft.find("# A"),
            "positive control: the ordinal alone lands before heading A"
        );
        assert_eq!(
            shown_block_offset(Some(shown), draft, shown, Some(2)),
            Some(0)
        );
        assert_eq!(
            shown_block_offset(Some(shown), draft, shown, Some(0)),
            draft.find("# A")
        );
        assert_eq!(
            shown_block_offset(Some(shown), draft, shown, None),
            Some(draft.len())
        );
        // The shown block is gone from the draft: refused, not guessed.
        let without_b = "# A\n\nParagraph A.\n\nOther.\n\nMore.\n";
        assert_eq!(
            shown_block_offset(Some(shown), without_b, shown, Some(2)),
            None
        );
        // No draft: the editor's text is the shown one.
        assert_eq!(
            shown_block_offset(Some(shown), shown, shown, Some(2)),
            shown.find("# B")
        );
        assert_eq!(
            shown_block_offset(None, shown, shown, Some(2)),
            shown.find("# B")
        );
    }

    /// Review of #3074 (83378): the Reader showed a title the recovered
    /// draft no longer has; its `#` survives only in a YAML comment. The
    /// drop is refused instead of going into the frontmatter.
    #[test]
    fn a_drop_on_a_title_gone_from_the_draft_is_refused() {
        let shown = "---\ntags: [a]\n---\n# Title\n\nBody.\n";
        let opened = "---\ntags: [a] # label\n---\nBody.\n";
        let rendered = "# Title\n\nBody.\n";
        assert_eq!(
            block_drop_offset(shown, rendered, Some(0)),
            shown.find("# Title"),
            "positive control: the title is placed in the shown revision"
        );
        assert_eq!(
            shown_block_offset(Some(shown), opened, rendered, Some(0)),
            None
        );
    }

    #[test]
    fn block_drop_offset_places_or_refuses() {
        let source = "---\ntags: [a]\n---\n# Title\n\nPara.\n";
        let rendered = "# Title\n\nPara.\n";
        assert_eq!(
            block_drop_offset(source, rendered, Some(0)),
            source.find("# Title")
        );
        assert_eq!(
            block_drop_offset(source, rendered, Some(1)),
            source.find("Para.")
        );
        assert_eq!(
            block_drop_offset(source, rendered, None),
            Some(source.len())
        );
        // Rendered blocks that do not match the note's: refused, not the end.
        assert_eq!(block_drop_offset(source, "# Title\n", Some(1)), None);
        assert_eq!(block_drop_offset(source, rendered, Some(9)), None);
    }

    /// Review of #3078: a missed drop's saved files are removed under their
    /// writer lease. When the lease cannot be entered (here: the vault folder
    /// was replaced at its path), they stay and are named, never left
    /// unnamed.
    #[test]
    fn leftovers_are_removed_or_named_when_the_lease_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let vault = temp.path().join("vault");
        std::fs::create_dir(&vault).unwrap();
        let authority = okilum_write_authority::Authority::for_root(&vault).unwrap();
        let lease = authority.admit().unwrap();
        let removed = vault.join("removed.png");
        std::fs::write(&removed, b"png").unwrap();
        assert_eq!(
            Leftovers::new(Some(lease.clone()), vec![removed.clone()]).remove(),
            ""
        );
        assert!(
            !removed.exists(),
            "positive control: removed under the lease"
        );
        // The folder replaced at the same path: the lease is refused.
        std::fs::rename(&vault, temp.path().join("vault.old")).unwrap();
        std::fs::create_dir(&vault).unwrap();
        let kept = vault.join("kept.png");
        std::fs::write(&kept, b"png").unwrap();
        assert!(
            lease.enter().is_err(),
            "positive control: the lease is refused"
        );
        assert_eq!(
            Leftovers::new(Some(lease), vec![kept.clone()]).remove(),
            "kept.png",
            "a refused lease: kept and named"
        );
        assert!(kept.exists());
    }

    #[test]
    fn line_start_is_the_offset_of_a_one_based_line() {
        let text = "a\nbc\r\n\nd";
        assert_eq!(line_start(text, 1), Some(0));
        assert_eq!(line_start(text, 2), Some(2));
        assert_eq!(line_start(text, 3), Some(6));
        assert_eq!(line_start(text, 4), Some(7));
        assert_eq!(line_start(text, 5), None);
        assert_eq!(line_start(text, 0), None);
    }
}
