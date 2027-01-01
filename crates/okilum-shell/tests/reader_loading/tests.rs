use gpui::*;
use gpui_component::text::{SelectionFormat, TextView, TextViewState};
use okilum_core::{Searcher, Vault, VaultWatcher};
use okilum_shell::reader_loading_fixture::*;
use okilum_shell_kit::{reader_history, reader_layout, reader_sidebar};
use okilum_shell_platform::diagnostic_trace as reader_diagnostics;
use okilum_shell_platform::reader_cache::{self, validate_external_cache};
use okilum_shell_text::markdown_style::note_outline;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

macro_rules! diagnostic_error {
    ($($arg:tt)*) => {{
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}
use gpui_component::WindowExt;

// Exercise a failed read through the real asynchronous candidate-publication
// path, independently of runner identity and platform file-sharing rules.
struct DeniedNote {
    read: FirstDocumentRead,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}
impl DeniedNote {
    fn new(path: PathBuf) -> Self {
        std::fs::write(&path, "# Unreadable candidate\n").unwrap();
        assert!(
            path.is_file(),
            "the candidate is a note, not an empty vault"
        );
        let path = path.canonicalize().unwrap();
        let expected_path = path.clone();
        let read: FirstDocumentRead = Arc::new(move |requested| {
            assert_eq!(
                requested, expected_path,
                "only the failed candidate is injected"
            );
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "synthetic candidate read denial",
            ))
        });
        // Probe the same injected read used by the worker, without counting
        // the probe as evidence that the asynchronous path actually fired.
        let error = read(&path).expect_err("positive control: injected read must fail");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "positive control: the expected I/O failure, not decoding"
        );
        Self {
            read,
            calls: Default::default(),
        }
    }

    fn inject(&self, mut opts: Opts) -> Opts {
        let read = self.read.clone();
        let calls = self.calls.clone();
        opts.first_document_read = Some(Arc::new(move |path| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            read(path)
        }));
        opts
    }

    fn assert_fired(&self) {
        assert!(
            self.calls.load(std::sync::atomic::Ordering::SeqCst) > 0,
            "positive control: the candidate worker actually attempted the failing read"
        );
    }
}

#[gpui::test]
fn damaged_utf8_opens_read_only_without_attention_and_stays_searchable(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let path = root.join("Damaged.md");
    let mut bytes = b"# Synthetic note\n\nencodingcanary Before ".to_vec();
    bytes.push(0xff);
    bytes.extend_from_slice(b" After\n");
    std::fs::write(&path, &bytes).unwrap();
    std::fs::write(root.join("Valid.md"), "# Valid\n\nLiteral \u{fffd}\n").unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("Damaged.md".into()),
                session_directory: Some(fixture.path().join("state")),
                index_dir: Some(fixture.path().join("index")),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    reader.update_in(visual, |r, window, cx| {
        assert!(r.document_ready());
        assert_eq!(*r.current_rel(), "Damaged.md");
        assert!(r.note_source().contains("encodingcanary"));
        assert!(r.note_source().contains('\u{fffd}'));
        assert!(r.note_encoding().read_only());
        assert!(r.note_canonical_source().is_none());
        assert_eq!(
            r.searcher()
                .as_ref()
                .unwrap()
                .search("encodingcanary", 10)
                .unwrap()
                .len(),
            1
        );
        r.toggle_source(window, cx);
        r.open_live_preview(window, cx);
        assert!(
            r.editing().is_none(),
            "neither editing entry accepts lossy text"
        );
        assert!(r.save_source(cx)); // Saving without an editor is a no-op.
        r.show_unreadable_items(window, cx);
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("note-encoding-notice").is_some());
    assert!(visual.debug_bounds("reader-attention-items").is_none());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    // A real, valid replacement character must not make another note read-only.
    reader.update_in(visual, |r, window, cx| {
        r.open_note("Valid.md", None, window, cx)
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window, cx| {
        assert_eq!(*r.current_rel(), "Valid.md");
        assert!(!r.note_encoding().read_only());
        r.toggle_source(window, cx);
        assert!(r.editing().is_some());
        assert!(r.save_source(cx));
        r.toggle_source(window, cx);
        // Positive control: ordinary I/O errors still open the attention dialog.
        Arc::make_mut(r.vault_mut())
            .unreadable
            .push(okilum_core::vault::UnreadableEntry {
                path: root.join("Unavailable.md"),
                operation: "read note",
                error: "Permission denied (synthetic)".into(),
            });
        r.show_unreadable_items(window, cx);
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds("note-encoding-notice").is_none());
    assert!(visual.debug_bounds("reader-attention-items").is_some());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn delimited_quick_open_has_no_markdown_projection_or_recursive_index() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("folder");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("unrelated.md"), "# Not a CSV header\n").unwrap();
    let source = b"\xef\xbb\xbfname,value\r\nhello,42\r\n";
    for name in ["sheet.csv", "sheet.TSV", "sheet.txt"] {
        let path = root.join(name);
        std::fs::write(&path, source).unwrap();
        let Event::First {
            intent,
            vault,
            document,
            searcher,
            snapshot,
            cache_lease,
            ..
        } = prepare_first(
            &Opts {
                open_path: Some(path.clone()),
                ..Default::default()
            },
            &Cancellation::default(),
        )
        .unwrap()
        else {
            panic!("first publication")
        };
        assert!(intent.single_file && vault.single_file);
        assert_eq!(intent.note.as_deref(), Some(name));
        assert!(vault.notes.is_empty());
        let (_, document) = document.unwrap();
        assert!(document.source.is_empty() && document.canonical_source.is_none());
        assert!(searcher.is_none() && snapshot.is_none() && cache_lease.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), source);
    }
    let Event::First { document, .. } = prepare_first(
        &Opts {
            open_path: Some(root.join("unrelated.md")),
            ..Default::default()
        },
        &Cancellation::default(),
    )
    .unwrap() else {
        panic!("Markdown positive control")
    };
    assert!(document.unwrap().1.source.contains("Not a CSV header"));
    assert!(!root.join(".okilum-index").exists());
}

#[gpui::test]
fn delimited_quick_file_mounts_table_and_exact_editor(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let path = fixture.path().join("sheet.tsv");
    let source = "name\tvalue\r\nשלום\t42\r\n";
    std::fs::write(&path, source).unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let entity = new_reader(
            Opts {
                open_path: Some(path.clone()),
                session_directory: Some(fixture.path().join("state")),
                ..Default::default()
            },
            window,
            cx,
        );
        reader = Some(entity.clone());
        root_view(&entity, window, cx)
    });
    let reader = reader.unwrap();
    visual.run_until_parked();
    assert!(visual.debug_bounds("delimited-cell-1-0").is_some());
    reader.update_in(visual, |r, window, cx| {
        assert!(*r.single_file());
        assert_eq!(r.selected_file(), "sheet.tsv");
        assert!(r.searcher().is_none() && r.watcher().is_some());
        assert!(r.file_preview_has_table(cx));
        r.toggle_source(window, cx);
        assert_eq!(r.editing().unwrap().read(cx).value().as_ref(), source);
        assert!(r.save_source(cx));
        r.toggle_source(window, cx);
        assert!(r.file_preview_has_table(cx));
    });
    assert_eq!(std::fs::read(path).unwrap(), source.as_bytes());
}
use ::core::prelude::v1::test;

struct TestDirectory(PathBuf);
impl TestDirectory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("okilum-review-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[gpui::test]
fn canonical_source_refreshes_frontmatter_and_close_rejects_pending_snapshot(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let initial = "\u{feff}---\r\ntype: dashboard\r\nview: tasks\r\n---\r\n# Same body\r\n";
    let changed = initial.replace("view: tasks", "view: future-view");
    std::fs::write(root.join("Dashboard.md"), initial).unwrap();
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("Dashboard.md".into()),
                index_dir: Some(fixture.path().join("index")),
                session_directory: Some(fixture.path().join("state")),
                panel_settings_override: Some(fixture.path().join("panels.json")),
                ..Default::default()
            },
            window,
            cx,
        );
        reader = Some(view.clone());
        root_view(&view, window, cx)
    });
    let reader = reader.unwrap();
    visual.run_until_parked();
    let (old_snapshot, rendered) = reader.read_with(visual, |r, _| {
        assert_eq!(r.note_canonical_source().as_deref(), Some(initial));
        (
            r.note_canonical_source().clone().unwrap(),
            r.note_source().clone(),
        )
    });
    // The worker must use this accepted inventory snapshot, not reopen the
    // older file on disk. Only frontmatter differs; rendered body is equal.
    let sources = std::collections::HashMap::from([("Dashboard.md".into(), changed.clone())]);
    reader.update_in(visual, |r, window, cx| {
        r.reconcile_inventory_document(
            &std::collections::HashMap::from([(
                "Dashboard.md".into(),
                initial.replace("view: tasks", "view: stale-view"),
            )]),
            window,
            cx,
        );
        r.reconcile_inventory_document(&sources, window, cx);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_eq!(*r.note_source(), rendered);
        assert_eq!(r.note_canonical_source().as_deref(), Some(changed.as_str()));
        assert_eq!(
            old_snapshot.as_ref(),
            initial,
            "retained evidence stays immutable"
        );
        assert_eq!(
            *r.properties(),
            okilum_core::properties::parse(
                okilum_core::properties::frontmatter_block(&changed).unwrap()
            )
        );
        assert!(matches!(
            okilum_core::typed_view::select(
                r.note_canonical_source().as_deref().unwrap(),
                &Default::default()
            ),
            okilum_core::typed_view::Selection::Fallback(_)
        ));
    });
    assert_eq!(
        std::fs::read_to_string(root.join("Dashboard.md")).unwrap(),
        initial
    );
    // Reverting to the already displayed bytes still cancels older work.
    reader.update_in(visual, |r, window, cx| {
        r.reconcile_inventory_document(
            &std::collections::HashMap::from([("Dashboard.md".into(), initial.into())]),
            window,
            cx,
        );
        r.reconcile_inventory_document(&sources, window, cx);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_eq!(r.note_canonical_source().as_deref(), Some(changed.as_str()));
    });
    // Shared-session fallback has no retained source map. Its worker must
    // publish canonical bytes from the same read as the rendered document.
    reader.update_in(visual, |r, window, cx| {
        r.reconcile_published_document(window, cx);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_eq!(r.note_canonical_source().as_deref(), Some(initial));
        assert_eq!(*r.note_source(), rendered);
    });
    reader.update_in(visual, |r, window, cx| {
        r.reconcile_inventory_document(&sources, window, cx);
        r.close_note(window, cx);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert!(r.current_rel().is_empty());
        assert!(
            r.note_canonical_source().is_none(),
            "late preparation cannot revive a closed note"
        );
    });
}

#[gpui::test]
fn cache_is_bound_to_new_vault_before_background_ready(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = TestDirectory::new();
    let a = temp.path().join("a");
    let b = temp.path().join("b");
    for root in [&a, &b] {
        std::fs::create_dir(root).unwrap();
        std::fs::write(root.join("start.md"), "# Start").unwrap();
    }
    let a = a.canonicalize().unwrap();
    let b = b.canonicalize().unwrap();
    let opts_for = |root: &Path| Opts {
        vault: Some(root.to_owned()),
        cache_base_override: Some(temp.path().join("os-cache")),
        session_directory: Some(temp.path().join("state")),
        ..Default::default()
    };
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let v = new_reader(opts_for(&a), window, cx);
        reader = Some(v.clone());
        root_view(&v, window, cx)
    });
    let reader = reader.unwrap();
    visual.run_until_parked();
    let old_lease = reader.read_with(visual, |v, _| {
        Arc::downgrade(v.cache_lease().as_ref().unwrap())
    });
    assert!(
        old_lease.upgrade().is_some(),
        "positive control: published old-root lease"
    );
    let old_cache = reader.read_with(visual, |v, _| v.index_dir().clone().unwrap());
    let (release, hold) = async_channel::bounded(1);
    let mut opts = opts_for(&b);
    opts.preparation_hold = Some(hold);
    let new_cache = reader_open::cache_path_for(&b, &opts).unwrap();
    reader.update_in(visual, |v, window, cx| v.start_loading(opts, window, cx));
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(v.document_ready() && *v.loading().active());
        assert_eq!(*v.vault_root(), b);
        let lease = v.cache_lease().as_ref().unwrap();
        assert_eq!(lease.root, b);
        assert_eq!(lease.path, new_cache);
        assert!(
            old_lease.upgrade().is_none(),
            "new publication releases predecessor lease"
        );
        assert_ne!(
            old_cache, new_cache,
            "positive control: vault-scoped cache paths"
        );
        assert_eq!(
            v.index_dir().as_ref(),
            Some(&new_cache),
            "Retry/Rescan must not reuse the previous vault's cache before Ready"
        );
    });
    release.try_send(()).unwrap();
    visual.run_until_parked();
    let published_lease = reader.read_with(visual, |v, _| {
        Arc::downgrade(v.cache_lease().as_ref().unwrap())
    });
    let empty = temp.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    // Actual read denial must preserve the published vault/cache; damaged
    // encoding is admitted read-only and is no longer a failed candidate.
    let denied = DeniedNote::new(empty.join("bad.md"));
    let empty = empty.canonicalize().unwrap();
    let opts = denied.inject(opts_for(&empty));
    let unused_cache = reader_open::cache_path_for(&empty, &opts).unwrap();
    reader.update_in(visual, |v, window, cx| v.start_loading(opts, window, cx));
    visual.run_until_parked();
    denied.assert_fired();
    reader.read_with(visual, |v, _| {
        assert_eq!(*v.vault_root(), b);
        assert_eq!(v.index_dir().as_ref(), Some(&new_cache));
        assert!(published_lease.upgrade().is_some());
        assert!(v.loading().opts().cache_lease.is_none());
    });
    assert!(
        !unused_cache.exists(),
        "failed candidate creates no empty recent cache"
    );
}

#[test]
fn quick_file_open_discards_a_foreign_candidate_lease() {
    let temp = TestDirectory::new();
    let a = temp.path().join("a");
    let b = temp.path().join("b");
    for root in [&a, &b] {
        std::fs::create_dir(root).unwrap();
        std::fs::write(root.join("start.md"), "# Start").unwrap();
    }
    let a = a.canonicalize().unwrap();
    let b = b.canonicalize().unwrap();
    let mut opts = Opts {
        open_path: Some(b.join("start.md")),
        cache_base_override: Some(temp.path().join("os-cache")),
        ..Default::default()
    };
    let old_path = reader_open::cache_path_for(&a, &opts).unwrap();
    opts.cache_lease = Some(Arc::new(
        reader_cache::Lease::acquire(old_path.clone(), &a).unwrap(),
    ));
    opts.cache_lease.as_ref().unwrap().mark_published().unwrap();
    assert!(old_path.exists(), "published vault cache positive control");
    let quick_cache = reader_open::cache_path_for(&b, &opts).unwrap();
    let Event::First {
        intent,
        cache_lease,
        ..
    } = prepare_first_with_last_document(&opts, &Cancellation::default(), |_| Ok(None)).unwrap()
    else {
        unreachable!()
    };
    assert!(cache_lease.is_none());
    assert!(intent.single_file);
    assert_eq!(intent.root, b);
    assert!(old_path.exists(), "existing published cache remains intact");
    assert!(!quick_cache.exists(), "quick open never creates its cache");
}

#[gpui::test]
fn switching_vaults_reuses_each_tree_last_document_and_search_before_reconcile(
    cx: &mut TestAppContext,
) {
    warm_switch_fixture(cx, 16);
}

#[gpui::test]
#[ignore = "same-host 5001-note warm-switch profile"]
fn five_thousand_note_warm_switch_profile(cx: &mut TestAppContext) {
    warm_switch_fixture(cx, 5001);
}

fn warm_switch_fixture(cx: &mut TestAppContext, count: usize) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = TestDirectory::new();
    let roots: Vec<_> = ["a", "b"]
        .into_iter()
        .map(|name| {
            let root = temp.path().join(name);
            std::fs::create_dir(&root).unwrap();
            for n in 0..count {
                std::fs::write(
                    root.join(format!("{n:05}.md")),
                    format!(
                        "# {name} {n}\n\n{}",
                        if name == "a" {
                            "orchardvaultsentinel"
                        } else {
                            "mountainvaultsentinel"
                        }
                    ),
                )
                .unwrap();
            }
            root.canonicalize().unwrap()
        })
        .collect();
    let opts_for = |root: &Path, note: Option<String>| Opts {
        vault: Some(root.to_owned()),
        note,
        cache_base_override: Some(temp.path().join("os-cache")),
        session_directory: Some(temp.path().join("state")),
        ..Default::default()
    };
    let note = format!("{:05}.md", count - 1);
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let v = new_reader(opts_for(&roots[0], Some(note.clone())), window, cx);
        reader = Some(v.clone());
        root_view(&v, window, cx)
    });
    let reader = reader.unwrap();
    visual.run_until_parked();
    reader.update_in(visual, |v, window, cx| {
        v.start_loading(opts_for(&roots[1], Some("00000.md".into())), window, cx)
    });
    visual.run_until_parked();
    for index in [0, 1, 0] {
        let root = &roots[index];
        let expected = if index == 0 { &note } else { "00000.md" };
        let (release, hold) = async_channel::bounded(1);
        let mut opts = opts_for(root, None);
        opts.preparation_hold = Some(hold);
        let started = std::time::Instant::now();
        reader.update_in(visual, |v, window, cx| v.start_loading(opts, window, cx));
        visual.run_until_parked();
        let first = started.elapsed();
        reader.read_with(visual, |v, cx| {
            assert!(v.document_ready() && *v.loading().warm() && *v.loading().active());
            assert_eq!(*v.vault_root(), *root);
            assert_eq!(*v.current_rel(), expected);
            assert_eq!(
                v.vault().notes.len(),
                count,
                "full cached tree before reconcile"
            );
            assert!(v.vault().inventory_scanned);
            assert_eq!(v.content().read(cx).preparation_status(), Some(Ok(())));
            let own = if index == 0 {
                "orchardvaultsentinel"
            } else {
                "mountainvaultsentinel"
            };
            let other = if index == 0 {
                "mountainvaultsentinel"
            } else {
                "orchardvaultsentinel"
            };
            let search = v
                .searcher()
                .as_ref()
                .expect("saved search available before reconcile");
            assert!(!search.search(own, 1).unwrap().is_empty());
            assert!(
                search.search(other, 1).unwrap().is_empty(),
                "no predecessor-root results"
            );
        });
        diagnostic_error!(
            "{count}-note warm switch to vault {index}: first_usable={first:?}; background held; native timing NOT_RUN"
        );
        release.try_send(()).unwrap();
        visual.run_until_parked();
    }
}

/// The wait between staging the first note and publishing it has its own
/// diagnostic, split by cause, and the outline is scanned beside the
/// parse instead of on the UI thread at publication (#3073).
#[gpui::test]
fn first_note_preparation_is_traced_and_publishes_the_background_outline(cx: &mut TestAppContext) {
    cx.update(test_init);
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    let state = temp.path().join("state");
    std::fs::create_dir(&root).unwrap();
    let note = "# Outline control\n\nText.\n\n```text\nplain\n```\n\n> # Quoted heading\n\n## Second section\n";
    std::fs::write(root.join("first.md"), note).unwrap();
    let trace = reader_diagnostics::Trace::new(Some(state.clone()), None);
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("first.md".into()),
                diagnostics: Some(trace),
                index_dir: Some(temp.path().join("cache")),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    let mut prepare = None;
    for _ in 0..500 {
        visual.run_until_parked();
        let text = std::fs::read_to_string(state.join("reader-diagnostic.log")).unwrap_or_default();
        prepare = text
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event["phase"] == "note_open_prepare");
        if prepare.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let details = prepare.expect("note_open_prepare logged")["details"].clone();
    for key in ["duration_ms", "parse_ms", "code_languages_ms", "outline_ms"] {
        assert!(
            details[key].as_f64().is_some_and(|ms| ms >= 0.),
            "{key}: {details}"
        );
    }
    assert!(details["duration_ms"].as_f64() >= details["parse_ms"].as_f64());
    assert!(details["bytes"].as_u64().is_some_and(|bytes| bytes > 0));
    reader.read_with(visual, |r, _| {
        assert_eq!(*r.current_rel(), "first.md");
        // The background outline is the one published, container filter included.
        assert_eq!(
            r.outline()
                .iter()
                .map(|h| h.text.as_str())
                .collect::<Vec<_>>(),
            ["Outline control", "Second section"]
        );
        assert_eq!(*r.outline(), note_outline(r.note_source()));
    });
}

