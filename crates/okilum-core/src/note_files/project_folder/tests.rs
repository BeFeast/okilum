use super::*;

const INDEX: &[u8] = b"# Index\n";

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn the_folder_appears_with_its_notes() {
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path();
    let notes: &[(&str, &[u8])] = &[("@index.md", INDEX), ("AGENTS.md", b"# Agents\n")];
    create_folder_with_notes(root, Path::new("state/dev/new"), notes).unwrap();
    let new = root.join("state/dev/new");
    assert_eq!(std::fs::read(new.join("@index.md")).unwrap(), INDEX);
    assert_eq!(names(&new), ["@index.md", "AGENTS.md"]);
    assert_eq!(
        names(&root.join("state/dev")),
        ["new"],
        "no private leftovers"
    );

    // Something at the name already: refused, and it stays as it is.
    assert!(create_folder_with_notes(root, Path::new("state/dev/new"), &[("x.md", b"x")]).is_err());
    assert_eq!(names(&new), ["@index.md", "AGENTS.md"]);
    assert_eq!(names(&root.join("state/dev")), ["new"]);
}

#[cfg(unix)]
mod review {
    use super::*;
    use std::cell::Cell;
    use std::os::unix::fs::MetadataExt;
    use std::rc::Rc;

    fn create(root: &Path, notes: &[(&str, &[u8])]) -> Result<()> {
        create_folder_with_notes(root, Path::new("state/dev/new"), notes)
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
        hooks::set(&hooks::AFTER_PUBLISH, move || {
            let gone = std::fs::remove_dir(&at).is_ok();
            if gone {
                std::fs::create_dir(&at).unwrap();
            }
            seen.set(Some(gone));
        });
        let published = create(root, &[("@index.md", INDEX)]);
        assert_eq!(
            replaced.get(),
            Some(false),
            "the folder was empty at its name, so another writer could replace it before the notes went in"
        );
        published.unwrap();
        assert_eq!(std::fs::read(new.join("@index.md")).unwrap(), INDEX);
    }

    /// Finding 5: another writer puts its own empty folder at the private
    /// name before Okilum opens it. Publication preserves that object.
    #[test]
    fn a_folder_substituted_while_it_was_made_is_never_destroyed() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path();
        let dev = root.join("state/dev");
        std::fs::create_dir_all(&dev).unwrap();
        let theirs = Rc::new(Cell::new(None));
        let (at, seen) = (dev.clone(), theirs.clone());
        hooks::set(&hooks::STAGED, move || {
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
        create(root, &[("@index.md", INDEX)]).unwrap();
        let inode = theirs.get().expect("the substitution happened");
        assert_eq!(
            std::fs::metadata(dev.join("new")).unwrap().ino(),
            inode,
            "the other writer's folder was destroyed"
        );
    }
}

#[cfg(unix)]
mod review_r3 {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn failed_publish_preserves_a_substituted_staging_folder() {
        let vault = tempfile::tempdir().unwrap();
        let parent = vault.path().join("state/dev");
        let target = parent.join("new");
        std::fs::create_dir_all(&parent).unwrap();
        let staged = Rc::new(RefCell::new(None));
        let (dir, destination, saved) = (parent.clone(), target.clone(), staged.clone());
        hooks::set(&hooks::STAGED, move || {
            let path = dir.join(&names(&dir)[0]);
            assert!(path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".okilum-create-"));
            std::fs::rename(&path, dir.join("moved-aside")).unwrap();
            std::fs::create_dir(&path).unwrap();
            std::fs::create_dir(&destination).unwrap();
            std::fs::write(destination.join("Plan.md"), b"theirs").unwrap();
            *saved.borrow_mut() = Some(path);
        });

        let result = create_folder_with_notes(
            vault.path(),
            Path::new("state/dev/new"),
            &[("@index.md", INDEX)],
        );
        assert!(
            result.is_err(),
            "the occupied destination must reject publication"
        );
        let substituted = staged.take().expect("the staging substitution ran");
        assert!(
            substituted.is_dir(),
            "cleanup removed the other writer's staging directory"
        );
        assert_eq!(std::fs::read(target.join("Plan.md")).unwrap(), b"theirs");
        assert!(!target.join("@index.md").exists());
    }

    #[test]
    fn unsupported_exclusive_rename_never_populates_a_replacement() {
        let vault = tempfile::tempdir().unwrap();
        let parent = vault.path().join("state/dev");
        std::fs::create_dir_all(&parent).unwrap();
        let target = parent.join("new");
        // The fail-before probe swapped the directory after the old
        // fallback's mkdir. The final path must never be created at all.
        let result = crate::unix_publish::inject(rustix::io::Errno::NOTSUP, || {
            create_folder_with_notes(
                vault.path(),
                Path::new("state/dev/new"),
                &[("@index.md", INDEX)],
            )
        });
        assert!(
            !target.join("@index.md").exists(),
            "fallback populated another writer's folder"
        );
        let error = result.unwrap_err();
        assert!(
            format!("{error:#}").contains("does not support publishing"),
            "{error:#}"
        );
        assert!(!target.exists(), "the canonical name must never be exposed");
        let staged = names(&parent);
        assert_eq!(staged.len(), 1);
        assert_eq!(
            std::fs::read(parent.join(&staged[0]).join("@index.md")).unwrap(),
            INDEX
        );
        assert!(format!("{error:#}").contains(&staged[0]), "{error:#}");
    }
}
