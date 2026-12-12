use super::{Operation, Preview};
use anyhow::{ensure, Result};
use std::{collections::BTreeMap, fs, path::Path};

#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(windows)]
use std::os::windows::fs::symlink_file as symlink;

#[test]
fn linked_note_move_rebases_relative_payload_rewrites_backlink_and_undoes() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().join("vault");
    let state = temporary.path().join("state");
    fs::create_dir_all(root.join("Archive/2026"))?;
    fs::create_dir(root.join("Inbox"))?;
    let from = "Inbox/Capture.md";
    let to = "Archive/2026/Capture.md";
    let original_payload = Path::new("../Original.md");
    let original_text = b"# Original\n\n[Adjacent](Inbox/Adjacent.md)\n";
    let backlink = "[Capture](Inbox/Capture.md#section)\n";
    fs::write(root.join("Original.md"), original_text)?;
    fs::write(root.join("Inbox/Adjacent.md"), b"Adjacent")?;
    fs::write(root.join("Reference.md"), backlink)?;
    symlink(original_payload, root.join(from))?;

    let preview = Preview::prepare(&root, from, to)?;
    assert_eq!(preview.affected_paths(), ["Reference.md"]);
    assert_eq!(
        preview.rewritten("Reference.md")?,
        "[Capture](./Archive/2026/Capture.md#section)\n"
    );
    assert_eq!(fs::read_link(root.join(from))?, original_payload);
    assert!(fs::symlink_metadata(root.join(to)).is_err());

    let applied = preview.apply(&root, &state, &mut BTreeMap::new())?;
    ensure!(applied.moved, "{:?}", applied.warning);
    assert!(applied.warning.is_none(), "{:?}", applied.warning);
    assert!(fs::symlink_metadata(root.join(from)).is_err());
    let payload = fs::read_link(root.join(to))?;
    assert_eq!(
        payload.components().collect::<Vec<_>>(),
        Path::new("../../Original.md")
            .components()
            .collect::<Vec<_>>()
    );
    assert_eq!(fs::read(root.join(to))?, original_text);
    assert_eq!(fs::read(root.join("Original.md"))?, original_text);
    assert!(!Operation::load(&applied.journal)?.files.contains_key(from));

    Operation::revert(&applied.journal, &state)?;
    assert_eq!(fs::read_link(root.join(from))?, original_payload);
    assert_eq!(fs::read(root.join("Original.md"))?, original_text);
    assert_eq!(fs::read_to_string(root.join("Reference.md"))?, backlink);
    assert!(fs::symlink_metadata(root.join(to)).is_err());
    assert!(Operation::load(&applied.journal)?.reverted);
    Ok(())
}

#[test]
fn linked_note_move_binds_preview_and_undo_to_the_entry() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().join("vault");
    let state = temporary.path().join("state");
    fs::create_dir(&root)?;
    fs::write(root.join("Original.md"), "original")?;
    fs::write(root.join("Different.md"), "different")?;
    symlink("Original.md", root.join("Alias.md"))?;
    let preview = Preview::prepare(&root, "Alias.md", "Renamed.md")?;

    fs::rename(root.join("Alias.md"), root.join("Backup.md"))?;
    symlink("Original.md", root.join("Alias.md"))?;
    assert!(preview.validate(&root).is_err());

    let fresh = Preview::prepare(&root, "Alias.md", "Renamed.md")?;
    let applied = fresh.apply(&root, &state, &mut BTreeMap::new())?;
    ensure!(applied.moved, "{:?}", applied.warning);
    assert_eq!(
        fs::read_link(root.join("Renamed.md"))?,
        Path::new("Original.md")
    );
    fs::rename(root.join("Renamed.md"), root.join("Replaced.md"))?;
    symlink("Different.md", root.join("Renamed.md"))?;
    assert!(Operation::revert(&applied.journal, &state).is_err());
    assert_eq!(
        fs::read_link(root.join("Renamed.md"))?,
        Path::new("Different.md")
    );
    assert!(fs::symlink_metadata(root.join("Alias.md")).is_err());
    Ok(())
}

#[test]
fn linked_note_move_refuses_outside_hops_and_directory_redirects() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let root = temporary.path().join("vault");
    fs::create_dir(&root)?;
    fs::write(root.join("Original.md"), "original")?;
    symlink(root.join("Original.md"), temporary.path().join("Return.md"))?;
    symlink("../Return.md", root.join("Escape.md"))?;
    assert!(Preview::prepare(&root, "Escape.md", "Moved.md").is_err());
    assert_eq!(
        fs::read_link(root.join("Escape.md"))?,
        Path::new("../Return.md")
    );

    fs::create_dir(root.join("Real"))?;
    symlink("Original.md", root.join("Alias.md"))?;
    #[cfg(unix)]
    symlink("Real", root.join("Redirect.md"))?;
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(root.join("Redirect.md"))
            .arg(root.join("Real"))
            .output()?;
        ensure!(
            output.status.success(),
            "mklink: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert!(Preview::prepare(&root, "Redirect.md", "Moved.md").is_err());
    assert!(Preview::prepare(&root, "Alias.md", "Redirect.md/Moved.md").is_err());
    assert!(fs::read_dir(root.join("Real"))?.next().is_none());
    Ok(())
}
