//! Fixtures come from `scripts/fixtures/make-shell-links.py` (deterministic).
use super::*;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/shell_link")
        .join(name)
}

fn parsed(name: &str) -> ShellLink {
    parse(&fs::read(fixture(name)).unwrap()).unwrap()
}

#[test]
fn parses_local_base_path_suffix_relative_path_and_working_dir() {
    assert_eq!(
        parsed("local-and-relative.lnk"),
        ShellLink {
            local_path: Some(r"C:\Vault\notes\Target.md".into()),
            network_path: None,
            relative_path: Some(r".\notes\Target.md".into()),
            working_dir: Some(r"C:\Vault\notes".into()),
        }
    );
}

#[test]
fn local_and_relative_link_opens_the_markdown_target() {
    // The stored C:\Vault path does not exist on any test host, so the
    // relative path is what resolves; on Windows the absolute path is tried first.
    let target = resolve(&fixture("local-and-relative.lnk"));
    assert_eq!(target, LinkTarget::Note(fixture("notes").join("Target.md")));
    let LinkTarget::Note(path) = target else {
        unreachable!()
    };
    assert!(read_target_note(&path)
        .unwrap()
        .contains("Reached through a shortcut."));
}

#[test]
fn relative_only_link_resolves_beside_the_shortcut() {
    let link = parsed("relative-only.lnk");
    assert_eq!(link.local_path, None);
    assert_eq!(link.relative_path.as_deref(), Some(r".\notes\Target.md"));
    assert!(matches!(
        resolve(&fixture("relative-only.lnk")),
        LinkTarget::Note(path) if path.ends_with("Target.md") && path.is_file()
    ));
}

#[test]
fn broken_link_reports_the_missing_target() {
    let target = resolve(&fixture("broken.lnk"));
    assert_eq!(target, LinkTarget::Missing(r"C:\Gone\Missing.md".into()));
    assert!(target.message().contains("target is missing"));
}

#[test]
fn program_and_folder_targets_are_described_not_opened() {
    let program = resolve(&fixture("program.lnk"));
    assert!(
        matches!(&program, LinkTarget::File(path) if path.extension().is_some_and(|e| e == "exe")),
        "{program:?}"
    );
    assert!(program.message().contains("never runs"));
    assert!(matches!(
        resolve(&fixture("folder.lnk")),
        LinkTarget::Folder(path) if path.ends_with("notes")
    ));
}

#[test]
fn unc_target_is_reported_without_touching_the_network() {
    let link = parsed("unc.lnk");
    assert_eq!(
        link.network_path.as_deref(),
        Some(r"\\fileserver\team\Plan.md")
    );
    assert_eq!(link.local_path, None);
    // No local or relative candidate exists, so nothing is stat'ed.
    assert_eq!(
        resolve(&fixture("unc.lnk")),
        LinkTarget::Network(r"\\fileserver\team\Plan.md".into())
    );
}

#[test]
fn unc_local_base_path_counts_as_network() {
    let link = ShellLink {
        local_path: Some(r"\\nas\share\Plan.md".into()),
        ..Default::default()
    };
    assert_eq!(
        resolve_parsed(&fixture("unc.lnk"), &link),
        LinkTarget::Network(r"\\nas\share\Plan.md".into())
    );
}

#[test]
fn damaged_and_foreign_files_are_unreadable_not_panics() {
    let bytes = fs::read(fixture("local-and-relative.lnk")).unwrap();
    for len in 0..bytes.len() {
        let _ = parse(&bytes[..len]);
    }
    assert!(parse(b"[InternetShortcut]\r\nURL=https://example.invalid\r\n").is_err());
    let mut wrong_clsid = bytes.clone();
    wrong_clsid[4] ^= 0xFF;
    assert!(parse(&wrong_clsid).is_err());
    let dir = tempfile::tempdir().unwrap();
    let junk = dir.path().join("junk.lnk");
    fs::write(&junk, b"not a shortcut").unwrap();
    assert!(matches!(resolve(&junk), LinkTarget::Unreadable(_)));
    assert!(matches!(
        resolve(&dir.path().join("absent.lnk")),
        LinkTarget::Unreadable(_)
    ));
}

#[test]
fn relative_path_cannot_be_absolute() {
    let link = ShellLink {
        relative_path: Some("/etc/passwd".into()),
        ..Default::default()
    };
    assert_eq!(
        resolve_parsed(&fixture("unc.lnk"), &link),
        LinkTarget::Missing("/etc/passwd".into())
    );
}

#[test]
fn shortcut_extension_matches_any_case() {
    assert!(is_shell_link("Plan.lnk"));
    assert!(is_shell_link("dir/Plan.LNK"));
    assert!(!is_shell_link("Plan.md"));
    assert!(!is_shell_link("lnk"));
}