#[gpui::test]
fn folder_picker_open_binds_worker_and_ui_diagnostics_to_resolved_root(cx: &mut TestAppContext) {
    cx.update(test_init);
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    let state = temp.path().join("state");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("first.md"), "# Positive control").unwrap();
    let trace = reader_diagnostics::Trace::new(Some(state.clone()), None);
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = new_reader(
            Opts {
                open_path: Some(root.clone()),
                diagnostics: Some(trace),
                index_dir: Some(temp.path().join("cache")),
                ..Default::default()
            },
            window,
            cx,
        );
        root_view(&view, window, cx)
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let expected = okilum_core::vault::display_path(&root.canonicalize().unwrap());
    let mut events = Vec::new();
    for _ in 0..100 {
        let text = std::fs::read_to_string(state.join("reader-diagnostic.log")).unwrap_or_default();
        events = text
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .collect();
        if events.iter().any(|event| event["phase"] == "vault_ready") {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    for phase in [
        "first_worker_ready",
        "reconcile_stats",
        "first_ui_stage",
        "vault_ready",
    ] {
        let event = events
            .iter()
            .find(|event| event["phase"] == phase)
            .unwrap_or_else(|| panic!("missing positive control phase {phase}"));
        assert_eq!(event["vault"], expected, "resolved context for {phase}");
    }
}

#[test]
fn search_publication_failure_still_persists_warm_inventory_and_sources() {
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    let cache = temp.path().join("cache");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(root.join("last.md"), "# Last\n\npositivecontrol [[target]]").unwrap();
    std::fs::write(root.join("target.md"), "# Target").unwrap();
    // Deny only search publication; the source-bank directory is writable.
    std::fs::write(cache.join("generations"), "search publication obstruction").unwrap();
    let before = source_manifest(&root);
    let opts = Opts {
        vault: Some(root.clone()),
        note: Some("last.md".into()),
        index_dir: Some(cache.clone()),
        ..Default::default()
    };
    let (send, _receive) = async_channel::unbounded();
    let mut reads = 0;
    let Event::Ready {
        searcher: Some(searcher),
        warnings,
        ..
    } = prepare_rest_with_io(
        &root,
        &opts,
        &Cancellation::default(),
        &send,
        &mut |path| {
            reads += 1;
            std::fs::read(path)
        },
        |_| Err(anyhow::anyhow!("test watcher unavailable")),
        MAX_MEMORY_SEARCH_BYTES,
    )
    .unwrap()
    else {
        panic!("Ready with memory search")
    };
    assert_eq!(reads, 2, "cold source-read positive control");
    assert!(warnings
        .iter()
        .any(|w| w.operation == "persist search cache"));
    assert_eq!(searcher.search("positivecontrol", 10).unwrap().len(), 1);
    let saved = okilum_core::vault::warm::Snapshot::load_checked(&cache, &root).unwrap();
    assert!(
        saved.search_generation.is_none(),
        "never persist a nonexistent disk generation"
    );
    assert_eq!(
        saved.source("last.md").as_deref(),
        Some("# Last\n\npositivecontrol [[target]]")
    );
    let Event::First {
        vault,
        document,
        searcher,
        ..
    } = prepare_first(&opts, &Cancellation::default()).unwrap()
    else {
        panic!("warm First")
    };
    assert!(vault.inventory_scanned);
    assert_eq!(vault.notes.len(), 2);
    assert!(document.unwrap().1.source.contains("positivecontrol"));
    assert!(searcher.is_none());
    let Event::Ready { .. } = prepare_rest_with_io(
        &root,
        &opts,
        &Cancellation::default(),
        &send,
        &mut |_| panic!("unchanged precise source must be reused despite search failure"),
        |_| Err(anyhow::anyhow!("test watcher unavailable")),
        MAX_MEMORY_SEARCH_BYTES,
    )
    .unwrap() else {
        panic!("warm Ready")
    };
    assert_eq!(source_manifest(&root), before);
}

#[test]
fn cold_inventory_is_published_before_search_build() {
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("last.md"), "# Last [[target]]").unwrap();
    std::fs::write(root.join("target.md"), "# Target").unwrap();
    let (send, receive) = async_channel::unbounded();
    let observed = Arc::new(AtomicBool::new(false));
    let hook_observed = observed.clone();
    let hook = Arc::new(move |_: &Path| {
        while let Ok(event) = receive.try_recv() {
            if let Event::Inventory {
                reconciled_names: Some(notes),
                vault,
            } = event
            {
                assert_eq!(notes.len(), 2);
                assert_eq!(vault.notes.len(), 2);
                assert!(vault.inventory_scanned);
                assert_eq!(vault.backlinks("target.md").len(), 1);
                hook_observed.store(true, Ordering::SeqCst);
            }
        }
        assert!(
            hook_observed.load(Ordering::SeqCst),
            "tree inventory precedes any search work"
        );
    });
    prepare_rest(
        &root,
        &Opts {
            index_dir: Some(temp.path().join("cache")),
            index_build_hook: Some(hook),
            ..Default::default()
        },
        &Cancellation::default(),
        &send,
    )
    .unwrap();
    assert!(
        observed.load(Ordering::SeqCst),
        "build checkpoint positive control"
    );
}

#[test]
fn in_place_search_publication_is_complete_immutable_and_reusable() {
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    let base = temp.path().join("cache");
    let destination = base.join("generations").join("a".repeat(64));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("last.md"), "positivecontrol").unwrap();
    let vault = Vault::scan(&root).unwrap();
    let documents = vec![okilum_core::search::SearchDocument {
        path: "last.md".into(),
        title: "Last".into(),
        text: "positivecontrol".into(),
    }];
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let builds = attempts.clone();
    let hook_destination = destination.clone();
    let hook = Arc::new(move |_: &Path| {
        builds.fetch_add(1, Ordering::SeqCst);
        assert!(
            open_completed_generation(&hook_destination).is_none(),
            "unfinished index must never be published"
        );
    });
    let opts = Opts {
        search_publish_in_place: true,
        index_build_hook: Some(hook),
        ..Default::default()
    };
    let cancel = Cancellation::default();
    let (send, _receive) = async_channel::unbounded();
    let mut docs = Some(documents);
    let active = prepare_search_generation(
        &vault,
        None,
        &mut docs,
        &base,
        &destination,
        &opts,
        &cancel,
        &send,
    )
    .unwrap();
    assert!(
        attempts.load(Ordering::SeqCst) > 0,
        "build positive control"
    );
    assert!(!base.join("attempts").exists());
    assert!(
        !destination.exists(),
        "no directory move or mutable pointer"
    );
    let completed = std::fs::read_dir(destination.with_extension("repairs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(completed.len(), 1);
    assert_eq!(std::fs::read(completed[0].join("complete")).unwrap(), b"1");
    let count = attempts.load(Ordering::SeqCst);
    let reused = prepare_search_generation(
        &vault,
        None,
        &mut docs,
        &base,
        &destination,
        &opts,
        &cancel,
        &send,
    )
    .unwrap();
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        count,
        "warm search never rebuilds"
    );
    assert_eq!(active.search("positivecontrol", 10).unwrap().len(), 1);
    assert_eq!(reused.search("positivecontrol", 10).unwrap().len(), 1);
}

#[test]
fn manual_rescan_reads_unchanged_revisions_and_replaces_search_contents() {
    let temp = TestDirectory::new();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), "# Note\noldword").unwrap();
    let mut opts = Opts {
        index_dir: Some(temp.path().join("cache")),
        ..Default::default()
    };
    let (send, _receive) = async_channel::unbounded();
    drop(prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap());
    let mut reads = 0;
    let Event::Ready {
        searcher: Some(searcher),
        ..
    } = prepare_rest_with_reader(&root, &opts, &Cancellation::default(), &send, &mut |_| {
        reads += 1;
        Ok(b"# Note\nnewword".to_vec())
    })
    .unwrap()
    else {
        panic!("warm Ready")
    };
    assert_eq!(reads, 0, "precise unchanged revision positive control");
    assert_eq!(searcher.search("oldword", 10).unwrap().len(), 1);
    drop(searcher);
    opts.force_source_read = true;
    let Event::Ready {
        move_snapshot,
        searcher: Some(searcher),
        ..
    } = prepare_rest_with_reader(&root, &opts, &Cancellation::default(), &send, &mut |_| {
        reads += 1;
        Ok(b"# Note\nnewword".to_vec())
    })
    .unwrap()
    else {
        panic!("manual Rescan Ready")
    };
    assert_eq!(reads, 1, "manual refresh reads despite unchanged metadata");
    assert!(move_snapshot.source("note.md").unwrap().contains("newword"));
    assert_eq!(searcher.search("oldword", 10).unwrap().len(), 0);
    assert_eq!(searcher.search("newword", 10).unwrap().len(), 1);
    assert_eq!(
        std::fs::read_to_string(root.join("note.md")).unwrap(),
        "# Note\noldword"
    );
}

#[test]
fn prepare_publishes_readable_inventory_when_an_entry_is_permission_denied() {
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    let cache = temp.path().join("cache");
    let state = temp.path().join("state");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("readable.md"),
        "# Readable\n\npositivecontrol [[locked]]",
    )
    .unwrap();
    std::fs::write(root.join("locked.md"), "# Locked\n\ndeniedcontent").unwrap();
    let before = source_manifest(&root);
    let locked = root.canonicalize().unwrap().join("locked.md");
    let mut denied = 0;
    let mut watch_attempted = false;
    let (send, _receive) = async_channel::unbounded();
    let Event::Ready {
        move_snapshot,
        vault,
        searcher: Some(searcher),
        warnings,
        titles,
        watcher,
        ..
    } = prepare_rest_with_io(
        &root,
        &Opts {
            index_dir: Some(cache.clone()),
            session_directory: Some(state.clone()),
            ..Default::default()
        },
        &Cancellation::default(),
        &send,
        &mut |path| {
            if path == locked {
                denied += 1;
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "Access is denied. (os error 5)",
                ))
            } else {
                std::fs::read(path)
            }
        },
        // A real recursive watcher depends on the host fd/inotify limits
        // and is not under test here; keep this test independent of them.
        |path| {
            watch_attempted = true;
            assert_eq!(path, root);
            Err(anyhow::anyhow!("test watcher disabled"))
        },
        MAX_MEMORY_SEARCH_BYTES,
    )
    .unwrap()
    else {
        panic!("Ready must publish readable inventory")
    };
    assert_eq!(denied, 1, "The denied read actually fired");
    assert!(watch_attempted, "Stub watcher positive control");
    assert!(watcher.is_none());
    assert!(vault.inventory_scanned);
    assert!(!vault.inventory_complete);
    assert_eq!(vault.unreadable.len(), 1);
    assert_eq!(vault.unreadable[0].path, locked);
    assert_eq!(vault.unreadable[0].operation, "read note");
    // The only preparation warning is the stubbed watcher; no search
    // cache warning means disk search was validated, built and persisted.
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].operation.starts_with("watch vault"));
    assert!(warnings[0].error.contains("test watcher disabled"));
    assert!(move_snapshot.has_source("readable.md"));
    assert!(!move_snapshot.has_source("locked.md"));
    assert_eq!(titles["readable.md"], "Readable");
    assert_eq!(
        titles["locked.md"], "locked",
        "unavailable title keeps the filename without another read"
    );
    assert_eq!(vault.backlinks("locked.md").len(), 1);
    assert_eq!(searcher.search("positivecontrol", 10).unwrap().len(), 1);
    assert!(searcher.search("deniedcontent", 10).unwrap().is_empty());
    let saved = okilum_core::vault::warm::Snapshot::load(&cache, &root).unwrap();
    assert!(
        !saved.vault().inventory_complete,
        "Partial cache stays provisional"
    );
    assert!(
        saved.search_generation.is_some(),
        "Disk search positive control"
    );
    let startup = okilum_core::vault::warm::StartupSnapshot::load(&cache, &root).unwrap();
    assert_eq!(startup.vault().notes.len(), 2);
    assert_eq!(startup.vault().unreadable.len(), 1);
    let Event::First {
        vault: first_vault,
        searcher: first_search,
        ..
    } = prepare_first(
        &Opts {
            vault: Some(root.clone()),
            note: Some("readable.md".into()),
            index_dir: Some(cache.clone()),
            ..Default::default()
        },
        &Cancellation::default(),
    )
    .unwrap()
    else {
        panic!("cached First expected")
    };
    assert!(first_vault.inventory_scanned);
    assert!(!first_vault.inventory_complete);
    assert_eq!(first_vault.notes.len(), 2);
    assert_eq!(first_vault.unreadable.len(), 1);
    assert_eq!(
        first_search
            .unwrap()
            .search("positivecontrol", 10)
            .unwrap()
            .len(),
        1
    );
    let log = std::fs::read_to_string(state.join("reader-diagnostic.log")).unwrap();
    assert!(log.contains("locked.md") && log.contains("read note") && log.contains("os error 5"));
    assert_eq!(
        source_manifest(&root),
        before,
        "No canonical bytes or paths changed"
    );
}

#[test]
fn denied_cache_keeps_inventory_backlinks_and_search_and_reports_operation_chain() {
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    let cache = temp.path().join("blocked-cache");
    let state = temp.path().join("state");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("readable.md"),
        "# Readable\n\npositivecontrol [[target]]",
    )
    .unwrap();
    std::fs::write(root.join("target.md"), "# Target").unwrap();
    // A real, deterministic filesystem failure, independent of root/ACL privileges.
    std::fs::write(&cache, "cache path is a file").unwrap();
    let before = source_manifest(&root);
    let (send, _receive) = async_channel::unbounded();
    let opts = Opts {
        index_dir: Some(cache.clone()),
        session_directory: Some(state.clone()),
        ..Default::default()
    };
    let Event::Ready {
        move_snapshot,
        vault,
        searcher: Some(searcher),
        warnings,
        ..
    } = prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap()
    else {
        panic!("Ready despite cache failure")
    };
    assert!(vault.inventory_scanned && vault.inventory_complete);
    assert!(vault.unreadable.is_empty());
    assert_eq!(move_snapshot.source_paths().count(), 2);
    assert_eq!(vault.backlinks("target.md").len(), 1);
    assert_eq!(searcher.search("positivecontrol", 10).unwrap().len(), 1);
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].path, cache);
    // Pinning is the first cache write of a generation build.
    assert!(warnings[0].error.contains("Pin external search generation"));
    assert!(warnings[0]
        .error
        .contains("Create search generation pin directory"));
    assert!(warnings[0].error.contains("blocked-cache"));
    let log = std::fs::read_to_string(state.join("reader-diagnostic.log")).unwrap();
    assert!(
        log.contains("preparation_warnings")
            && log.contains("Create search generation pin directory")
    );
    assert_eq!(
        std::fs::read_to_string(&cache).unwrap(),
        "cache path is a file"
    );
    assert_eq!(source_manifest(&root), before);
    // Retry after the external obstruction is removed returns to persistent search.
    std::fs::remove_file(&cache).unwrap();
    let Event::Ready { warnings, .. } =
        prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap()
    else {
        panic!("Ready after recovery")
    };
    assert!(warnings.is_empty());
    assert!(cache
        .join(okilum_core::vault::warm::SNAPSHOT_FILE)
        .is_file());
    assert_eq!(source_manifest(&root), before);
}

#[test]
fn displayed_error_chains_hide_verbatim_prefixes_without_changing_io_paths() {
    use okilum_core::vault::{display_error, display_path};
    let path = PathBuf::from(r"\\?\C:\Users\user\Obsidian Vault");
    #[cfg(windows)]
    assert_eq!(display_path(&path), r"C:\Users\user\Obsidian Vault");
    #[cfg(not(windows))]
    assert_eq!(display_path(&path), path.to_str().unwrap());
    assert_eq!(path.to_str().unwrap(), r"\\?\C:\Users\user\Obsidian Vault");
    let message = r"Prepare vault \\?\C:\vault: Read note \\?\UNC\server\share\locked.md: Access is denied. (os error 5)";
    #[cfg(windows)]
    assert_eq!(
        display_error(message),
        r"Prepare vault C:\vault: Read note \\server\share\locked.md: Access is denied. (os error 5)"
    );
    #[cfg(not(windows))]
    assert_eq!(display_error(message), message);
}

#[test]
fn watcher_permission_denied_is_visible_without_blocking_readable_inventory() {
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("readable.md"), "# Readable\n\npositivecontrol").unwrap();
    let before = source_manifest(&root);
    let (send, _receive) = async_channel::unbounded();
    let mut attempted = false;
    let Event::Ready {
        vault,
        watcher,
        warnings,
        searcher: Some(searcher),
        ..
    } = prepare_rest_with_io(
        &root,
        &Opts {
            index_dir: Some(temp.path().join("cache")),
            ..Default::default()
        },
        &Cancellation::default(),
        &send,
        &mut |path| std::fs::read(path),
        |path| {
            attempted = true;
            assert_eq!(path, root);
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "Access is denied. (os error 5)",
            )
            .into())
        },
        MAX_MEMORY_SEARCH_BYTES,
    )
    .unwrap()
    else {
        panic!("Ready despite watcher failure")
    };
    assert!(attempted, "Watcher failure positive control");
    assert!(vault.inventory_scanned && vault.inventory_complete);
    assert!(watcher.is_none());
    assert_eq!(searcher.search("positivecontrol", 10).unwrap().len(), 1);
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].path, root);
    assert!(warnings[0]
        .operation
        .contains("automatic refresh unavailable"));
    assert!(
        warnings[0]
            .error
            .contains("Register recursive change watcher")
            && warnings[0].error.contains("os error 5")
    );
    assert_eq!(source_manifest(&root), before);
}

#[test]
fn oversized_memory_fallback_keeps_notes_ready_and_reports_search_unavailable() {
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    let cache = temp.path().join("blocked-cache");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("readable.md"),
        "# Readable\n\npositivecontrol [[target]]",
    )
    .unwrap();
    std::fs::write(root.join("target.md"), "# Target").unwrap();
    std::fs::write(&cache, "external cache obstruction").unwrap();
    let before = source_manifest(&root);
    let (send, _receive) = async_channel::unbounded();
    let Event::Ready {
        move_snapshot,
        vault,
        searcher,
        warnings,
        ..
    } = prepare_rest_with_io(
        &root,
        &Opts {
            index_dir: Some(cache),
            ..Default::default()
        },
        &Cancellation::default(),
        &send,
        &mut |path| std::fs::read(path),
        |path| VaultWatcher::new(path).map_err(anyhow::Error::new),
        1,
    )
    .unwrap()
    else {
        panic!("Ready without content search")
    };
    assert!(vault.inventory_scanned && vault.inventory_complete);
    assert_eq!(move_snapshot.source_paths().count(), 2);
    assert_eq!(vault.backlinks("target.md").len(), 1);
    assert!(searcher.is_none());
    assert!(
        warnings.iter().any(|issue| issue
            .error
            .contains("Create search generation pin directory")),
        "A real cache failure precedes the budget guard"
    );
    assert!(warnings
        .iter()
        .any(|issue| issue.error.contains("in-memory fallback limit")));
    assert_eq!(source_manifest(&root), before);
}

