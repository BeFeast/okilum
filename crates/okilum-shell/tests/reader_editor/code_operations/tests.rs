use gpui::{App, Entity, Modifiers, TestAppContext, VisualTestContext};
use gpui_component::input::{EditorState, Undo};
use okilum_shell::reader_editor_code_operations_fixture::{
    set_edit_code_chrome_for_test, take_source_work_bytes, text_code_comforts as code_comforts,
    unit_test_init, Action, CodeOpsReader, Launch, EDIT_CODE_CHROME,
};
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use std::time::Duration;

struct Fixture {
    reader: CodeOpsReader,
    input: Entity<EditorState>,
    directory: tempfile::TempDir,
}

fn open<'a>(cx: &'a mut TestAppContext, source: &str) -> (Fixture, &'a mut VisualTestContext) {
    open_file(cx, source, "note.md")
}

fn open_file<'a>(
    cx: &'a mut TestAppContext,
    source: &str,
    relative: &str,
) -> (Fixture, &'a mut VisualTestContext) {
    // These tests cover the code toolbar that hotfix #3695 hides in the
    // product; `hotfix3695_edit_mode_hides_code_chrome_by_default` pins
    // the shipped default.
    set_edit_code_chrome_for_test(true);
    cx.update(unit_test_init);
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("vault");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join(relative), source).unwrap();
    let (reader, visual) = CodeOpsReader::open(
        Launch {
            vault: Some(root.clone()),
            open_path: Some(root.join(relative)),
            index_dir: Some(directory.path().join("index")),
            session_directory: Some(directory.path().join("state")),
            ..Default::default()
        },
        cx,
    );
    visual.run_until_parked();
    visual.update(|window, cx| reader.toggle_source(window, cx));
    visual.run_until_parked();
    let input = visual.read(|cx| reader.source_input(cx).unwrap());
    let start = source.find('{').unwrap();
    input.update(visual, |state, cx| {
        state.set_selected_range(start..start, cx)
    });
    settle(visual);
    (
        Fixture {
            reader,
            input,
            directory,
        },
        visual,
    )
}

fn value(f: &Fixture, cx: &App) -> String {
    f.input.read(cx).value().to_string()
}

fn settle(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.executor().advance_clock(Duration::from_millis(101));
    visual.run_until_parked();
}

fn click(visual: &mut VisualTestContext, selector: &'static str) {
    settle(visual);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let bounds = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
}

#[gpui::test]
fn edit2803_continuous_typing_has_one_timer_and_a_two_second_save_ceiling(cx: &mut TestAppContext) {
    let original = "Before\n```json\n{\"a\":1}\n```\nAfter\n";
    let (f, visual) = open(cx, original);
    for i in 0..9 {
        visual.simulate_input(" ");
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(250));
        visual.run_until_parked();
        if i < 6 {
            assert_eq!(
                std::fs::read_to_string(f.directory.path().join("vault/note.md")).unwrap(),
                original,
                "the idle debounce must coalesce quick keys"
            );
        }
    }
    let saved = std::fs::read_to_string(f.directory.path().join("vault/note.md")).unwrap();
    assert_ne!(
        saved, original,
        "continuous input still publishes within two seconds"
    );
    let newest = visual.read(|cx| value(&f, cx));
    visual.executor().advance_clock(Duration::from_millis(1100));
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(f.directory.path().join("vault/note.md")).unwrap(),
        newest
    );
}

