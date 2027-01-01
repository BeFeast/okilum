//! Native notifications for one preview and checked source reads for the
//! selected document in a quick viewer window.
use crate::reader_file_metadata::checked_path;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::Path;

pub fn read_selected_source(root: &Path, rel: &str) -> anyhow::Result<String> {
    anyhow::ensure!(
        root.canonicalize()? == root,
        "The opened folder has been redirected"
    );
    let path = checked_path(root, rel)?;
    Ok(std::fs::read_to_string(path)?)
}

/// Watch the parent so replacing the file's inode keeps the subscription.
pub fn watch_preview(
    path: &Path,
    mut on_change: impl FnMut() + Send + 'static,
) -> notify::Result<RecommendedWatcher> {
    // macOS temporary/vault roots can contain a /var symlink; native
    // notifications use the resolved parent spelling.
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(notify::Error::generic("Expected a preview file path"));
    };
    let parent = parent.canonicalize().map_err(notify::Error::io)?;
    let watched = parent.join(name);
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
        let changed = match event {
            Ok(event) => affects_file(&event, &watched),
            Err(_) => true,
        };
        if changed {
            on_change();
        }
    })?;
    watcher.watch(&parent, RecursiveMode::NonRecursive)?;
    Ok(watcher)
}

fn affects_file(event: &Event, path: &Path) -> bool {
    !matches!(event.kind, EventKind::Access(_))
        && (event.need_rescan() || event.paths.iter().any(|p| p == path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    #[test]
    fn notifications_ignore_reads_and_other_files_but_keep_both_rename_endpoints() {
        let path = PathBuf::from("folder/picture.svg");
        let other = PathBuf::from("folder/other.svg");
        assert!(!affects_file(
            &Event::new(EventKind::Access(notify::event::AccessKind::Read)).add_path(path.clone()),
            &path
        ));
        assert!(!affects_file(
            &Event::new(EventKind::Modify(notify::event::ModifyKind::Data(
                notify::event::DataChange::Any
            )))
            .add_path(other.clone()),
            &path
        ));
        let rename = Event::new(EventKind::Modify(notify::event::ModifyKind::Name(
            notify::event::RenameMode::Both,
        )))
        .add_path(other)
        .add_path(path.clone());
        assert!(affects_file(&rename, &path));
        assert!(affects_file(
            &Event::new(EventKind::Remove(notify::event::RemoveKind::File)).add_path(path.clone()),
            &path
        ));
    }

    #[test]
    fn source_reads_refuse_paths_escaping_the_open_root() {
        let fixture = tempfile::tempdir().unwrap();
        let notes = fixture.path().join("notes");
        std::fs::create_dir(&notes).unwrap();
        std::fs::write(notes.join("start.md"), "# Original\n").unwrap();
        let root = fixture.path().join("notes").canonicalize().unwrap();
        let outside = fixture.path().join("outside.md");
        std::fs::write(&outside, "outside bytes").unwrap();
        assert_eq!(
            read_selected_source(&root, "start.md").unwrap(),
            "# Original\n"
        );
        assert!(read_selected_source(&root, "../outside.md").is_err());
        assert!(read_selected_source(&root, outside.to_str().unwrap()).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, root.join("redirect.md")).unwrap();
            assert!(read_selected_source(&root, "redirect.md").is_err());
            let outside_root = fixture.path().join("outside-folder");
            std::fs::create_dir(&outside_root).unwrap();
            std::fs::write(outside_root.join("start.md"), "outside selected bytes").unwrap();
            assert_eq!(
                read_selected_source(&outside_root.canonicalize().unwrap(), "start.md").unwrap(),
                "outside selected bytes"
            );
            std::fs::rename(&root, fixture.path().join("old-notes")).unwrap();
            std::os::unix::fs::symlink(outside_root, &root).unwrap();
            assert!(read_selected_source(&root, "start.md").is_err());
        }
        assert_eq!(std::fs::read_to_string(outside).unwrap(), "outside bytes");
    }
}
