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
    let from = "docs/source.md";

    // Missing folder: refuses with a short message and never creates it.
    let missing = links::resolve("NoSuchFolder/", false, &vault, from);
    assert_eq!(missing.status, "unsupported");
    assert_eq!(missing.reason, Some("Folder not found."));
    assert!(!root.path().join("docs/NoSuchFolder").exists());

    // Outside vault via `..`.
    let escaped = links::resolve("../../outside/", false, &vault, from);
    assert_eq!(escaped.status, "unsupported");
    assert_eq!(escaped.reason, Some("This folder is outside the vault."));

    // Outside vault via absolute path.
    let abs_outside = format!(
        "{}/",
        outside.path().join("escape-target").to_string_lossy()
    );
    let abs_res = links::resolve(&abs_outside, false, &vault, from);
    assert_eq!(abs_res.status, "unsupported");
    assert_eq!(abs_res.reason, Some("This folder is outside the vault."));

    // Outside vault via symlink.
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
        }
    }

    // Crossing into a nested vault boundary.
    let nested = links::resolve("../nested/sub/", false, &vault, from);
    assert_eq!(nested.status, "unsupported");
    assert_eq!(nested.reason, Some("This folder is outside the vault."));

    // Service / ignored folders hidden from the tree.
    for target in [".git/", "node_modules/"] {
        let hidden = links::resolve(target, false, &vault, from);
        assert_eq!(hidden.status, "unsupported", "{target}");
        assert_eq!(
            hidden.reason,
            Some("This folder is hidden from the tree."),
            "{target}"
        );
    }

    // Extensionless file keeps refusal, and message no longer says folders cannot be opened.
    let makefile = links::resolve("Makefile", false, &vault, from);
    assert_eq!(makefile.status, "unsupported");
    let reason = makefile.reason.expect("refusal message");
    assert!(
        !reason
            .to_lowercase()
            .contains("folders and files without an extension"),
        "stale message still says folders cannot be opened: {reason}"
    );
    assert!(
        reason.to_lowercase().contains("files without an extension"),
        "refusal message should still explain extensionless files: {reason}"
    );

    // Backslash links keep existing refusal.
    let backslash = links::resolve("Anthropic(ANT)\\", false, &vault, from);
    assert_eq!(backslash.status, "unsupported");
    assert_eq!(
        backslash.reason,
        Some("This URI or filesystem link is not supported.")
    );
}
