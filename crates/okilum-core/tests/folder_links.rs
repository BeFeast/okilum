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
    fs::create_dir_all(root.path().join("docs/Anthropic(ANT)")).unwrap();
    fs::create_dir_all(root.path().join("docs/Sub Folder")).unwrap();
    fs::create_dir_all(root.path().join("docs/v1.0")).unwrap();
    fs::create_dir_all(root.path().join("docs/Topic")).unwrap();
    fs::create_dir_all(root.path().join("other/TargetFolder")).unwrap();
    fs::create_dir_all(root.path().join("docs/.git")).unwrap();
    fs::create_dir_all(root.path().join("docs/node_modules")).unwrap();
    fs::create_dir_all(root.path().join("nested/.obsidian")).unwrap();
    fs::create_dir_all(root.path().join("nested/sub")).unwrap();
    fs::create_dir_all(outside.path().join("escape-target")).unwrap();

    fs::write(root.path().join("docs/source.md"), "# Source\n").unwrap();
    fs::write(
        root.path().join("docs/Anthropic(ANT)/inside.md"),
        "# Inside\n",
    )
    .unwrap();
    fs::write(root.path().join("docs/Topic.md"), "# Topic Note\n").unwrap();
    fs::write(root.path().join("docs/Makefile"), "all:\n").unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(
            outside.path().join("escape-target"),
            root.path().join("docs/escape-link"),
        )
        .unwrap();
    }

    (root, outside)
}

#[test]
fn folder_links_resolve_with_and_without_slash_encoding_parens_and_relative_paths() {
    let (root, _outside) = make_vault();
    let vault = Vault::scan(root.path()).unwrap();
    let indexed = IndexedResolver::new(&vault);
    let from = "docs/source.md";

    for (target, expected_path) in [
        ("Anthropic(ANT)/", "docs/Anthropic(ANT)"),
        ("Anthropic(ANT)", "docs/Anthropic(ANT)"),
        ("./Anthropic(ANT)/", "docs/Anthropic(ANT)"),
        ("Anthropic%28ANT%29/", "docs/Anthropic(ANT)"),
        ("Sub%20Folder/", "docs/Sub Folder"),
        ("Sub%20Folder", "docs/Sub Folder"),
        ("Sub Folder/", "docs/Sub Folder"),
        ("../other/TargetFolder/", "other/TargetFolder"),
        ("../other/TargetFolder", "other/TargetFolder"),
        ("/other/TargetFolder/", "other/TargetFolder"),
        ("v1.0/", "docs/v1.0"),
        ("v1.0", "docs/v1.0"),
    ] {
        let resolved = links::resolve(target, false, &vault, from);
        assert_eq!(resolved.status, "folder", "resolve({target:?})");
        assert_eq!(resolved.candidates, [expected_path], "resolve({target:?})");
        assert_eq!(
            resolved.url,
            format!("okilum://folder/{}", links::encode(expected_path)),
            "resolve({target:?})"
        );

        let idx = indexed.resolve(target, false, from);
        assert_eq!(idx.status, "folder", "indexed.resolve({target:?})");
        assert_eq!(
            idx.candidates,
            [expected_path],
            "indexed.resolve({target:?})"
        );
        assert_eq!(idx.url, resolved.url, "indexed.resolve({target:?})");

        let mut prep = LinkPreparation::new(&vault, from, |_| -> Result<TargetSnapshot, String> {
            panic!("folder link should not load a note snapshot")
        })
        .with_local_files();
        let (prep_resolved, state) = prep.link(target, false);
        assert_eq!(prep_resolved.status, "folder", "prep({target:?})");
        assert_eq!(state.status, LinkStatus::Resolved, "prep({target:?})");
        assert_eq!(
            state.action_url.as_deref(),
            Some(resolved.url.as_str()),
            "prep({target:?})"
        );
    }

    // Angle brackets and unencoded space fallback parse into resolvable links.
    let source = "[A](<Anthropic(ANT)/>) [B](<Sub Folder/>) [C](Sub Folder/)";
    let parsed = links::parse_in_vault(source, &vault, from);
    assert_eq!(
        parsed.iter().map(|l| l.target.as_str()).collect::<Vec<_>>(),
        ["Anthropic(ANT)/", "Sub Folder/", "Sub Folder/"]
    );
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

        let idx = indexed.resolve(&target, false, "start.md");
        assert_eq!(idx.status, "folder", "indexed {target}");
        assert_eq!(idx.candidates, resolved.candidates, "indexed {target}");
    }
}

