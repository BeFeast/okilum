use okilum_core::{
    document_links::{
        self as links,
        prepared::{LinkPreparation, LinkStatus, TargetSnapshot},
        IndexedResolver,
    },
    Vault,
};
use std::fs;
use unicode_normalization::UnicodeNormalization;

fn make_vault() -> (tempfile::TempDir, tempfile::TempDir) {
    let root = tempfile::Builder::new()
        .prefix("okilum-folder-links-")
        .tempdir()
        .unwrap();
    let outside = tempfile::Builder::new()
        .prefix("okilum-folder-outside-")
        .tempdir()
        .unwrap();
    for dir in [
        "docs/Anthropic(ANT)",
        "docs/Sub Folder",
        "docs/v1.0",
        "docs/Topic",
        "docs/Projects",
        "docs/Archive",
        "docs/Plain",
        "docs/Case",
        "docs/Why",
        "docs/What",
        "docs/Really?",
        "docs/C#",
        "docs/What is Rust",
        "Rooted",
        "other/TargetFolder",
        "other/x",
        "docs/.git",
        "docs/node_modules",
        "nested/.obsidian",
        "nested/sub",
    ] {
        fs::create_dir_all(root.path().join(dir)).unwrap();
    }
    #[cfg(target_os = "linux")]
    fs::create_dir_all(root.path().join("docs/case")).unwrap();

    fs::create_dir_all(outside.path().join("escape-target")).unwrap();

    for (path, body) in [
        ("root.md", "# Root\n"),
        ("Rooted.md", "# Rooted Note\n"),
        ("docs/source.md", "# Source\n"),
        ("docs/Anthropic(ANT)/inside.md", "# Inside\n"),
        ("docs/Topic.md", "# Topic Note\n"),
        ("docs/Projects/Projects.md", "# Folder Note\n"),
        ("other/x/Archive.md", "# Unrelated Archive Note\n"),
        ("docs/Why?.md", "# Why Note\n"),
        ("docs/Plain/?.md", "# Question Note\n"),
        ("docs/What is Rust?.md", "# Rust Note\n"),
        ("docs/Makefile", "all:\n"),
        ("docs/pic.png", "png"),
        ("nested/a.md", "# Nested\n"),
    ] {
        fs::write(root.path().join(path), body).unwrap();
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(
            outside.path().join("escape-target"),
            root.path().join("docs/escape-link"),
        )
        .unwrap();
        symlink(
            root.path().join("other/TargetFolder"),
            root.path().join("docs/alias"),
        )
        .unwrap();
    }

    (root, outside)
}

