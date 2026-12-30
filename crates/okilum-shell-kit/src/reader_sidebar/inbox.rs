//! Local, revision-bound Inbox removals. Inventory remains the source of pending items.
use super::{
    birth_time, compute_inbox,
    identity::{Identity, Oversized},
    now, InboxItem, INBOX_WINDOW_SECS,
};
use anyhow::{ensure, Result};
use gpui::{prelude::*, App, Global};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::notification::Notification;
use gpui_component::Sizable as _;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

/// All windows for the vault refresh from the committed store.
pub struct Changed(pub PathBuf);
impl Global for Changed {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removal {
    id: Uuid,
    at: u64,
    identity: Identity,
}

/// Every saved removal per note path, one per removed revision. Undo drops
/// only its own entry, so an earlier revision's removal keeps applying.
type Removals = BTreeMap<String, Vec<Removal>>;

#[derive(Clone)]
pub struct Opened {
    pub path: String,
    revision: Option<[u8; 32]>,
    pub moved: bool,
}

impl Opened {
    pub fn new(item: &InboxItem) -> Self {
        Self {
            path: item.path.clone(),
            revision: item.identity.as_ref().and_then(|revision| revision.hash),
            moved: false,
        }
    }

    pub fn moved_to(&mut self, path: String) {
        self.path = path;
        self.moved = true;
    }

    pub fn undo_move(&mut self, root: &Path, from: &str, to: &str) {
        if self.moved && self.path == to {
            self.path = from.to_owned();
            self.moved = false;
            #[cfg(any(unix, windows))]
            if okilum_core::note_symlink::is_vault_symlink_note(root, Path::new(from)) {
                self.revision =
                    okilum_core::note_move::link_move_revision(root, Path::new(from)).ok();
            }
        }
    }

    pub fn move_revision(&self, read_only: bool) -> Result<[u8; 32]> {
        ensure!(!read_only, "This vault is read-only.");
        self.revision.ok_or_else(|| {
            anyhow::anyhow!("This note has no verified revision. Open it from Inbox again.")
        })
    }
}

/// Largest note whose bytes are hashed as removal evidence. A larger note
/// stays in Inbox and cannot be removed, which bounds the work per scan.
const HASHED_BYTES: u64 = 16 << 20;

const TOO_LARGE: &str = "This note is too large to remove from Inbox.";
const CHANGED: &str = "The note changed. Open it from Inbox again.";

/// A note revision: file identity, size, mtime and a SHA-256 of the bytes.
/// The hash catches an in-place edit that keeps the length and mtime.
/// The read itself is capped at [`HASHED_BYTES`]; an oversized revision is
/// reported as such. Reads the file, so callers run it off the UI thread.
fn revision(root: &Path, relative: &str) -> Result<Identity, &'static str> {
    let path = root.join(relative);
    #[cfg(any(unix, windows))]
    if okilum_core::note_symlink::is_vault_symlink_note_path(&path) {
        let hash = okilum_core::note_move::link_move_revision(root, Path::new(relative))
            .map_err(|_| CHANGED)?;
        return Ok(Identity::link_entry(hash));
    }
    match Identity::read_capped(&path, true, None, HASHED_BYTES) {
        Err(Oversized) => Err(TOO_LARGE),
        Ok(Some(revision)) if revision.hash.is_some() => Ok(revision),
        Ok(_) => Err(CHANGED),
    }
}

pub fn inventory(
    vault: &okilum_core::Vault,
    first_seen: &mut BTreeMap<String, u64>,
    baseline: bool,
    sidebar: Option<&Path>,
) -> Vec<InboxItem> {
    let mut items = compute_inbox(vault, first_seen, baseline, now(), |rel| {
        birth_time(&vault.root, rel)
    });
    let removals = sidebar
        .and_then(|path| load(&store_path(path)).ok())
        .unwrap_or_default();
    items.retain_mut(|item| {
        item.identity = revision(&vault.root, &item.path).ok();
        !removals.get(&item.path).is_some_and(|saved| {
            saved
                .iter()
                .any(|removal| item.identity.as_ref() == Some(&removal.identity))
        })
    });
    items
}

pub fn remove(sidebar: &Path, root: &Path, item: &InboxItem) -> Result<Removal> {
    let observed = revision(root, &item.path).map_err(anyhow::Error::msg)?;
    ensure!(item.identity.as_ref() == Some(&observed), "{CHANGED}");
    let removal = Removal {
        id: Uuid::new_v4(),
        at: now(),
        identity: observed,
    };
    edit(sidebar, |removals| {
        let saved = removals.entry(item.path.clone()).or_default();
        if let Some(existing) = saved.iter().find(|old| old.identity == removal.identity) {
            return existing.clone();
        }
        saved.push(removal.clone());
        removal
    })
}

