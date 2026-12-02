//! Re-exports [`okilum_safe_write::unix_publish`] and runs the vault integration controls.
pub use okilum_safe_write::unix_publish::*;

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::{fs::RenameFlags, io::Errno};
    use std::{ffi::OsStr, fs, fs::File};

    #[test]
    fn ordinary_errors_do_not_downgrade_the_vault() {
        for error in [Errno::ACCESS, Errno::IO, Errno::TIMEDOUT] {
            inject(error, || {
                let root = tempfile::tempdir().unwrap();
                register_vault(root.path()).unwrap();
                let fd = File::open(root.path()).unwrap();
                reset_flag_calls();
                for _ in 0..3 {
                    assert_eq!(
                        flagged_rename(
                            &fd,
                            OsStr::new("a"),
                            &fd,
                            OsStr::new("b"),
                            RenameFlags::NOREPLACE
                        ),
                        Err(error)
                    );
                }
                assert_eq!(flag_calls(), 3);
                assert_eq!(capabilities_len(), 0);
            });
        }
    }

    #[test]
    fn unsupported_capability_is_shared_across_folders_and_flags_are_independent() {
        inject(Errno::INVAL, || {
            let root = tempfile::tempdir().unwrap();
            fs::create_dir(root.path().join("nested")).unwrap();
            register_vault(root.path()).unwrap();
            let other = tempfile::tempdir().unwrap();
            register_vault(other.path()).unwrap();
            let parent = File::open(root.path()).unwrap();
            let child = File::open(root.path().join("nested")).unwrap();
            reset_flag_calls();
            for fd in [&parent, &child, &parent] {
                assert!(flagged_rename(
                    fd,
                    OsStr::new("a"),
                    fd,
                    OsStr::new("b"),
                    RenameFlags::NOREPLACE
                )
                .is_err());
            }
            assert_eq!(flag_calls(), 1);
            assert!(flagged_rename(
                &child,
                OsStr::new("a"),
                &child,
                OsStr::new("b"),
                RenameFlags::EXCHANGE
            )
            .is_err());
            assert_eq!(flag_calls(), 2);
            assert!(all_capabilities_reported());
            fs::rename(root.path().join("nested"), other.path().join("nested")).unwrap();
            assert!(flagged_rename(
                &child,
                OsStr::new("a"),
                &child,
                OsStr::new("b"),
                RenameFlags::NOREPLACE
            )
            .is_err());
            assert_eq!(flag_calls(), 3);
            let fd = File::open(other.path()).unwrap();
            assert!(flagged_rename(
                &fd,
                OsStr::new("a"),
                &fd,
                OsStr::new("b"),
                RenameFlags::NOREPLACE
            )
            .is_err());
            assert_eq!(flag_calls(), 3);
            assert_eq!(capabilities_len(), 2);
        });
    }

    #[test]
    fn unsupported_flags_publish_files_and_directories_without_clobber() {
        for error in [Errno::NOTSUP, Errno::INVAL, Errno::NOSYS, Errno::OPNOTSUPP] {
            for directory in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let fd = File::open(root.path()).unwrap();
                if directory {
                    fs::create_dir(root.path().join("source")).unwrap();
                } else {
                    fs::write(root.path().join("source"), b"exact bytes").unwrap();
                }
                fs::write(root.path().join("target"), b"external").unwrap();
                let run = || {
                    no_replace_with(
                        &fd,
                        OsStr::new("source"),
                        &fd,
                        OsStr::new("target"),
                        |_, _, _, _| Err(error),
                    )
                };
                assert_eq!(run(), Err(Errno::EXIST));
                assert_eq!(fs::read(root.path().join("target")).unwrap(), b"external");
                fs::remove_file(root.path().join("target")).unwrap();
                run().unwrap();
                assert!(!root.path().join("source").exists());
                assert_eq!(root.path().join("target").is_dir(), directory);
                if !directory {
                    assert_eq!(
                        fs::read(root.path().join("target")).unwrap(),
                        b"exact bytes"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod operation_tests {
    use super::*;
    use crate::{
        file_editor::{FileEditor, Save},
        note_files,
        note_move::MovePlan,
    };
    use rustix::io::Errno;
    use std::fs;

    #[test]
    fn create_save_move_rename_and_external_conflict_on_unsupported_flags() {
        for error in [Errno::NOTSUP, Errno::INVAL, Errno::NOSYS, Errno::OPNOTSUPP] {
            inject(error, || {
                let root = tempfile::tempdir().unwrap();
                let vault = root.path().join("vault");
                fs::create_dir(&vault).unwrap();
                note_files::create_with_source(&vault, std::path::Path::new("note.md"), b"base")
                    .unwrap();
                assert!(note_files::create(&vault, std::path::Path::new("note.md")).is_err());
                let mut editor =
                    FileEditor::open(&vault.join("note.md"), &root.path().join("state")).unwrap();
                editor.set_text("saved".into()).unwrap();
                assert_eq!(editor.save().unwrap(), Save::Saved);
                assert_eq!(fs::read(vault.join("note.md")).unwrap(), b"saved");
                editor.set_text("draft".into()).unwrap();
                fs::write(vault.join("note.md"), b"external").unwrap();
                assert_eq!(editor.save().unwrap(), Save::Conflict);
                assert_eq!(fs::read(vault.join("note.md")).unwrap(), b"external");
                assert_eq!(editor.text(), "draft");
                drop(editor);
                MovePlan::prepare(
                    &vault,
                    std::path::Path::new("note.md"),
                    std::path::Path::new("renamed.md"),
                )
                .unwrap()
                .commit()
                .unwrap();
                fs::create_dir(vault.join("folder")).unwrap();
                MovePlan::prepare(
                    &vault,
                    std::path::Path::new("renamed.md"),
                    std::path::Path::new("folder/moved.md"),
                )
                .unwrap()
                .commit()
                .unwrap();
                assert_eq!(
                    fs::read(vault.join("folder/moved.md")).unwrap(),
                    b"external"
                );
                assert!(fs::read_dir(&vault).unwrap().all(|e| !e
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".okilum-")));
            });
        }
    }
}

#[cfg(test)]
mod folder_tests {
    use super::*;
    use crate::note_move::{DirectoryMovePlan, DirectorySnapshot};
    use rustix::io::Errno;
    use std::{fs, path::Path};

    #[test]
    fn directory_move_and_rename_accept_both_unsupported_errors() {
        for error in [Errno::NOTSUP, Errno::INVAL, Errno::NOSYS, Errno::OPNOTSUPP] {
            inject(error, || {
                let root = tempfile::tempdir().unwrap();
                fs::create_dir(root.path().join("old")).unwrap();
                fs::write(root.path().join("old/note.md"), b"bytes").unwrap();
                let expected = DirectorySnapshot::read(root.path(), Path::new("old")).unwrap();
                DirectoryMovePlan::prepare(
                    root.path(),
                    Path::new("old"),
                    Path::new("new"),
                    &expected,
                )
                .unwrap()
                .commit()
                .unwrap();
                assert_eq!(fs::read(root.path().join("new/note.md")).unwrap(), b"bytes");
                assert!(!root.path().join("old").exists());
            });
        }
    }
}
