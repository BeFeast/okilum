use super::*;

fn metadata_test_page(open: &Open, root: &std::path::Path) -> MetadataPage {
    MetadataPage {
        seen: (
            SourceStamp {
                document: 1,
                generation: 1,
            },
            4..4,
            true,
        ),
        query: open.query.clone(),
        root: root.into(),
        from: "note.md".into(),
        show_hidden: false,
        rows: MetadataPage::rows(open),
    }
}

#[test]
fn tail_metadata_enriches_only_the_visible_page_without_moving_selection() {
    let directory = tempfile::tempdir().unwrap();
    let query = LinkQuery {
        start: 2,
        caret: 4,
        query: "go".into(),
        kind: Kind::Note,
    };
    let mut items: Vec<_> = (0..20)
        .map(|n| {
            let mut item = row(&format!("note{n}"), &format!("note{n}"), "");
            item.path = format!("note{n}.md");
            item
        })
        .collect();
    // A badge from an older observation must clear if the source vanishes.
    items[15].badge = Some("obsolete".into());
    let mut open = Open {
        query,
        items,
        selected: 15,
    };
    let page = metadata_test_page(&open, directory.path());
    assert_eq!(page.rows.len(), MAX_ROWS);
    for (path, _) in &page.rows {
        std::fs::write(
            directory.path().join(path),
            "---\ntype: project\n---\n# Body\n",
        )
        .unwrap();
    }
    let cache = std::sync::Mutex::new(providers::MetadataCache::default());
    let updates = load_metadata(&page, &cache);
    assert_eq!(updates.len(), MAX_ROWS);
    assert!(apply_metadata(&mut open, &page, &page.seen, updates));
    assert_eq!(open.selected, 15);
    let mut stale = page.seen.clone();
    stale.0.generation += 1;
    assert!(
        !apply_metadata(&mut open, &page, &stale, load_metadata(&page, &cache)),
        "an unchanged query cannot authorize old-source metadata"
    );
    for (n, item) in open.items.iter().enumerate() {
        assert_eq!(
            item.badge.as_deref(),
            (8..16).contains(&n).then_some("project")
        );
        assert_eq!(item.path, format!("note{n}.md"), "ranking stays fixed");
    }
    // A different page rejects late enrichment entirely.
    open.selected = 16;
    assert!(!apply_metadata(
        &mut open,
        &page,
        &page.seen,
        load_metadata(&page, &cache)
    ));
    assert_eq!(open.selected, 16);
    open.selected = 15;
    std::fs::remove_file(directory.path().join("note15.md")).unwrap();
    assert!(apply_metadata(
        &mut open,
        &page,
        &page.seen,
        load_metadata(&page, &cache)
    ));
    assert_eq!(
        open.items[15].badge, None,
        "missing source cannot reuse a badge"
    );
}

#[test]
fn metadata_cache_skips_bytes_until_native_revision_changes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Plan.md");
    std::fs::write(&path, "---\ntype: project\n---\n").unwrap();
    let cache = std::sync::Mutex::new(providers::MetadataCache::default());
    METADATA_READS.with(|reads| reads.set(0));
    assert_eq!(
        cached_type_badge(directory.path(), "Plan.md", &cache).as_deref(),
        Some("project")
    );
    assert_eq!(
        METADATA_READS.with(|reads| reads.get()),
        1,
        "positive control: real prefix read"
    );
    for _ in 0..30 {
        assert_eq!(
            cached_type_badge(directory.path(), "Plan.md", &cache).as_deref(),
            Some("project")
        );
    }
    assert_eq!(
        METADATA_READS.with(|reads| reads.get()),
        1,
        "typing does not reopen unchanged notes"
    );
    let before = MetadataRevision::read(&path).unwrap();
    std::fs::write(&path, "---\ntype: contact\n---\n").unwrap();
    // This test exercises an observed revision change, not the host's
    // timestamp resolution: rapid same-size writes can share one tick.
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(before.modified + std::time::Duration::from_secs(2))
        .unwrap();
    assert_ne!(MetadataRevision::read(&path).unwrap(), before);
    assert_eq!(
        cached_type_badge(directory.path(), "Plan.md", &cache).as_deref(),
        Some("contact")
    );
    assert_eq!(
        METADATA_READS.with(|reads| reads.get()),
        2,
        "changed note read again"
    );
    std::fs::remove_file(&path).unwrap();
    assert_eq!(cached_type_badge(directory.path(), "Plan.md", &cache), None);
}