#[gpui::test]
fn panel_preferences_rebind_without_writing_new_root(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = TestDirectory::new();
    let a = temp.path().join("a");
    let b = temp.path().join("b");
    for root in [&a, &b] {
        std::fs::create_dir(root).unwrap();
        std::fs::write(root.join("start.md"), "# Readable").unwrap();
    }
    let settings = b.join("config/okilum/reader-layout.json");
    let opts = Opts {
        vault: Some(a.clone()),
        panel_settings_override: Some(settings.clone()),
        index_dir: Some(temp.path().join("cache")),
        ..Default::default()
    };
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(opts.clone(), window, cx);
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    reader.update_in(visual, |v, _, _| {
        assert_eq!(v.panel_settings().as_ref(), Some(&settings));
        v.set_panel_width(reader_layout::Panel::Notes, 410.);
        v.persist_panel_width(reader_layout::Panel::Notes);
    });
    let bytes = std::fs::read(&settings).unwrap(); // Save positive control.
    let (release, hold) = async_channel::bounded(1);
    reader.update_in(visual, |v, window, cx| {
        v.start_loading(
            Opts {
                vault: Some(b.clone()),
                panel_preferences_hold: Some(hold),
                ..opts.clone()
            },
            window,
            cx,
        )
    });
    visual.run_until_parked();
    reader.update_in(visual, |v, _, _| {
        assert_eq!(*v.vault_root(), b);
        assert!(v.document_ready());
        assert!(
            v.panel_settings().is_none(),
            "publication revokes predecessor capability"
        );
        v.set_panel_width(reader_layout::Panel::Notes, 510.);
        v.persist_panel_width(reader_layout::Panel::Notes);
    });
    assert_eq!(std::fs::read(&settings).unwrap(), bytes);
    release.try_send(()).unwrap();
    visual.run_until_parked();
    reader.update_in(visual, |v, window, cx| {
        assert!(*v.panel_preferences_ready());
        assert!(
            v.panel_settings().is_none(),
            "settings inside accepted root refused"
        );
        v.persist_panel_width(reader_layout::Panel::Notes);
        v.start_loading(
            Opts {
                vault: Some(temp.path().join("missing")),
                ..opts.clone()
            },
            window,
            cx,
        );
    });
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert_eq!(*v.vault_root(), b);
        assert!(v.panel_settings().is_none());
    });
    assert_eq!(std::fs::read(&settings).unwrap(), bytes);
}

#[gpui::test]
fn panel_preferences_held_io_keeps_document_input_and_live_widths(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = TestDirectory::new();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("start.md"), "# Usable before preferences").unwrap();
    let settings = temp.path().join("settings.json");
    std::fs::write(&settings, r#"{"notes":620,"backlinks":420}"#).unwrap();
    let (release, hold) = async_channel::bounded(1);
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(root.clone()),
                panel_settings_override: Some(settings.clone()),
                panel_preferences_hold: Some(hold),
                index_dir: Some(temp.path().join("cache")),
                ..Default::default()
            },
            window,
            cx,
        );
        assert!(!*reader.read(cx).panel_preferences_ready());
        assert_eq!(
            reader.read(cx).panel_widths().notes,
            reader_layout::DEFAULT_PANEL_WIDTH
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    reader.update_in(visual, |v, window, cx| {
        assert!(v.document_ready());
        assert!(!*v.panel_preferences_ready());
        v.open_find(window, cx);
        v.find_input()
            .update(cx.app(), |input, cx| input.set_value("Usable", window, cx));
        v.set_panel_width(reader_layout::Panel::Notes, 350.);
    });
    release.try_send(()).unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(*v.panel_preferences_ready());
        assert_eq!(v.panel_settings().as_ref(), Some(&settings));
        assert_eq!(
            v.panel_widths().notes,
            350.,
            "late disk widths cannot overwrite live edit"
        );
    });
    let (release, hold) = async_channel::bounded(1);
    reader.update_in(visual, |v, window, cx| {
        v.start_loading(
            Opts {
                vault: Some(root.clone()),
                panel_preferences_hold: Some(hold),
                panel_settings_override: Some(settings.clone()),
                ..Default::default()
            },
            window,
            cx,
        )
    });
    visual.run_until_parked();
    reader.update_in(visual, |v, _, cx| {
        assert!(v.document_ready());
        v.cancel_loading(cx);
        assert!(!*v.loading().active());
    });
    let next = temp.path().join("next");
    std::fs::create_dir(&next).unwrap();
    std::fs::write(next.join("next.md"), "# Next root").unwrap();
    let next_settings = temp.path().join("next-settings.json");
    std::fs::write(&next_settings, r#"{"notes":470,"backlinks":430}"#).unwrap();
    reader.update_in(visual, |v, window, cx| {
        v.start_loading(
            Opts {
                vault: Some(next.clone()),
                panel_settings_override: Some(next_settings.clone()),
                index_dir: Some(temp.path().join("next-cache")),
                ..Default::default()
            },
            window,
            cx,
        )
    });
    visual.run_until_parked();
    release.try_send(()).unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert_eq!(*v.vault_root(), next);
        assert_eq!(v.panel_settings().as_ref(), Some(&next_settings));
        assert_eq!(
            v.panel_widths().notes,
            470.,
            "stale held job cannot override new root"
        );
    });
}

#[gpui::test]
fn panel_preferences_failed_root_exact_retry_rebinds(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = TestDirectory::new();
    let root = temp.path().join("later");
    let settings = temp.path().join("settings.json");
    std::fs::write(&settings, r#"{"notes":620,"backlinks":420}"#).unwrap();
    let opts = Opts {
        open_path: Some(root.join("start.md")),
        panel_settings_override: Some(settings.clone()),
        index_dir: Some(temp.path().join("cache")),
        ..Default::default()
    };
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(opts.clone(), window, cx);
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(!v.document_ready());
        assert!(v.panel_settings().is_none());
    });
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("start.md"), "# Exact retry").unwrap();
    reader.update_in(visual, |v, window, cx| {
        let retry = v.loading().opts().clone();
        v.start_loading(retry, window, cx);
    });
    visual.run_until_parked();
    reader.update_in(visual, |v, _, _| {
        assert_eq!(*v.vault_root(), root);
        assert_eq!(*v.current_rel(), "start.md");
        assert_eq!(v.panel_settings().as_ref(), Some(&settings));
        assert_eq!(v.panel_widths().notes, 620.);
        v.set_panel_width(reader_layout::Panel::Notes, 480.);
        v.persist_panel_width(reader_layout::Panel::Notes);
    });
    assert_eq!(reader_layout::Widths::load(&settings).notes, 480.);
}

#[gpui::test]
fn local_writer_admission_recreated_vault_reattaches_on_explicit_retry(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = TestDirectory::new();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("start.md"), "# Before").unwrap();
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("start.md".into()),
                index_dir: Some(temp.path().join("cache")),
                session_directory: Some(temp.path().join("state")),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert_eq!(*v.loading().phase(), "Ready");
    });
    // Sync re-receives the vault: a new folder at the same path (#2589).
    std::fs::rename(&root, temp.path().join("vault.previous")).unwrap();
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("start.md"), "# After").unwrap();
    reader.update_in(visual, |v, window, cx| {
        v.refresh_inventory_unshared(Default::default(), true, window, cx);
    });
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        let load = v.loading();
        assert!(!*load.active());
        assert_eq!(
            *load.phase(),
            "Vault folder changed. Re-attach it to continue."
        );
        assert_eq!(
            load.replaced_root().as_deref(),
            Some(root.canonicalize().unwrap().as_path())
        );
    });
    assert!(
        okilum_write_authority::operation(&root).is_err(),
        "writes stay refused until the user re-attaches the folder"
    );
    reader.update_in(visual, |v, window, cx| v.retry_loading(window, cx));
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        let load = v.loading();
        assert_eq!(*load.phase(), "Ready");
        assert!(load.replaced_root().is_none());
    });
    okilum_write_authority::operation(&root).unwrap();
}

#[gpui::test]
fn retained_watcher_survives_candidate_cancel_and_new_root_clears_search_rows(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = TestDirectory::new();
    for name in ["a", "b", "empty"] {
        std::fs::create_dir(temp.path().join(name)).unwrap();
    }
    let denied = DeniedNote::new(temp.path().join("empty/bad.md"));
    std::fs::write(
        temp.path().join("a/shared.md"),
        format!(
            "# A\n\noldrootword\n\n{}",
            "Distinct paragraph for scrolling.\n\n".repeat(40)
        ),
    )
    .unwrap();
    std::fs::write(temp.path().join("b/shared.md"), "# B\n\nnewrootword").unwrap();
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(temp.path().join("a")),
                note: Some("shared.md".into()),
                index_dir: Some(temp.path().join("cache-a")),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    let (release_poll, hold_poll) = async_channel::bounded(1);
    let (release_validation, hold_validation) = async_channel::bounded(1);
    let published_cache = reader.read_with(visual, |v, _| v.index_dir().clone());
    let (content, epoch) = reader.update_in(visual, |v, window, cx| {
        assert!(v.watcher().is_some());
        assert_eq!(
            v.searcher()
                .as_ref()
                .unwrap()
                .search("oldrootword", 30)
                .unwrap()
                .len(),
            1,
            "old search positive control"
        );
        v.content().read(cx).list_state().scroll_to(ListOffset {
            item_ix: 5,
            offset_in_item: px(3.),
        });
        window.focus(&v.content().read(cx).focus_handle().clone(), cx);
        v.set_watcher_poll_hold(hold_poll);
        v.poll_vault(window, cx);
        assert!(v.watcher().is_none(), "worker really borrowed the watcher");
        let identity = (v.content().entity_id(), *v.watcher_generation());
        v.start_loading(
            Opts {
                vault: Some(temp.path().join("b")),
                validation_hold: Some(hold_validation),
                ..Default::default()
            },
            window,
            cx,
        );
        identity
    });
    release_poll.try_send(()).unwrap();
    visual.run_until_parked();
    reader.update_in(visual, |v, window, cx| {
        assert!(
            v.watcher().is_some(),
            "old published root regains its borrowed watcher during candidate load"
        );
        assert_eq!(*v.watcher_generation(), epoch);
        v.cancel_loading(cx);
        assert_eq!(v.content().entity_id(), content);
        assert_eq!(
            v.searcher()
                .as_ref()
                .unwrap()
                .search("oldrootword", 30)
                .unwrap()
                .len(),
            1
        );
        assert!(v.content().read(cx).focus_handle().is_focused(window));
    });
    release_validation.try_send(()).unwrap();
    visual.run_until_parked();
    reader.update_in(visual, |v, window, cx| {
        v.start_loading(
            denied.inject(Opts {
                vault: Some(temp.path().join("empty")),
                ..Default::default()
            }),
            window,
            cx,
        )
    });
    visual.run_until_parked();
    denied.assert_fired();
    reader.update_in(visual, |v, window, cx| {
        assert!(v.document_ready());
        assert!(v.watcher().is_some());
        assert_eq!(v.content().entity_id(), content);
        assert_eq!(*v.vault_root(), temp.path().join("a"));
        assert_eq!(*v.index_dir(), published_cache);
        assert!(
            v.loading().opts().cache_lease.is_none(),
            "failed candidate no longer pins an unused cache"
        );
        assert_eq!(
            v.content()
                .read(cx)
                .list_state()
                .logical_scroll_top()
                .item_ix,
            5
        );
        assert!(v.content().read(cx).focus_handle().is_focused(window));
        assert_eq!(
            v.searcher()
                .as_ref()
                .unwrap()
                .search("oldrootword", 30)
                .unwrap()
                .len(),
            1
        );
    });
    let path = temp.path().join("a/shared.md");
    let updated = format!(
        "{}\nWatcherSurvivedPositiveControl\n",
        std::fs::read_to_string(&path).unwrap()
    );
    std::fs::write(&path, updated).unwrap();
    // Poll as the app does until the change arrives: a fixed 390 ms missed it on a
    // busy CI runner (main run 6634). The deadline still fails a dead watcher.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        std::thread::sleep(Duration::from_millis(40));
        reader.update_in(visual, |v, window, cx| v.poll_vault(window, cx));
        visual.run_until_parked();
        let arrived = reader.read_with(visual, |v, _| {
            v.note_source().contains("WatcherSurvivedPositiveControl")
        });
        if arrived || std::time::Instant::now() > deadline {
            break;
        }
    }
    reader.read_with(visual, |v, _| {
        assert!(
            v.note_source().contains("WatcherSurvivedPositiveControl"),
            "the retained watcher actually delivers later source changes"
        )
    });
    let (release_rest, hold_rest) = async_channel::bounded(1);
    reader.update_in(visual, |v, window, cx| {
        v.start_loading(
            Opts {
                vault: Some(temp.path().join("b")),
                note: Some("shared.md".into()),
                preparation_hold: Some(hold_rest),
                index_dir: Some(temp.path().join("cache-b")),
                ..Default::default()
            },
            window,
            cx,
        )
    });
    visual.run_until_parked();
    reader.update_in(visual, |v, _, cx| {
        assert_eq!(*v.vault_root(), temp.path().join("b"));
        assert!(v.note_source().contains("newrootword"));
        assert!(
            v.searcher().is_none(),
            "old-root rows disappear at first publication"
        );
        v.cancel_loading(cx);
        assert!(v.searcher().is_none());
        assert!(v.document_ready());
    });
    release_rest.try_send(()).unwrap();
    visual.run_until_parked();
}

#[test]
fn cancelled_staged_build_cannot_remove_concurrent_completed_generation() {
    cancelled_search_build(false);
    cancelled_search_build(true);
}

fn cancelled_search_build(in_place: bool) {
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), "# Concurrent\n\nsearchable").unwrap();
    let manifest = source_manifest(&root);
    let (entered, received) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel();
    let held = std::sync::Mutex::new(held);
    let once = AtomicBool::new(false);
    let hook = Arc::new(move |path: &Path| {
        if path.exists() && !once.swap(true, Ordering::SeqCst) {
            entered.send(path.to_path_buf()).unwrap();
            held.lock().unwrap().recv().unwrap();
        }
    });
    let cache = temp.path().join("cache");
    let opts = Opts {
        index_dir: Some(cache),
        index_build_hook: Some(hook),
        search_publish_in_place: in_place,
        ..Default::default()
    };
    let cancellation = Cancellation::default();
    let worker_cancel = cancellation.clone();
    let worker_root = root.clone();
    let worker_opts = opts.clone();
    let worker = std::thread::spawn(move || {
        let (send, _receive) = async_channel::unbounded();
        prepare_rest(&worker_root, &worker_opts, &worker_cancel, &send)
    });
    // A rendezvous with the hook, not a speed check: it only guards against a
    // hang. Ten seconds expired on a loaded host (#3271).
    let staged = received.recv_timeout(Duration::from_secs(120)).unwrap();
    assert!(
        staged.is_dir(),
        "first worker owns an actual in-progress index"
    );
    let (send, _receive) = async_channel::unbounded();
    let Event::Ready {
        searcher: Some(winner),
        ..
    } = prepare_rest(
        &root,
        &Opts {
            index_build_hook: None,
            ..opts
        },
        &Cancellation::default(),
        &send,
    )
    .unwrap()
    else {
        panic!("winner")
    };
    cancellation.cancel();
    release.send(()).unwrap();
    assert!(worker.join().unwrap().is_err());
    assert!(
        !staged.exists(),
        "only cancelled attempt's staging is removed"
    );
    assert_eq!(winner.search("searchable", 10).unwrap().len(), 1);
    assert_eq!(source_manifest(&root), manifest);
}

#[gpui::test]
fn parser_configuration_revision_is_part_of_preparation_readiness(cx: &mut TestAppContext) {
    cx.update(test_init);
    let text = "# Title\n\nLong prepared paragraph.\n\n".repeat(300);
    let content = cx.new(|cx| TextViewState::markdown(&text, cx));
    cx.run_until_parked();
    content.update(cx, |state, cx| {
        assert_eq!(state.preparation_status(), Some(Ok(())));
        let configured = markdown_plugins(
            TextView::markdown("configuration-regression", ""),
            Arc::new(|_, _, _, _| {}),
            Arc::new(|_| None),
            SelectionFormat::Plain,
        );
        configured.prepare_state(state, cx);
        assert_eq!(
            state.preparation_status(),
            None,
            "equal source bytes cannot acknowledge a pending configuration parse"
        );
    });
    cx.run_until_parked();
    content.read_with(cx, |state, _| {
        assert_eq!(state.preparation_status(), Some(Ok(())))
    });
}

