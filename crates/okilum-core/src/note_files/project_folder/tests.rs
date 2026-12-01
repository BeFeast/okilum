use super::*;
use std::cell::Cell;
#[cfg(unix)]
use std::path::PathBuf;

const INDEX: &[u8] = b"# Index\n";

fn dirs() -> (tempfile::TempDir, tempfile::TempDir) {
    (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap())
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A Trash like the system one: the original path is recorded first, then
/// the folder moves there with one rename.
fn trash_into(bin: &Path) -> impl FnOnce(&Path, &Path) -> Result<()> + '_ {
    move |root, relative| {
        let id = uuid::Uuid::new_v4().to_string();
        std::fs::write(
            bin.join(format!("{id}.trashinfo")),
            relative.to_string_lossy().as_bytes(),
        )?;
        std::fs::rename(root.join(relative), bin.join(&id))?;
        Ok(())
    }
}

#[test]
fn the_folder_appears_with_its_notes_and_undo_moves_it_to_trash() {
    let (vault, bin) = dirs();
    let root = vault.path();
    let notes: &[(&str, &[u8])] = &[("@index.md", INDEX), ("AGENTS.md", b"# Agents\n")];
    let made = create_folder_with_notes(root, Path::new("state/dev/new"), notes).unwrap();
    assert_eq!(made.relative(), "state/dev/new");
    let new = root.join("state/dev/new");
    assert_eq!(std::fs::read(new.join("@index.md")).unwrap(), INDEX);
    assert_eq!(names(&new), ["@index.md", "AGENTS.md"]);
    assert_eq!(
        names(&root.join("state/dev")),
        ["new"],
        "no private leftovers"
    );
    made.unchanged(root).unwrap();

    // Something at the name already: refused, and it stays as it is.
    assert!(create_folder_with_notes(root, Path::new("state/dev/new"), &[("x.md", b"x")]).is_err());
    assert_eq!(names(&new), ["@index.md", "AGENTS.md"]);
    assert_eq!(names(&root.join("state/dev")), ["new"]);

    made.discard(root, trash_into(bin.path())).unwrap();
    assert!(!new.exists());
    assert!(root.join("state/dev").is_dir(), "parents stay");
    let moved: Vec<_> = std::fs::read_dir(bin.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .collect();
    assert_eq!(moved.len(), 1);
    assert_eq!(std::fs::read(moved[0].join("@index.md")).unwrap(), INDEX);
    assert!(made
        .unchanged(root)
        .unwrap_err()
        .to_string()
        .contains("already gone"));
}

#[test]
fn undo_does_nothing_once_anything_changed() {
    type Change = fn(&Path);
    let cases: [(&str, Change); 4] = [
        ("edited", |folder| {
            std::fs::write(folder.join("@index.md"), "# Index edited\n").unwrap()
        }),
        ("added", |folder| {
            std::fs::write(folder.join("Plan.md"), "# Plan\n").unwrap()
        }),
        ("removed", |folder| {
            std::fs::remove_file(folder.join("@index.md")).unwrap()
        }),
        // Same bytes, another file: both exist at once, so no inode reuse.
        ("replaced", |folder| {
            std::fs::write(folder.join("copy.tmp"), INDEX).unwrap();
            std::fs::rename(folder.join("copy.tmp"), folder.join("@index.md")).unwrap();
        }),
    ];
    for (case, change) in cases {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        let made =
            create_folder_with_notes(root, Path::new("state/dev/new"), &[("@index.md", INDEX)])
                .unwrap();
        let new = root.join("state/dev/new");
        change(&new);
        let before = names(&new);
        let called = Cell::new(false);
        let error = made
            .discard(root, |_, _| {
                called.set(true);
                Ok(())
            })
            .unwrap_err();
        assert!(!called.get(), "{case}: moved to Trash anyway");
        assert!(
            format!("{error:#}").contains("nothing was undone"),
            "{case}: {error:#}"
        );
        assert_eq!(names(&new), before, "{case}");
    }

    // Another folder with the same content put at the name.
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path();
    let made = create_folder_with_notes(root, Path::new("state/dev/new"), &[("@index.md", INDEX)])
        .unwrap();
    let dev = root.join("state/dev");
    std::fs::rename(dev.join("new"), dev.join("ours")).unwrap();
    std::fs::create_dir(dev.join("new")).unwrap();
    std::fs::write(dev.join("new/@index.md"), INDEX).unwrap();
    let error = made.discard(root, |_, _| unreachable!()).unwrap_err();
    assert!(format!("{error:#}").contains("replaced"), "{error:#}");
    assert_eq!(names(&dev.join("new")), ["@index.md"]);
}

/// Regression tests for the second review of PR #3402 (comment 98511). Each
/// failed on 53ff8cd0b with only the adapters below pointed at that head's
/// API and hook points; the test bodies are the same.
#[cfg(unix)]
mod review {
    use super::*;
    use std::io::Write as _;
    use std::os::unix::fs::MetadataExt;
    use std::rc::Rc;

    // ---- adapters ----------------------------------------------------------

    type Made = CreatedFolder;
    fn create(root: &Path, notes: &[(&str, &[u8])]) -> Result<Made> {
        create_folder_with_notes(root, Path::new("state/dev/new"), notes)
    }
    fn undo(root: &Path, made: &Made, bin: &Path) -> Result<()> {
        made.discard(root, trash_into(bin))
    }
    /// Undo, with the process dying right after its first change on disk.
    fn undo_crashing(root: &Path, made: &Made, bin: &Path) -> Result<()> {
        made.discard(root, |root, relative| {
            trash_into(bin)(root, relative)?;
            panic!("crash right after the first change on disk");
        })
    }
    fn after_check(hook: impl FnOnce() + 'static) {
        super::super::hooks::set(&super::super::hooks::AFTER_CHECK, hook);
    }
    fn while_staged(hook: impl FnOnce() + 'static) {
        super::super::hooks::set(&super::super::hooks::STAGED, hook);
    }
    fn after_published(hook: impl FnOnce() + 'static) {
        super::super::hooks::set(&super::super::hooks::AFTER_PUBLISH, hook);
    }
    fn while_putting_back(hook: impl FnOnce() + 'static) {
        crate::unix_publish::BEFORE_COMPAT_DIRECTORY_RENAME
            .with(|slot| slot.set(Some(Box::new(hook))));
    }
    fn without_exclusive_rename<T>(body: impl FnOnce() -> T) -> T {
        crate::unix_publish::inject(rustix::io::Errno::NOTSUP, body)
    }

    // ---- shared ------------------------------------------------------------

    /// Every entry below `dir`, with whether a component on its way is a
    /// private `.okilum-*` name the user would not look for.
    fn walk(dir: &Path, hidden: bool, out: &mut Vec<(PathBuf, bool)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let hidden = hidden
                || path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(".okilum-"));
            out.push((path.clone(), hidden));
            if std::fs::symlink_metadata(&path).unwrap().is_dir() {
                walk(&path, hidden, out);
            }
        }
    }
    fn entries(dirs: &[&Path]) -> Vec<(PathBuf, bool)> {
        let mut out = Vec::new();
        for dir in dirs {
            walk(dir, false, &mut out);
        }
        out
    }
    /// The bytes are in a file the user can find: in the vault or in Trash,
    /// not under a private name.
    fn recoverable(dirs: &[&Path], bytes: &[u8]) -> bool {
        entries(dirs).into_iter().any(|(path, hidden)| {
            !hidden && path.is_file() && std::fs::read(&path).is_ok_and(|read| read == bytes)
        })
    }
    fn hidden(root: &Path) -> Vec<PathBuf> {
        entries(&[root])
            .into_iter()
            .filter(|(_, hidden)| *hidden)
            .map(|(path, _)| path)
            .collect()
    }
    fn has_folder(dirs: &[&Path], inode: u64) -> bool {
        entries(dirs).into_iter().any(|(path, _)| {
            std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && m.ino() == inode)
        })
    }

    /// Finding 1: an editor holds `@index.md` open for writing before Undo
    /// and saves after Undo checked the bytes. The save must not be lost.
    #[test]
    fn a_save_through_a_handle_open_before_undo_is_kept() {
        let (vault, bin) = dirs();
        let root = vault.path();
        let made = create(root, &[("@index.md", INDEX)]).unwrap();
        let mut editor = std::fs::OpenOptions::new()
            .write(true)
            .open(root.join("state/dev/new/@index.md"))
            .unwrap();
        undo(root, &made, bin.path()).unwrap();
        editor.write_all(b"# Index, edited by hand\n").unwrap();
        drop(editor);
        assert!(
            recoverable(&[root, bin.path()], b"# Index, edited by hand\n"),
            "the save went into a file Undo deleted"
        );
    }

    /// Finding 2: an editor installs its copy after Undo's check, and the
    /// process dies right after Undo's first change on disk. The editor's
    /// copy must be at a name the user can find, never only under a private
    /// name.
    #[test]
    fn an_interrupted_undo_leaves_nothing_under_a_hidden_name() {
        let (vault, bin) = dirs();
        let root = vault.path();
        let made = create(root, &[("@index.md", INDEX)]).unwrap();
        let at = root.join("state/dev/new");
        after_check(move || {
            std::fs::write(at.join("edit.tmp"), "# Index, saved by an editor\n").unwrap();
            std::fs::rename(at.join("edit.tmp"), at.join("@index.md")).unwrap();
        });
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            undo_crashing(root, &made, bin.path())
        }))
        .is_err();
        assert!(crashed, "the simulated crash did not happen");
        assert!(
            recoverable(&[root, bin.path()], b"# Index, saved by an editor\n"),
            "the editor's copy is only under a hidden name: {:?}",
            hidden(root)
        );
        assert!(hidden(root).is_empty(), "{:?}", hidden(root));
    }

    /// Finding 3: on a drive without exclusive rename, the folder changes
    /// during Undo and another writer makes an empty folder at the name in
    /// the window of the compatible directory rename. That folder must stay.
    #[test]
    fn undo_never_puts_a_folder_back_over_another_writer() {
        let (vault, bin) = dirs();
        let root = vault.path();
        let made = create(root, &[]).unwrap();
        let new = root.join("state/dev/new");
        let at = new.clone();
        after_check(move || std::fs::write(at.join("late.md"), "# Late\n").unwrap());
        let theirs = Rc::new(Cell::new(None));
        let (at, seen) = (new.clone(), theirs.clone());
        while_putting_back(move || {
            std::fs::create_dir(&at).unwrap();
            seen.set(Some(std::fs::metadata(&at).unwrap().ino()));
        });
        let _ = without_exclusive_rename(|| undo(root, &made, bin.path()));
        if let Some(inode) = theirs.get() {
            assert_eq!(
                std::fs::symlink_metadata(&new).map(|m| m.ino()).ok(),
                Some(inode),
                "Undo replaced the folder another writer made at the name"
            );
        }
        assert!(
            theirs.get().is_none(),
            "Undo moved something back to the original name"
        );
        assert!(recoverable(&[root, bin.path()], b"# Late\n"));
    }

    /// Finding 4: once the project folder exists at its name, another writer
    /// deletes it and makes a new one at the same path. Without a creation
    /// time that new folder can carry the same inode and match the receipt.
    /// The folder must never be at its name without its notes, so there is
    /// no empty folder to replace and nothing is written by name later.
    #[test]
    fn the_folder_is_never_at_its_name_without_its_notes() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        let new = root.join("state/dev/new");
        let replaced = Rc::new(Cell::new(None));
        let (at, seen) = (new.clone(), replaced.clone());
        after_published(move || {
            let gone = std::fs::remove_dir(&at).is_ok();
            if gone {
                std::fs::create_dir(&at).unwrap();
            }
            seen.set(Some(gone));
        });
        let made = create(root, &[("@index.md", INDEX)]);
        assert_eq!(
            replaced.get(),
            Some(false),
            "the folder was empty at its name, so another writer could replace it before the notes went in"
        );
        made.unwrap();
        assert_eq!(std::fs::read(new.join("@index.md")).unwrap(), INDEX);
    }

    /// Finding 5: another writer puts its own empty folder at the private
    /// name before Okilum opened it, so the receipt names that folder. Undo
    /// must never destroy it; at most it goes to Trash.
    #[test]
    fn a_folder_substituted_while_it_was_made_is_never_destroyed() {
        let (vault, bin) = dirs();
        let root = vault.path();
        let dev = root.join("state/dev");
        std::fs::create_dir_all(&dev).unwrap();
        let theirs = Rc::new(Cell::new(None));
        let (at, seen) = (dev.clone(), theirs.clone());
        while_staged(move || {
            let staging = std::fs::read_dir(&at)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| {
                    path.file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with(".okilum-create-"))
                })
                .unwrap();
            std::fs::rename(&staging, at.join("moved-aside")).unwrap();
            std::fs::create_dir(&staging).unwrap();
            seen.set(Some(std::fs::metadata(&staging).unwrap().ino()));
        });
        let made = create(root, &[("@index.md", INDEX)]).unwrap();
        let inode = theirs.get().expect("the substitution happened");
        let _ = undo(root, &made, bin.path());
        assert!(
            has_folder(&[root, bin.path()], inode),
            "the other writer's folder was destroyed"
        );
    }
}