#[test]
fn metadata_cache_refreshes_same_size_same_mtime_rewrites() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Plan.md");
    std::fs::write(&path, "---\ntype: project\n---\n").unwrap();
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    let cache = std::sync::Mutex::new(providers::MetadataCache::default());
    assert_eq!(
        cached_type_badge(directory.path(), "Plan.md", &cache).as_deref(),
        Some("project")
    );
    let before = MetadataRevision::read(&path).unwrap();
    std::fs::write(&path, "---\ntype: contact\n---\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    if MetadataRevision::read(&path).unwrap() == before {
        // A coarse filesystem can hide an in-place rewrite completely.
        // Those changes invalidate the editor cache through the vault
        // watcher. Exercise native invalidation here with a replacement
        // whose size and mtime still match, without waiting for a tick.
        let replacement = directory.path().join("replacement.md");
        std::fs::write(&replacement, "---\ntype: contact\n---\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::rename(replacement, &path).unwrap();
    }
    let after = MetadataRevision::read(&path).unwrap();
    assert_eq!(after.len, before.len, "same-size rewrite");
    assert_eq!(after.modified, before.modified, "restored mtime");
    assert_ne!(after, before, "positive control: native revision changed");
    assert_eq!(
        cached_type_badge(directory.path(), "Plan.md", &cache).as_deref(),
        Some("contact")
    );
}

#[test]
fn metadata_prefix_bounds_reads_and_handles_a_partial_final_codepoint() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("large.md");
    let mut source = "---\ntype: project\n---\n".to_owned();
    source.push_str(&"x".repeat(MAX_METADATA_BYTES - source.len() - 1));
    source.push_str("🙂tail");
    std::fs::write(&path, source).unwrap();
    let prefix = metadata_prefix(directory.path(), &path).unwrap();
    assert!(prefix.len() <= MAX_METADATA_BYTES);
    assert_eq!(type_badge(&prefix).as_deref(), Some("project"));
}

#[test]
fn source_refresh_keeps_identity_across_pending_rows_and_reorders() {
    let query = LinkQuery {
        start: 2,
        caret: 4,
        query: "go".into(),
        kind: Kind::Note,
    };
    let a = row("Goals", "Goals", "");
    let b = row("Good", "Good", "");
    let mut open = None;
    let mut preferred = None;
    publish(
        &mut open,
        &mut preferred,
        query.clone(),
        vec![a.clone(), b.clone()],
    );
    open.as_mut().unwrap().selected = 1;
    publish(&mut open, &mut preferred, query.clone(), Vec::new());
    assert!(open.is_none(), "pending rows cannot accept stale source");
    // Multiple source edits may supersede workers before any rows return.
    publish(&mut open, &mut preferred, query.clone(), Vec::new());
    publish(
        &mut open,
        &mut preferred,
        query.clone(),
        vec![a.clone(), b.clone()],
    );
    assert_eq!(
        open.as_ref().unwrap().selected,
        1,
        "pending source refresh preserves the selected second row"
    );
    publish(&mut open, &mut preferred, query.clone(), Vec::new());
    publish(
        &mut open,
        &mut preferred,
        query.clone(),
        vec![b.clone(), a.clone()],
    );
    assert_eq!(open.as_ref().unwrap().selected, 0);
    assert_eq!(open.as_ref().unwrap().items[0].target, "Good");
    // If that choice disappears, select the first remaining current row.
    publish(&mut open, &mut preferred, query.clone(), Vec::new());
    publish(&mut open, &mut preferred, query.clone(), vec![a.clone()]);
    assert_eq!(open.as_ref().unwrap().items[0].target, "Goals");
    // A new trigger does not inherit the previous session's choice.
    let next = LinkQuery {
        start: 12,
        caret: 14,
        ..query
    };
    publish(&mut open, &mut preferred, next, vec![b, a]);
    assert_eq!(open.as_ref().unwrap().selected, 0);
}

