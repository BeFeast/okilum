use okilum_core::{
    document_links::{
        self,
        prepared::{LinkPreparation, LinkStatus, TargetSnapshot},
        HeadingFailure, HeadingInventory,
    },
    Vault,
};
use std::{cell::Cell, collections::BTreeMap};

fn target(source: &str) -> TargetSnapshot {
    TargetSnapshot {
        revision: format!("test:{source}"),
        headings: HeadingInventory::new(source),
        supports_setext: true,
        managed: None,
    }
}

#[test]
fn typed_preparation_uses_exact_destinations_headings_and_one_read_per_target() {
    let dir = tempfile::Builder::new()
        .prefix("okilum-prepared-")
        .tempdir()
        .unwrap();
    for (path, source) in [
        ("start.md", "# Start"),
        ("same.md", "# Root"),
        (
            "notes/same.md",
            "# Sibling\n\nSetext\n===\n\n# Dup\n\n> # Dup\n\n> # Nested",
        ),
        ("a/shared.md", "a"),
        ("b/shared.md", "b"),
        ("notes/Юникод space.md", "# C# 😀"),
    ] {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }
    let vault = Vault::scan_metadata(dir.path()).unwrap();
    assert!(!vault.notes.is_empty(), "inventory positive control");
    let reads = Cell::new(0);
    let mut prep = LinkPreparation::new(&vault, "notes/start.md", |path| {
        reads.set(reads.get() + 1);
        Ok(target(
            &std::fs::read_to_string(dir.path().join(path)).unwrap(),
        ))
    });
    let (md, found) = prep.link("same.md#Sibling", false);
    assert_eq!(md.candidates, ["notes/same.md"]);
    assert_eq!(found.status, LinkStatus::Resolved);
    assert_eq!(
        prep.link("same.md#Setext", false).1.status,
        LinkStatus::Resolved
    );
    assert_eq!(
        prep.link("same.md#No", false).1.status,
        LinkStatus::MissingHeading
    );
    assert_eq!(
        prep.link("same.md#Dup", false).1.status,
        LinkStatus::Ambiguous
    );
    assert_eq!(
        prep.link("same.md#Nested", false).1.status,
        LinkStatus::Unsupported
    );
    assert_eq!(
        reads.get(),
        1,
        "different fragments reuse one exact source revision"
    );
    let (wiki, found) = prep.link("same.md#Root", true);
    assert_eq!(wiki.candidates, ["same.md"]);
    assert_eq!(found.status, LinkStatus::Resolved);
    assert_eq!(
        prep.link("Юникод%20space.md#C%23%20😀", false).1.status,
        LinkStatus::Resolved
    );
    assert_eq!(prep.link("shared", true).1.status, LinkStatus::Ambiguous);
    assert_eq!(
        prep.link("missing.md", false).1.status,
        LinkStatus::MissingDocument
    );
    assert_eq!(
        prep.link("missing", true).1.status,
        LinkStatus::MissingDocument
    );
    let missing_block = prep.link("same.md#^block", false).1;
    assert_eq!(missing_block.status, LinkStatus::MissingHeading);
    assert_eq!(missing_block.reason, "Block not found: ^block");
    assert_eq!(
        prep.link("https://example.invalid/missing.md", false)
            .1
            .status,
        LinkStatus::External
    );
    assert_eq!(
        prep.link("../../escape.md", false).1.status,
        LinkStatus::Unknown
    );
    assert_eq!(
        reads.get(),
        3,
        "missing/ambiguous/external links do not fetch source"
    );
    let source = "`[[example]]`\n\n```md\n[x](code.md)\n```\n\n[[missing|Keep label]] [**Readable**](missing.md)";
    assert_eq!(prep.source(source).len(), 2);
    let rendered = okilum_core::render::rewrite_source_links(source, &vault, "notes/start.md");
    assert!(rendered.contains("[Keep label](okilum://unresolved/missing)"));
    assert!(rendered.contains("[**Readable**](okilum://unresolved/missing.md)"));
}