#[test]
fn note_beside_folder_keeps_existing_behavior_without_slash() {
    let (root, _outside) = make_vault();
    let vault = Vault::scan(root.path()).unwrap();
    let indexed = IndexedResolver::new(&vault);
    let from = "docs/source.md";

    // With trailing slash -> folder.
    let slash = links::resolve("Topic/", false, &vault, from);
    assert_eq!(slash.status, "folder");
    assert_eq!(slash.candidates, ["docs/Topic"]);
    assert_eq!(indexed.resolve("Topic/", false, from).status, "folder");

    // Without trailing slash in Markdown -> keeps existing refusal (does not open folder).
    let bare = links::resolve("Topic", false, &vault, from);
    assert_eq!(bare.status, "unsupported");
    assert_eq!(indexed.resolve("Topic", false, from).status, "unsupported");

    // Wikilink without slash -> still opens Topic.md.
    let wiki = links::resolve("Topic", true, &vault, from);
    assert_eq!(wiki.status, "resolved");
    assert_eq!(wiki.candidates, ["docs/Topic.md"]);

    // Markdown .md link -> still opens Topic.md.
    let md = links::resolve("Topic.md", false, &vault, from);
    assert_eq!(md.status, "resolved");
    assert_eq!(md.candidates, ["docs/Topic.md"]);
}

#[test]
fn missing_outside_hidden_extensionless_and_backslash_links_refuse_clearly() {
    let (root, outside) = make_vault();
    let vault = Vault::scan(root.path()).unwrap();
    let indexed = IndexedResolver::new(&vault);
    let from = "docs/source.md";

    // Missing folder: refuses with a short message and never creates it.
    let missing = links::resolve("NoSuchFolder/", false, &vault, from);
    assert_eq!(missing.status, "unsupported");
    assert_eq!(missing.reason, Some("Folder not found."));
    assert_eq!(indexed.resolve("NoSuchFolder/", false, from), missing);
    assert!(!root.path().join("docs/NoSuchFolder").exists());

    // Outside vault via `..`.
    let escaped = links::resolve("../../outside/", false, &vault, from);
    assert_eq!(escaped.status, "unsupported");
    assert_eq!(escaped.reason, Some("This folder is outside the vault."));
    assert_eq!(indexed.resolve("../../outside/", false, from), escaped);

    // Outside vault via absolute path.
    let abs_outside = format!(
        "{}/",
        outside.path().join("escape-target").to_string_lossy()
    );
    let abs_res = links::resolve(&abs_outside, false, &vault, from);
    assert_eq!(abs_res.status, "unsupported");
    assert_eq!(abs_res.reason, Some("This folder is outside the vault."));

    // Outside vault via symlink (both live and indexed resolvers agree).
    #[cfg(unix)]
    {
        for target in ["escape-link/", "escape-link"] {
            let sym = links::resolve(target, false, &vault, from);
            assert_eq!(sym.status, "unsupported", "{target}");
            assert_eq!(
                sym.reason,
                Some("This folder is outside the vault."),
                "{target}"
            );
            assert_eq!(
                indexed.resolve(target, false, from),
                sym,
                "indexed {target}"
            );
        }
    }

    // Crossing into a nested vault boundary.
    let nested = links::resolve("../nested/sub/", false, &vault, from);
    assert_eq!(nested.status, "unsupported");
    assert_eq!(nested.reason, Some("This folder is outside the vault."));
    assert_eq!(indexed.resolve("../nested/sub/", false, from), nested);

    // Service / ignored folders hidden from the tree.
    for target in [".git/", "node_modules/"] {
        let hidden = links::resolve(target, false, &vault, from);
        assert_eq!(hidden.status, "unsupported", "{target}");
        assert_eq!(
            hidden.reason,
            Some("This folder is hidden from the tree."),
            "{target}"
        );
        assert_eq!(
            indexed.resolve(target, false, from),
            hidden,
            "indexed {target}"
        );
    }

    // Extensionless file and missing extensionless target keep a true refusal
    // message that mentions existing folders and files without an extension.
    for target in ["Makefile", "NoSuchThing"] {
        let res = links::resolve(target, false, &vault, from);
        assert_eq!(res.status, "unsupported", "{target}");
        let reason = res.reason.expect("refusal message");
        assert!(
            !reason
                .to_lowercase()
                .contains("folders and files without an extension"),
            "stale message still says folders cannot be opened: {reason}"
        );
        assert!(
            reason.to_lowercase().contains("existing folders"),
            "refusal message should stay true for missing targets too: {reason}"
        );
        assert!(
            reason.to_lowercase().contains("files without an extension"),
            "refusal message should still explain extensionless files: {reason}"
        );
        assert_eq!(
            indexed.resolve(target, false, from),
            res,
            "indexed {target}"
        );
    }

    // Backslash links keep existing refusal.
    let backslash = links::resolve("Anthropic(ANT)\\", false, &vault, from);
    assert_eq!(backslash.status, "unsupported");
    assert_eq!(
        backslash.reason,
        Some("This URI or filesystem link is not supported.")
    );
    assert_eq!(indexed.resolve("Anthropic(ANT)\\", false, from), backslash);
}

#[test]
fn directory_index_scales_for_many_links_and_entries() {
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
    let elapsed = started.elapsed();
    eprintln!(
        "folder_links_perf: 1000 links over {} entries took {:.2} ms",
        vault.entries.len(),
        elapsed.as_secs_f64() * 1000.0
    );
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "expected O(1) directory lookups, took {elapsed:?}"
    );
}