#[test]
fn painted_click_cannot_retarget_after_source_edit_or_async_reorder() {
    let query = LinkQuery {
        start: 2,
        caret: 4,
        query: "go".into(),
        kind: Kind::Note,
    };
    let source = SourceStamp {
        document: 7,
        generation: 1,
    };
    let intent = RowIntent {
        query: query.clone(),
        source,
        path: String::new(),
        target: "Good".into(),
    };
    let mut open = Open {
        query,
        items: vec![row("Goals", "Goals", ""), row("Good", "Good", "")],
        selected: 0,
    };
    assert_eq!(intent.choice(&open, source), Some(1), "positive control");
    open.items.swap(0, 1);
    assert_eq!(
        intent.choice(&open, source),
        Some(0),
        "identity follows a reorder"
    );
    assert_eq!(
        intent.choice(
            &open,
            SourceStamp {
                generation: 2,
                ..source
            }
        ),
        None
    );
    assert_eq!(
        intent.choice(
            &open,
            SourceStamp {
                document: 8,
                ..source
            }
        ),
        None
    );
    open.query.query.push('d');
    assert_eq!(intent.choice(&open, source), None, "another query");
    open.query = intent.query.clone();
    open.items.remove(0);
    assert_eq!(intent.choice(&open, source), None, "removed candidate");
}

/// `|` is the caret.
fn at(text: &str) -> (String, usize) {
    let caret = text.find('|').unwrap();
    (text.replacen('|', "", 1), caret)
}

/// The caret is the last `|`, so an alias bar can come before it.
fn query(text: &str) -> Option<String> {
    let caret = text.rfind('|').unwrap();
    let text = format!("{}{}", &text[..caret], &text[caret + 1..]);
    link_query(&text, caret).map(|q| q.query)
}

#[test]
fn a_name_after_double_brackets_is_a_query() {
    assert_eq!(query("See [[|").as_deref(), Some(""));
    assert_eq!(query("See [[Pla|").as_deref(), Some("Pla"));
    assert_eq!(query("See [[Pla|]]").as_deref(), Some("Pla"));
    assert_eq!(query("See [[Work/Pl|an]] x").as_deref(), Some("Work/Pl"));
    assert_eq!(query("![[Diag|").as_deref(), Some("Diag"), "an embed too");
    assert_eq!(query("[[a]] and [[ש|").as_deref(), Some("ש"));
    // Positive controls for every refusal below.
    assert_eq!(query("[[Plan]] |"), None, "after a closed link");
    assert_eq!(query("[[Plan|alias|"), None, "in the alias");
    assert_eq!(
        query("[[Plan#Head|").as_deref(),
        Some("Head"),
        "in the heading"
    );
    assert_eq!(query("[[\nPlan|"), None, "another line");
    assert_eq!(query("Plan|"), None, "no brackets");
    assert_eq!(query("[Plan|"), None, "one bracket");
    assert_eq!(query("`[[Pla|`"), None, "inline code");
    assert_eq!(query(r"\[[Pla|"), None, "escaped opener");
    assert_eq!(
        query("``x\nx`` [[Pla|").as_deref(),
        Some("Pla"),
        "after multiline inline code"
    );
    assert_eq!(query("``` \n[[Pla|\n```"), None, "fenced code");
    assert_eq!(query("---\na: [[Pla|\n---\n"), None, "front matter");
    assert_eq!(
        query("`x` [[Pla|").as_deref(),
        Some("Pla"),
        "after a code span"
    );
    assert_eq!(
        query("```\nx\n```\n[[Pla|").as_deref(),
        Some("Pla"),
        "after a fence"
    );
    let long = format!("[[{}|", "a".repeat(MAX_QUERY_CHARS + 1));
    assert_eq!(query(&long), None);
}