#[test]
fn folder_links_table_live_and_indexed() {
    let (root, outside) = make_vault();
    let vault = Vault::scan(root.path()).unwrap();
    let indexed = IndexedResolver::new(&vault);
    let from = "docs/source.md";

    let abs_root = root.path().canonicalize().unwrap();
    let abs_root_slash = format!("{}/", abs_root.to_string_lossy());
    let abs_root_bare = abs_root.to_string_lossy().into_owned();
    let abs_nested_sub = format!("{}/", abs_root.join("nested/sub").to_string_lossy());
    let abs_docs_plain = format!("{}/", abs_root.join("docs/Plain").to_string_lossy());
    let abs_outside = format!(
        "{}/",
        outside.path().join("escape-target").to_string_lossy()
    );

    type Case<'a> = (
        &'a str,
        &'a str,
        &'a str,
        Option<&'a str>,
        &'a str,
        Option<&'a str>,
    );
    let cases: Vec<Case<'_>> = vec![
        // Standard folder links (with/without slash, encoding, parens, relative, dot-name)
        (
            from,
            "Anthropic(ANT)/",
            "folder",
            Some("docs/Anthropic(ANT)"),
            "folder",
            Some("docs/Anthropic(ANT)"),
        ),
        (
            from,
            "Anthropic(ANT)",
            "folder",
            Some("docs/Anthropic(ANT)"),
            "folder",
            Some("docs/Anthropic(ANT)"),
        ),
        (
            from,
            "./Anthropic(ANT)/",
            "folder",
            Some("docs/Anthropic(ANT)"),
            "folder",
            Some("docs/Anthropic(ANT)"),
        ),
        (
            from,
            "Anthropic%28ANT%29/",
            "folder",
            Some("docs/Anthropic(ANT)"),
            "folder",
            Some("docs/Anthropic(ANT)"),
        ),
        (
            from,
            "Sub%20Folder/",
            "folder",
            Some("docs/Sub Folder"),
            "folder",
            Some("docs/Sub Folder"),
        ),
        (
            from,
            "Sub%20Folder",
            "folder",
            Some("docs/Sub Folder"),
            "folder",
            Some("docs/Sub Folder"),
        ),
        (
            from,
            "Sub Folder/",
            "folder",
            Some("docs/Sub Folder"),
            "folder",
            Some("docs/Sub Folder"),
        ),
        (
            from,
            "../other/TargetFolder/",
            "folder",
            Some("other/TargetFolder"),
            "folder",
            Some("other/TargetFolder"),
        ),
        (
            from,
            "../other/TargetFolder",
            "folder",
            Some("other/TargetFolder"),
            "folder",
            Some("other/TargetFolder"),
        ),
        (
            from,
            "/other/TargetFolder/",
            "folder",
            Some("other/TargetFolder"),
            "folder",
            Some("other/TargetFolder"),
        ),
        (
            from,
            "v1.0/",
            "folder",
            Some("docs/v1.0"),
            "folder",
            Some("docs/v1.0"),
        ),
        (
            from,
            "v1.0",
            "folder",
            Some("docs/v1.0"),
            "folder",
            Some("docs/v1.0"),
        ),
        // Non-sibling notes of the same name must not block folder links without slash
        (
            from,
            "Projects",
            "folder",
            Some("docs/Projects"),
            "folder",
            Some("docs/Projects"),
        ),
        (
            from,
            "Archive",
            "folder",
            Some("docs/Archive"),
            "folder",
            Some("docs/Archive"),
        ),
        // Direct sibling note X.md beside folder X (local and root fallback, finding D)
        (
            from,
            "Topic/",
            "folder",
            Some("docs/Topic"),
            "folder",
            Some("docs/Topic"),
        ),
        (from, "Topic", "unsupported", None, "unsupported", None),
        (
            from,
            "Rooted/",
            "folder",
            Some("Rooted"),
            "folder",
            Some("Rooted"),
        ),
        (from, "Rooted", "unsupported", None, "unsupported", None),
        // Vault root links vs escaping above root
        (from, "../", "folder", Some(""), "folder", Some("")),
        ("root.md", "./", "folder", Some(""), "folder", Some("")),
        (from, "/", "folder", Some(""), "folder", Some("")),
        (
            from,
            &abs_root_slash,
            "folder",
            Some(""),
            "folder",
            Some(""),
        ),
        (from, &abs_root_bare, "folder", Some(""), "folder", Some("")),
        (
            from,
            "../../",
            "unsupported",
            Some("This folder is outside the vault."),
            "unsupported",
            Some("This folder is outside the vault."),
        ),
        (
            "root.md",
            "../",
            "unsupported",
            Some("This folder is outside the vault."),
            "unsupported",
            Some("This folder is outside the vault."),
        ),
        (
            from,
            "../../outside/",
            "unsupported",
            Some("This folder is outside the vault."),
            "unsupported",
            Some("This folder is outside the vault."),
        ),
        // Nested vaults & absolute paths inside vault from nested note (finding B)
        (
            "nested/a.md",
            "sub/",
            "folder",
            Some("nested/sub"),
            "unresolved",
            None,
        ),
        (
            "nested/a.md",
            "/sub/",
            "folder",
            Some("nested/sub"),
            "unresolved",
            None,
        ),
        (
            "nested/a.md",
            &abs_nested_sub,
            "folder",
            Some("nested/sub"),
            "unresolved",
            None,
        ),
        (
            "nested/a.md",
            &abs_docs_plain,
            "unsupported",
            Some("This folder is outside the vault."),
            "unsupported",
            Some("This folder is outside the vault."),
        ),
        (
            "nested/a.md",
            &abs_root_slash,
            "folder",
            Some(""),
            "folder",
            Some(""),
        ),
        (
            from,
            &abs_outside,
            "unsupported",
            Some("This folder is outside the vault."),
            "unresolved",
            None,
        ),
        (
            from,
            "../nested/sub/",
            "unsupported",
            Some("This folder is outside the vault."),
            "unsupported",
            Some("This folder is outside the vault."),
        ),
        (
            from,
            "../nested/sub",
            "unsupported",
            Some("This folder is outside the vault."),
            "unresolved",
            None,
        ),
        // Finding A: literal `?` is never cut; `#` tries complete name first then before `#`
        (
            from,
            "Why?.md",
            "resolved",
            Some("docs/Why?.md"),
            "resolved",
            Some("docs/Why?.md"),
        ),
        (
            from,
            "Plain/?.md",
            "resolved",
            Some("docs/Plain/?.md"),
            "resolved",
            Some("docs/Plain/?.md"),
        ),
        (from, "What?.md", "unresolved", None, "unresolved", None),
        (
            from,
            "Really?/",
            "folder",
            Some("docs/Really?"),
            "folder",
            Some("docs/Really?"),
        ),
        (from, "Plain/?a=b", "unsupported", None, "unsupported", None),
        (
            from,
            "C#/",
            "folder",
            Some("docs/C#"),
            "folder",
            Some("docs/C#"),
        ),
        (
            from,
            "C#",
            "folder",
            Some("docs/C#"),
            "folder",
            Some("docs/C#"),
        ),
        (
            from,
            "Plain/#part",
            "folder",
            Some("docs/Plain"),
            "folder",
            Some("docs/Plain"),
        ),
        // Extension + slash without matching folder keeps main behavior
        (from, "gone.d/", "unresolved", None, "unresolved", None),
        (
            from,
            "pic.png/",
            "unresolved",
            None,
            "attachment",
            Some("docs/pic.png"),
        ),
        // Missing, service/hidden (finding C: indexed is neutral for service paths), backslash
        (
            from,
            "NoSuchFolder/",
            "unsupported",
            Some("Folder not found."),
            "unsupported",
            Some("Folder not found."),
        ),
        (
            from,
            ".git/",
            "unsupported",
            Some("This folder is hidden from the tree."),
            "unresolved",
            None,
        ),
        (
            from,
            "node_modules/",
            "unsupported",
            Some("This folder is hidden from the tree."),
            "unresolved",
            None,
        ),
        (
            "root.md",
            ".git/",
            "unsupported",
            Some("Folder not found."),
            "unresolved",
            None,
        ),
        (
            "root.md",
            "node_modules/",
            "unsupported",
            Some("Folder not found."),
            "unresolved",
            None,
        ),
        (
            from,
            "Anthropic(ANT)\\",
            "unsupported",
            Some("This URI or filesystem link is not supported."),
            "unsupported",
            Some("This URI or filesystem link is not supported."),
        ),
    ];

    for (src, target, live_st, live_detail, idx_st, idx_detail) in cases {
        let live = links::resolve(target, false, &vault, src);
        assert_eq!(live.status, live_st, "live({src}, {target:?}): {live:?}");
        if let Some(detail) = live_detail {
            if matches!(live_st, "folder" | "attachment" | "resolved") {
                assert_eq!(live.candidates, [detail], "live({src}, {target:?})");
            } else {
                assert_eq!(live.reason, Some(detail), "live({src}, {target:?})");
            }
        }
        let idx = indexed.resolve(target, false, src);
        assert_eq!(idx.status, idx_st, "indexed({src}, {target:?}): {idx:?}");
        if let Some(detail) = idx_detail {
            if matches!(idx_st, "folder" | "attachment" | "resolved") {
                assert_eq!(idx.candidates, [detail], "indexed({src}, {target:?})");
            } else {
                assert_eq!(idx.reason, Some(detail), "indexed({src}, {target:?})");
            }
        }
    }

    // Case-sensitive sibling folders (`Case` beside `case`): exact spelling wins in both resolvers.
    #[cfg(target_os = "linux")]
    {
        for (target, expected) in [("Case/", "docs/Case"), ("case/", "docs/case")] {
            let live = links::resolve(target, false, &vault, from);
            let idx = indexed.resolve(target, false, from);
            assert_eq!(live.status, "folder", "live {target}");
            assert_eq!(live.candidates, [expected], "live {target}");
            assert_eq!(idx, live, "indexed {target}");
        }
    }

    // Symlinks: inside resolves live; outside refuses live; indexed stays neutral.
    #[cfg(unix)]
    {
        let alias_live = links::resolve("alias/", false, &vault, from);
        assert_eq!(alias_live.status, "folder");
        assert_eq!(alias_live.candidates, ["other/TargetFolder"]);
        assert_eq!(indexed.resolve("alias/", false, from).status, "unresolved");

        for target in ["escape-link/", "escape-link"] {
            let sym_live = links::resolve(target, false, &vault, from);
            assert_eq!(sym_live.status, "unsupported", "{target}");
            assert_eq!(
                sym_live.reason,
                Some("This folder is outside the vault."),
                "{target}"
            );
            assert_eq!(
                indexed.resolve(target, false, from).status,
                "unresolved",
                "indexed {target}"
            );
        }
    }

    // LinkPreparation checks: `gone.d/` -> MissingFile, `What?.md` -> MissingDocument.
    let mut prep = LinkPreparation::new(&vault, from, |_| -> Result<TargetSnapshot, String> {
        panic!("should not load a note snapshot")
    })
    .with_local_files();
    assert_eq!(
        prep.link("gone.d/", false).1.status,
        LinkStatus::MissingFile
    );
    assert_eq!(
        prep.link("What?.md", false).1.status,
        LinkStatus::MissingDocument
    );
    assert_eq!(
        prep.link("Anthropic(ANT)/", false).1.status,
        LinkStatus::Resolved
    );
    assert!(!root.path().join("docs/NoSuchFolder").exists());

    // Extensionless file and missing extensionless target keep a true refusal message.
    for target in ["Makefile", "NoSuchThing"] {
        let res = links::resolve(target, false, &vault, from);
        assert_eq!(res.status, "unsupported", "{target}");
        let reason = res.reason.expect("refusal message");
        assert!(!reason
            .to_lowercase()
            .contains("folders and files without an extension"));
        assert!(reason.to_lowercase().contains("existing folders"));
        assert!(reason.to_lowercase().contains("files without an extension"));
        assert_eq!(indexed.resolve(target, false, from), res);
    }

    // Wikilink and Markdown `.md` still open `Topic.md`.
    assert_eq!(
        links::resolve("Topic", true, &vault, from).candidates,
        ["docs/Topic.md"]
    );
    assert_eq!(
        links::resolve("Topic.md", false, &vault, from).candidates,
        ["docs/Topic.md"]
    );

    // Angle brackets and unencoded space fallback parse into resolvable links.
    let source = "[A](<Anthropic(ANT)/>) [B](<Sub Folder/>) [C](Sub Folder/)";
    let parsed = links::parse_in_vault(source, &vault, from);
    assert_eq!(
        parsed.iter().map(|l| l.target.as_str()).collect::<Vec<_>>(),
        ["Anthropic(ANT)/", "Sub Folder/", "Sub Folder/"]
    );
}