#[gpui::test]
fn edit2803_blur_saves_off_thread_and_quit_keeps_the_newest_revision(cx: &mut TestAppContext) {
    let original = "Before\n```json\n{\"a\":1}\n```\nAfter\n";
    let (f, visual) = open(cx, original);
    let changed = original.replace("1", "2");
    f.input.update_in(visual, |input, window, cx| {
        input.set_value(&changed, window, cx)
    });
    visual.update(|window, cx| {
        f.reader.save_source_in_background(window, cx);
        assert!(f.reader.editing_autosaving(cx));
        assert_eq!(
            std::fs::read_to_string(f.directory.path().join("vault/note.md")).unwrap(),
            original,
            "blur queues work; no canonical write on the foreground executor"
        );
    });
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(f.directory.path().join("vault/note.md")).unwrap(),
        changed
    );
    let newest = original.replace("1", "3");
    f.input.update_in(visual, |input, window, cx| {
        input.set_value(&newest, window, cx)
    });
    visual.update(|window, cx| {
        f.reader.save_source_in_background(window, cx);
        assert!(
            f.reader.save_source_for_close(cx),
            "quit still waits for durable latest bytes"
        );
    });
    visual.run_until_parked();
    assert_eq!(
        std::fs::read_to_string(f.directory.path().join("vault/note.md")).unwrap(),
        newest
    );
}