fn vault(paths: &[&str]) -> Arc<Vault> {
    Arc::new(Vault::from_note_paths(paths.iter().map(|p| p.to_string())))
}

fn titles(found: &[Candidate]) -> Vec<&str> {
    found.iter().map(|c| c.path.as_str()).collect()
}

#[test]
fn issue2847_underscore_paths_are_offered_with_hidden_files_off() {
    let index = Index::new(
        vault(&[
            "_Private/Target.md",
            "_Assets/Target template.md",
            "@Private/Target.md",
            ".hidden/Target.md",
            "Here.md",
        ]),
        false,
    );
    let results = index.search("Target", "Here.md");
    assert_eq!(titles(&results).len(), 2);
    assert!(titles(&results).contains(&"_Private/Target.md"));
    assert!(titles(&results).contains(&"_Assets/Target template.md"));
    let shown = Index::new(index.vault.clone(), true);
    assert_eq!(shown.search("Target", "Here.md").len(), 4);
}

#[test]
fn notes_rank_by_how_their_name_matches() {
    let index = Index::new(
        vault(&[
            "Archive/Old roadmap.md",
            "Road.md",
            "Roadmap 2027.md",
            "Projects/Railroad.md",
            "Projects/roadcanary/notes.md",
            "Unrelated.md",
            "Here.md",
            ".hidden/Road trip.md",
        ]),
        false,
    );
    assert_eq!(
        titles(&index.search("road", "Here.md")),
        [
            "Road.md",
            "Roadmap 2027.md",
            "Archive/Old roadmap.md",
            "Projects/Railroad.md",
            "Projects/roadcanary/notes.md",
        ]
    );
    assert_eq!(
        titles(&index.search("ROADM", "Here.md")).len(),
        2,
        "any case"
    );
    assert!(index.search("zzz", "Here.md").is_empty());
    // The note being edited is not offered; hidden folders stay hidden.
    assert!(titles(&index.search("here", "Here.md")).is_empty());
    assert_eq!(titles(&index.search("here", "Road.md")), ["Here.md"]);
    let shown = Index::new(index.vault.clone(), true);
    assert!(titles(&shown.search("trip", "Here.md")).contains(&".hidden/Road trip.md"));
    // Nothing typed: the note's own folder first, at most a page.
    let many: Vec<String> = (0..20).map(|n| format!("Other/n{n:02}.md")).collect();
    let mut paths: Vec<&str> = many.iter().map(String::as_str).collect();
    paths.extend(["Mine/Here.md", "Mine/Sibling.md"]);
    let found = Index::new(vault(&paths), false).search("", "Mine/Here.md");
    assert_eq!(found.len(), 21);
    assert_eq!(found[0].path, "Mine/Sibling.md");
    assert_eq!(found[0].folder, "Mine");
}

#[test]
fn the_target_is_the_shortest_unambiguous_name() {
    let v = vault(&[
        "Work/Plan.md",
        "Home/Plan.md",
        "Work/Solo.md",
        "a/b/Deep.md",
    ]);
    assert_eq!(target_for(&v, "Work/Solo.md", ""), "Solo");
    assert_eq!(target_for(&v, "Work/Plan.md", ""), "Work/Plan");
    assert_eq!(target_for(&v, "Home/Plan.md", ""), "Home/Plan");
    assert_eq!(target_for(&v, "a/b/Deep.md", ""), "Deep");
    let found = Index::new(v.clone(), false).search("plan", "Work/Solo.md");
    assert_eq!(
        found.iter().map(|c| c.target.as_str()).collect::<Vec<_>>(),
        ["Home/Plan", "Work/Plan"]
    );
    // Every written target resolves back to the chosen note (positive control).
    for c in &found {
        assert!(matches!(
            v.resolve_from(&c.target, "Work/Solo.md"),
            okilum_core::vault::Resolution::Resolved { path: p } if p == c.path
        ));
    }
}