/// Drops only this removal; a newer one for the same revision has another id.
pub fn undo(sidebar: &Path, note: &str, removal: &Removal) -> Result<()> {
    edit(sidebar, |removals| {
        if let Some(saved) = removals.get_mut(note) {
            saved.retain(|saved| saved.id != removal.id);
            if saved.is_empty() {
                removals.remove(note);
            }
        }
    })
}

fn store_path(sidebar: &Path) -> PathBuf {
    sidebar.with_extension("inbox.json")
}

fn load(path: &Path) -> Result<Removals> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Removals::new()),
        Err(error) => Err(error.into()),
    }
}

fn edit<T>(sidebar: &Path, update: impl FnOnce(&mut Removals) -> T) -> Result<T> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let path = store_path(sidebar);
    let mut removals = load(&path)?;
    let now = now();
    removals.retain(|_, saved| {
        saved.retain(|removal| now.saturating_sub(removal.at) <= INBOX_WINDOW_SECS);
        !saved.is_empty()
    });
    let result = update(&mut removals);
    let parent = path.parent().expect("sidebar state has a parent");
    fs::create_dir_all(parent)?;
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(temp.as_file(), &removals)?;
    temp.persist(path)?;
    Ok(result)
}

pub fn actions(
    extra: impl IntoIterator<Item = gpui::AnyElement>,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut App) + 'static,
) -> impl IntoElement {
    gpui_component::h_flex()
        .px_4()
        .gap_1()
        .flex_wrap()
        .justify_end()
        .children(extra)
        .child(
            Button::new("remove-from-inbox")
                .ghost()
                .small()
                .label("Remove from Inbox")
                .on_click(on_click),
        )
}