/// Rule 1: every target that base `ef0ecc208` resolves (note, attachment,
/// external, ambiguous) produces the exact same `(status, candidates, heading)`
/// in both live and indexed resolvers on this head.
#[test]
fn main_resolved_targets_stay_identical_to_ef0ecc208() {
    let root = tempfile::Builder::new()
        .prefix("okilum-rule1-ef0ecc208-")
        .tempdir()
        .unwrap();
    for dir in [
        "docs/Why",
        "docs/Plain",
        "docs/v1.0",
        "docs/C#",
        "docs/Case",
        "a",
        "b",
    ] {
        fs::create_dir_all(root.path().join(dir)).unwrap();
    }
    #[cfg(target_os = "linux")]
    fs::create_dir_all(root.path().join("docs/case")).unwrap();

    for (path, body) in [
        ("docs/source.md", "# Source\n"),
        ("docs/Why?.md", "# Why\n"),
        ("docs/Plain/?.md", "# Q\n"),
        ("docs/percent%23.md", "# Pct\n"),
        ("docs/Space Note.md", "# Space\n"),
        ("docs/v1.0.txt", "ver"),
        ("docs/pic.png", "png"),
        ("a/dup.md", "# A\n"),
        ("b/dup.md", "# B\n"),
        ("a/dup.png", "a"),
        ("b/dup.png", "b"),
    ] {
        fs::write(root.path().join(path), body).unwrap();
    }

    let vault = Vault::scan(root.path()).unwrap();
    let indexed = IndexedResolver::new(&vault);
    let from = "docs/source.md";

    // Expected results recorded on base `ef0ecc208`:
    type Expected<'a> = (&'a str, bool, &'a str, &'a [&'a str], Option<&'a str>);
    let expected_on_ef0ecc208: &[Expected<'_>] = &[
        ("Why?.md", false, "resolved", &["docs/Why?.md"], None),
        ("Plain/?.md", false, "resolved", &["docs/Plain/?.md"], None),
        (
            "percent%2523.md",
            false,
            "resolved",
            &["docs/percent%23.md"],
            None,
        ),
        (
            "Space%20Note.md",
            false,
            "resolved",
            &["docs/Space Note.md"],
            None,
        ),
        (
            "Space Note.md",
            false,
            "resolved",
            &["docs/Space Note.md"],
            None,
        ),
        (
            "Why?.md#Intro",
            false,
            "resolved",
            &["docs/Why?.md"],
            Some("Intro"),
        ),
        ("v1.0.txt", false, "attachment", &["docs/v1.0.txt"], None),
        ("pic.png", false, "attachment", &["docs/pic.png"], None),
        (
            "dup.md",
            false,
            "ambiguous",
            &["a/dup.md", "b/dup.md"],
            None,
        ),
        ("dup", true, "ambiguous", &["a/dup.md", "b/dup.md"], None),
        (
            "dup.png",
            false,
            "ambiguous",
            &["a/dup.png", "b/dup.png"],
            None,
        ),
        ("https://example.com/?a=1#b", false, "external", &[], None),
    ];

    for &(target, wiki, status, cands, heading) in expected_on_ef0ecc208 {
        let live = links::resolve(target, wiki, &vault, from);
        let idx = indexed.resolve(target, wiki, from);
        assert_eq!(live.status, status, "live({target:?}, wiki={wiki})");
        assert_eq!(live.candidates, cands, "live({target:?}, wiki={wiki})");
        assert_eq!(live.heading.as_deref(), heading, "live({target:?})");
        assert_eq!(idx.status, status, "idx({target:?}, wiki={wiki})");
        assert_eq!(idx.candidates, cands, "idx({target:?}, wiki={wiki})");
        assert_eq!(idx.heading.as_deref(), heading, "idx({target:?})");
    }
}