#[test]
fn corrupt_generation_rebuilds_without_deleting_active_cache_or_source() {
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("note.md"), "# Repair\n\nsearchable").unwrap();
    let cache = temp.path().join("cache");
    let opts = Opts {
        index_dir: Some(cache.clone()),
        ..Default::default()
    };
    let (send, _receive) = async_channel::unbounded();
    let Event::Ready {
        searcher: Some(old),
        ..
    } = prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap()
    else {
        panic!("ready")
    };
    let old_directory = std::fs::read_dir(cache.join("generations"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::write(
        root.join("note.md"),
        "# Repair\n\nsearchable new generation",
    )
    .unwrap();
    let manifest = source_manifest(&root);
    assert!(matches!(
        prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap(),
        Event::Ready { .. }
    ));
    let generation = std::fs::read_dir(cache.join("generations"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| *path != old_directory)
        .unwrap();
    std::fs::write(generation.join("meta.json"), "broken metadata").unwrap();
    let Event::Ready {
        searcher: Some(repaired),
        ..
    } = prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap()
    else {
        panic!("repaired")
    };
    assert_eq!(old.search("searchable", 10).unwrap().len(), 1);
    assert_eq!(repaired.search("searchable", 10).unwrap().len(), 1);
    assert_eq!(
        std::fs::read_to_string(generation.join("meta.json")).unwrap(),
        "broken metadata"
    );
    let repairs = generation.with_extension("repairs");
    let count = std::fs::read_dir(&repairs).unwrap().count();
    assert!(count > 0);
    assert!(matches!(
        prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap(),
        Event::Ready { .. }
    ));
    assert_eq!(
        std::fs::read_dir(&repairs).unwrap().count(),
        count,
        "warm reuse of healthy repair"
    );
    assert_eq!(source_manifest(&root), manifest);
    let invalid = Opts {
        index_dir: Some(temp.path().join("not-created/../source/cache")),
        ..Default::default()
    };
    assert!(prepare_rest(&root, &invalid, &Cancellation::default(), &send).is_err());
    assert!(!temp.path().join("not-created").exists());
    assert_eq!(
        source_manifest(&root),
        manifest,
        "F8: no cache names or bytes under source"
    );
}

#[gpui::test]
fn configured_first_document_reconciles_pending_embeds_and_scan_time_edits(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    std::fs::create_dir(&root).unwrap();
    let source = format!(
        "# Start\n\n> [!note] SpecialCallout\n> ==highlighted body==\n\n![[target]]\n\n{}",
        "Paragraph filler for asynchronous parsing.\n\n".repeat(180)
    );
    std::fs::write(root.join("start.md"), &source).unwrap();
    std::fs::write(
        root.join("target.md"),
        "# Embedded\n\nEmbeddedPositiveControl",
    )
    .unwrap();
    let (release, hold) = async_channel::bounded(1);
    let changed = root.join("start.md");
    let hook_source = format!("{source}\nScanTimePositiveControl\n");
    let once = Arc::new(AtomicBool::new(false));
    let hook = Arc::new(move || {
        if !once.swap(true, Ordering::SeqCst) {
            std::fs::write(&changed, &hook_source).unwrap();
            // Let the real notify receiver observe the edit before draining.
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("start.md".into()),
                index_dir: Some(temp.path().join("cache")),
                preparation_hold: Some(hold),
                rest_snapshot_hook: Some(hook),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    reader.update_in(visual, |v, window, cx| {
        assert!(v.document_ready());
        assert!(v.searcher().is_none());
        assert!(v.note_source().contains("pending target"));
        assert!(!v.note_source().contains("missing target"));
        assert_eq!(v.content().read(cx).preparation_status(), Some(Ok(())));
        let configured = v.reader_plugins(cx);
        v.content().update(cx.app(), |state, cx| {
            configured.prepare_state(state, cx);
            assert_eq!(
                state.preparation_status(),
                Some(Ok(())),
                "visible parser configuration must not start a replacement parse"
            );
            state.set_search_query("SpecialCallout", cx);
            assert!(
                state.search_status().1 > 0,
                "parsed custom callout positive control"
            );
        });
        window.focus(&v.content().read(cx).focus_handle().clone(), cx);
        v.content().read(cx).list_state().scroll_to(ListOffset {
            item_ix: 10,
            offset_in_item: px(3.),
        });
    });
    visual.run_until_parked();
    let (history, position) = reader.read_with(visual, |v, cx| {
        (
            v.navigation_history().clone(),
            v.content().read(cx).list_state().logical_scroll_top(),
        )
    });
    // This edit happens before watcher registration, independently of the
    // scan-time hook. Both must be reconciled by the prepared source snapshot.
    std::fs::write(
        root.join("target.md"),
        "# Embedded\n\nEmbeddedPositiveControl changed before watcher",
    )
    .unwrap();
    release.try_send(()).unwrap();
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(300));
    visual.run_until_parked();
    reader.read_with(visual, |v, cx| {
        assert!(v.note_source().contains("ScanTimePositiveControl"));
        assert!(v
            .note_source()
            .contains("EmbeddedPositiveControl changed before watcher"));
        assert!(!v.note_source().contains("pending target"));
        assert_eq!(*v.navigation_history(), history);
        let now = v.content().read(cx).list_state().logical_scroll_top();
        assert_eq!(now.item_ix, position.item_ix);
        assert_eq!(now.offset_in_item, position.offset_in_item);
        assert!(v
            .searcher()
            .as_ref()
            .unwrap()
            .search("ScanTimePositiveControl", 10)
            .unwrap()
            .iter()
            .any(|hit| hit.path == "start.md"));
    });
    std::fs::remove_file(root.join("start.md")).unwrap();
    reader.update_in(visual, |v, window, cx| {
        v.refresh_inventory(Default::default(), window, cx)
    });
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        // #1986: the deleted-note notice keeps the last contents on screen.
        assert!(v.deleted_current(), "{:?}", v.link_notice());
        assert!(v.note_source().contains("ScanTimePositiveControl"));
        assert_eq!(*v.current_rel(), "start.md");
        assert_eq!(*v.navigation_history(), history);
    });
}

/// #932: an unchanged note whose only pending embed is a block embed must
/// still be rendered again once the inventory is complete.
#[gpui::test]
fn unchanged_note_resolves_pending_block_embeds_without_reopening(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    std::fs::create_dir(&root).unwrap();
    let source = format!(
        "# Start\n\n![[target#^blk932]]\n\n{}",
        "Paragraph filler for asynchronous parsing.\n\n".repeat(180)
    );
    std::fs::write(root.join("start.md"), &source).unwrap();
    std::fs::write(root.join("target.md"), "# Target\n\nBlockBody932 ^blk932\n").unwrap();
    let (release, hold) = async_channel::bounded(1);
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("start.md".into()),
                index_dir: Some(temp.path().join("cache")),
                preparation_hold: Some(hold),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(v.document_ready());
        // Positive control: the first render really is waiting on the inventory.
        assert!(okilum_core::render::has_pending_embeds(v.note_source()));
        assert!(!v.note_source().contains("BlockBody932"));
    });
    release.try_send(()).unwrap();
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(300));
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert_eq!(*v.current_rel(), "start.md");
        assert!(!okilum_core::render::has_pending_embeds(v.note_source()));
        assert!(v.note_source().contains("BlockBody932"));
    });
}

/// #932 on 0.1.10993: one non-UTF-8 note in the vault kept every block
/// embed on "Loading embedded block…", even after reopening (night QA on
/// Windows and macOS). Since #1120 an unreadable note no longer holds the
/// inventory open; this pins that for block embeds.
#[gpui::test]
fn block_embeds_resolve_on_first_open_despite_a_non_utf8_note(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    std::fs::create_dir_all(root.join("Archive")).unwrap();
    std::fs::write(
        root.join("embeds.md"),
        "# Embeds\n\n![[block-src#^qa0909a]]\n\n![[block-src#^missing0909]]\n",
    )
    .unwrap();
    std::fs::write(
        root.join("block-src.md"),
        "# Block source\n\nQuietBlock932 ^qa0909a\n",
    )
    .unwrap();
    // Windows-1252 bytes that are not UTF-8, as in the night QA fixture.
    std::fs::write(root.join("legacy.md"), b"# Legacy\n\nCaf\xe9 \xff\xfe\n").unwrap();
    std::fs::write(root.join("Archive/old.md"), b"# Old\n\n\x80\x81\n").unwrap();
    let (release, hold) = async_channel::bounded(1);
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("embeds.md".into()),
                index_dir: Some(temp.path().join("cache")),
                preparation_hold: Some(hold),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        // Positive control: the first render waits on the inventory.
        assert!(okilum_core::render::has_pending_embeds(v.note_source()));
        assert!(!v.note_source().contains("QuietBlock932"));
    });
    release.try_send(()).unwrap();
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(300));
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert_eq!(*v.current_rel(), "embeds.md");
        assert!(
            !okilum_core::render::has_pending_embeds(v.note_source()),
            "no embed may stay on Loading"
        );
        assert!(v.note_source().contains("QuietBlock932"));
    });
}

/// #1126: in a fresh vault, the first note's local image is drawn once the
/// inventory completes, without navigating away and back.
#[gpui::test]
fn first_note_of_a_fresh_vault_draws_its_local_image_without_reopening(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("Recovery.md"),
        "# Recovery\n\nA paragraph.\n\n![Blue](blue.png)\n\n[[Other]]\n",
    )
    .unwrap();
    std::fs::write(root.join("Other.md"), "# Other\n\n[[Recovery]]\n").unwrap();
    std::fs::write(root.join("blue.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    let (release, hold) = async_channel::bounded(1);
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("Recovery.md".into()),
                index_dir: Some(temp.path().join("cache")),
                preparation_hold: Some(hold),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(v.document_ready());
        // Positive control: the first render really ran before the
        // inventory knew the image.
        assert!(okilum_core::render::has_unavailable_images(v.note_source()));
    });
    release.try_send(()).unwrap();
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(300));
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert_eq!(*v.current_rel(), "Recovery.md", "no navigation");
        assert!(!okilum_core::render::has_unavailable_images(
            v.note_source()
        ));
        // The image now points at the vault file.
        assert!(
            v.note_source()
                .split(['(', ')'])
                .any(|url| url.starts_with("file://") && url.ends_with("/blue.png")),
            "{}",
            *v.note_source()
        );
    });
}

/// #4156: the inventory resolves the note's image, so its rendered Markdown
/// changes while the source bytes do not. Runs the refresh one scheduler task
/// at a time and checks the reading place in every state between the release
/// and the end, the staged replacement's parse included.
fn same_source_refresh_keeps_the_place(cx: &mut TestAppContext, jump_while_parsing: bool) {
    use std::{cell::RefCell, rc::Rc};

    // Unlike `simulate_click`, runs no scheduler task: a click in the middle
    // of the refresh must not finish that refresh.
    fn click_outline_row(visual: &mut VisualTestContext, row: &'static str) {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let position = visual
            .debug_bounds(row)
            .expect("the outline row is drawn")
            .center();
        visual.update(|window, cx| {
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position,
                    modifiers: Modifiers::default(),
                    button: MouseButton::Left,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position,
                    modifiers: Modifiers::default(),
                    button: MouseButton::Left,
                    click_count: 1,
                }),
                cx,
            );
        });
    }
    fn top_block(reader: &Reader, visual: &VisualTestContext) -> usize {
        reader.read_with(visual, |v, cx| {
            let list = v.content().read(cx).list_state().clone();
            list.logical_scroll_top().item_ix
        })
    }
    fn headings(reader: &Reader, visual: &VisualTestContext) -> Vec<(String, usize)> {
        reader.read_with(visual, |v, _| {
            v.outline()
                .iter()
                .map(|heading| (heading.text.clone(), heading.target.block))
                .collect()
        })
    }

    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    // Every document state created from here on, to see a replacement parse
    // whether or not the Reader already shows it.
    let created = Rc::new(RefCell::new(Vec::<WeakEntity<TextViewState>>::new()));
    let _created = cx.update(|cx| {
        let created = created.clone();
        cx.observe_new(move |_: &mut TextViewState, _, cx| {
            created.borrow_mut().push(cx.weak_entity());
        })
    });
    let temp = TestDirectory::new();
    let root = temp.path().join("source");
    std::fs::create_dir(&root).unwrap();
    // Over the text view's 4 KiB synchronous limit, so it parses in the
    // background; the long tail lets the last heading reach the top.
    let source = format!(
        "# Top\n\n![Blue](blue.png)\n\n{}## Middle\n\n{}## End\n\n{}",
        "A paragraph before the middle.\n\n".repeat(80),
        "A paragraph before the end.\n\n".repeat(80),
        "Ending paragraph.\n\n".repeat(80)
    );
    std::fs::write(root.join("start.md"), &source).unwrap();
    std::fs::write(root.join("blue.png"), b"\x89PNG\r\n\x1a\n").unwrap();
    let (release, hold) = async_channel::bounded(1);
    let (reader, visual) = open_reader(
        cx,
        Opts {
            vault: Some(root.clone()),
            note: Some("start.md".into()),
            index_dir: Some(temp.path().join("cache")),
            preparation_hold: Some(hold),
            ..Default::default()
        },
    );
    visual.simulate_resize(size(px(1400.), px(960.)));
    reader.update(visual, |v, cx| {
        v.panels_mut().open(reader_layout::Panel::Backlinks);
        cx.notify();
    });
    visual.run_until_parked();

    let outline = headings(&reader, visual);
    assert_eq!(
        outline
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>(),
        ["Top", "Middle", "End"]
    );
    let (middle, end) = (outline[1].1, outline[2].1);
    assert!(
        middle > 50 && end > middle + 50,
        "far, distinct targets: {outline:?}"
    );
    click_outline_row(visual, "reader-outline-row-1");
    visual.run_until_parked();
    assert_eq!(top_block(&reader, visual), middle, "away from the top");
    let (shown, rendered, canonical) = reader.read_with(visual, |v, _| {
        assert!(!v.vault().inventory_complete, "the inventory is held");
        // Positive control: this render ran before the image was known.
        assert!(okilum_core::render::has_unavailable_images(v.note_source()));
        (
            v.content().entity_id(),
            v.note_source().clone(),
            v.note_canonical_source().clone(),
        )
    });
    assert_eq!(canonical.as_deref(), Some(source.as_str()));

    let mut target = middle;
    let mut parsing_seen = Vec::new();
    created.borrow_mut().clear();
    release.try_send(()).unwrap();
    while visual.executor().tick() {
        assert_eq!(
            top_block(&reader, visual),
            target,
            "the refresh moved the top block"
        );
        assert_eq!(
            headings(&reader, visual),
            outline,
            "the refresh changed or emptied the outline"
        );
        let parsing = visual.update(|_, cx| {
            created
                .borrow()
                .iter()
                .filter_map(|state| state.upgrade())
                .find(|state| state.read(cx).preparation_status().is_none())
                .map(|state| state.entity_id())
        });
        let Some(parsing) = parsing else {
            continue;
        };
        reader.read_with(visual, |v, _| {
            assert_ne!(
                v.content().entity_id(),
                parsing,
                "a document that is still parsing is on screen"
            );
        });
        if parsing_seen.is_empty() && jump_while_parsing {
            click_outline_row(visual, "reader-outline-row-2");
            target = end;
            assert_eq!(
                top_block(&reader, visual),
                target,
                "the jump waits for the replacement"
            );
        }
        parsing_seen.push(parsing);
    }
    assert!(
        !parsing_seen.is_empty(),
        "positive control: a replacement was sampled while it was parsing"
    );
    // Nothing left on a timer moves the list either.
    visual.executor().advance_clock(Duration::from_millis(300));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(top_block(&reader, visual), target, "after publication");
    assert_eq!(headings(&reader, visual), outline);
    reader.read_with(visual, |v, cx| {
        assert!(v.vault().inventory_complete);
        assert_eq!(*v.current_rel(), "start.md");
        assert_eq!(v.content().read(cx).preparation_status(), Some(Ok(())));
        assert!(v.link_notice().is_none(), "{:?}", v.link_notice());
        // Positive controls: the sampled replacement is the one published,
        // and it differs only in the rendered Markdown.
        assert_ne!(v.content().entity_id(), shown);
        assert!(parsing_seen.contains(&v.content().entity_id()));
        assert_ne!(*v.note_source(), rendered);
        assert!(!okilum_core::render::has_unavailable_images(
            v.note_source()
        ));
        assert_eq!(*v.note_canonical_source(), canonical);
    });
    assert_eq!(
        std::fs::read_to_string(root.join("start.md")).unwrap(),
        source
    );
}

#[gpui::test]
fn same_source_refresh_keeps_the_top_block_and_outline(cx: &mut TestAppContext) {
    same_source_refresh_keeps_the_place(cx, false);
}

#[gpui::test]
fn outline_jump_during_a_same_source_refresh_lands_on_its_heading(cx: &mut TestAppContext) {
    same_source_refresh_keeps_the_place(cx, true);
}

fn source_manifest(root: &Path) -> std::collections::BTreeMap<PathBuf, String> {
    fn visit(base: &Path, path: &Path, out: &mut std::collections::BTreeMap<PathBuf, String>) {
        use sha2::{Digest, Sha256};
        for entry in std::fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                out.insert(path.strip_prefix(base).unwrap().into(), "directory".into());
                visit(base, &path, out);
            } else {
                out.insert(
                    path.strip_prefix(base).unwrap().into(),
                    format!("{:x}", Sha256::digest(std::fs::read(path).unwrap())),
                );
            }
        }
    }
    let mut result = std::collections::BTreeMap::new();
    visit(root, root, &mut result);
    result
}

#[gpui::test]
fn network_stall_keeps_document_coalesces_retry_and_recovers(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = TestDirectory::new();
    let root = temp.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("start.md"), "# Before\nOriginal content").unwrap();
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("start.md".into()),
                index_dir: Some(temp.path().join("cache")),
                session_directory: Some(temp.path().join("state")),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.simulate_resize(size(px(1600.), px(960.)));
    visual.run_until_parked();
    // Remote FUSE keeps its local watcher and gains only the inline
    // Rescan control. This must not open a modal or lose the document.
    for limited in [true, false] {
        reader.update_in(visual, |v, window, cx| {
            let load = v.loading();
            assert!(!*load.active());
            assert!(!*load.network());
            v.set_limited_external_refresh(limited);
            assert!(
                v.watcher().is_some() || v.has_native_watcher(),
                "limited visibility must retain native watching"
            );
            assert!(!window.has_active_dialog(cx));
            cx.notify();
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            visual.debug_bounds("rescan-network-vault").is_some(),
            limited
        );
        reader.update(visual, |v, _| {
            assert!(v.document_ready());
            assert!(!*v.loading().network_waiting());
        });
    }
    // A slow local scan is the negative control: elapsed time alone must
    // never classify an ordinary folder as a disconnected network vault.
    for network in [false, true] {
        let (release, hold) = async_channel::bounded(1);
        let (content, generation) = reader.update_in(visual, |v, window, cx| {
            assert!(v.document_ready());
            assert!(!*v.loading().active());
            v.set_network(network);
            let mut opts = v.loading().opts();
            opts.validation_hold = Some(hold);
            opts.force_source_read = true;
            v.start_preparation(opts, Some(Default::default()), window, cx);
            (v.content().entity_id(), *v.loading().generation())
        });
        visual.run_until_parked();
        for _ in 0..6 {
            visual.executor().advance_clock(Duration::from_secs(1));
            visual.run_until_parked();
        }
        reader.update_in(visual, |v, window, cx| {
            let load = v.loading();
            assert!(*load.active());
            assert_eq!(*load.network_waiting(), network);
            assert_eq!(
                v.content().entity_id(),
                content,
                "last readable document retained"
            );
            if network {
                v.refresh_inventory(Default::default(), window, cx);
                assert_eq!(
                    *v.loading().generation(),
                    generation,
                    "Retry must not accumulate blocked filesystem workers"
                );
            }
        });
        std::fs::write(
            root.join("start.md"),
            format!("# After\nReconnect positive control {network}"),
        )
        .unwrap();
        release.try_send(()).unwrap();
        visual.run_until_parked();
        reader.read_with(visual, |v, _| {
            let load = v.loading();
            assert!(!*load.active(), "released worker completes");
            assert!(!*load.network_waiting());
            assert_eq!(
                *load.network(),
                network,
                "network capability survives refresh"
            );
            assert!(v
                .note_source()
                .contains(&format!("Reconnect positive control {network}")));
        });
    }
    // A completed root failure is different from a blocked syscall: Retry
    // must start a new scan, while retaining the last usable publication.
    let offline = temp.path().join("offline");
    std::fs::rename(&root, &offline).unwrap();
    let (old_source, failed_generation) = reader.update_in(visual, |v, window, cx| {
        let old = v.note_source().clone();
        v.refresh_inventory_unshared(Default::default(), true, window, cx);
        (old, *v.loading().generation())
    });
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(!*v.loading().active());
        assert!(*v.loading().network_waiting());
        assert_eq!(*v.note_source(), old_source);
        assert!(!v.vault().notes.is_empty(), "failed root retains inventory");
    });
    std::fs::rename(&offline, &root).unwrap();
    reader.update_in(visual, |v, window, cx| {
        v.refresh_inventory_unshared(Default::default(), true, window, cx);
        assert!(*v.loading().generation() > failed_generation);
    });
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(!*v.loading().active());
        assert!(!*v.loading().network_waiting());
        assert_eq!(*v.loading().phase(), "Ready");
    });
}