pub fn removed_notice(
    on_undo: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut App) + Clone + 'static,
) -> Notification {
    Notification::new()
        .message("Removed from Inbox")
        .action(move |_, _, cx| {
            let notice = cx.weak_entity();
            let on_undo = on_undo.clone();
            Button::new("undo-inbox-removal")
                .small()
                .label("Undo")
                .on_click(move |event, window, cx| {
                    let _ = notice.update(cx, |notice, cx| notice.dismiss(window, cx));
                    on_undo(event, window, cx);
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        sidebar: PathBuf,
        vault: okilum_core::Vault,
    }

    impl Fixture {
        fn new(body: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("vault");
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("Capture.md"), body).unwrap();
            let vault = okilum_core::Vault::scan(&root).unwrap();
            let sidebar = dir.path().join("state").join("sidebar.json");
            Self {
                _dir: dir,
                root,
                sidebar,
                vault,
            }
        }

        fn note(&self) -> PathBuf {
            self.root.join("Capture.md")
        }

        fn pending(&self) -> Option<InboxItem> {
            inventory(&self.vault, &mut BTreeMap::new(), true, Some(&self.sidebar))
                .into_iter()
                .find(|item| item.path == "Capture.md")
        }

        /// Overwrites the bytes in place, keeping the inode, length and mtime.
        fn rewrite_in_place(&self, body: &str) {
            let path = self.note();
            let before = fs::metadata(&path).unwrap();
            assert_eq!(before.len(), body.len() as u64);
            let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.write_all(body.as_bytes()).unwrap();
            file.set_modified(before.modified().unwrap()).unwrap();
            drop(file);
            let after = fs::metadata(&path).unwrap();
            assert_eq!(after.modified().unwrap(), before.modified().unwrap());
        }
    }

    #[test]
    fn inbox_move_requires_writable_vault() {
        let fixture = Fixture::new("# Capture\n");
        let opened = Opened::new(&fixture.pending().unwrap());
        assert!(opened.move_revision(false).is_ok());
        assert_eq!(
            opened.move_revision(true).unwrap_err().to_string(),
            "This vault is read-only."
        );
        assert_eq!(fs::read_to_string(fixture.note()).unwrap(), "# Capture\n");
    }

    #[test]
    fn capped_read_never_hashes_past_the_cap() {
        let fixture = Fixture::new("0123456789");
        let note = fixture.note();
        assert_eq!(Identity::read_capped(&note, true, None, 9), Err(Oversized));
        let at_cap = Identity::read_capped(&note, true, None, 10)
            .unwrap()
            .expect("10 bytes fit");
        assert!(at_cap.hash.is_some());
        assert_eq!(Identity::read(&note, true, None), Some(at_cap));
    }

    #[test]
    fn note_grown_past_the_cap_stays_pending_with_the_size_error() {
        let fixture = Fixture::new("# Capture\n");
        let item = fixture.pending().expect("new note is pending");
        fs::OpenOptions::new()
            .write(true)
            .open(fixture.note())
            .unwrap()
            .set_len(HASHED_BYTES + 1)
            .unwrap();
        let error = remove(&fixture.sidebar, &fixture.root, &item).unwrap_err();
        assert_eq!(error.to_string(), TOO_LARGE);
        let pending = fixture.pending().expect("an oversized note stays in Inbox");
        assert!(
            pending.identity.is_none(),
            "an oversized note is not hashed"
        );
    }

    #[test]
    fn equal_length_edit_that_keeps_mtime_returns_the_note() {
        let fixture = Fixture::new("# Capture A\n");
        let metadata_a = Identity::metadata(&fixture.note(), true);
        let item = fixture.pending().expect("new note is pending");
        remove(&fixture.sidebar, &fixture.root, &item).unwrap();
        assert!(fixture.pending().is_none(), "removed revision stays hidden");

        fixture.rewrite_in_place("# Capture B\n");
        // Control: metadata alone cannot tell the two revisions apart.
        assert_eq!(Identity::metadata(&fixture.note(), true), metadata_a);
        assert!(
            fixture.pending().is_some(),
            "an edited note returns to Inbox"
        );
    }

    #[test]
    fn stale_action_cannot_remove_an_equal_length_edit() {
        let fixture = Fixture::new("# Capture A\n");
        let stale = fixture.pending().expect("new note is pending");
        let metadata_a = Identity::metadata(&fixture.note(), true);
        fixture.rewrite_in_place("# Capture B\n");
        assert_eq!(Identity::metadata(&fixture.note(), true), metadata_a);

        let error = remove(&fixture.sidebar, &fixture.root, &stale).unwrap_err();
        assert!(error.to_string().contains("The note changed"), "{error}");
        assert!(load(&store_path(&fixture.sidebar)).unwrap().is_empty());
        assert!(fixture.pending().is_some());
    }

    #[test]
    fn undo_of_a_later_revision_keeps_the_earlier_removal() {
        let fixture = Fixture::new("# Capture A\n");
        let mtime_a = fs::metadata(fixture.note()).unwrap().modified().unwrap();
        let first = remove(&fixture.sidebar, &fixture.root, &fixture.pending().unwrap()).unwrap();

        // An ordinary edit: B differs from A in length, not only in bytes.
        fs::write(fixture.note(), "# Capture B, longer\n").unwrap();
        let revision_b = fixture.pending().expect("revision B is pending");
        let second = remove(&fixture.sidebar, &fixture.root, &revision_b).unwrap();
        assert_ne!(first.id, second.id);
        assert!(fixture.pending().is_none());

        undo(&fixture.sidebar, "Capture.md", &second).unwrap();
        assert_eq!(fixture.pending(), Some(revision_b), "B is back after Undo");
        let saved = load(&store_path(&fixture.sidebar)).unwrap();
        assert_eq!(saved.get("Capture.md"), Some(&vec![first.clone()]));

        // Revision A returns with its old bytes and mtime: still removed.
        fs::write(fixture.note(), "# Capture A\n").unwrap();
        fs::File::options()
            .write(true)
            .open(fixture.note())
            .unwrap()
            .set_modified(mtime_a)
            .unwrap();
        assert!(fixture.pending().is_none(), "A's removal still applies");
    }

    #[test]
    fn stale_undo_does_not_drop_a_newer_removal() {
        let fixture = Fixture::new("# Capture A\n");
        let first = remove(&fixture.sidebar, &fixture.root, &fixture.pending().unwrap()).unwrap();
        undo(&fixture.sidebar, "Capture.md", &first).unwrap();
        let again = fixture.pending().expect("Undo restores the row");
        let newer = remove(&fixture.sidebar, &fixture.root, &again).unwrap();
        assert_ne!(first.id, newer.id);

        undo(&fixture.sidebar, "Capture.md", &first).unwrap();
        assert!(fixture.pending().is_none(), "the newer removal stays");
        let saved = load(&store_path(&fixture.sidebar)).unwrap();
        assert_eq!(saved.get("Capture.md"), Some(&vec![newer]));
    }
}