#[test]
fn lifecycle_reuses_rendered_identity_but_refreshes_state_and_action() {
    let dir = tempfile::Builder::new()
        .prefix("okilum-prepared-")
        .tempdir()
        .unwrap();
    std::fs::write(dir.path().join("start.md"), "[target](target.md#Landing)").unwrap();
    let original = Vault::scan_metadata(dir.path()).unwrap();
    let source = "[target](target.md#Landing)";
    let identities = okilum_core::render::reader_document(&original, "start.md")
        .unwrap()
        .links;
    let key = document_links::resolve("target.md#Landing", false, &original, "start.md").url;
    let statuses = [
        (None, LinkStatus::MissingDocument),
        (Some("# Elsewhere"), LinkStatus::MissingHeading),
        (Some("# Landing"), LinkStatus::Resolved),
        (None, LinkStatus::MissingDocument),
    ];
    for (content, expected) in statuses {
        if let Some(content) = content {
            std::fs::write(dir.path().join("target.md"), content).unwrap();
        } else {
            let _ = std::fs::remove_file(dir.path().join("target.md"));
        }
        let vault = Vault::scan_metadata(dir.path()).unwrap();
        let mut prep = LinkPreparation::new(&vault, "start.md", |p| {
            Ok(target(
                &std::fs::read_to_string(dir.path().join(p)).unwrap(),
            ))
        });
        let states = prep.identities(&identities);
        assert_eq!(states[&key].status, expected);
        if expected == LinkStatus::Resolved {
            assert_eq!(
                states[&key].action_url.as_deref(),
                Some("okilum://open/target.md#Landing")
            );
        }
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("start.md")).unwrap(),
        source
    );
}

#[test]
fn incomplete_unreadable_and_managed_surface_limits_are_not_missing() {
    let dir = tempfile::Builder::new()
        .prefix("okilum-prepared-")
        .tempdir()
        .unwrap();
    std::fs::write(dir.path().join("target.md"), "Title\n===").unwrap();
    let mut vault = Vault::scan_metadata(dir.path()).unwrap();
    vault.inventory_complete = false;
    let mut prep = LinkPreparation::new(&vault, "start.md", |_| Err("Backend offline".into()));
    assert_eq!(prep.link("missing.md", false).1.status, LinkStatus::Unknown);
    assert_eq!(
        prep.link("target.md#Title", false).1.status,
        LinkStatus::Unknown
    );
    let mut prep = LinkPreparation::new(&vault, "start.md", |_| {
        let mut t = target("Title\n===");
        t.supports_setext = false;
        Ok(t)
    });
    assert_eq!(
        prep.link("target.md#Title", false).1.status,
        LinkStatus::Unsupported
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("absent", dir.path().join("dangling.md")).unwrap();
        vault.inventory_complete = true;
        let mut prep = LinkPreparation::new(&vault, "start.md", |_| unreachable!());
        assert_eq!(
            prep.link("dangling.md", false).1.status,
            LinkStatus::Unknown
        );
    }
}

#[test]
fn many_links_large_target_reuse_and_inventory_locators() {
    let dir = tempfile::Builder::new()
        .prefix("okilum-prepared-")
        .tempdir()
        .unwrap();
    std::fs::write(dir.path().join("target.md"), "# Placeholder").unwrap();
    let vault = Vault::scan_metadata(dir.path()).unwrap();
    let large = format!("{}\n# Landing\n", "Large paragraph.\n\n".repeat(20_000));
    let source = "[yes](target.md#Landing) [no](target.md#Missing)\n".repeat(2000);
    assert!(!vault.notes.is_empty(), "inventory positive control");
    let reads = Cell::new(0);
    let mut prep = LinkPreparation::new(&vault, "start.md", |_| {
        reads.set(reads.get() + 1);
        Ok(target(&large))
    });
    let now = std::time::Instant::now();
    let states: BTreeMap<_, _> = prep.source(&source);
    eprintln!(
        "4000 links / {} target bytes: {:?}, reads={}",
        large.len(),
        now.elapsed(),
        reads.get()
    );
    assert_eq!(reads.get(), 1);
    assert_eq!(states.len(), 2);
    assert_eq!(
        states["okilum://open/target.md#Landing"].status,
        LinkStatus::Resolved
    );
    assert_eq!(
        states["okilum://open/target.md#Missing"].status,
        LinkStatus::MissingHeading
    );
    let inventory =
        HeadingInventory::new("## **Unicode 😀**\n\nSetext\n===\n\n> # Nested\n\n# Dup\n\n> # Dup");
    assert_eq!(inventory.entries[0].level, 2);
    assert_eq!(inventory.locate("Unicode 😀").unwrap().block, 0);
    assert!(inventory.locate("Setext").unwrap().setext);
    assert_eq!(inventory.locate("Nested"), Err(HeadingFailure::Unsupported));
    assert_eq!(inventory.locate("Dup"), Err(HeadingFailure::Ambiguous));
}