#[test]
fn explicit_missing_never_falls_back_and_discovery_is_read_only() {
    let root = std::env::temp_dir().join(format!("okilum-progressive-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("other.md"), "# Other").unwrap();
    let mut opts = Opts {
        vault: Some(root.clone()),
        note: Some("absent.md".into()),
        ..Default::default()
    };
    assert!(prepare_first(&opts, &Cancellation::default()).is_err());
    opts.note = None;
    let Event::First {
        document, vault, ..
    } = prepare_first(&opts, &Cancellation::default()).unwrap()
    else {
        panic!("first")
    };
    assert_eq!(document.unwrap().0, "other.md");
    assert!(!vault.inventory_complete);
    assert_eq!(
        std::fs::read_to_string(root.join("other.md")).unwrap(),
        "# Other"
    );
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
    let cancel = Cancellation::default();
    cancel.cancel();
    assert!(prepare_first(&opts, &cancel).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn warm_tree_note_and_search_precede_background_work_and_keep_position(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let fixture = std::env::temp_dir().join(format!("okilum-warm-ui-{}", uuid::Uuid::new_v4()));
    let root = fixture.join("vault");
    std::fs::create_dir_all(root.join("folder")).unwrap();
    let source = (0..100)
        .map(|n| format!("## Section {n}\n\nSaved paragraph {n}.\n\n"))
        .collect::<String>();
    std::fs::write(root.join("last.md"), &source).unwrap();
    for n in 0..100 {
        std::fs::write(root.join(format!("stable-{n:02}.md")), "stable canary").unwrap();
    }
    std::fs::write(root.join("folder/old.md"), "oldcanary").unwrap();
    std::fs::write(root.join("unreadable.md"), [0xff]).unwrap();
    let state = fixture.join("state");
    let diagnostics = reader_diagnostics::Trace::new(Some(state.clone()), Some(root.clone()));
    let opts = Opts {
        diagnostics: Some(diagnostics),
        vault: Some(root.clone()),
        index_dir: Some(fixture.join("cache")),
        session_directory: Some(fixture.join("state")),
        ..Default::default()
    };
    let (send, _receive) = async_channel::unbounded();
    drop(
        prepare_rest(
            &root,
            &Opts {
                note: Some("last.md".into()),
                ..opts.clone()
            },
            &Cancellation::default(),
            &send,
        )
        .unwrap(),
    );
    std::fs::remove_file(root.join("unreadable.md")).unwrap();
    reader_history::ReadingHistory::record_usable_document(
        opts.session_directory.as_ref().unwrap(),
        &root,
        "last.md",
    )
    .unwrap();
    std::fs::remove_file(root.join("folder/old.md")).unwrap();
    std::fs::write(root.join("folder/new.md"), "newcanary").unwrap();
    let (release, hold) = async_channel::bounded(1);
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = new_reader(
            Opts {
                preparation_hold: Some(hold),
                ..opts
            },
            window,
            cx,
        );
        reader = Some(view.clone());
        root_view(&view, window, cx)
    });
    let reader = reader.unwrap();
    reader.update_in(visual, |v, _, _| {
        v.panels_mut().open(reader_layout::Panel::Notes)
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    reader.update_in(visual, |v, window, cx| {
        assert!(v.document_ready());
        assert_eq!(*v.current_rel(), "last.md");
        assert_eq!(v.vault().notes.len(), 103);
        assert_eq!(
            v.vault().unreadable.len(),
            1,
            "cached partial inventory remains explicit"
        );
        assert!(v.vault().entries.iter().any(|e| e.path == "folder/old.md"));
        assert!(*v.loading().active());
        assert!(*v.loading().warm());
        assert!(!*v.loading().show_progress());
        assert!(!v.vault().inventory_complete, "reconciliation is held");
        assert_eq!(
            v.searcher()
                .as_ref()
                .unwrap()
                .search("oldcanary", 5)
                .unwrap()
                .len(),
            1
        );
        v.sync_tree();
        v.tree_mut().toggle("folder");
        v.tree_mut().cursor = Some("stable-30.md".into());
        v.tree_scroll()
            .scroll_to_item_strict(20, ScrollStrategy::Top);
        v.content()
            .update(cx.app(), |state, cx| state.select_all(cx));
        v.content().read(cx).list_state().scroll_to(ListOffset {
            item_ix: 20,
            offset_in_item: px(6.),
        });
        v.open_quick_open(false, window, cx);
        v.set_quick_open_input("old", window, cx);
        v.refresh_quick_open(cx);
    });
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert_eq!(v.quick_open_rows()[0].path, "folder/old.md")
    });
    visual.executor().advance_clock(Duration::from_millis(500));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let (content, selected, tree_offset) = reader.read_with(visual, |v, cx| {
        // Cached search is already open and no rebuild has started yet, so
        // silent warm verification must not show "Checking search data" (#3689).
        assert!(!*v.loading().show_progress());
        let selected = v.content().read(cx).selected_text();
        assert!(
            !selected.is_empty(),
            "selection established before reconciliation"
        );
        let tree_offset = v.tree_scroll().0.borrow().base_handle.offset().y;
        assert!(
            tree_offset < px(-100.),
            "nonzero tree-scroll positive control"
        );
        (v.content().entity_id(), selected, tree_offset)
    });
    release.try_send(()).unwrap();
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    reader.read_with(visual, |v, cx| {
        assert!(v.vault().inventory_complete, "completion positive control");
        assert!(!*v.loading().active());
        assert!(!v.vault().entries.iter().any(|e| e.path == "folder/old.md"));
        assert!(v.vault().entries.iter().any(|e| e.path == "folder/new.md"));
        assert!(
            v.tree().rows.iter().any(|row| row.path == "folder/new.md"),
            "expanded folder survived"
        );
        assert_eq!(v.tree().cursor.as_deref(), Some("stable-30.md"));
        assert_eq!(
            v.tree_scroll().0.borrow().base_handle.offset().y,
            tree_offset
        );
        assert_eq!(v.content().entity_id(), content);
        assert_eq!(v.content().read(cx).selected_text(), selected);
        assert_eq!(
            v.content()
                .read(cx)
                .list_state()
                .logical_scroll_top()
                .item_ix,
            20
        );
        assert_eq!(
            v.content()
                .read(cx)
                .list_state()
                .logical_scroll_top()
                .offset_in_item,
            px(6.)
        );
        assert_eq!(
            v.searcher()
                .as_ref()
                .unwrap()
                .search("newcanary", 5)
                .unwrap()
                .len(),
            1
        );
        assert!(v
            .searcher()
            .as_ref()
            .unwrap()
            .search("oldcanary", 5)
            .unwrap()
            .is_empty());
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let log = std::fs::read_to_string(state.join("reader-diagnostic.log")).unwrap_or_default();
        let events = log
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .collect::<Vec<_>>();
        if events
            .iter()
            .any(|event| event["phase"] == "inventory_first_paint")
        {
            assert!(events
                .iter()
                .any(|event| event["phase"] == "warm_cache" && event["details"]["found"] == true));
            assert!(events
                .iter()
                .any(|event| event["phase"] == "document_published"
                    && event["details"]["warm"] == true));
            assert!(events
                .iter()
                .any(|event| event["phase"] == "primary_selection"
                    && event["details"]["cached"] == true));
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "real paint callback timing positive control"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    visual.update(|window, _| window.remove_window());
    visual.run_until_parked();
    std::fs::remove_dir_all(fixture).unwrap();
}

#[test]
fn warm_progress_policy_suppresses_silent_checks_and_shows_real_search_work() {
    assert!(!warm_publish_needs_progress(false, false));
    assert!(!warm_publish_needs_progress(false, true));
    assert!(!warm_publish_needs_progress(true, true));
    assert!(warm_publish_needs_progress(true, false));

    for silent in [
        "Watching for changes",
        "Discovering notes · 7,989 notes",
        "Checking notes · 7,989 notes",
        "Checking changed folders · 40 notes",
        "Checking changed notes · 40 notes",
    ] {
        assert!(
            !warm_phase_needs_progress(silent),
            "{silent:?} should remain silent on a warm launch"
        );
    }
    for active in [
        "Checking search data",
        "Preparing search",
        "Preparing search in memory",
        "Updating changed notes",
        "Preparing backlinks",
        "Preparing backlinks · 12 notes",
        "Indexing · 42 notes",
        "Reading changed notes · 3,000 notes",
        "Reading notes · 7,989 notes",
        "Preparing aliases · 7,989 notes",
    ] {
        assert!(
            warm_phase_needs_progress(active),
            "{active:?} should schedule warm progress"
        );
    }
}

#[gpui::test]
fn warm_launch_with_missing_search_cache_shows_progress_after_delay(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let fixture =
        std::env::temp_dir().join(format!("okilum-warm-cold-search-{}", uuid::Uuid::new_v4()));
    let root = fixture.join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.md"), "# Warm note\n\nSearchable body.").unwrap();
    let cache = fixture.join("cache");
    let opts = Opts {
        vault: Some(root.clone()),
        index_dir: Some(cache.clone()),
        session_directory: Some(fixture.join("state")),
        ..Default::default()
    };
    let (send, _receive) = async_channel::unbounded();
    drop(
        prepare_rest(
            &root,
            &Opts {
                note: Some("note.md".into()),
                ..opts.clone()
            },
            &Cancellation::default(),
            &send,
        )
        .unwrap(),
    );
    // Remove the persisted search generation so warm launch has no usable searcher.
    std::fs::remove_dir_all(cache.join("generations")).unwrap();

    let (release, hold) = async_channel::bounded(1);
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = new_reader(
            Opts {
                preparation_hold: Some(hold),
                ..opts
            },
            window,
            cx,
        );
        reader = Some(view.clone());
        root_view(&view, window, cx)
    });
    let reader = reader.unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        let load = v.loading();
        assert!(*load.active() && *load.warm());
        assert!(
            v.searcher().is_none(),
            "missing cache leaves search unavailable"
        );
        assert!(!*load.show_progress());
    });
    visual.executor().advance_clock(Duration::from_millis(499));
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(!*v.loading().show_progress());
    });
    visual.executor().advance_clock(Duration::from_millis(1));
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        let load = v.loading();
        assert!(*load.show_progress());
        assert_eq!(*load.phase(), "Checking search data");
    });
    release.try_send(()).unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(!*v.loading().active());
        assert!(v.searcher().is_some());
    });
    visual.update(|window, _| window.remove_window());
    visual.run_until_parked();
    std::fs::remove_dir_all(fixture).unwrap();
}

#[gpui::test]
fn warm_launch_with_cached_search_shows_progress_only_on_real_search_rebuild(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let fixture =
        std::env::temp_dir().join(format!("okilum-warm-rebuild-{}", uuid::Uuid::new_v4()));
    let root = fixture.join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.md"), "# Warm note\n\nSearchable body.").unwrap();
    let opts = Opts {
        vault: Some(root.clone()),
        index_dir: Some(fixture.join("cache")),
        session_directory: Some(fixture.join("state")),
        ..Default::default()
    };
    let (send, _receive) = async_channel::unbounded();
    drop(
        prepare_rest(
            &root,
            &Opts {
                note: Some("note.md".into()),
                ..opts.clone()
            },
            &Cancellation::default(),
            &send,
        )
        .unwrap(),
    );

    let (release, hold) = async_channel::bounded(1);
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = new_reader(
            Opts {
                preparation_hold: Some(hold),
                ..opts
            },
            window,
            cx,
        );
        reader = Some(view.clone());
        root_view(&view, window, cx)
    });
    let reader = reader.unwrap();
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_secs(2));
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        let load = v.loading();
        assert!(*load.active() && *load.warm());
        assert!(v.searcher().is_some());
        assert!(!*load.show_progress());
    });
    reader.update_in(visual, |v, window, cx| {
        let generation = *v.loading().generation();
        v.apply_preparation_event(
            generation,
            Event::Progress("Preparing search".into()),
            window,
            cx,
        );
    });
    visual.executor().advance_clock(Duration::from_millis(499));
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(!*v.loading().show_progress());
    });
    visual.executor().advance_clock(Duration::from_millis(1));
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        let load = v.loading();
        assert!(*load.show_progress());
        assert_eq!(*load.phase(), "Preparing search");
    });
    release.try_send(()).unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |v, _| {
        assert!(!*v.loading().active());
    });
    visual.update(|window, _| window.remove_window());
    visual.run_until_parked();
    std::fs::remove_dir_all(fixture).unwrap();
}

/// Same-host test-renderer publication probe. Optional Linux preload delays
/// actual vault I/O before publication; the preferences hold only isolates
/// that phase from the deterministic executor's serial background work.
#[gpui::test]
#[ignore = "manual before/after warm first-tree frame measurement"]
fn warm_first_tree_frame_profile(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let fixture = std::env::temp_dir().join(format!("okilum-warm-frame-{}", uuid::Uuid::new_v4()));
    let root = fixture.join("vault");
    std::fs::create_dir_all(&root).unwrap();
    let paragraphs = std::env::var("OKILUM_WARM_PROFILE_PARAGRAPHS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(40);
    #[cfg(unix)]
    std::fs::write(
        root.join("asset:literal-name.bin"),
        "literal name cache positive control",
    )
    .unwrap();
    let filesystem_delay = std::env::var_os("OKILUM_SLOW_FS_MS").is_some();
    let set_fs_phase = |name: &'static std::ffi::CStr| {
        if !filesystem_delay {
            return;
        }
        #[cfg(target_os = "linux")]
        unsafe {
            #[link(name = "dl")]
            unsafe extern "C" {
                fn dlsym(
                    handle: *mut std::ffi::c_void,
                    name: *const std::ffi::c_char,
                ) -> *mut std::ffi::c_void;
            }
            let symbol = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_phase".as_ptr());
            assert!(!symbol.is_null(), "use the slow-vault-fs preload");
            let set: unsafe extern "C" fn(*const std::ffi::c_char) = std::mem::transmute(symbol);
            set(name.as_ptr());
        }
        #[cfg(not(target_os = "linux"))]
        panic!("filesystem-delay probe is Linux-only: {name:?}");
    };
    let unreadable = std::env::var_os("OKILUM_WARM_PROFILE_UNREADABLE").is_some();
    let total_notes = if unreadable { 5002 } else { 5001 };
    if unreadable {
        std::fs::write(root.join("unreadable.md"), [0xff]).unwrap();
    }
    for section in 0..10 {
        let dir = root.join(format!("section-{section}"));
        std::fs::create_dir(&dir).unwrap();
        for note in 0..500 {
            std::fs::write(
                dir.join(format!("note-{section}-{note}.md")),
                format!(
                    "# Note {section} {note}\n\n[[last]]\n\n{}",
                    "Unicode текст paragraph.\n\n".repeat(paragraphs)
                ),
            )
            .unwrap();
        }
    }
    let links = std::env::var("OKILUM_WARM_PROFILE_LINKS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    assert!(links <= 5000);
    let mut primary = String::from("# Last\n\nSaved searchcanary\n\n");
    for n in 0..links {
        primary.push_str(&format!("[Note {n}](note-{}-{}.md)\n\n", n / 500, n % 500));
    }
    std::fs::write(root.join("last.md"), &primary).unwrap();
    if filesystem_delay {
        set_fs_phase(c"positive_control");
        let delay: u64 = std::env::var("OKILUM_SLOW_FS_MS").unwrap().parse().unwrap();
        let start = std::time::Instant::now();
        std::fs::metadata(root.join("last.md")).unwrap();
        assert!(start.elapsed() >= Duration::from_millis(delay));
        let start = std::time::Instant::now();
        assert_eq!(
            std::fs::read_to_string(root.join("last.md")).unwrap(),
            primary
        );
        assert!(start.elapsed() >= Duration::from_millis(delay));
        set_fs_phase(c"setup");
    }
    let opts = Opts {
        vault: Some(root.clone()),
        note: Some("last.md".into()),
        index_dir: Some(fixture.join("cache")),
        ..Default::default()
    };
    let (send, _receive) = async_channel::unbounded();
    drop(prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap());
    let delays = if filesystem_delay {
        vec![0]
    } else {
        vec![0, 650]
    };
    let samples = if filesystem_delay { 3 } else { 5 };
    for delay_ms in delays {
        for sample in 0..samples {
            let (release, hold) = async_channel::bounded(1);
            let mut reader = None;
            set_fs_phase(c"warm_primary");
            let start = std::time::Instant::now();
            let (_, visual) = cx.add_window_view(|window, cx| {
                let view = new_reader(
                    Opts {
                        panel_preferences_hold: Some(hold),
                        ..opts.clone()
                    },
                    window,
                    cx,
                );
                reader = Some(view.clone());
                root_view(&view, window, cx)
            });
            let reader = reader.unwrap();
            reader.update_in(visual, |v, _, _| {
                v.panels_mut().open(reader_layout::Panel::Notes)
            });
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let first_document_ms = start.elapsed().as_secs_f64() * 1000.;
            let early_tree = reader.read_with(visual, |v, _| v.vault().notes.len() == total_notes);
            let mut first_tree_ms = early_tree.then(|| start.elapsed().as_secs_f64() * 1000.);
            set_fs_phase(c"setup");
            reader.update_in(visual, |v, _, cx| {
                assert!(v.document_ready());
                assert_eq!(v.link_identities().len(), links);
                assert_eq!(v.link_original_source().as_deref(), Some(primary.as_str()));
                assert!(v.tree().rows.iter().any(|row| row.path == "last.md"));
                v.content().update(cx.app(), |state, cx| {
                    state.set_search_query("searchcanary", cx);
                    assert!(
                        state.search_status().1 > 0,
                        "parsed document input positive control"
                    );
                });
            });
            // Positive control: preferences/reconciliation are provably unfinished.
            reader.read_with(visual, |v, _| assert!(*v.loading().active()));
            if filesystem_delay {
                // The deterministic executor would run the blocking rest
                // worker serially. Measure first publication, then cancel;
                // normal regressions cover reconciliation and retention.
                assert!(early_tree, "complete cached tree precedes reconciliation");
                reader.update_in(visual, |v, _, cx| v.cancel_loading(cx));
            }
            std::thread::sleep(Duration::from_millis(delay_ms));
            release.try_send(()).unwrap();
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
            let tree_ms = first_tree_ms
                .take()
                .unwrap_or_else(|| start.elapsed().as_secs_f64() * 1000.);
            reader.read_with(visual, |v, _| {
                assert_eq!(v.vault().notes.len(), total_notes);
                assert_eq!(*v.current_rel(), "last.md");
                assert!(!*v.loading().active());
                assert_eq!(
                    v.searcher()
                        .as_ref()
                        .unwrap()
                        .search("searchcanary", 5)
                        .unwrap()
                        .len(),
                    1
                );
            });
            visual.update(|window, _| window.remove_window());
            visual.run_until_parked();
            diagnostic_error!(
                "WARM_FRAME_PROFILE sample={sample} notes={total_notes} links={links} filesystem_delay={filesystem_delay} paragraphs={paragraphs} unreadable={unreadable} first_document_ms={first_document_ms:.2} first_tree_frame_ms={tree_ms:.2} tree_before_reconcile={early_tree}; GPUI test renderer, OS-warm fixture, controlled {delay_ms}ms preferences hold, native timing NOT_RUN"
            );
        }
    }
    std::fs::remove_dir_all(fixture).unwrap();
}

#[test]
fn warm_snapshot_is_published_before_reconciliation_and_updates_search() {
    let temp = std::env::temp_dir().join(format!("okilum-warm-{}", uuid::Uuid::new_v4()));
    let root = temp.join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("Target.md"), "# Target").unwrap();
    std::fs::write(root.join("Note.md"), "[[Target]] oldcanary").unwrap();
    let opts = Opts {
        vault: Some(root.clone()),
        index_dir: Some(temp.join("cache")),
        session_directory: Some(temp.join("state")),
        ..Default::default()
    };
    let (send, receive) = async_channel::unbounded();
    let cold = prepare_rest(
        &root,
        &Opts {
            note: Some("Note.md".into()),
            ..opts.clone()
        },
        &Cancellation::default(),
        &send,
    )
    .unwrap();
    while let Ok(event) = receive.try_recv() {
        assert!(!matches!(event, Event::First { .. }));
    }
    drop(cold);
    std::fs::write(
        root.join("Note.md"),
        "[[Target]] newcanary plus changed length",
    )
    .unwrap();
    let (send, receive) = async_channel::unbounded();
    let Event::First {
        vault,
        searcher,
        document,
        ..
    } = prepare_first_with_last_document(&opts, &Cancellation::default(), |_| {
        Ok(Some("Note.md".into()))
    })
    .unwrap()
    else {
        panic!("first publication expected")
    };
    assert_eq!(vault.notes.len(), 2);
    assert_eq!(vault.backlinks("Target.md").len(), 1);
    assert!(!vault.inventory_complete, "saved state is provisional");
    assert_eq!(searcher.unwrap().search("oldcanary", 10).unwrap().len(), 1);
    assert!(document.unwrap().1.source.contains("oldcanary"));
    let ready = prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap();
    while receive.try_recv().is_ok() {}
    let Event::Ready {
        vault, searcher, ..
    } = ready
    else {
        panic!("ready inventory expected")
    };
    assert!(vault.inventory_complete);
    let searcher = searcher.unwrap();
    assert!(searcher.search("oldcanary", 10).unwrap().is_empty());
    assert_eq!(searcher.search("newcanary", 10).unwrap().len(), 1);
    // Best effort: background indexing may still be writing here (main run 6557 failed
    // only in this cleanup, with every assertion above passing).
    let _ = std::fs::remove_dir_all(temp);
}