#[test]
fn folder_links_match_nfd_folder_names_on_disk() {
    let root = tempfile::Builder::new()
        .prefix("okilum-folder-nfd-")
        .tempdir()
        .unwrap();
    let nfc_name = "похудеешь-ёлка-й";
    let nfd_name: String = nfc_name.nfd().collect();
    assert_ne!(nfc_name.as_bytes(), nfd_name.as_bytes());
    fs::create_dir_all(root.path().join("sources").join(&nfd_name)).unwrap();
    fs::write(root.path().join("start.md"), "# Start\n").unwrap();

    let vault = Vault::scan(root.path()).unwrap();
    let indexed = IndexedResolver::new(&vault);
    for target in [
        format!("sources/{nfc_name}/"),
        format!("sources/{nfc_name}"),
    ] {
        let resolved = links::resolve(&target, false, &vault, "start.md");
        assert_eq!(resolved.status, "folder", "{target}");
        assert_eq!(resolved.candidates.len(), 1, "{target}");
        assert_eq!(
            resolved.candidates[0].nfc().collect::<String>(),
            format!("sources/{nfc_name}")
        );
        assert_eq!(indexed.resolve(&target, false, "start.md"), resolved);
    }
}

#[test]
fn rename_preview_keeps_question_mark_notes_and_does_not_skip_space_folder_links() {
    let (root, _outside) = make_vault();
    fs::write(
        root.path().join("docs/source.md"),
        "# Source\n\n[A](<What is Rust?.md>)\n\n[Q](What is Rust?.md)\n\n[Folder](Sub Folder/)\n",
    )
    .unwrap();
    let preview = okilum_core::link_rewrite::Preview::prepare(
        root.path(),
        "docs/What is Rust?.md",
        "docs/Rust.md",
    )
    .expect("rename preview");
    assert!(
        preview.skipped.is_empty(),
        "space folder link must not appear in rename preview skipped: {:?}",
        preview.skipped
    );
    assert_eq!(
        preview.changes.len(),
        2,
        "both angle-bracket and plain-space `?` note links must rewrite: {:?}",
        preview.changes
    );
}