#[test]
fn refreshed_sibling_candidate_uses_original_rendered_url_and_embeds_keep_own_source() {
    let dir = tempfile::Builder::new()
        .prefix("okilum-prepared-identities-")
        .tempdir()
        .unwrap();
    for (path, body) in [
        (
            "notes/start.md",
            "[chosen](target.md)\n\n![[embedded/child]]\n",
        ),
        ("other/target.md", "# Old"),
        ("embedded/child.md", "[own](./own.md)"),
        ("embedded/own.md", "# Own"),
    ] {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let vault = Vault::scan_metadata(dir.path()).unwrap();
    let document = okilum_core::render::reader_document(&vault, "notes/start.md").unwrap();
    assert!(document.rendered.contains("okilum://open/other/target.md"));
    assert!(document
        .links
        .iter()
        .any(|l| l.from == "embedded/child.md" && l.url == "okilum://open/embedded/own.md"));
    std::fs::write(dir.path().join("notes/target.md"), "# New sibling").unwrap();
    let refreshed = Vault::scan_metadata(dir.path()).unwrap();
    let mut prep = LinkPreparation::new(&refreshed, "notes/start.md", |p| {
        Ok(target(
            &std::fs::read_to_string(dir.path().join(p)).unwrap(),
        ))
    });
    let states = prep.identities(&document.links);
    assert_eq!(
        states["okilum://open/other/target.md"]
            .action_url
            .as_deref(),
        Some("okilum://open/notes/target.md")
    );
    assert_eq!(
        states["okilum://open/embedded/own.md"].status,
        LinkStatus::Resolved
    );
}

#[test]
fn heading_snapshot_preserves_embed_boundaries_without_reading_bodies() {
    let dir = tempfile::Builder::new()
        .prefix("okilum-embed-heading-")
        .tempdir()
        .unwrap();
    for (path, source) in [
        ("child.md", "# Embedded heading must stay fenced"),
        ("a/shared.md", "a"),
        ("b/shared.md", "b"),
        ("target.md", ""),
    ] {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }
    let vault = Vault::scan_metadata(dir.path()).unwrap();
    assert!(matches!(
        vault.resolve("shared"),
        okilum_core::Resolution::Ambiguous { .. }
    ));
    assert!(matches!(
        vault.resolve("child"),
        okilum_core::Resolution::Resolved { .. }
    ));
    for (prefix, landing) in [
        ("![[child]]", true),
        ("![[absent]]", true),
        ("![[target]]", true),
        ("![[shared]]", false),
        ("inline ![[child]]", false),
        ("![[image.png]]", true),
    ] {
        let raw = format!("{prefix}\nLanding\n=======\n");
        std::fs::write(dir.path().join("target.md"), &raw).unwrap();
        let structural = okilum_core::render::reader_heading_source(&vault, "target.md", &raw);
        let rendered = okilum_core::render::reader_document(&vault, "target.md").unwrap();
        assert_eq!(
            document_links::heading(&structural, "Landing").is_ok(),
            landing,
            "{prefix}: {structural}"
        );
        assert_eq!(
            document_links::heading(&rendered.rendered, "Landing").is_ok(),
            landing,
            "{prefix}: {}",
            rendered.rendered
        );
        assert!(document_links::heading(&structural, "Embedded heading must stay fenced").is_err());
    }
    let raw = "![[child]]\nLanding\n=======\n";
    let before = okilum_core::render::reader_heading_source(&vault, "target.md", raw);
    std::fs::write(dir.path().join("child.md"), [0xff, 0xfe]).unwrap();
    assert_eq!(
        before,
        okilum_core::render::reader_heading_source(&vault, "target.md", raw),
        "embedded source bytes do not affect structural preparation"
    );
}

#[test]
fn block_references_land_on_the_marked_block() {
    let vault = Vault::from_note_paths(["note.md".into()]);
    let raw = "# Title\n\nFirst paragraph. ^first\n\n| a |\n|---|\n\n^table\n\n- item ^dup\n- other ^DUP\n\n`code ^not`\n";
    let rendered = okilum_core::render::reader_heading_source(&vault, "note.md", raw);
    let inventory = HeadingInventory::new(&rendered);
    // heading 0, paragraph 1, table 2, table marker 3, list 4, code 5
    assert_eq!(inventory.locate("^first").map(|t| t.block), Ok(1));
    assert_eq!(
        inventory.locate("^table").map(|t| t.block),
        Ok(2),
        "an ID alone on its line names the block before it"
    );
    assert_eq!(
        inventory.locate("^dup"),
        Err(HeadingFailure::AmbiguousBlock)
    );
    assert_eq!(inventory.locate("^not"), Err(HeadingFailure::MissingBlock));
    assert_eq!(
        inventory.locate("Title").map(|t| t.block),
        Ok(0),
        "positive control: headings still resolve"
    );
    assert_eq!(
        document_links::heading(&rendered, "^first").map(|t| t.block),
        Ok(1)
    );
}

/// #1120: one note that is not valid UTF-8 must not turn every link between the other
/// notes into "the vault is loading". The file is listed under its real name, only its
/// bytes need a read-only lossy projection, so known paths and links stay usable.
#[test]
fn a_non_utf8_note_leaves_links_between_readable_notes_working() {
    let dir = tempfile::Builder::new()
        .prefix("okilum-prepared-cp1251-")
        .tempdir()
        .unwrap();
    std::fs::write(
        dir.path().join("Target.md"),
        "# Target\n\n[[Other vault]]\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("Other vault.md"),
        "# Other vault\n\n[[Target]]\n",
    )
    .unwrap();
    // "# Legacy encoding\n\nПривет мир\n" in CP1251: 0xCF 0xF0 ... is not UTF-8.
    let legacy: Vec<u8> = [
        &b"# Legacy encoding\n\n"[..],
        &[
            0xCF, 0xF0, 0xE8, 0xE2, 0xE5, 0xF2, 0x20, 0xEC, 0xE8, 0xF0, 0x0A,
        ],
    ]
    .concat();
    assert!(
        std::str::from_utf8(&legacy).is_err(),
        "the fixture must really be non-UTF-8"
    );
    std::fs::write(dir.path().join("Non-UTF8.md"), &legacy).unwrap();

    let (vault, sources) = Vault::scan_snapshot_with(dir.path(), &mut |_, _| Ok(())).unwrap();
    // The encoding warning stays while the lossy display source is retained.
    assert_eq!(
        vault.unreadable.len(),
        1,
        "one item unreadable remains reported"
    );
    assert_eq!(vault.unreadable[0].path, dir.path().join("Non-UTF8.md"));
    assert_eq!(
        vault.unreadable[0].operation,
        okilum_core::vault::DECODE_NOTE
    );
    assert!(vault.paths_complete());
    assert!(
        !vault.inventory_complete,
        "the encoding warning still reports incomplete canonical text"
    );
    assert!(vault.inventory_scanned);
    assert!(sources.contains_key("Target.md"));
    assert_eq!(sources["Non-UTF8.md"], legacy);

    let mut prep = LinkPreparation::new(&vault, "Target.md", |path| {
        let bytes = sources
            .get(path)
            .ok_or_else(|| "Document source is unavailable.".to_owned())?;
        Ok(target(&String::from_utf8_lossy(bytes)))
    });
    let (resolved, state) = prep.link("Other vault", true);
    assert_eq!(resolved.candidates, ["Other vault.md"]);
    assert_eq!(
        (state.status, state.reason.as_str()),
        (LinkStatus::Resolved, "Open document"),
        "a wikilink between two readable notes works"
    );
    // A link to a note that really is absent is reported as missing, not as loading.
    assert_eq!(
        prep.link("No such note", true).1.status,
        LinkStatus::MissingDocument
    );
    // Damaged encoding opens through its display projection without changing disk bytes.
    let (legacy_link, legacy_state) = prep.link("Non-UTF8", true);
    assert_eq!(legacy_link.candidates, ["Non-UTF8.md"]);
    assert_eq!(legacy_state.status, LinkStatus::Resolved);
    assert_eq!(legacy_state.reason, "Open document");
    assert_eq!(
        std::fs::read(dir.path().join("Non-UTF8.md")).unwrap(),
        legacy
    );
    // A genuine source read failure still refuses navigation to that known note.
    let mut denied = LinkPreparation::new(&vault, "Target.md", |_| {
        Err("Document source is unavailable.".to_owned())
    });
    let (_, denied_state) = denied.link("Non-UTF8", true);
    assert_eq!(denied_state.status, LinkStatus::Unknown);
    assert_eq!(denied_state.reason, "Document source is unavailable.");

    // Positive control for the guard: a vault that is still being scanned (a cached,
    // provisional snapshot) is loading, and its links stay unavailable.
    let mut loading = Vault::scan_metadata(dir.path()).unwrap();
    loading.inventory_scanned = false;
    loading.inventory_complete = false;
    let mut prep = LinkPreparation::new(&loading, "Target.md", |_| Ok(target("# Other vault")));
    assert_eq!(
        prep.link("Other vault", true).1.reason,
        "Link unavailable while the vault is loading."
    );

    // And so is a vault whose enumeration lost an entry: absence cannot be claimed.
    let mut partial = Vault::scan_metadata(dir.path()).unwrap();
    partial.inventory_complete = false;
    partial
        .unreadable
        .push(okilum_core::vault::UnreadableEntry {
            path: dir.path().join("Hidden"),
            operation: "enumerate entry",
            error: "Permission denied".into(),
        });
    let mut prep = LinkPreparation::new(&partial, "Target.md", |_| Ok(target("# Other vault")));
    assert_eq!(
        prep.link("Other vault", true).1.reason,
        "Link unavailable while the vault is loading."
    );
}

/// #3950: a note in a subfolder links to sibling notes with ordinary Markdown
/// links whose destination is a bare file name (`[opus55.md](opus55.md)`), plain
/// and percent-encoded Cyrillic. Both the Read click (prepared state) and the
/// Edit Ctrl+click (`document_links::resolve`) must open the sibling. The
/// Windows hosted runner runs this (`windows_` filter in forgejo-native-core).
#[test]
fn windows_sibling_markdown_links_open_the_sibling_note() {
    let dir = tempfile::Builder::new()
        .prefix("okilum-sibling-")
        .tempdir()
        .unwrap();
    let folder = dir.path().join("jira").join("SFDCI-189-agent-blocks");
    std::fs::create_dir_all(&folder).unwrap();
    let source =
        "# English\n\n[opus55.md](opus55.md)\n\n[Б.md](%D0%91.md)\n\n[missing.md](missing.md)\n";
    std::fs::write(folder.join("opus55.en.md"), source).unwrap();
    std::fs::write(folder.join("opus55.md"), "# Russian original\n").unwrap();
    std::fs::write(folder.join("Б.md"), "# Б\n").unwrap();
    let from = "jira/SFDCI-189-agent-blocks/opus55.en.md";

    for (label, root) in [
        ("as given", dir.path().to_path_buf()),
        ("canonical", dir.path().canonicalize().unwrap()),
    ] {
        let (vault, sources) = Vault::scan_snapshot_with(&root, &mut |_, _| Ok(())).unwrap();
        assert!(vault.paths_complete(), "{label}");
        let parsed = document_links::parse(source);
        let targets: Vec<_> = parsed.iter().map(|l| l.target.as_str()).collect();
        assert_eq!(targets, ["opus55.md", "%D0%91.md", "missing.md"], "{label}");
        for (link, expected) in [
            ("opus55.md", "jira/SFDCI-189-agent-blocks/opus55.md"),
            ("%D0%91.md", "jira/SFDCI-189-agent-blocks/Б.md"),
        ] {
            let edit = document_links::resolve(link, false, &vault, from);
            assert_eq!(
                (edit.status, edit.candidates.as_slice()),
                ("resolved", [expected.to_owned()].as_slice()),
                "{label}: Edit Ctrl+click on {link}: {edit:?}"
            );
            let mut prep = LinkPreparation::new(&vault, from, |path| {
                let bytes = sources
                    .get(path)
                    .ok_or_else(|| format!("Document source is unavailable: {path}"))?;
                Ok(target(&String::from_utf8_lossy(bytes)))
            });
            let (read, state) = prep.link(link, false);
            assert_eq!(
                (state.status, read.candidates.as_slice()),
                (LinkStatus::Resolved, [expected.to_owned()].as_slice()),
                "{label}: Read click on {link}: {read:?} {state:?}"
            );
        }
        // A missing sibling keeps today's missing-document behaviour.
        let mut prep = LinkPreparation::new(&vault, from, |_| Ok(target("")));
        assert_eq!(
            prep.link("missing.md", false).1.status,
            LinkStatus::MissingDocument,
            "{label}"
        );
    }
}

/// #3950: the reporter's note sits in a folder that is its own vault inside the
/// opened one (an `.obsidian` folder or `.okilum/vault.json` marks it). The outer
/// vault does not index it, but the tree opens its notes, so a relative Markdown
/// link there must open the file it names, within that nested vault only.
#[test]
fn markdown_links_inside_a_nested_vault_open_files_of_that_vault() {
    for marker in [".obsidian", ".okilum"] {
        let dir = tempfile::Builder::new()
            .prefix("okilum-nested-links-")
            .tempdir()
            .unwrap();
        let folder = dir.path().join("jira").join("SFDCI-189-agent-blocks");
        for (path, source) in [
            ("opus55.en.md", "# English\n"),
            ("opus55.md", "# Russian original\n"),
            ("Б.md", "# Б\n"),
            ("with space.md", "# Space\n"),
            ("sub/child.md", "# Child\n"),
        ] {
            let path = folder.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, source).unwrap();
        }
        std::fs::create_dir_all(folder.join(marker)).unwrap();
        if marker == ".okilum" {
            std::fs::write(folder.join(marker).join("vault.json"), "{}").unwrap();
        }
        std::fs::write(dir.path().join("jira").join("outer.md"), "# Outer\n").unwrap();
        let from = "jira/SFDCI-189-agent-blocks/opus55.en.md";
        let nested = "jira/SFDCI-189-agent-blocks";

        for (label, root) in [
            ("as given", dir.path().to_path_buf()),
            ("canonical", dir.path().canonicalize().unwrap()),
        ] {
            let vault = Vault::scan(&root).unwrap();
            assert!(vault.nested_boundary(from).is_some(), "{marker} {label}");
            for (link, expected) in [
                ("opus55.md", "opus55.md"),
                ("./opus55.md", "opus55.md"),
                ("%D0%91.md", "Б.md"),
                ("with%20space.md", "with space.md"),
                ("sub/child.md", "sub/child.md"),
                ("sub/../opus55.md", "opus55.md"),
                ("/sub/child.md", "sub/child.md"),
            ] {
                let expected = format!("{nested}/{expected}");
                let edit = document_links::resolve(link, false, &vault, from);
                assert_eq!(
                    (edit.status, edit.candidates.as_slice()),
                    ("resolved", [expected.clone()].as_slice()),
                    "{marker} {label}: Edit Ctrl+click on {link}: {edit:?}"
                );
                let mut prep = LinkPreparation::new(&vault, from, |path| {
                    let source = vault.read_note(path).map_err(|error| error.to_string())?;
                    Ok(target(&source))
                })
                .with_local_files();
                let (read, state) = prep.link(link, false);
                assert_eq!(
                    (state.status, read.candidates.as_slice()),
                    (LinkStatus::Resolved, [expected].as_slice()),
                    "{marker} {label}: Read click on {link}: {read:?} {state:?}"
                );
            }
            // Links without an extension stay unsupported, as everywhere.
            assert_eq!(
                document_links::resolve("opus55", false, &vault, from).status,
                "unsupported",
                "{marker} {label}"
            );
            // Missing files and files outside this nested vault stay closed.
            for link in ["missing.md", "../outer.md", "/../outer.md", "outer.md"] {
                let edit = document_links::resolve(link, false, &vault, from);
                assert_ne!(
                    edit.status, "resolved",
                    "{marker} {label}: {link}: {edit:?}"
                );
                let mut prep = LinkPreparation::new(&vault, from, |path| {
                    panic!("{marker} {label}: {link} loaded {path}")
                })
                .with_local_files();
                assert_ne!(
                    prep.link(link, false).1.status,
                    LinkStatus::Resolved,
                    "{marker} {label}: {link}"
                );
            }
            // The outer vault still cannot reach into the nested one.
            assert_ne!(
                document_links::resolve(
                    "SFDCI-189-agent-blocks/opus55.md",
                    false,
                    &vault,
                    "jira/outer.md"
                )
                .status,
                "resolved",
                "{marker} {label}"
            );
        }
    }
}