#[cfg(target_os = "linux")]
#[test]
fn issue2044_startup_repairs_before_primary_path_and_cached_inventory() {
    use okilum_sync_controller::conflicts::{self, ApplyOutcome, Choice};
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    let state = fixture.path().join("state");
    let recovery = state.join("sync-conflicts");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&state).unwrap();
    conflicts::prepare_recovery(&recovery).unwrap();
    let copy = Path::new("note.sync-conflict-20261104-123456-ABC2345.md");
    std::fs::write(root.join("note.md"), b"this").unwrap();
    std::fs::write(root.join(copy), b"that").unwrap();
    let preview = conflicts::preview(&root, copy).unwrap();
    let ApplyOutcome::Applied(receipt) =
        conflicts::apply(&preview, Choice::KeepBoth, &recovery).unwrap()
    else {
        panic!("fixture must apply")
    };
    // Model the durable capture gap. Actual process termination at both
    // captures is independently exercised by the controller subprocess test.
    std::fs::remove_file(receipt.recovery_record.with_extension("complete")).unwrap();
    std::fs::remove_file(root.join("note.md")).unwrap();
    let opts = Opts {
        vault: Some(root.clone()),
        note: Some("note.md".into()),
        session_directory: Some(state),
        index_dir: Some(fixture.path().join("index")),
        ..Default::default()
    };
    assert!(!root.join("note.md").exists(), "gap control");
    assert_eq!(reader_sync_conflicts::recover_before_open(&opts).len(), 1);
    let Event::First {
        document, vault, ..
    } = prepare_first(&opts, &Cancellation::default()).unwrap()
    else {
        panic!("first document expected")
    };
    assert_eq!(document.unwrap().0, "note.md");
    assert!(vault.notes.iter().any(|note| note.path == "note.md"));
    assert_eq!(std::fs::read(root.join("note.md")).unwrap(), b"this");
    assert_eq!(std::fs::read(root.join(copy)).unwrap(), b"that");
}

#[cfg(unix)]
#[test]
fn outside_symlink_startup_preserves_link_identity_with_an_empty_pane() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let outside = fixture.path().join("outside.md");
    std::fs::write(&outside, "# External\n\nOutside target body.").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("Linked.md")).unwrap();

    let Event::First {
        intent, document, ..
    } = prepare_first(
        &Opts {
            vault: Some(root.clone()),
            note: Some("Linked.md".into()),
            index_dir: Some(fixture.path().join("index")),
            ..Default::default()
        },
        &Cancellation::default(),
    )
    .unwrap()
    else {
        panic!("expected a first document");
    };
    assert_eq!(intent.root, root.canonicalize().unwrap());
    assert_eq!(intent.note.as_deref(), Some("Linked.md"));
    let (rel, prepared) = document.unwrap();
    assert_eq!(rel, "Linked.md");
    assert!(prepared.source.is_empty());
    assert!(prepared.canonical_source.is_none());
    assert_eq!(
        prepared.unavailable_reason,
        Some(okilum_core::note_symlink::UnavailableNoteLink::OutsideVault)
    );
}