#[test]
fn directory_index_scales_for_many_links_entries_and_symlinks() {
    use okilum_core::vault::{EntryKind, VaultEntry};

    let mut vault = Vault::from_note_paths(["docs/source.md".into()]);
    for i in 0..2_000 {
        vault.entries.push(VaultEntry {
            path: format!("docs/folder-{i:04}"),
            kind: EntryKind::Directory,
        });
    }
    for i in 0..18_000 {
        vault.entries.push(VaultEntry {
            path: format!("assets/item-{i:05}.bin"),
            kind: EntryKind::Attachment,
        });
    }
    let indexed = IndexedResolver::new(&vault);
    let started = std::time::Instant::now();
    for i in 0..1_000 {
        let target = if i % 2 == 0 {
            format!("folder-{i:04}/")
        } else {
            format!("missing-{i:04}/")
        };
        let resolved = indexed.resolve(&target, false, "docs/source.md");
        if i % 2 == 0 {
            assert_eq!(resolved.status, "folder");
        } else {
            assert_eq!(resolved.status, "unsupported");
            assert_eq!(resolved.reason, Some("Folder not found."));
        }
    }
    let elapsed_dirs = started.elapsed();
    eprintln!(
        "folder_links_perf: 1000 folder+missing links over {} entries took {:.2} ms",
        vault.entries.len(),
        elapsed_dirs.as_secs_f64() * 1000.0
    );
    assert!(elapsed_dirs < std::time::Duration::from_secs(5));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("docs")).unwrap();
        fs::write(dir.path().join("docs/source.md"), "# Source\n").unwrap();
        for i in 0..1_000 {
            symlink(outside.path(), dir.path().join(format!("docs/sym-{i:04}"))).unwrap();
        }
        let mut sym_vault = Vault::scan_metadata(dir.path()).unwrap();
        for i in 0..20_000 {
            sym_vault.entries.push(VaultEntry {
                path: format!("assets/item-{i:05}.bin"),
                kind: EntryKind::Attachment,
            });
        }
        sym_vault.invalidate_attachment_index();
        let sym_indexed = IndexedResolver::new(&sym_vault);
        let sym_started = std::time::Instant::now();
        for i in 0..1_000 {
            let target = format!("sym-{i:04}/");
            assert_eq!(
                sym_indexed.resolve(&target, false, "docs/source.md").status,
                "unresolved"
            );
        }
        let elapsed_syms = sym_started.elapsed();
        eprintln!(
            "folder_links_perf_symlinks: 1000 symlinked-folder links over {} entries took {:.2} ms",
            sym_vault.entries.len(),
            elapsed_syms.as_secs_f64() * 1000.0
        );
        assert!(
            elapsed_syms < std::time::Duration::from_secs(5),
            "expected O(1) directory symlink checks, took {elapsed_syms:?}"
        );
    }
}