fn complete(text: &str, target: &str) -> String {
    let (text, caret) = at(text);
    let query = link_query(&text, caret).unwrap();
    let (edits, caret) = completion(&text, &query, target);
    let mut out = lists::apply(&text, &edits);
    out.insert(caret, '|');
    out
}

#[test]
fn completion_writes_the_name_and_closes_the_link_once() {
    assert_eq!(complete("See [[Pl|", "Plan"), "See [[Plan]]|");
    assert_eq!(complete("See [[Pl|]] more", "Plan"), "See [[Plan]]| more");
    assert_eq!(complete("[[Pl|xx]]", "Work/Plan"), "[[Work/Plan]]|");
    assert_eq!(complete("[[Pl|an|alias]]", "Plan"), "[[Plan||alias]]");
    assert_eq!(complete("[[Pl|#Goals]]", "Plan"), "[[Plan|#Goals]]");
    assert_eq!(
        complete("[[Pl| rest of line", "Plan"),
        "[[Plan]]| rest of line"
    );
    assert_eq!(complete("[[Pl|\r\nnext", "Plan"), "[[Plan]]|\r\nnext");
    assert_eq!(complete("[[ש|", "שלום"), "[[שלום]]|");
}

#[test]
fn headings_use_unsaved_source_and_never_choose_ambiguous_targets() {
    let v = vault(&["note.md", "a/Plan.md", "b/Plan.md"]);
    let (text, caret) = at("# Goals\n\n[[#Go|");
    let q = link_query(&text, caret).unwrap();
    let rows = enrich(&v, "note.md", Some(&text), &q, Vec::new());
    assert_eq!(
        rows.iter().map(|r| r.target.as_str()).collect::<Vec<_>>(),
        ["#Goals"]
    );
    let (edits, _) = completion(&text, &q, &rows[0].target);
    assert_eq!(lists::apply(&text, &edits), "# Goals\n\n[[#Goals]]");
    let ambiguous = link_query("[[Plan#Go", 9).unwrap();
    assert!(enrich(&v, "note.md", Some(&text), &ambiguous, Vec::new()).is_empty());
    let duplicate = "# Goals\n# Goals\n[[#Go";
    let q = link_query(duplicate, duplicate.len()).unwrap();
    assert!(enrich(&v, "note.md", Some(duplicate), &q, Vec::new()).is_empty());
    for marked in ["` :smi|`", "```\n/ta|\n```", "---\ntype: :smi|\n---"] {
        let (text, caret) = at(marked);
        assert!(link_query(&text, caret).is_none(), "{marked}");
    }
}

#[test]
fn note_rows_read_type_metadata_and_heading_rows_read_the_resolved_note() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("Plan.md"),
        "---\ntype: project\n---\n# Goals\n",
    )
    .unwrap();
    let mut v = Vault::from_note_paths(["Plan.md".into(), "note.md".into()]);
    v.root = directory.path().into();
    let v = Arc::new(v);
    let q = link_query("[[Pla", 5).unwrap();
    let candidates = Index::new(v.clone(), false).search("Pla", "note.md");
    let mut open = Open {
        query: q.clone(),
        items: candidates,
        selected: 0,
    };
    let page = MetadataPage {
        seen: (
            SourceStamp {
                document: 1,
                generation: 1,
            },
            5..5,
            true,
        ),
        query: q,
        root: v.root.clone(),
        from: "note.md".into(),
        show_hidden: false,
        rows: MetadataPage::rows(&open),
    };
    let cache = std::sync::Mutex::new(providers::MetadataCache::default());
    assert!(apply_metadata(
        &mut open,
        &page,
        &page.seen,
        load_metadata(&page, &cache)
    ));
    assert_eq!(open.items.len(), 1);
    assert_eq!(open.items[0].badge.as_deref(), Some("project"));
    let q = link_query("[[Plan#Go", 9).unwrap();
    let rows = enrich(&v, "note.md", None, &q, Vec::new());
    assert_eq!(rows[0].target, "Plan#Goals");
    let q = link_query("/dat", 4).unwrap();
    let rows = catalog(&q);
    assert_eq!(rows[0].title, "date");
    assert!(chrono::NaiveDate::parse_from_str(&rows[0].target, "%Y-%m-%d").is_ok());
}