#[cfg(unix)]
#[gpui::test]
fn outside_symlink_restore_and_full_refresh_respect_opening_snapshot(cx: &mut TestAppContext) {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    let outside = fixture.path().join("outside.md");
    std::fs::write(&outside, "# Original outside note").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("Linked.md")).unwrap();
    let other = fixture.path().join("other.md");
    std::fs::write(&other, "# Original outside note").unwrap();
    std::os::unix::fs::symlink(&other, root.join("Other.md")).unwrap();
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(root.canonicalize().unwrap()),
                note: Some("Linked.md".into()),
                exact_restore: true,
                index_dir: Some(fixture.path().join("index")),
                session_directory: Some(fixture.path().join("state")),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    let assert_refused = |r: &ReaderRef, rel| {
        assert_eq!(*r.current_rel(), rel);
        assert!(r.note_source().is_empty());
        assert!(!*r.outside_link());
        assert_eq!(
            r.link_notice(),
            Some(okilum_core::note_symlink::OUTSIDE_UNAVAILABLE),
        );
    };
    visual.run_until_parked();
    reader.update_in(visual, |r, window, cx| {
        assert!(r.document_ready());
        assert_refused(&r.view(), "Linked.md");
        r.open_selected_note("Linked.md", None, None, window, cx);
    });
    visual.run_until_parked();
    let refresh = |r: &mut ReaderMut, window: &mut Window, cx: &mut ReaderCx| {
        r.refresh_inventory_unshared(okilum_core::Changes::default(), true, window, cx);
    };
    let assert_original = |r: &ReaderRef| {
        assert!(*r.outside_link());
        assert!(r.note_source().contains("Original outside note"));
    };
    reader.update_in(visual, |r, window, cx| {
        assert_original(&r.view());
        refresh(r, window, cx);
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window, cx| {
        assert_original(&r.view());
        r.open_selected_note("Linked.md", None, None, window, cx);
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window, cx| {
        assert_original(&r.view());
        std::fs::rename(&outside, fixture.path().join("retired.md")).unwrap();
        std::fs::write(&outside, "# Replacement outside note").unwrap();
        refresh(r, window, cx);
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window, cx| {
        assert_refused(&r.view(), "Linked.md");
        r.open_selected_note("Other.md", None, None, window, cx);
    });
    visual.run_until_parked();
    reader.update_in(visual, |r, window, cx| {
        assert_original(&r.view());
        std::fs::remove_file(root.join("Other.md")).unwrap();
        refresh(r, window, cx);
    });
    visual.run_until_parked();
    reader.read_with(visual, |r, _| {
        assert_refused(&r.view(), "Other.md");
        assert!(r.deleted_note_is_none());
    });
}

#[test]
fn corrupt_history_does_not_block_folder_open() {
    let temp = std::env::temp_dir().join(format!("okilum-open-history-{}", uuid::Uuid::new_v4()));
    let root = temp.join("vault");
    let state = temp.join("state");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(root.join("first.md"), "# First").unwrap();
    for bytes in [b"broken".as_slice(), b"{\"schema\":999}"] {
        std::fs::write(state.join("update-session.json"), bytes).unwrap();
        let Event::First {
            document,
            recovery_notice,
            ..
        } = prepare_first(
            &Opts {
                vault: Some(root.clone()),
                session_directory: Some(state.clone()),
                ..Default::default()
            },
            &Cancellation::default(),
        )
        .unwrap()
        else {
            panic!("first document expected")
        };
        assert_eq!(document.unwrap().0, "first.md");
        assert!(recovery_notice.is_some());
        assert_eq!(std::fs::read(root.join("first.md")).unwrap(), b"# First");
    }
    std::fs::remove_dir_all(temp).unwrap();
}

#[test]
fn root_open_uses_start_note_only_in_saved_now_mode() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let root = fixture.path().join("vault");
    std::fs::create_dir_all(root.join(".okilum")).unwrap();
    let root = root.canonicalize().unwrap();
    let descriptor = okilum_core::vault_descriptor::path(&root);
    std::fs::write(&descriptor, r#"{"start":{"note":"Feed.md"}}"#).unwrap();
    std::fs::write(root.join("Feed.md"), "# Feed").unwrap();
    std::fs::write(root.join("Other.md"), "# Other").unwrap();
    let sidebar_path = reader_sidebar::State::path(&state, &root);
    let opts = Opts {
        vault: Some(root.clone()),
        session_directory: Some(state),
        ..Default::default()
    };
    let opens = |opts: &Opts, expected: &str, reads_history: bool| {
        let Event::First { document, .. } =
            prepare_first_with_last_document(opts, &Cancellation::default(), |_| {
                assert!(reads_history, "history must not supply this target");
                Ok(Some("Other.md".into()))
            })
            .unwrap()
        else {
            panic!("first document expected");
        };
        assert_eq!(document.unwrap().0, expected);
    };
    opens(&opts, "Other.md", true);
    let mut saved = reader_sidebar::State::default();
    saved.choose_now(true);
    saved.select_left_mode(reader_sidebar::LeftMode::Tree);
    saved.save(&sidebar_path).unwrap();
    opens(&opts, "Other.md", true);
    saved.select_left_mode(reader_sidebar::LeftMode::Now);
    saved.save(&sidebar_path).unwrap();
    opens(&opts, "Feed.md", false);

    let explicit = Opts {
        note: Some("Other.md".into()),
        ..opts.clone()
    };
    opens(&explicit, "Other.md", false);
    opens(
        &Opts {
            exact_restore: true,
            ..explicit.clone()
        },
        "Other.md",
        false,
    );
    opens(
        &Opts {
            single_file: true,
            ..explicit
        },
        "Other.md",
        false,
    );
    opens(
        &Opts {
            open_path: Some(root.join("Other.md")),
            ..opts.clone()
        },
        "Other.md",
        false,
    );

    std::fs::write(&descriptor, r#"{"start":{"note":"../Feed.md"}}"#).unwrap();
    opens(&opts, "Other.md", true);
    std::fs::remove_file(descriptor).unwrap();
    opens(&opts, "Other.md", true);
}

/// The sidebar files are the bytes older versions wrote, not a state built
/// here: they are the only way left to reach `start.note` (#4362).
#[test]
fn start_note_works_only_until_tree_replaces_the_now_saved_by_an_older_version() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let root = fixture.path().join("vault");
    std::fs::create_dir_all(root.join(".okilum")).unwrap();
    let root = root.canonicalize().unwrap();
    let descriptor = okilum_core::vault_descriptor::path(&root);
    let declared = r#"{"start":{"note":"Feed.md"}}"#;
    std::fs::write(&descriptor, declared).unwrap();
    std::fs::write(root.join("Feed.md"), "# Feed").unwrap();
    std::fs::write(root.join("Other.md"), "# Other").unwrap();
    let sidebar_path = reader_sidebar::State::path(&state, &root);
    std::fs::create_dir_all(sidebar_path.parent().unwrap()).unwrap();
    let opts = Opts {
        vault: Some(root.clone()),
        session_directory: Some(state),
        ..Default::default()
    };
    let opened = || {
        let Event::First { document, .. } =
            prepare_first_with_last_document(&opts, &Cancellation::default(), |_| {
                Ok(Some("Other.md".into()))
            })
            .unwrap()
        else {
            panic!("first document expected");
        };
        document.unwrap().0
    };

    // Selecting Now today enables it and leaves the saved tab alone.
    let mut current = reader_sidebar::State::default();
    current.set_now_enabled(true);
    current.save(&sidebar_path).unwrap();
    assert_eq!(opened(), "Other.md");

    for older in [
        r#"{"left_mode":"now"}"#,
        r#"{"left_mode":"now","now_enabled":true}"#,
    ] {
        std::fs::write(&sidebar_path, older).unwrap();
        assert_eq!(opened(), "Feed.md", "{older}");
        assert_eq!(opened(), "Feed.md", "opening alone keeps it: {older}");

        let mut chosen = reader_sidebar::State::load(&sidebar_path);
        chosen.select_left_mode(reader_sidebar::LeftMode::Tree);
        chosen.save(&sidebar_path).unwrap();
        assert_eq!(opened(), "Other.md", "{older}");
        chosen.set_now_enabled(true);
        chosen.save(&sidebar_path).unwrap();
        assert_eq!(opened(), "Other.md", "{older}");
    }
    assert_eq!(std::fs::read_to_string(&descriptor).unwrap(), declared);
}

#[test]
fn root_bound_last_document_hint_is_validated_and_missing_hint_falls_back() {
    let root = std::env::temp_dir().join(format!("okilum-last-hint-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("first.md"), "# First").unwrap();
    std::fs::write(root.join("last.md"), "# Last").unwrap();
    let opts = Opts {
        vault: Some(root.clone()),
        ..Default::default()
    };
    let Event::First { document, .. } =
        prepare_first_with_last_document(&opts, &Cancellation::default(), |queried| {
            assert_eq!(queried, root.canonicalize().unwrap());
            Ok(Some("last.md".into()))
        })
        .unwrap()
    else {
        panic!("first")
    };
    assert_eq!(document.unwrap().0, "last.md");
    std::fs::remove_file(root.join("last.md")).unwrap();
    let Event::First { document, .. } =
        prepare_first_with_last_document(&opts, &Cancellation::default(), |_| {
            Ok(Some("last.md".into()))
        })
        .unwrap()
    else {
        panic!("first")
    };
    assert_eq!(document.unwrap().0, "");
    let explicit = Opts {
        note: Some("absent.md".into()),
        ..opts
    };
    assert!(
        prepare_first_with_last_document(&explicit, &Cancellation::default(), |_| panic!(
            "explicit request must not consult last document"
        ))
        .is_err()
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn vault_note_that_is_an_archive_opens_as_a_file_not_a_document() {
    // `--vault <v> --note qa.zip` (#1080): the vault loads with an empty first
    // document and the archive keeps its place as the requested file.
    let root = std::env::temp_dir().join(format!("okilum-zip-note-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("first.md"), "# First").unwrap();
    std::fs::write(root.join("qa.zip"), b"PK\x05\x06").unwrap();
    let opts = Opts {
        vault: Some(root.clone()),
        note: Some("qa.zip".into()),
        ..Default::default()
    };
    let Event::First {
        intent, document, ..
    } = prepare_first_with_last_document(&opts, &Cancellation::default(), |_| Ok(None)).unwrap()
    else {
        panic!("first")
    };
    assert!(!intent.single_file);
    assert_eq!(intent.note.as_deref(), Some("qa.zip"));
    assert_eq!(document.unwrap().0, "");
    // The remembered archive uses the same preview path as the explicit open.
    let vault = Opts { note: None, ..opts };
    let Event::First {
        intent, document, ..
    } = prepare_first_with_last_document(&vault, &Cancellation::default(), |_| {
        Ok(Some("qa.zip".into()))
    })
    .unwrap()
    else {
        panic!("first")
    };
    assert_eq!(intent.note.as_deref(), Some("qa.zip"));
    assert_eq!(document.unwrap().0, "");

    std::fs::remove_file(root.join("qa.zip")).unwrap();
    let Event::First {
        intent, document, ..
    } = prepare_first_with_last_document(&vault, &Cancellation::default(), |_| {
        Ok(Some("qa.zip".into()))
    })
    .unwrap()
    else {
        panic!("first")
    };
    assert_eq!(intent.note, None);
    assert_eq!(document.unwrap().0, "");
    std::fs::remove_dir_all(root).unwrap();
}

#[gpui::test]
fn uncached_deep_document_switches_before_inventory_and_survives_completion(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let temp = TestDirectory::new();
    let root = temp.path().join("vault");
    std::fs::create_dir_all(root.join("deep/new")).unwrap();
    std::fs::write(root.join("first.md"), "# Initial").unwrap();
    for n in 0..5000 {
        std::fs::write(root.join(format!("note{n}.md")), "# Inventory\n\n[[first]]").unwrap();
    }
    let (release, hold) = async_channel::bounded(1);
    let mut entity = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let reader = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("first.md".into()),
                index_dir: Some(temp.path().join("cache")),
                preparation_hold: Some(hold),
                ..Default::default()
            },
            window,
            cx,
        );
        entity = Some(reader.clone());
        root_view(&reader, window, cx)
    });
    let reader = entity.unwrap();
    visual.run_until_parked();
    // Created AFTER first publication, never inventoried or cached.
    let deep = "deep/new/Unicode-заметка.md";
    let source = (0..300)
        .map(|n| format!("## Fresh {n}\n\nUncached readable paragraph {n}.\n\n"))
        .collect::<String>();
    std::fs::write(root.join(deep), &source).unwrap();
    let started = std::time::Instant::now();
    reader.update_in(visual, |v, window, cx| {
        assert!(*v.loading().active());
        assert!(!v.vault().inventory_complete);
        assert!(!v.vault().notes.iter().any(|note| note.path == deep));
        assert!(v.searcher().is_none());
        v.open_note(deep, None, window, cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let readable = started.elapsed();
    reader.update_in(visual, |v, window, cx| {
        assert_eq!(*v.current_rel(), deep);
        assert!(v.note_source().contains("Fresh 299"));
        assert_eq!(v.content().read(cx).preparation_status(), Some(Ok(())));
        assert!(v.searcher().is_none());
        v.open_find(window, cx);
        v.find_input().update(cx.app(), |input, cx| {
            input.set_value("Uncached", window, cx)
        });
        v.run_find(window, cx);
        assert_eq!(v.content().read(cx).search_status().1, 300);
    });
    // Find intentionally reveals its first match on the next layout.
    // Settle that user action before establishing the scroll baseline.
    visual.run_until_parked();
    for _ in 0..3 {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
    }
    reader.update_in(visual, |v, _, cx| {
        v.content().read(cx).list_state().scroll_to(ListOffset {
            item_ix: 10,
            offset_in_item: px(7.),
        });
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
    let content = reader.read_with(visual, |v, cx| {
        let position = v.content().read(cx).list_state().logical_scroll_top();
        assert_eq!(
            position.item_ix, 10,
            "nonzero baseline established BEFORE inventory release"
        );
        assert_eq!(position.offset_in_item, px(7.));
        assert!(!v.vault().inventory_complete);
        v.content().entity_id()
    });
    release.try_send(()).unwrap();
    visual.run_until_parked();
    reader.read_with(visual, |v, cx| {
        assert_eq!(*v.current_rel(), deep);
        assert_eq!(
            v.content().entity_id(),
            content,
            "inventory must not replace unchanged selected document"
        );
        assert!(v.vault().inventory_complete);
        assert!(v.searcher().is_some());
        assert_eq!(
            v.content()
                .read(cx)
                .list_state()
                .logical_scroll_top()
                .item_ix,
            10
        );
        assert_eq!(
            v.content()
                .read(cx)
                .list_state()
                .logical_scroll_top()
                .offset_in_item,
            px(7.)
        );
        assert_eq!(v.find_input().read(cx).value().as_ref(), "Uncached");
    });
    assert_eq!(std::fs::read_to_string(root.join(deep)).unwrap(), source);
    diagnostic_error!(
        "338 uncached deep >4KiB selected after publication, 5002 synthetic notes: readable={readable:?}; inventory held; no native timing claim"
    );
}

#[gpui::test]
fn first_document_and_input_work_before_inventory_release(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let root = std::env::temp_dir().join(format!("okilum-progressive-ui-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let source = (0..200)
        .map(|i| format!("## Section {i}\n\nReadable paragraph {i}.\n\n"))
        .collect::<String>();
    std::fs::write(root.join("first.md"), &source).unwrap();
    for n in 0..5000 {
        std::fs::write(
            root.join(format!("note-{n}.md")),
            format!("# Synthetic {n}\n\n[[first]]"),
        )
        .unwrap();
    }
    let (release, hold) = async_channel::bounded(1);
    let mut reader = None;
    let start = std::time::Instant::now();
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("first.md".into()),
                preparation_hold: Some(hold),
                ..Default::default()
            },
            window,
            cx,
        );
        reader = Some(view.clone());
        root_view(&view, window, cx)
    });
    let reader = reader.unwrap();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let first_frame = start.elapsed();
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let first = start.elapsed();
    reader.update_in(visual, |v, window, cx| {
        assert!(v.document_ready());
        assert_eq!(*v.current_rel(), "first.md");
        assert!(*v.loading().active());
        assert!(v.searcher().is_none(), "positive unfinished-work control");
        assert!(!v.vault().inventory_complete);
        v.open_find(window, cx);
        v.find_input().update(cx.app(), |input, cx| {
            input.set_value("Readable", window, cx)
        });
        v.run_find(window, cx);
        v.content().read(cx).list_state().scroll_to_reveal_item(100);
    });
    visual.run_until_parked();
    let input = start.elapsed();
    reader.update_in(visual, |v, window, cx| {
        assert_eq!(v.find_input().read(cx).value().as_ref(), "Readable");
        assert!(
            v.content()
                .read(cx)
                .list_state()
                .logical_scroll_top()
                .item_ix
                > 0
        );
        v.dismiss(window, cx);
        assert!(!*v.loading().active());
        assert!(v.document_ready());
        assert_eq!(*v.current_rel(), "first.md");
    });
    let cancelled = start.elapsed();
    // An independently delayed worker phase remains held for >3 seconds.
    // Input and cancellation above ran while it was provably unfinished.
    let delayed_release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(3100));
        release
    });
    delayed_release.join().unwrap().try_send(()).unwrap();
    visual.run_until_parked();
    let teardown = start.elapsed();
    reader.update_in(visual, |v, _, _| {
        assert!(v.searcher().is_none());
        assert_eq!(*v.current_rel(), "first.md");
        assert_eq!(*v.loading().phase(), "Preparation cancelled");
    });
    diagnostic_error!(
        "progressive GPUI harness, 5001 synthetic notes: first_frame={first_frame:?}, first_document={first:?}, input_scroll={input:?}, cancel_ack={cancelled:?}, worker_teardown={teardown:?}; all input before >3s inventory release; whole_ready=cancelled; native timing NOT_RUN"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("first.md")).unwrap(),
        source
    );
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 5001);
    std::fs::remove_dir_all(root).unwrap();
}
#[gpui::test]
fn cancelled_prepublication_and_superseded_open_preserve_current_document(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let root = std::env::temp_dir().join(format!("okilum-open-race-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("a")).unwrap();
    std::fs::create_dir_all(root.join("b")).unwrap();
    std::fs::write(root.join("a/first.md"), "# Old document").unwrap();
    std::fs::write(root.join("b/second.md"), "# New document").unwrap();
    let (old_release, old_hold) = async_channel::bounded(1);
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = new_reader(
            Opts {
                vault: Some(root.join("a")),
                note: Some("first.md".into()),
                preparation_hold: Some(old_hold),
                ..Default::default()
            },
            window,
            cx,
        );
        reader = Some(view.clone());
        root_view(&view, window, cx)
    });
    let reader = reader.unwrap();
    visual.run_until_parked();
    let (late_release, late_hold) = async_channel::bounded(1);
    reader.update_in(visual, |v, window, cx| {
        let content = v.content().entity_id();
        let history = v.navigation_history().clone();
        v.start_loading(
            Opts {
                vault: Some(root.join("missing")),
                validation_hold: Some(late_hold),
                ..Default::default()
            },
            window,
            cx,
        );
        v.cancel_loading(cx);
        assert_eq!(v.content().entity_id(), content);
        assert_eq!(*v.navigation_history(), history);
        assert_eq!(*v.vault_root(), root.join("a"));
        assert!(v.document_ready());
    });
    let (new_release, new_hold) = async_channel::bounded(1);
    reader.update_in(visual, |v, window, cx| {
        v.start_loading(
            Opts {
                vault: Some(root.join("b")),
                note: Some("second.md".into()),
                preparation_hold: Some(new_hold),
                ..Default::default()
            },
            window,
            cx,
        )
    });
    visual.run_until_parked();
    old_release.try_send(()).unwrap();
    late_release.try_send(()).unwrap();
    visual.run_until_parked();
    reader.update_in(visual, |v, _, cx| {
        assert_eq!(*v.current_rel(), "second.md");
        assert_eq!(*v.vault_root(), root.join("b"));
        assert_eq!(*v.navigation_history(), ["second.md"]);
        assert!(v.link_notice().is_none());
        assert!(*v.loading().active());
        v.cancel_loading(cx);
    });
    new_release.try_send(()).unwrap();
    visual.run_until_parked();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn search_batch_uses_only_the_named_complete_generation_including_repairs() {
    use okilum_core::search::SearchDocument;
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    let base = fixture.path().join("cache");
    std::fs::create_dir(&root).unwrap();
    for path in ["a.md", "b.md"] {
        std::fs::write(root.join(path), "source").unwrap();
    }
    let vault = Vault::scan(&root).unwrap();
    let documents = [
        SearchDocument {
            path: "a.md".into(),
            title: "A".into(),
            text: "initialcanary".into(),
        },
        SearchDocument {
            path: "b.md".into(),
            title: "B".into(),
            text: "retainedcanary".into(),
        },
    ];
    let baseline =
        Searcher::build_snapshot_in_memory(&vault, &documents, &mut |_, _| Ok(())).unwrap();
    let prior = base.join("generations").join("a".repeat(64));
    let completed = prior.with_extension("repairs").join("completed");
    std::fs::create_dir_all(&completed).unwrap();
    baseline.copy_committed_to(&completed).unwrap();
    std::fs::write(completed.join("complete"), b"1").unwrap();
    assert!(
        !prior.exists(),
        "Windows/checkpoint storage positive control"
    );
    let updated = [SearchDocument {
        path: "a.md".into(),
        title: "A".into(),
        text: "updatedcanary".into(),
    }];
    let cancel = Cancellation::default();
    let (first, generation, _first_pin) =
        prepare_search_batch(&vault, &updated, &[], &base, &prior, &cancel)
            .unwrap()
            .unwrap();
    assert!(first.search("initialcanary", 5).unwrap().is_empty());
    assert_eq!(first.search("updatedcanary", 5).unwrap().len(), 1);
    assert_eq!(first.search("retainedcanary", 5).unwrap().len(), 1);
    assert_eq!(baseline.search("initialcanary", 5).unwrap().len(), 1);
    let next = base.join("generations").join(generation);
    assert!(!next.exists());
    let (second, _, _) = prepare_search_batch(&vault, &[], &["b.md".into()], &base, &next, &cancel)
        .unwrap()
        .unwrap();
    assert_eq!(second.search("updatedcanary", 5).unwrap().len(), 1);
    assert!(second.search("retainedcanary", 5).unwrap().is_empty());
    assert_eq!(first.search("retainedcanary", 5).unwrap().len(), 1);
    // Other IDs' completed repairs cannot satisfy a missing baseline.
    let missing = base.join("generations").join("b".repeat(64));
    assert!(
        prepare_search_batch(&vault, &[], &[], &base, &missing, &cancel)
            .unwrap()
            .is_none()
    );
    // Index files copied before a crash are not published without the marker.
    let incomplete = missing.with_extension("repairs").join("incomplete");
    std::fs::create_dir_all(&incomplete).unwrap();
    first.copy_committed_to(&incomplete).unwrap();
    assert!(
        prepare_search_batch(&vault, &[], &[], &base, &missing, &cancel)
            .unwrap()
            .is_none()
    );
}

/// Each launch is a new process with only the persisted snapshot/search bank.
#[test]
fn second_unchanged_relaunch_reuses_sources_and_graph() {
    unchanged_relaunch_fixture(false, 0);
}

#[test]
fn second_unchanged_relaunch_after_topology_delta_reuses_sources_and_graph() {
    unchanged_relaunch_fixture(true, 0);
}

#[test]
fn persisted_relaunch_with_small_source_batch_refreshes_graph_and_search() {
    for changed in [1, 10] {
        unchanged_relaunch_fixture(false, changed);
    }
}

fn unchanged_relaunch_fixture(topology_delta: bool, changed_sources: usize) {
    let fixture = tempfile::Builder::new()
        .prefix("okilum-unchanged-relaunch-")
        .tempdir()
        .unwrap();
    let root = fixture.path().join("vault");
    std::fs::create_dir_all(root.join("notes")).unwrap();
    std::fs::write(root.join("last.md"), "# Last\n\nunchangedcanary").unwrap();
    for n in 0..5000 {
        std::fs::write(
            root.join(format!("notes/note-{n}.md")),
            format!(
                "# Note {n}\n\n[[last]]\n[Last](../last.md)\n{}",
                "Stable paragraph.\n\n".repeat(40)
            ),
        )
        .unwrap();
        std::fs::File::options()
            .write(true)
            .open(root.join(format!("notes/note-{n}.md")))
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + n)),
            )
            .unwrap();
    }
    for launch in 0..=2 {
        if launch == 1 {
            for n in 0..changed_sources {
                std::fs::write(
                    root.join(format!("notes/note-{n}.md")),
                    format!(
                        "# Changed {n}\n\nnewbatchcanary\n[[notes/note-4999]]\n[New](note-4999.md)"
                    ),
                )
                .unwrap();
            }
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "reader_loading::tests::unchanged_relaunch_probe_child",
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("OKILUM_UNCHANGED_RELAUNCH_FIXTURE", fixture.path())
            .env("OKILUM_UNCHANGED_RELAUNCH_NUMBER", launch.to_string())
            .env(
                "OKILUM_RELAUNCH_CHANGED_SOURCES",
                changed_sources.to_string(),
            )
            .env(
                "OKILUM_RELAUNCH_TOPOLOGY_DELTA",
                if topology_delta { "1" } else { "0" },
            )
            .status()
            .unwrap();
        assert!(status.success(), "fresh-process launch {launch}");
    }
}

#[test]
fn unchanged_relaunch_probe_child() {
    let Some(fixture) = std::env::var_os("OKILUM_UNCHANGED_RELAUNCH_FIXTURE") else {
        return;
    };
    let fixture = PathBuf::from(fixture);
    let root = fixture.join("vault").canonicalize().unwrap();
    let launch: usize = std::env::var("OKILUM_UNCHANGED_RELAUNCH_NUMBER")
        .unwrap()
        .parse()
        .unwrap();
    let changed_sources: usize = std::env::var("OKILUM_RELAUNCH_CHANGED_SOURCES")
        .unwrap_or_else(|_| "0".into())
        .parse()
        .unwrap();
    #[cfg(target_os = "linux")]
    let calls = if std::env::var_os("OKILUM_SLOW_FS_MS").is_some() {
        #[link(name = "dl")]
        unsafe extern "C" {
            fn dlsym(
                handle: *mut std::ffi::c_void,
                name: *const std::ffi::c_char,
            ) -> *mut std::ffi::c_void;
        }
        unsafe {
            let set = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_phase".as_ptr());
            let count = dlsym(std::ptr::null_mut(), c"okilum_slow_fs_count".as_ptr());
            assert!(
                !set.is_null() && !count.is_null(),
                "filesystem injection must be installed"
            );
            let set: unsafe extern "C" fn(*const std::ffi::c_char) = std::mem::transmute::<
                *mut std::ffi::c_void,
                unsafe extern "C" fn(*const std::ffi::c_char),
            >(set);
            let count: unsafe extern "C" fn(i32) -> std::ffi::c_ulong = std::mem::transmute::<
                *mut std::ffi::c_void,
                unsafe extern "C" fn(i32) -> std::ffi::c_ulong,
            >(count);
            set(c"positive_control".as_ptr());
            std::fs::read(root.join("last.md")).unwrap();
            okilum_core::vault::warm::SourceRevision::read(&root.join("last.md")).unwrap();
            assert!(
                count(0) > 0 && count(1) > 0 && count(2) > 0,
                "open/read/stat positive control"
            );
            set(c"warm_reconcile".as_ptr());
            Some(count)
        }
    } else {
        None
    };
    let state = fixture.join(format!("trace-{launch}"));
    let session = fixture.join("session");
    let trace = reader_diagnostics::Trace::new(Some(state.clone()), Some(root.clone()));
    let opts = Opts {
        vault: Some(root.clone()),
        note: Some("last.md".into()),
        index_dir: Some(fixture.join("cache")),
        session_directory: Some(session),
        diagnostics: Some(trace.clone()),
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let first = prepare_first(&opts, &Cancellation::default()).unwrap();
    let first_ms = started.elapsed().as_secs_f64() * 1000.;
    let Event::First {
        snapshot,
        vault: first_vault,
        searcher: first_searcher,
        ..
    } = first
    else {
        panic!("first publication")
    };
    if launch > 0 {
        assert_eq!(first_vault.notes.len(), 5001, "cached first inventory");
        assert!(
            first_searcher.is_some(),
            "persisted search generation must open before reconcile"
        );
    }
    let (send, _receive) = async_channel::unbounded();
    let ready = prepare_rest_with_snapshot(
        &root,
        &opts,
        &Cancellation::default(),
        &send,
        snapshot.map(|snapshot| *snapshot),
    )
    .unwrap();
    let Event::Ready { move_snapshot, .. } = &ready else {
        panic!("ready source bank")
    };
    assert_eq!(move_snapshot.source_paths().count(), 5001);
    assert!(
        move_snapshot
            .source_paths()
            .all(|path| move_snapshot.source_revision(path).is_some()),
        "every unchanged/read source must retain a verified stamp regardless of ctime age"
    );
    let ready_ms = started.elapsed().as_secs_f64() * 1000.;
    if launch == 0 && std::env::var("OKILUM_RELAUNCH_TOPOLOGY_DELTA").as_deref() == Ok("1") {
        let Event::Ready {
            move_snapshot,
            vault,
            searcher: Some(searcher),
            ..
        } = ready
        else {
            panic!("ready baseline")
        };
        let mut state =
            okilum_core::vault::warm::incremental::State::new((*vault).clone(), *move_snapshot);
        let session = searcher.fork_session().unwrap();
        let transient = root.join("transient.md");
        for present in [true, false] {
            if present {
                std::fs::write(&transient, "# Transient\n\n[[last]]").unwrap();
            } else {
                std::fs::remove_file(&transient).unwrap();
            }
            let mut changes = okilum_core::Changes::default();
            if present {
                changes.changed.insert("transient.md".into());
            } else {
                changes.removed.insert("transient.md".into());
            }
            let batch = state.apply(&changes, &mut |_, _| Ok(())).unwrap();
            let documents: Vec<_> = batch
                .affected
                .iter()
                .filter_map(|path| {
                    Some(okilum_core::search::SearchDocument {
                        path: path.clone(),
                        title: path.clone(),
                        text: state.snapshot.source(path)?,
                    })
                })
                .collect();
            session
                .update_snapshot_batch(
                    &state.vault,
                    &documents,
                    &batch.removed.into_iter().collect::<Vec<_>>(),
                )
                .unwrap();
        }
        let generation = "abcdef0123456789".repeat(4);
        let cache = fixture.join("cache");
        let destination = cache.join("generations").join(&generation);
        std::fs::create_dir_all(&destination).unwrap();
        session.copy_committed_to(&destination).unwrap();
        std::fs::write(destination.join("complete"), b"1").unwrap();
        state.set_search_generation(Some(generation));
        state.persist_delta(&cache).unwrap();
    } else {
        let Event::Ready {
            vault,
            searcher: Some(searcher),
            ..
        } = ready
        else {
            panic!("ready search");
        };
        if changed_sources > 0 && launch > 0 {
            assert_eq!(
                searcher.search("newbatchcanary", 20).unwrap().len(),
                changed_sources
            );
            assert_eq!(
                vault.backlinks("notes/note-4999.md").len(),
                2 * changed_sources
            );
            assert_eq!(
                vault.backlinks("last.md").len(),
                2 * (5000 - changed_sources)
            );
            // First's prior generation stays immutable while reconcile commits.
            assert_eq!(
                first_searcher
                    .unwrap()
                    .search("newbatchcanary", 20)
                    .unwrap()
                    .len(),
                if launch == 1 { 0 } else { changed_sources }
            );
        }
    }
    trace.event("unchanged_relaunch_probe_done", serde_json::json!({}));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let events = loop {
        let events: Vec<serde_json::Value> =
            std::fs::read_to_string(state.join("reader-diagnostic.log"))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
        if events
            .iter()
            .any(|e| e["phase"] == "unchanged_relaunch_probe_done")
        {
            break events;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "diagnostic delivery positive control"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    let stats: Vec<_> = events
        .iter()
        .filter(|e| e["phase"] == "reconcile_stats")
        .map(|e| e["details"].clone())
        .collect();
    let replay = events
        .iter()
        .find(|e| e["phase"] == "replay_invalidations")
        .unwrap()["details"]
        .clone();
    assert!(!stats.is_empty());
    for s in &stats {
        assert_eq!(
            s["reuse"]["invalidated_revision"], 0,
            "elapsed time must not invalidate saved revisions: {s}"
        );
    }
    if launch == 0 {
        assert_eq!(stats[0]["read"], 5001, "cold read counter positive control");
        assert_eq!(stats[0]["reused"], 0);
    }
    if launch == 1 && changed_sources > 0 {
        let batch = events
            .iter()
            .find(|event| event["phase"] == "search_incremental_prepare")
            .expect("incremental search must run against persisted generation");
        assert_eq!(batch["details"]["updated"], changed_sources);
        let graph = events
            .iter()
            .find(|event| {
                event["phase"] == "reconcile_phase"
                    && event["details"]["name"] == "Preparing backlinks"
            })
            .expect("graph refresh positive control");
        if std::env::var_os("OKILUM_SLOW_FS_MS").is_some() {
            assert!(
                graph["details"]["duration_ms"].as_f64().unwrap() < 300.,
                "bounded graph refresh budget"
            );
        }
        diagnostic_error!(
            "CHANGED_RELAUNCH graph_ms={} search_ms={}",
            graph["details"]["duration_ms"],
            events
                .iter()
                .find(|e| e["phase"] == "background_search_prepare")
                .unwrap()["details"]["duration_ms"]
        );
        for s in &stats {
            assert_eq!(s["read"], changed_sources);
            assert_eq!(s["reused"], 5001 - changed_sources);
            assert_eq!(s["graph_reused"], true);
            assert_eq!(s["graph_updated_sources"], changed_sources);
        }
    } else if launch > 0 {
        let search_lookups: Vec<_> = events
            .iter()
            .filter(|event| event["phase"] == "search_generation_cache")
            .collect();
        assert!(
            !search_lookups.is_empty(),
            "search cache lookup positive control"
        );
        assert!(
            search_lookups
                .iter()
                .all(|event| event["details"]["hit"] == true),
            "unchanged relaunch must not rebuild search"
        );
        for s in &stats {
            assert_eq!(
                s["read"], 0,
                "unchanged fresh relaunch must not read sources: {s}"
            );
            assert_eq!(s["reused"], 5001);
            assert_eq!(s["graph_reused"], true);
            assert_eq!(s["replay_force_all"], false);
        }
    }
    #[cfg(target_os = "linux")]
    if let Some(count) = calls {
        diagnostic_error!(
            "ACTUAL_FS_CALLS launch={launch} {:?}",
            (0..4).map(|i| unsafe { count(i) }).collect::<Vec<_>>()
        );
    }
    diagnostic_error!(
        "UNCHANGED_RELAUNCH launch={launch} first_ms={first_ms:.2} ready_ms={ready_ms:.2} stats={} replay={replay}",
        serde_json::to_string(&stats).unwrap()
    );
}

/// Generated vault for the warm startup tail (#652): 5000 notes in 50
/// folders (~7 KiB each), every third with a frontmatter title, plus `last.md`.
fn warm_tail_fixture(root: &Path, notes: usize) {
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(root.join("last.md"), "# Last\n\nwarmtailcanary").unwrap();
    for n in 0..notes {
        let folder = root.join(format!("area-{}", n % 50));
        std::fs::create_dir_all(&folder).unwrap();
        let frontmatter = if n % 3 == 0 {
            format!("---\ntitle: Titled {n}\ntags: [generated]\n---\n")
        } else {
            String::new()
        };
        std::fs::write(
            folder.join(format!("note-{n}.md")),
            format!(
                "{frontmatter}# Note {n}\n\n[[last]] [[note-{}]] [Last](../last.md)\n\n{}",
                (n + 1) % notes,
                "A stable generated paragraph with ordinary words for search.\n\n".repeat(110)
            ),
        )
        .unwrap();
    }
}

/// Positive-controlled trace reader: waits for `sentinel`, which is
/// enqueued after every phase of interest has been dropped.
fn trace_events(state: &Path, trace: &reader_diagnostics::Trace) -> Vec<serde_json::Value> {
    trace.event("warm_tail_probe_done", serde_json::json!({}));
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let events: Vec<serde_json::Value> =
            std::fs::read_to_string(state.join("reader-diagnostic.log"))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str(line).ok())
                .collect();
        if events
            .iter()
            .any(|event| event["phase"] == "warm_tail_probe_done")
        {
            return events;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "diagnostic delivery positive control"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn phase_ms(events: &[serde_json::Value], phase: &str) -> Option<f64> {
    events
        .iter()
        .find(|event| event["phase"] == phase)
        .and_then(|event| event["details"]["duration_ms"].as_f64())
}

struct WarmLaunch {
    events: Vec<serde_json::Value>,
    rest_ms: f64,
    sources: std::collections::HashMap<String, String>,
    titles: Vec<(String, String)>,
    id: String,
    generation: Option<String>,
}

/// One complete launch as the desktop worker runs it: First, then Ready.
fn warm_tail_launch(root: &Path, cache: &Path, state: PathBuf) -> WarmLaunch {
    let trace = reader_diagnostics::Trace::new(Some(state.clone()), Some(root.to_path_buf()));
    let opts = Opts {
        vault: Some(root.to_path_buf()),
        note: Some("last.md".into()),
        index_dir: Some(cache.to_path_buf()),
        diagnostics: Some(trace.clone()),
        ..Default::default()
    };
    let Event::First { snapshot, .. } = prepare_first(&opts, &Cancellation::default()).unwrap()
    else {
        panic!("first publication")
    };
    let (send, _receive) = async_channel::unbounded();
    let started = std::time::Instant::now();
    let ready = prepare_rest_with_snapshot(
        root,
        &opts,
        &Cancellation::default(),
        &send,
        snapshot.map(|snapshot| *snapshot),
    )
    .unwrap();
    let rest_ms = started.elapsed().as_secs_f64() * 1000.;
    let Event::Ready {
        move_snapshot,
        vault,
        titles,
        searcher: Some(searcher),
        ..
    } = ready
    else {
        panic!("ready with search")
    };
    assert_eq!(searcher.search("warmtailcanary", 5).unwrap().len(), 1);
    let sources = move_snapshot.note_sources(&vault.notes);
    let mut titles: Vec<_> = titles.into_iter().collect();
    titles.sort();
    WarmLaunch {
        events: trace_events(&state, &trace),
        rest_ms,
        sources,
        titles,
        id: move_snapshot.id.clone(),
        generation: move_snapshot.search_generation.clone(),
    }
}

fn file_identity(path: &Path) -> (u64, std::time::SystemTime, Vec<u8>) {
    let metadata = std::fs::metadata(path).unwrap();
    (
        metadata.len(),
        metadata.modified().unwrap(),
        std::fs::read(path).unwrap(),
    )
}

#[test]
fn warm_quick_open_inventory_is_prepared_before_ui_delivery() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    let cache = fixture.path().join("cache");
    warm_tail_fixture(&root, 12);
    let root = root.canonicalize().unwrap();
    let cold = warm_tail_launch(&root, &cache, fixture.path().join("cold"));
    assert!(phase_ms(&cold.events, "cached_quick_open_inventory").is_none());

    let warm = warm_tail_launch(&root, &cache, fixture.path().join("warm"));
    let ready = warm.events.iter().position(|event| {
        event["phase"] == "first_worker_ready"
            && event["details"]["warm"] == true
            && event["details"]["notes"] == 13
    });
    let ready = ready.expect("the cached vault must reach first worker publication");
    assert!(
        phase_ms(&warm.events[..ready], "cached_quick_open_inventory").is_some(),
        "build the warm name inventory before handing the document to the UI"
    );
}

/// #652: an unchanged warm relaunch publishes identical Ready data without
/// rewriting the source bank; a changed note still rewrites it.
#[test]
fn unchanged_warm_relaunch_keeps_persisted_snapshot_and_ready_data() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    let cache = fixture.path().join("cache");
    warm_tail_fixture(&root, 60);
    let root = root.canonicalize().unwrap();
    let cold = warm_tail_launch(&root, &cache, fixture.path().join("trace-cold"));
    let bank = cache.join(okilum_core::vault::warm::SNAPSHOT_FILE);
    let startup = cache.join("reader-startup.json");
    let (bank_before, startup_before) = (file_identity(&bank), file_identity(&startup));
    // Coarse filesystem timestamps must not hide a rewrite.
    std::thread::sleep(Duration::from_millis(20));

    let warm = warm_tail_launch(&root, &cache, fixture.path().join("trace-warm"));
    let stats = &warm
        .events
        .iter()
        .find(|event| event["phase"] == "reconcile_stats")
        .unwrap()["details"];
    assert_eq!(
        (stats["read"].clone(), stats["reused"].clone()),
        (0.into(), 61.into())
    );
    assert_eq!(stats["graph_reused"], true);
    assert!(
        phase_ms(&warm.events, "snapshot_persist").is_some(),
        "persist phase still runs and decides"
    );
    assert_eq!(
        file_identity(&bank),
        bank_before,
        "unchanged bank is not rewritten"
    );
    assert_eq!(
        file_identity(&startup),
        startup_before,
        "unchanged manifest is not rewritten"
    );
    assert_eq!(
        warm.id, cold.id,
        "identical content keeps its snapshot identity"
    );
    assert_eq!(warm.generation, cold.generation);
    assert_eq!(warm.sources, cold.sources);
    assert_eq!(warm.titles, cold.titles);
    assert!(warm
        .titles
        .contains(&("area-0/note-0.md".into(), "Note 0".into())));

    // Positive control: the same probe observes a rewrite after an edit.
    std::fs::write(
        root.join("area-1/note-1.md"),
        "# Edited\n\n[[last]] warmtailedit",
    )
    .unwrap();
    let edited = warm_tail_launch(&root, &cache, fixture.path().join("trace-edit"));
    assert_ne!(
        file_identity(&bank),
        bank_before,
        "edited vault rewrites the bank"
    );
    assert_ne!(edited.id, cold.id);
    let saved = okilum_core::vault::warm::Snapshot::load_checked(&cache, &root).unwrap();
    assert_eq!(saved.id, edited.id);
    assert!(saved
        .source("area-1/note-1.md")
        .unwrap()
        .contains("warmtailedit"));

    // A different primary note changes only the small startup manifest.
    let startup_edited = file_identity(&startup);
    let bank_edited = file_identity(&bank);
    std::thread::sleep(Duration::from_millis(20));
    let trace = reader_diagnostics::Trace::new(None, Some(root.clone()));
    let opts = Opts {
        vault: Some(root.clone()),
        note: Some("area-2/note-2.md".into()),
        index_dir: Some(cache.clone()),
        diagnostics: Some(trace),
        ..Default::default()
    };
    let (send, _receive) = async_channel::unbounded();
    prepare_rest_with_snapshot(&root, &opts, &Cancellation::default(), &send, None).unwrap();
    assert_eq!(file_identity(&bank), bank_edited);
    assert_ne!(
        file_identity(&startup),
        startup_edited,
        "new primary is persisted"
    );
    let manifest = okilum_core::vault::warm::StartupSnapshot::load(&cache, &root).unwrap();
    assert!(manifest.source("area-2/note-2.md").is_some());
}

/// #652 benchmark. Run in the release profile on one host:
/// `cargo test --release --locked -p okilum-shell warm_startup_tail_profile -- --ignored --nocapture --test-threads=1`
#[test]
#[ignore = "release-profile benchmark; run explicitly"]
fn warm_startup_tail_profile() {
    // Release budget for the unchanged-vault tail after document publication
    // (search prepare + snapshot persist + titles). Calibrated on the Linux
    // host in docs/reader-startup-diagnostics.md: ~460-520 ms before #652,
    // ~100-200 ms after. Override only for a slower host, never to pass.
    let budget_ms: f64 = std::env::var("OKILUM_WARM_TAIL_BUDGET_MS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(400.);
    let samples: usize = std::env::var("OKILUM_WARM_TAIL_SAMPLES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(3);
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("vault");
    let cache = fixture.path().join("cache");
    warm_tail_fixture(&root, 5000);
    let root = root.canonicalize().unwrap();
    let cold = warm_tail_launch(&root, &cache, fixture.path().join("trace-cold"));
    let bytes = std::fs::metadata(cache.join(okilum_core::vault::warm::SNAPSHOT_FILE))
        .unwrap()
        .len();
    diagnostic_error!(
        "WARM_TAIL cold rest_ms={:.2} bank_bytes={bytes} notes={}",
        cold.rest_ms,
        cold.sources.len()
    );
    let phases = [
        "background_reconcile",
        "background_search_prepare",
        "search_generation_lookup",
        "snapshot_persist",
        "cached_backlink_titles",
    ];
    for sample in 0..samples {
        let warm = warm_tail_launch(
            &root,
            &cache,
            fixture.path().join(format!("trace-{sample}")),
        );
        let stats = &warm
            .events
            .iter()
            .find(|event| event["phase"] == "reconcile_stats")
            .unwrap()["details"];
        // Positive controls: this is the unchanged warm path, not a rebuild.
        assert_eq!(stats["read"], 0, "{stats}");
        assert_eq!(stats["reused"], 5001);
        assert_eq!(stats["graph_reused"], true);
        assert_eq!(warm.sources, cold.sources);
        assert_eq!(warm.titles, cold.titles);
        let mut tail = 0.;
        let mut line = format!("WARM_TAIL sample={sample} rest_ms={:.2}", warm.rest_ms);
        for phase in phases {
            let ms = phase_ms(&warm.events, phase);
            if matches!(
                phase,
                "background_search_prepare" | "snapshot_persist" | "cached_backlink_titles"
            ) {
                tail += ms.expect("tail phase recorded");
            }
            line.push_str(&format!(" {phase}={:.2}", ms.unwrap_or(f64::NAN)));
        }
        diagnostic_error!("{line} tail_ms={tail:.2}");
        if !cfg!(debug_assertions) {
            assert!(
                tail < budget_ms,
                "warm tail {tail:.2} ms exceeds {budget_ms} ms"
            );
        }
    }
}

#[test]
fn cold_warm_cache_is_external_complete_and_immutable() {
    let fixture =
        std::env::temp_dir().join(format!("okilum-cache-generation-{}", uuid::Uuid::new_v4()));
    let root = fixture.join("source");
    let cache = fixture.join("cache");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.md"), "# Alpha\n\noldword").unwrap();
    for folder in 0..10 {
        let directory = root.join(format!("section-{folder}"));
        std::fs::create_dir_all(&directory).unwrap();
        for note in 0..500 {
            std::fs::write(
                directory.join(format!("synthetic-{note}.md")),
                format!("# Synthetic {folder} {note}\n\n[[a]] generated corpus"),
            )
            .unwrap();
        }
    }
    let before = source_manifest(&root);
    let opts = Opts {
        vault: Some(root.clone()),
        index_dir: Some(cache.clone()),
        ..Default::default()
    };
    let (send, _receive) = async_channel::unbounded();
    let started = std::time::Instant::now();
    let first = prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap();
    let cold_ready = started.elapsed();
    let Event::Ready {
        searcher: Some(first),
        ..
    } = first
    else {
        panic!("ready")
    };
    assert_eq!(first.search("oldword", 10).unwrap().len(), 1);
    let entries = std::fs::read_dir(cache.join("generations"))
        .unwrap()
        .count();
    let started = std::time::Instant::now();
    let warm = prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap();
    let warm_ready = started.elapsed();
    assert_eq!(
        source_manifest(&root),
        before,
        "all source names/bytes unchanged by cold and warm preparation"
    );
    diagnostic_error!(
        "5001 nested synthetic notes: cold_whole_ready={cold_ready:?}, warm_whole_ready={warm_ready:?}; same host/session, external cache"
    );
    assert!(matches!(warm, Event::Ready { .. }));
    assert_eq!(
        std::fs::read_dir(cache.join("generations"))
            .unwrap()
            .count(),
        entries
    );
    std::fs::write(root.join("a.md"), "# Alpha\n\nnewword").unwrap();
    let next = prepare_rest(&root, &opts, &Cancellation::default(), &send).unwrap();
    let Event::Ready {
        searcher: Some(next),
        ..
    } = next
    else {
        panic!("ready")
    };
    assert_eq!(next.search("newword", 10).unwrap().len(), 1);
    assert_eq!(
        first.search("oldword", 10).unwrap().len(),
        1,
        "active previous generation remains readable"
    );
    assert!(validate_external_cache(&root.join("derived"), &root).is_err());
    assert!(validate_external_cache(&fixture.join("absent/../source"), &root).is_err());
    assert!(!fixture.join("absent").exists(), "validation is read-only");
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 11);
    assert_eq!(
        std::fs::read_to_string(root.join("a.md")).unwrap(),
        "# Alpha\n\nnewword"
    );
    drop((first, next, warm));
    std::fs::remove_dir_all(fixture).unwrap();
}
#[gpui::test]
fn inventory_completion_does_not_reopen_initial_document(cx: &mut TestAppContext) {
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let fixture =
        std::env::temp_dir().join(format!("okilum-ready-navigation-{}", uuid::Uuid::new_v4()));
    let root = fixture.join("source");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("first.md"), "# First").unwrap();
    std::fs::write(
        root.join("second.md"),
        "# Second\n\nReadable second document",
    )
    .unwrap();
    let before = source_manifest(&root);
    let (release, hold) = async_channel::bounded(1);
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = new_reader(
            Opts {
                vault: Some(root.clone()),
                note: Some("first.md".into()),
                index_dir: Some(fixture.join("cache")),
                preparation_hold: Some(hold),
                ..Default::default()
            },
            window,
            cx,
        );
        reader = Some(view.clone());
        root_view(&view, window, cx)
    });
    let reader = reader.unwrap();
    visual.run_until_parked();
    reader.update_in(visual, |v, window, cx| {
        assert!(v.document_ready());
        assert!(v.searcher().is_none());
        v.open_note("second.md", None, window, cx);
    });
    visual.run_until_parked();
    let (content, history) = reader.update_in(visual, |v, _, _| {
        assert_eq!(*v.current_rel(), "second.md");
        (v.content().entity_id(), v.navigation_history().clone())
    });
    release.try_send(()).unwrap();
    visual.run_until_parked();
    reader.update_in(visual, |v, _, _| {
        assert_eq!(*v.current_rel(), "second.md");
        assert_eq!(v.content().entity_id(), content);
        assert_eq!(*v.navigation_history(), history);
        assert!(v.vault().inventory_complete);
        assert!(
            v.searcher().is_some(),
            "uncancelled completion positive control"
        );
        assert_eq!(*v.loading().phase(), "Ready");
    });
    assert_eq!(source_manifest(&root), before);
    std::fs::create_dir_all(fixture.join("empty")).unwrap();
    let denied = DeniedNote::new(fixture.join("empty/bad.md"));
    reader.update_in(visual, |v, window, cx| {
        v.start_loading(
            denied.inject(Opts {
                vault: Some(fixture.join("empty")),
                index_dir: Some(fixture.join("empty-cache")),
                ..Default::default()
            }),
            window,
            cx,
        )
    });
    visual.run_until_parked();
    denied.assert_fired();
    reader.update_in(visual, |v, _, _| {
        assert!(v.document_ready(), "previous document remains usable");
        assert_eq!(*v.current_rel(), "second.md");
        assert_eq!(v.content().entity_id(), content);
        assert_eq!(*v.navigation_history(), history);
        assert!(!*v.loading().published());
        assert!(!*v.loading().active());
        assert!(v.loading().phase().contains("no readable"));
    });
    std::fs::remove_dir_all(fixture).unwrap();
}
#[gpui::test]
fn shared_session_history_records_only_published_documents_and_is_root_specific(
    cx: &mut TestAppContext,
) {
    use reader_history::ReadingHistory;
    cx.update(|cx| {
        test_init(cx);
        bind_keys(cx);
    });
    let fixture =
        std::env::temp_dir().join(format!("okilum-shared-history-{}", uuid::Uuid::new_v4()));
    let root = fixture.join("a");
    let other = fixture.join("b");
    let state = fixture.join("state");
    let cache = fixture.join("cache");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(root.join("first.md"), "# First").unwrap();
    std::fs::write(root.join("last.md"), "# Last").unwrap();
    std::fs::write(other.join("other.md"), "# Other root").unwrap();
    ReadingHistory::record_usable_document(&state, &root, "last.md").unwrap();
    let (release, hold) = async_channel::bounded(1);
    let mut reader = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = new_reader(
            Opts {
                vault: Some(root.clone()),
                index_dir: Some(cache.clone()),
                session_directory: Some(state.clone()),
                preparation_hold: Some(hold),
                ..Default::default()
            },
            window,
            cx,
        );
        reader = Some(view.clone());
        root_view(&view, window, cx)
    });
    let reader = reader.unwrap();
    visual.run_until_parked();
    reader.update_in(visual, |v, window, cx| {
        assert_eq!(
            *v.current_rel(),
            "last.md",
            "shared saved hint selected before inventory"
        );
        v.open_note("first.md", None, window, cx);
    });
    visual.run_until_parked();
    assert_eq!(
        ReadingHistory::last_document(&state, &root)
            .unwrap()
            .as_deref(),
        Some("first.md")
    );
    // Reconcile publication can trail navigation; the first frame of the
    // next launch must use the newly selected source without hydrating it.
    let (send, _receive) = async_channel::unbounded();
    drop(
        prepare_rest(
            &root,
            &Opts {
                note: Some("last.md".into()),
                index_dir: Some(cache.clone()),
                session_directory: Some(state.clone()),
                ..Default::default()
            },
            &Cancellation::default(),
            &send,
        )
        .unwrap(),
    );
    std::fs::write(root.join("first.md"), [0xff]).unwrap();
    let Event::First { document, .. } = prepare_first(
        &Opts {
            vault: Some(root.clone()),
            index_dir: Some(cache.clone()),
            session_directory: Some(state.clone()),
            ..Default::default()
        },
        &Cancellation::default(),
    )
    .unwrap() else {
        panic!("cached First expected")
    };
    let (rel, document) = document.unwrap();
    assert_eq!(rel, "first.md");
    assert!(document.source.contains("First"));
    let (release_validation, validation_hold) = async_channel::bounded(1);
    reader.update_in(visual, |v, window, cx| {
        v.start_loading(
            Opts {
                vault: Some(other.clone()),
                validation_hold: Some(validation_hold),
                ..Default::default()
            },
            window,
            cx,
        );
        v.cancel_loading(cx);
    });
    release.try_send(()).unwrap();
    release_validation.try_send(()).unwrap();
    visual.run_until_parked();
    assert_eq!(ReadingHistory::last_document(&state, &other).unwrap(), None);
    let Event::First { document, .. } = prepare_first(
        &Opts {
            vault: Some(other.clone()),
            session_directory: Some(state.clone()),
            ..Default::default()
        },
        &Cancellation::default(),
    )
    .unwrap() else {
        panic!("first")
    };
    assert_eq!(document.unwrap().0, "other.md");
    reader.update_in(visual, |v, _, _| assert_eq!(*v.vault_root(), root));
    std::fs::remove_dir_all(fixture).unwrap();
}