#[gpui::test]
fn edit2803_unwrapped_popup_frames_reuse_shapes_and_invalidate_on_edit(cx: &mut TestAppContext) {
    let original = format!("{{\"padding\":\"{}\"}}", "a".repeat(512 * 1024));
    let (f, visual) = open(cx, &original);
    f.input.update_in(visual, |input, window, cx| {
        input.set_soft_wrap(false, window, cx);
        input.enable_layout_diagnostics();
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let before = f
        .input
        .read_with(visual, |input, _| input.layout_diagnostics().unwrap());
    // Record existing native spans without I/O in the measured interval.
    // This case runs alone; retain the evidence even when its limit fails.
    #[cfg(target_os = "linux")]
    gpui_component::input::attribution::init(true);
    #[cfg(target_os = "linux")]
    let schedule_before = std::fs::read_to_string("/proc/thread-self/schedstat").ok();
    #[cfg(target_os = "linux")]
    let measured_document = f
        .input
        .read_with(visual, |input, _| input.source_stamp().document);
    let running = okilum_shell_platform::running_clock::RunningClock::thread();
    let mut frame_cpu_ms = Vec::with_capacity(10);
    let loop_started_ms = running.now_ms();
    for _ in 0..10 {
        // The same native layout work caused by popup hover/caret blink.
        let frame_started_ms = running.now_ms();
        f.input.update(visual, |_, cx| cx.notify());
        visual.update(|window, cx| window.draw(cx).clear(cx));
        frame_cpu_ms.push(running.now_ms() - frame_started_ms);
    }
    let loop_cpu_ms = running.now_ms() - loop_started_ms;
    #[cfg(target_os = "linux")]
    let attributed_shape_ns = {
        use gpui_component::input::attribution;
        let schedule_after = std::fs::read_to_string("/proc/thread-self/schedstat").ok();
        attribution::init(false);
        let evidence = attribution::dump();
        let mut totals = std::collections::BTreeMap::<String, (u64, u64)>::new();
        for event in evidence["events"].as_array().unwrap() {
            if event["identity"]["document"].as_u64() != Some(measured_document) {
                continue;
            }
            let total = totals
                .entry(event["name"].as_str().unwrap().into())
                .or_default();
            total.0 += 1;
            total.1 += event["end_ns"].as_u64().unwrap() - event["start_ns"].as_u64().unwrap();
        }
        let attributed_shape_ns: u64 = totals.values().map(|(_, ns)| *ns).sum();
        use std::io::Write as _;
        let _ = writeln!(
            std::io::stderr(),
            "CACHED_NATIVE_FRAMES loop_cpu_ms={loop_cpu_ms:.3} frame_cpu_ms={frame_cpu_ms:?} attributed_span_ns={attributed_shape_ns} measured_document_count_ns={totals:?} schedule_before={schedule_before:?} schedule_after={schedule_after:?} overflow={}",
            evidence["overflow"]
        );
        attributed_shape_ns
    };
    let after = f
        .input
        .read_with(visual, |input, _| input.layout_diagnostics().unwrap());
    assert_eq!(
        after.layout_calls, before.layout_calls,
        "no whole-buffer shaping on hover"
    );
    assert!(
        loop_cpu_ms < 300.,
        "ten cached native frames thread CPU: {loop_cpu_ms:.3} ms (frames={frame_cpu_ms:?})"
    );
    #[cfg(target_os = "linux")]
    assert!(
        attributed_shape_ns < 300_000_000,
        "ten cached native frames attributed layout span work: {attributed_shape_ns} ns, thread CPU {loop_cpu_ms:.3} ms"
    );
    f.input.update_in(visual, |input, window, cx| {
        input.replace_source_range(12..12, "x", window, cx);
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let edited = f
        .input
        .read_with(visual, |input, _| input.layout_diagnostics().unwrap());
    assert!(
        edited.layout_calls > after.layout_calls,
        "changed bytes must invalidate shapes"
    );
    visual.read(|cx| {
        assert_eq!(value(&f, cx), original.replacen("aaa", "xaaa", 1));
    });
}

#[gpui::test]
fn edit2803_typing_inside_a_code_body_keeps_the_toolbar_identity(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "Before\n```json\n{ a: 1 }\n```\nAfter\n");
    let key = visual.read(|cx| f.reader.code_operation_target_key(cx));
    for _ in 0..8 {
        visual.simulate_input(" ");
        visual.run_until_parked();
        visual.read(|cx| {
            assert_eq!(
                f.reader.code_operation_target_key(cx),
                key,
                "pending fence classification must not hide the toolbar on each key"
            );
        });
        settle(visual);
        visual.read(|cx| {
            assert_eq!(
                f.reader.code_operation_target_key(cx),
                key,
                "a key changes the body length, not its toolbar identity"
            );
        });
    }
    click(visual, "source-code-repair");
    click(visual, "source-code-repair-cancel");
    visual.simulate_input(" ");
    settle(visual);
    visual.read(|cx| {
        assert_eq!(f.reader.code_operation_target_key(cx), key);
        assert!(f.reader.operations_preview(cx).is_none());
    });
}

#[gpui::test]
fn code2771_invalid_format_is_callable_and_repair_preview_cancel_apply_is_explicit(
    cx: &mut TestAppContext,
) {
    let original = "# Before\n\n```json\n{ a: 1 }\n```\n\nAfter\n";
    let (f, visual) = open(cx, original);
    click(visual, "source-code-validate");
    visual.read(|cx| {
        assert!(f
            .reader
            .operations_status_text(cx)
            .unwrap()
            .starts_with("Invalid JSON"))
    });
    click(visual, "source-code-format");
    visual.read(|cx| {
        assert_eq!(value(&f, cx), original);
        assert!(f
            .reader
            .operations_notice(cx)
            .unwrap()
            .contains("Source unchanged"));
    });
    click(visual, "source-code-repair");
    visual.read(|cx| {
        assert_eq!(value(&f, cx), original);
        let (proposed, readonly) = f
            .reader
            .operations_preview_proposed_and_readonly(cx)
            .unwrap();
        assert_eq!(proposed, "{ \"a\": 1 }");
        assert!(readonly);
    });
    assert_eq!(
        std::fs::read_to_string(f.directory.path().join("vault/note.md")).unwrap(),
        original
    );
    click(visual, "source-code-repair-cancel");
    visual.read(|cx| {
        assert!(f.reader.operations_preview(cx).is_none());
        assert_eq!(value(&f, cx), original);
    });
    click(visual, "source-code-repair");
    click(visual, "source-code-repair-apply");
    visual.read(|cx| {
        assert_eq!(value(&f, cx), original.replace("{ a: 1 }", "{ \"a\": 1 }"));
        assert_eq!(
            f.reader.operations_status_text(cx).unwrap(),
            "Valid strict JSON"
        );
    });
    visual.dispatch_action(Undo);
    settle(visual);
    visual.read(|cx| assert_eq!(value(&f, cx), original));
}

#[gpui::test]
fn code2771_stale_repair_never_replaces_newer_source(cx: &mut TestAppContext) {
    let original = "```json\n{ a: 1 }\n```\n";
    let (f, visual) = open(cx, original);
    click(visual, "source-code-repair");
    f.input.update_in(visual, |input, window, cx| {
        let at = original.find('1').unwrap();
        input.replace_source_range(at..at + 1, "2", window, cx);
    });
    let newer = original.replace('1', "2");
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("source-code-repair-apply").is_none());
    visual.read(|cx| {
        assert!(f.reader.operations_preview(cx).is_none());
        assert_eq!(value(&f, cx), newer);
        assert!(f.reader.operations_notice(cx).unwrap().contains("stale"));
    });
}

#[gpui::test]
fn code2771_late_valid_formatter_has_positive_replacement_control(cx: &mut TestAppContext) {
    let original = "```json\n{\"a\":1}\n```\n";
    let (f, visual) = open(cx, original);
    // Positive control: this exact formatter produces a replacement.
    click(visual, "source-code-format");
    visual.read(|cx| {
        assert_eq!(value(&f, cx), "```json\n{\n  \"a\": 1\n}\n```\n");
    });
    visual.dispatch_action(Undo);
    settle(visual);
    visual.read(|cx| assert_eq!(value(&f, cx), original));
    // Queue the same real replacement, then advance the native revision
    // before any completion can be delivered to the UI executor.
    visual.update(|window, cx| f.reader.code_operation(Action::Format, window, cx));
    f.input.update_in(visual, |input, window, cx| {
        let at = original.find('1').unwrap();
        input.replace_source_range(at..at + 1, "3", window, cx);
    });
    visual.run_until_parked();
    visual.read(|cx| {
        assert_eq!(value(&f, cx), original.replace('1', "3"));
        assert!(!f.reader.operations_busy(cx));
        assert!(f
            .reader
            .operations_notice(cx)
            .unwrap()
            .contains("Source changed"));
    });
}

#[gpui::test]
fn code2771_single_line_crlf_fence_formats_without_mixed_endings(cx: &mut TestAppContext) {
    let original = "Before\r\n```json\r\n{\"a\":1}\r\n```\r\nAfter\r\n";
    let (f, visual) = open(cx, original);
    click(visual, "source-code-format");
    visual.read(|cx| {
        assert_eq!(
            value(&f, cx),
            original.replace("{\"a\":1}", "{\r\n  \"a\": 1\r\n}")
        );
    });
    visual.dispatch_action(Undo);
    settle(visual);
    visual.read(|cx| assert_eq!(value(&f, cx), original));
}

/// #2912: an `xml` fence in a note formats in place like a JSON fence,
/// as one Undo step; the note around it is untouched.
#[gpui::test]
fn xml2912_xml_fence_formats_in_place_as_one_undo_step(cx: &mut TestAppContext) {
    let original = "Before\n```xml\n<r><k>{x} &amp; y</k><!-- c --><d/></r>\n```\nAfter\n";
    let (f, visual) = open(cx, original);
    click(visual, "source-code-format");
    visual.read(|cx| {
        assert_eq!(
            value(&f, cx),
            "Before\n```xml\n<r>\n  <k>{x} &amp; y</k>\n  <!-- c -->\n  <d/>\n</r>\n```\nAfter\n"
        );
    });
    visual.dispatch_action(Undo);
    settle(visual);
    visual.read(|cx| assert_eq!(value(&f, cx), original));
}

#[gpui::test]
fn code2771_parking_source_retires_late_jobs_and_preserves_operations(cx: &mut TestAppContext) {
    let original = "```json\n{\"a\":1}\n```\n";
    let (f, visual) = open(cx, original);
    visual.update(|window, cx| {
        f.reader.code_operation(Action::Format, window, cx);
        assert!(f.reader.operations_busy(cx));
        f.reader.park_and_restore_editing(&f.input, cx);
    });
    visual.run_until_parked();
    visual.read(|cx| {
        assert_eq!(value(&f, cx), original);
        assert!(!f.reader.operations_busy(cx));
    });
    // The reassembled editor accepts a fresh operation normally.
    click(visual, "source-code-format");
    visual.read(|cx| {
        assert_eq!(value(&f, cx), "```json\n{\n  \"a\": 1\n}\n```\n");
    });
}

#[gpui::test]
fn hotfix3695_edit_mode_hides_code_chrome_by_default(cx: &mut TestAppContext) {
    let (f, visual) = open(cx, "Before\n```json\n{\"a\":1}\n```\nAfter\n");
    // Positive control: with the dormant toolbar enabled, the caret in
    // the fence mounts it.
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("source-code-format").is_some());
    // The shipped default (#3696): no edit-mode code chrome at all.
    set_edit_code_chrome_for_test(false);
    const { assert!(!EDIT_CODE_CHROME) };
    visual.update(|_, cx| f.reader.notify(cx));
    settle(visual);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    for control in [
        "source-code-format",
        "source-code-validate",
        "source-code-repair",
        "source-code-language-label",
    ] {
        assert!(visual.debug_bounds(control).is_none(), "{control}");
    }
}

#[gpui::test]
fn code2771_caret_crosses_targets_without_forced_reader_notification(cx: &mut TestAppContext) {
    let original = "Before\n```json\n{\"a\":1}\n```\nBetween\n```python\nprint({})\n```\nAfter\n";
    let (f, visual) = open(cx, original);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("source-code-language-label").is_some());
    let old = visual.read(|cx| f.reader.code_scope_handle(cx).unwrap());
    let at = original.find("Between").unwrap();
    f.input
        .update(visual, |state, cx| state.set_selected_range(at..at, cx));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("source-code-language-label").is_none());
    let at = original.find("print").unwrap();
    f.input
        .update(visual, |state, cx| state.set_selected_range(at..at, cx));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    assert!(visual.debug_bounds("source-code-language-label").is_some());
    visual.update(|_, cx| {
        assert_eq!(f.reader.code_target_language(cx).as_deref(), Some("python"));
        f.reader.select_code_language(&old, "jsonc", cx);
        assert_eq!(f.reader.code_target_language(cx).as_deref(), Some("python"));
        assert!(f.reader.operations_language(cx).is_none());
        let current = f.reader.code_scope_handle(cx).unwrap();
        f.reader.select_code_language(&current, "text", cx);
        assert_eq!(f.reader.code_target_language(cx).as_deref(), Some("text"));
    });
}