#[test]
fn named_heading_source_rejects_changed_missing_and_unsupported_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Plan.md");
    std::fs::write(&path, "# Goals\r\n").unwrap();
    let (proof, text) = HeadingSource::read(directory.path(), "Plan.md").unwrap();
    assert_eq!(
        text, "# Goals\r\n",
        "exact resident source positive control"
    );
    assert!(proof.current());
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::write(&path, "# Other\r\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    assert!(
        !proof.current(),
        "same size/mtime does not reuse old headings"
    );
    let (replacement, _) = HeadingSource::read(directory.path(), "Plan.md").unwrap();
    assert!(replacement.current(), "new revision remains readable");
    std::fs::remove_file(&path).unwrap();
    assert!(!replacement.current());
    std::fs::write(&path, [0xff, b'\n']).unwrap();
    assert!(HeadingSource::read(directory.path(), "Plan.md").is_none());
    std::fs::File::create(&path)
        .unwrap()
        .set_len(HeadingSource::MAX_BYTES + 1)
        .unwrap();
    assert!(HeadingSource::read(directory.path(), "Plan.md").is_none());
    assert!(HeadingSource::read(directory.path(), ".").is_none());
}

#[cfg(unix)]
#[test]
fn named_heading_source_cannot_follow_an_outside_replacement() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let path = root.join("Plan.md");
    std::fs::write(&path, "# Owned\n").unwrap();
    let (proof, _) = HeadingSource::read(&root, "Plan.md").unwrap();
    assert!(proof.current(), "contained regular file positive control");
    let outside = directory.path().join("outside.md");
    std::fs::write(&outside, "# Foreign\n").unwrap();
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&outside, &path).unwrap();
    assert!(!proof.current());
    assert!(HeadingSource::read(&root, "Plan.md").is_none());
    assert_eq!(std::fs::read_to_string(outside).unwrap(), "# Foreign\n");
}

#[test]
fn painted_heading_row_keeps_the_resolved_note_identity() {
    let query = link_query("[[Plan#Go", 9).unwrap();
    let source = SourceStamp {
        document: 7,
        generation: 1,
    };
    let mut candidate = row("Goals", "Plan#Goals", "");
    candidate.path = "a/Plan.md".into();
    let intent = RowIntent {
        query: query.clone(),
        source,
        path: candidate.path.clone(),
        target: candidate.target.clone(),
    };
    let mut open = Open {
        query,
        items: vec![candidate],
        selected: 0,
    };
    assert_eq!(intent.choice(&open, source), Some(0));
    open.items[0].path = "b/Plan.md".into();
    assert_eq!(
        intent.choice(&open, source),
        None,
        "same display text cannot retarget a painted heading to another note"
    );
}

#[test]
fn completion_obeys_at_hiding_without_hiding_inventory() {
    let vault = Arc::new(Vault::from_note_paths(
        ["Area/@index.md", "@Private/y.md", "Visible.md"]
            .into_iter()
            .map(str::to_owned),
    ));
    assert!(Index::new(vault.clone(), false)
        .search("y", "Visible.md")
        .is_empty());
    assert_eq!(
        Index::new(vault, true).search("y", "Visible.md")[0].path,
        "@Private/y.md"
    );
}