#[gpui::test]
fn code2771_toolbar_paint_and_caret_reuse_background_metadata_without_source_work(
    cx: &mut TestAppContext,
) {
    let original = format!(
        "{}\n```json\n{{\"a\":1}}\n```\nAfter\n",
        "Ordinary prose.\n".repeat(1000)
    );
    let (f, visual) = open(cx, &original);
    let at = original.find('{').unwrap();
    let key = visual.read(|cx| f.reader.code_operation_target_key(cx).unwrap());
    take_source_work_bytes();
    for offset in [at + 1, at + 3, at] {
        f.input.update(visual, |input, cx| {
            input.set_selected_range(offset..offset, cx)
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.read(|cx| assert_eq!(f.reader.code_operation_target_key(cx).as_ref(), Some(&key)));
    }
    assert_eq!(
        take_source_work_bytes(),
        0,
        "toolbar render and in-body caret movement share metadata, never flatten the note"
    );
    visual.update(|window, cx| {
        let at = original.find("json").unwrap();
        f.input.update(cx, |input, cx| {
            input.replace_source_range(at..at + 4, "python", window, cx);
            let body = original.find('{').unwrap() + 2;
            input.set_selected_range(body..body, cx);
        });
        assert!(
            f.reader.code_scope_handle(cx).is_none(),
            "old inventory cannot authorize a new revision"
        );
    });
    settle(visual);
    visual.read(|cx| {
        let scope = f.reader.code_scope_handle(cx).unwrap();
        assert_eq!(scope.language(), "python");
        assert_eq!(scope.stamp(), f.input.read(cx).source_stamp());
    });
}

#[gpui::test]
fn code2771_app_teardown_does_not_retain_input_during_metadata_debounce(cx: &mut TestAppContext) {
    let mut app = cx.new_app();
    let (fixture, visual) = open(&mut app, "```json\n{\"a\":1}\n```\n");
    visual.update(|_, cx| fixture.reader.reset_and_schedule_code_inventory(cx));
    visual.run_until_parked();
    visual.read(|cx| {
        let (requested, has_task, has_inventory) = fixture.reader.operations_inventory_state(cx);
        assert_eq!(requested, Some(fixture.input.read(cx).source_stamp()));
        assert!(has_task);
        assert!(!has_inventory, "positive control: timer has not fired");
    });
    visual.update(|window, _| window.remove_window());
    let Fixture {
        reader,
        input,
        directory,
    } = fixture;
    drop(reader);
    drop(input);
    app.run_until_parked();
    // Exercise the actual leak-checking teardown while debounce is pending,
    // rather than advancing time to let its captured handles disappear.
    app.quit();
    drop(app);
    cx.run_until_parked();
    drop(directory);
}

#[test]
fn code2771_background_inventory_matches_fenced_body_target_rules() {
    for source in [
        "---\ntitle: '```json'\n---\nBefore\n```json\n{\"a\":1}\n```\nAfter\n",
        "```json\r\n{\"a\":1}\r\n```\r\n~~~python\r\nprint({})\r\n~~~\r\n",
        "> ```json\n> {}\n> ```\n\n```unknown\nvalue",
        "```\n```\n```json\n{}\n```\n```python\n[]\n",
    ] {
        let blocks = code_comforts::blocks(source);
        assert!(!blocks.is_empty());
        for block in blocks {
            assert_eq!(
                code_comforts::block_at(source, block.body.start),
                Some(block.clone())
            );
            assert_eq!(code_comforts::block_at(source, block.body.end), Some(block));
        }
    }
}

#[gpui::test]
fn code2771_valid_format_keeps_fences_undo_and_explicit_dialect(cx: &mut TestAppContext) {
    let original = "Before\n```json\n{\"a\":1,\"a\":2e3}\n```\nAfter\n";
    let (f, visual) = open(cx, original);
    click(visual, "source-code-format");
    visual.read(|cx| {
        let text = value(&f, cx);
        assert!(text.starts_with("Before\n```json\n{\n") && text.ends_with("}\n```\nAfter\n"));
        assert_eq!(text.matches("\"a\"").count(), 2);
        assert!(text.contains("2e3"));
        assert_eq!(
            f.reader.operations_status_text(cx).unwrap(),
            "Valid strict JSON"
        );
    });
    visual.dispatch_action(Undo);
    settle(visual);
    visual.read(|cx| assert_eq!(value(&f, cx), original));
    visual.update(|_, cx| {
        f.reader
            .set_operations_language(Some(("Before\n```json\n".len(), "jsonc".into())), cx);
    });
    click(visual, "source-code-format");
    visual.read(|cx| {
        assert_eq!(value(&f, cx), original);
        assert!(f.reader.operations_notice(cx).unwrap().contains("jsonc"));
    });
}

#[gpui::test]
fn code2909_named_fence_has_a_label_and_only_an_unnamed_fence_a_picker(cx: &mut TestAppContext) {
    let original = "```json\n{\"a\":1}\n```\nBetween\n```\nplain\n```\n";
    let (f, visual) = open(cx, original);
    for (needle, picker) in [("\"a\"", false), ("plain", true)] {
        let at = original.find(needle).unwrap();
        f.input
            .update(visual, |state, cx| state.set_selected_range(at..at, cx));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            visual.debug_bounds("source-code-language").is_some(),
            picker,
            "{needle}: a picker only where the fence names no language"
        );
        assert_eq!(
            visual.debug_bounds("source-code-language-label").is_some(),
            !picker,
            "{needle}: a named fence shows its language as a label"
        );
    }
}
