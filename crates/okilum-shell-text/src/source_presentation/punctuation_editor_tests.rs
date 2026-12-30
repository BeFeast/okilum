//! The delivered punctuation adapter through the mounted shared editor.
//! Recording delegates every decision to CachedProvider; it adds no policy.
use super::*;
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::RopeExt as _;
use gpui_component::{
    input::{EditorState, Redo, Undo, WrappingIndent},
    Root,
};
use okilum_core::file_editor::{FileEditor, Save};
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use okilum_shell_editor::live_preview_host::LivePreviewHost;
use sha2::{Digest, Sha256};

type Frame = Arc<Mutex<Option<Arc<dyn SourceProjection>>>>;

struct Recording {
    provider: CachedProvider,
    frame: Frame,
}
impl ProjectionProvider for Recording {
    fn compose(
        &self,
        source: &SourceSnapshot,
        active: &ActiveSource,
    ) -> Option<Arc<dyn SourceProjection>> {
        let frame = self.provider.compose(source, active);
        *self.frame.lock().unwrap() = frame.clone();
        frame
    }
}

// Kit 1.0 (#4007): the projection is painted by the Live Preview host over
// the shared `EditorState`; the host is the mounted editor under test.
struct Surface(Entity<LivePreviewHost>);
impl Render for Surface {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

const ORIGINAL: &str = "\u{feff}**\"Привет\" -- ...** `literal -- ...`\r\n\r\nTail\r\n";

type Mounted<'a> = (
    Entity<EditorState>,
    Entity<LivePreviewHost>,
    Frame,
    &'a mut VisualTestContext,
);

fn editor(cx: &mut TestAppContext) -> Mounted<'_> {
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        gpui_component::init(cx);
    });
    let frame = Arc::new(Mutex::new(None));
    let mut handles = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .document_newlines(true)
                .keep_leading_bom(true)
                .soft_wrap(true)
                .searchable(false)
                .wrapping_indent(WrappingIndent::None)
                .line_number(false)
                .folding(false);
            state.set_value(ORIGINAL, window, cx);
            state.set_selected_range(ORIGINAL.len()..ORIGINAL.len(), cx);
            state
        });
        let host = cx.new(|cx| {
            let mut host = LivePreviewHost::new(state.clone(), cx);
            let recording = Recording {
                provider: CachedProvider::classify(SourceSnapshot {
                    stamp: state.read(cx).source_stamp(),
                    text: okilum_shell_editor::projection::SourceText::from(ORIGINAL),
                }),
                frame: frame.clone(),
            };
            host.set_projection_provider(Some(Arc::new(recording)), cx);
            host
        });
        host.read(cx).focus_handle(cx).focus(window, cx);
        window.activate_window();
        handles = Some((state, host.clone()));
        Root::new(cx.new(|_| Surface(host)), window, cx)
    });
    visual.simulate_resize(size(px(900.), px(450.)));
    draw(visual);
    let (input, host) = handles.unwrap();
    let current = frame
        .lock()
        .unwrap()
        .clone()
        .expect("actual editor compose");
    assert!(
        current.text().contains("«Привет» — …"),
        "rendered positive control"
    );
    assert!(
        current.text().contains("literal -- ..."),
        "code stays literal"
    );
    host.read_with(visual, |host, cx| {
        let state = host.input().read(cx);
        assert!(
            host.caret_bounds(cx).is_some(),
            "the shared editor actually laid out a frame"
        );
        assert_eq!(current.source().stamp, state.source_stamp());
        assert_eq!(state.value().as_ref(), ORIGINAL);
        // Compose counters alone also increment before a raw fallback.
        // The actual painted layout must collapse both authored bold markers
        // to the same point.
        let marker = ORIGINAL.find("**").unwrap();
        let before = host.range_to_bounds(&(marker..marker)).unwrap();
        let after = host.range_to_bounds(&(marker + 2..marker + 2)).unwrap();
        assert_eq!(
            before.origin, after.origin,
            "actual projected layout positive control"
        );
    });
    (input, host, frame, visual)
}

fn draw(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
}

fn value(input: &Entity<EditorState>, visual: &mut VisualTestContext) -> String {
    input.read_with(visual, |state, _| state.value().to_string())
}

#[gpui::test]
fn punctuation_editor_keyboard_copy_safe_save_and_undo_keep_authored_bytes(
    cx: &mut TestAppContext,
) {
    let (input, _, _, visual) = editor(cx);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("note.md");
    std::fs::write(&path, ORIGINAL).unwrap();
    let original_hash = Sha256::digest(std::fs::read(&path).unwrap());
    let mut store = FileEditor::open(&path, &directory.path().join("editor-drafts")).unwrap();
    store.set_text(value(&input, visual)).unwrap();
    assert_eq!(store.save().unwrap(), Save::Saved);
    assert_eq!(Sha256::digest(std::fs::read(&path).unwrap()), original_hash);

    input.update(visual, |state, cx| {
        state.set_selected_range(0..ORIGINAL.len(), cx)
    });
    visual.update(|_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("copy sentinel".to_owned()))
    });
    #[cfg(target_os = "macos")]
    visual.simulate_keystrokes("cmd-c");
    #[cfg(not(target_os = "macos"))]
    visual.simulate_keystrokes("ctrl-c");
    draw(visual);
    visual.update(|_, cx| {
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some(ORIGINAL)
        );
    });

    input.update(visual, |state, cx| {
        state.set_selected_range(ORIGINAL.len()..ORIGINAL.len(), cx)
    });
    visual.simulate_input(" -- ...");
    draw(visual);
    let authored = format!("{ORIGINAL} -- ...");
    assert_eq!(value(&input, visual), authored);
    store.set_text(value(&input, visual)).unwrap();
    assert_eq!(store.save().unwrap(), Save::Saved);
    assert_eq!(std::fs::read(&path).unwrap(), authored.as_bytes());
    visual.dispatch_action(Undo);
    draw(visual);
    assert_eq!(
        value(&input, visual),
        ORIGINAL,
        "projection and Save add no history step"
    );
    visual.dispatch_action(Redo);
    draw(visual);
    assert_eq!(value(&input, visual), authored);
    visual.dispatch_action(Undo);
    draw(visual);
    store.set_text(value(&input, visual)).unwrap();
    assert_eq!(store.save().unwrap(), Save::Saved);
    assert_eq!(Sha256::digest(std::fs::read(&path).unwrap()), original_hash);
}

#[gpui::test]
fn punctuation_editor_rendered_hit_reveals_and_edits_the_same_source_position(
    cx: &mut TestAppContext,
) {
    let executor = cx.executor();
    let (input, host, frame, visual) = editor(cx);
    let start = ORIGINAL.find("...").unwrap();
    let end = start + 3;
    let stamp = input.read_with(visual, |state, _| state.source_stamp());
    let bounds = host.read_with(visual, |host, _| host.input_bounds());
    let native_range =
        ORIGINAL[..start].encode_utf16().count()..ORIGINAL[..end].encode_utf16().count();
    let glyph = visual
        .update(|window, cx| {
            host.update(cx, |host, cx| {
                EntityInputHandler::bounds_for_range(host, native_range, bounds, window, cx)
            })
        })
        .expect("the projected punctuation has real layout geometry");
    assert!(glyph.size.width > px(0.) && glyph.size.height > px(0.));
    let hit = visual.update(|window, cx| {
        let utf16 = host.update(cx, |host, cx| {
            EntityInputHandler::character_index_for_point(host, glyph.center(), window, cx)
        })?;
        Some(input.read(cx).text().offset_utf16_to_offset(utf16))
    });
    assert!(
        hit == Some(start) || hit == Some(end),
        "the painted glyph maps to authored edges: {hit:?}"
    );
    visual.simulate_click(glyph.center(), Modifiers::none());
    draw(visual);
    let at = input.read_with(visual, |state, _| {
        assert_eq!(
            state.source_stamp(),
            stamp,
            "reveal must not mutate canonical text"
        );
        assert!(state.selected_range().is_empty());
        state.selected_range().start
    });
    assert!(
        at == start || at == end,
        "the glyph hit snaps to its authored edges: {at}"
    );
    // The shared editor pins the painted mapping for 500 ms after a press,
    // so double-clicks share one geometry. Reveal follows normal lease expiry.
    executor.advance_clock(std::time::Duration::from_millis(600));
    draw(visual);
    assert_eq!(
        frame.lock().unwrap().as_ref().unwrap().text(),
        ORIGINAL.replace("`literal -- ...`", "literal -- ..."),
        "punctuation reveals; untouched inline code retains its own policy"
    );
    visual.simulate_input("X");
    draw(visual);
    let mut expected = ORIGINAL.to_owned();
    expected.insert(at, 'X');
    assert_eq!(value(&input, visual), expected);
    visual.dispatch_action(Undo);
    draw(visual);
    assert_eq!(value(&input, visual), ORIGINAL);
}

fn synthetic_ru_45k() -> String {
    let mut out = String::with_capacity(48 * 1024);
    out.push_str("# Заметки о длинном документе на русском языке\n\n");
    let block = concat!(
        "## Раздел о типографике -- \"пример кавычек\" и прочее...\n\n",
        "В этом абзаце есть **жирный текст**, *курсив*, ~~зачёркнутый~~, `inline code -- ...`, ",
        "ссылка [описание](https://example.test/doc) и [[Вики-ссылка|метка]]. ",
        "Также встречаются кавычки \"Привет, мир\" и 'одинарные', тире -- и длинное ---, ",
        "многоточие..., сущности &nbsp; &mdash; &#38; и формула $x^2 + y^2 = z^2$.\n\n",
        "- Пункт списка с \"кавычками\" -- проверка isn't и прочих деталей...\n",
        "- [x] Выполненная задача с **важным** текстом &amp; ссылкой [[Заметка]].\n",
        "> Цитата с \"русскими кавычками\" -- длинный текст для проверки переносов...\n\n",
        "```rust\nfn demo(value: usize) -> usize { value + 1 }\n```\n\n",
    );
    while out.len() < 45 * 1024 {
        out.push_str(block);
    }
    out
}

#[test]
fn differential_ru_45k_and_raw_tail_60k_match_fresh_reference() {
    use gpui_component::RopeExt as _;
    use okilum_shell_editor::projection::{
        ActiveSource, ConcealBias, ProjectedByte, SourceByte, SourceSnapshot, SourceStamp,
        SourceText,
    };

    let theme = gpui_component::highlighter::HighlightTheme::default_light();
    let colors = ProjectionColors {
        headings: [gpui::rgb(0x112233).into(); 6],
        link: gpui::rgb(0x0044cc).into(),
        accent: gpui::rgb(0xcc4400).into(),
        muted: gpui::rgb(0x666666).into(),
        decorations: Default::default(),
    };

    let parse_links = |snap: &SourceSnapshot| {
        if snap.text.len() <= okilum_core::source_classifier::MAX_BYTES {
            okilum_core::document_links::parse(&snap.text)
                .into_iter()
                .map(|link| okilum_core::source_classifier::NoteLink {
                    label: link.range.clone(),
                    range: link.range,
                    target: link.target,
                    wiki: link.wiki,
                })
                .collect()
        } else {
            Vec::new()
        }
    };

    let assert_same_projection =
        |label: &str,
         inc: &dyn okilum_shell_editor::projection::SourceProjection,
         fresh: &dyn okilum_shell_editor::projection::SourceProjection| {
            assert_eq!(inc.text(), fresh.text(), "{label}: text mismatch");
            assert_eq!(inc.styles(), fresh.styles(), "{label}: styles mismatch");
            assert_eq!(
                format!("{:?}", inc.markers()),
                format!("{:?}", fresh.markers()),
                "{label}: markers mismatch"
            );
            assert_eq!(
                inc.line_scales(),
                fresh.line_scales(),
                "{label}: line_scales mismatch"
            );
            assert_eq!(
                inc.line_indents(),
                fresh.line_indents(),
                "{label}: line_indents mismatch"
            );
            assert_eq!(inc.blocks(), fresh.blocks(), "{label}: blocks mismatch");
            assert_eq!(
                inc.decorations(),
                fresh.decorations(),
                "{label}: decorations mismatch"
            );
            // Verify source <-> projected mappings across boundaries throughout the document.
            let src_len = inc.source().text.len();
            let step = (src_len / 200).max(1);
            for offset in (0..=src_len).step_by(step).chain(std::iter::once(src_len)) {
                for bias in [ConcealBias::Left, ConcealBias::Right] {
                    assert_eq!(
                        inc.to_projected(SourceByte(offset), bias),
                        fresh.to_projected(SourceByte(offset), bias),
                        "{label}: to_projected({offset}, {bias:?})"
                    );
                }
            }
            let proj_len = inc.text().len();
            let pstep = (proj_len / 200).max(1);
            for offset in (0..=proj_len)
                .step_by(pstep)
                .chain(std::iter::once(proj_len))
            {
                for bias in [ConcealBias::Left, ConcealBias::Right] {
                    assert_eq!(
                        inc.to_source(ProjectedByte(offset), bias),
                        fresh.to_source(ProjectedByte(offset), bias),
                        "{label}: to_source({offset}, {bias:?})"
                    );
                }
            }
        };

    // 1a. ru-45k sequential plain edits: incremental remap + metadata.advance +
    //     MathOverlay::new_persistent MUST match fresh CachedProvider::classify on every
    //     edit and reveal position (revealed caret, EOF unrevealed, BOF unrevealed).
    let ru_base = synthetic_ru_45k();
    let mut cur_text = ru_base.clone();
    let mut cur_rope = gpui_component::Rope::from_str(&cur_text);
    let mut cur_source_text = SourceText::from_rope(cur_rope.clone());
    let snap0 = SourceSnapshot {
        stamp: SourceStamp {
            document: 7001,
            generation: 1,
        },
        text: cur_source_text.clone(),
    };
    let inc_provider = CachedProvider::classify(snap0);
    let edit_pos = cur_text.find("абзаце").unwrap();
    let plain_edits: Vec<(usize, usize, &str)> = vec![
        (edit_pos, edit_pos, "а"),
        (edit_pos + "а".len(), edit_pos + "а".len(), " слово "),
        (edit_pos, edit_pos + "а".len(), ""),
        (edit_pos, edit_pos, "проверка "),
    ];
    let mut generation = 1u64;
    for (idx, (from, to, ins)) in plain_edits.into_iter().enumerate() {
        cur_text.replace_range(from..to, ins);
        cur_rope.replace(from..to, ins);
        cur_source_text = cur_source_text.edited(cur_rope.clone(), from..to, ins.len());
        generation += 1;
        let snap = SourceSnapshot {
            stamp: SourceStamp {
                document: 7001,
                generation,
            },
            text: cur_source_text.clone(),
        };
        let fresh_provider = CachedProvider::classify(snap.clone());
        for caret in [from + ins.len(), cur_text.len(), 0] {
            let active = ActiveSource {
                anchor: SourceByte(caret),
                head: SourceByte(caret),
                ..Default::default()
            };
            let inc_proj = inc_provider
                .compose_with_syntax(&snap, &active, Some(colors), CODE_FONT, Some(&theme))
                .expect("incremental ru-45k compose");
            let fresh_proj = fresh_provider
                .compose_with_syntax(&snap, &active, Some(colors), CODE_FONT, Some(&theme))
                .expect("fresh ru-45k compose");
            assert_same_projection(
                &format!("ru-45k plain step={idx} caret={caret}"),
                inc_proj.as_ref(),
                fresh_proj.as_ref(),
            );
        }
    }

    // 1b. ru-45k punctuation, quotes, and HTML entity edits via reusing worker classification
    //     (from_links_reusing -> classify_reusing + RetainedPresentation::new_reusing +
    //     display_metadata::Metadata::reusing) MUST match fresh CachedProvider::classify 100%.
    let mut prev_provider = inc_provider;
    let rich_edits: Vec<(usize, usize, &str)> = vec![
        (edit_pos, edit_pos, " -- "),
        (
            edit_pos + " -- ".len(),
            edit_pos + " -- ".len(),
            "\"тест\" ",
        ),
        (edit_pos, edit_pos, "&mdash; &#x2014; "),
    ];
    for (idx, (from, to, ins)) in rich_edits.into_iter().enumerate() {
        cur_text.replace_range(from..to, ins);
        cur_rope.replace(from..to, ins);
        cur_source_text = cur_source_text.edited(cur_rope.clone(), from..to, ins.len());
        generation += 1;
        let snap = SourceSnapshot {
            stamp: SourceStamp {
                document: 7001,
                generation,
            },
            text: cur_source_text.clone(),
        };
        let reused_provider = CachedProvider::from_links_reusing(
            snap.clone(),
            parse_links(&snap),
            Some(&prev_provider),
        );
        let fresh_provider = CachedProvider::classify(snap.clone());
        for caret in [from + ins.len(), cur_text.len(), 0] {
            let active = ActiveSource {
                anchor: SourceByte(caret),
                head: SourceByte(caret),
                ..Default::default()
            };
            let reused_proj = reused_provider
                .compose_with_syntax(&snap, &active, Some(colors), CODE_FONT, Some(&theme))
                .expect("reused ru-45k compose");
            let fresh_proj = fresh_provider
                .compose_with_syntax(&snap, &active, Some(colors), CODE_FONT, Some(&theme))
                .expect("fresh ru-45k compose");
            assert_same_projection(
                &format!("ru-45k reusing step={idx} caret={caret}"),
                reused_proj.as_ref(),
                fresh_proj.as_ref(),
            );
        }
        prev_provider = reused_provider;
    }

    // 2. raw-tail-60k differential:
    //    (a) Initial classification & reveal across positions (BOF, inside heading, inside fence, EOF).
    //    (b) After Return at EOF (remap_raw_tail): compare incremental projection against
    //        an independent fresh RetainedPresentation::remap_raw_tail reference, AND verify
    //        reusing worker classification matches fresh CachedProvider::classify.
    let raw_60k = include_str!("../../../../scripts/perf/editor/raw-tail-60k.md").to_owned();
    let raw_rope = gpui_component::Rope::from_str(&raw_60k);
    let raw_st = SourceText::from_rope(raw_rope.clone());
    let raw_snap0 = SourceSnapshot {
        stamp: SourceStamp {
            document: 7002,
            generation: 1,
        },
        text: raw_st.clone(),
    };
    let raw_inc = CachedProvider::classify(raw_snap0.clone());
    let raw_fresh = CachedProvider::classify(raw_snap0.clone());
    let mut init_eof_line_scales = Vec::new();
    for caret in [0, 10, 105, raw_60k.len()] {
        let active = ActiveSource {
            anchor: SourceByte(caret),
            head: SourceByte(caret),
            ..Default::default()
        };
        let p_inc = raw_inc
            .compose_with_syntax(&raw_snap0, &active, Some(colors), CODE_FONT, Some(&theme))
            .unwrap();
        let p_fresh = raw_fresh
            .compose_with_syntax(&raw_snap0, &active, Some(colors), CODE_FONT, Some(&theme))
            .unwrap();
        assert_same_projection(
            &format!("raw-tail-60k init caret={caret}"),
            p_inc.as_ref(),
            p_fresh.as_ref(),
        );
        if caret == raw_60k.len() {
            init_eof_line_scales = p_fresh.line_scales().to_vec();
        }
    }
    let mut raw_rope1 = raw_rope.clone();
    raw_rope1.replace(raw_60k.len()..raw_60k.len(), "\n");
    let raw_st1 = raw_st.edited(raw_rope1, raw_60k.len()..raw_60k.len(), 1);
    let raw_snap1 = SourceSnapshot {
        stamp: SourceStamp {
            document: 7002,
            generation: 2,
        },
        text: raw_st1,
    };
    let active_eof = ActiveSource {
        anchor: SourceByte(raw_60k.len() + 1),
        head: SourceByte(raw_60k.len() + 1),
        ..Default::default()
    };
    let p_tail_inc = raw_inc
        .compose_with_syntax(
            &raw_snap1,
            &active_eof,
            Some(colors),
            CODE_FONT,
            Some(&theme),
        )
        .expect("remap_raw_tail compose");
    // Build independent reference using raw_tail on a fresh RetainedPresentation.
    let ref_classified = okilum_core::source_classifier::classify(&core_snapshot(&raw_snap0));
    let ref_base = okilum_core::source_classifier::RetainedPresentation::new(&ref_classified);
    let ref_current = core_snapshot(&raw_snap1).with_edit(
        raw_snap1
            .text
            .edit_since(ref_base.snapshot().text().id())
            .map(|e| okilum_core::source_projection::revision::Edit {
                previous: e.previous,
                old: e.old,
                inserted: e.inserted,
            }),
    );
    let ref_retained = ref_base
        .remap_raw_tail(&ref_current)
        .expect("reference remap_raw_tail");
    let ref_active = okilum_core::source_projection::Active {
        selection: Some(raw_60k.len() + 1..raw_60k.len() + 1),
        composition: None,
    };
    let ref_proj = ref_retained
        .project(&ref_active)
        .expect("reference remap_raw_tail project");
    assert_eq!(p_tail_inc.text(), ref_proj.display());
    assert_eq!(p_tail_inc.markers().len(), 0);
    assert_eq!(p_tail_inc.styles().len(), 1);
    assert_eq!(p_tail_inc.line_scales(), init_eof_line_scales.as_slice());
    let raw_reused_eof = CachedProvider::from_links_reusing(
        raw_snap1.clone(),
        parse_links(&raw_snap1),
        Some(&raw_inc),
    );
    let raw_fresh_eof = CachedProvider::classify(raw_snap1.clone());
    for caret in [0, 10, raw_60k.len() + 1] {
        let active = ActiveSource {
            anchor: SourceByte(caret),
            head: SourceByte(caret),
            ..Default::default()
        };
        let p_reused = raw_reused_eof
            .compose_with_syntax(&raw_snap1, &active, Some(colors), CODE_FONT, Some(&theme))
            .unwrap();
        let p_fresh = raw_fresh_eof
            .compose_with_syntax(&raw_snap1, &active, Some(colors), CODE_FONT, Some(&theme))
            .unwrap();
        assert_same_projection(
            &format!("raw-tail-60k eof reusing caret={caret}"),
            p_reused.as_ref(),
            p_fresh.as_ref(),
        );
    }

    // (c) Verify incremental edit in the prose prefix above the unclosed fence
    //     on raw-tail-60k matches a fresh CachedProvider::classify 100%.
    let raw_inc2 = CachedProvider::classify(raw_snap0);
    let mut raw_rope_p = raw_rope;
    let p_at = raw_60k.find("edit-marker").unwrap();
    raw_rope_p.replace(p_at..p_at, "quick ");
    let raw_st_p = raw_st.edited(raw_rope_p, p_at..p_at, "quick ".len());
    let raw_snap_p = SourceSnapshot {
        stamp: SourceStamp {
            document: 7002,
            generation: 2,
        },
        text: raw_st_p,
    };
    let raw_fresh_p = CachedProvider::classify(raw_snap_p.clone());
    let active_p = ActiveSource {
        anchor: SourceByte(p_at + "quick ".len()),
        head: SourceByte(p_at + "quick ".len()),
        ..Default::default()
    };
    let p_inc_p = raw_inc2
        .compose_with_syntax(
            &raw_snap_p,
            &active_p,
            Some(colors),
            CODE_FONT,
            Some(&theme),
        )
        .expect("incremental raw-tail-60k prefix edit");
    let p_fresh_p = raw_fresh_p
        .compose_with_syntax(
            &raw_snap_p,
            &active_p,
            Some(colors),
            CODE_FONT,
            Some(&theme),
        )
        .expect("fresh raw-tail-60k prefix edit");
    assert_same_projection(
        "raw-tail-60k prefix edit",
        p_inc_p.as_ref(),
        p_fresh_p.as_ref(),
    );

    // 3. Projection-layer parity for 6-digit vs 7-digit hex entity, plus
    //    deletions, nonempty selections, and IME composition across marker/math seams.
    let seam_doc = concat!(
        "# Заголовок\n\n",
        "Текст **жирный** и $x^2 + y^2$ и &#x2014; и &#x0002014; -- \"кавычки\".\n\n",
        "- [x] задача с *курсивом* и `код`.\n",
    );
    let seam_snap = SourceSnapshot {
        stamp: SourceStamp {
            document: 7003,
            generation: 1,
        },
        text: SourceText::from_rope(gpui_component::Rope::from_str(seam_doc)),
    };
    let seam_prov = CachedProvider::classify(seam_snap.clone());
    let seam_proj = seam_prov
        .compose_with_syntax(
            &seam_snap,
            &ActiveSource {
                anchor: SourceByte(0),
                head: SourceByte(0),
                ..Default::default()
            },
            Some(colors),
            CODE_FONT,
            Some(&theme),
        )
        .unwrap();
    let proj_str = seam_proj.text().to_string();
    assert!(proj_str.contains('\u{2014}'), "6-digit hex renders em dash");
    assert!(
        proj_str.contains("&#x0002014;"),
        "7-digit hex stays authored at projection layer"
    );

    // Deletion, nonempty selection, and IME composition across bold & math seams.
    let bold_at = seam_doc.find("**жирный**").unwrap();
    let math_at = seam_doc.find("$x^2").unwrap();
    for (label, active) in [
        (
            "selection across bold seam",
            ActiveSource {
                anchor: SourceByte(bold_at),
                head: SourceByte(bold_at + "**жир".len()),
                ..Default::default()
            },
        ),
        (
            "selection across math seam",
            ActiveSource {
                anchor: SourceByte(math_at),
                head: SourceByte(math_at + "$x^2".len()),
                ..Default::default()
            },
        ),
        (
            "ime composition at math seam",
            ActiveSource {
                anchor: SourceByte(math_at + 1),
                head: SourceByte(math_at + 1),
                composition: Some(SourceByte(math_at + 1)..SourceByte(math_at + 3)),
                ..Default::default()
            },
        ),
    ] {
        let inc = seam_prov
            .compose_with_syntax(&seam_snap, &active, Some(colors), CODE_FONT, Some(&theme))
            .unwrap();
        let fresh = CachedProvider::classify(seam_snap.clone())
            .compose_with_syntax(&seam_snap, &active, Some(colors), CODE_FONT, Some(&theme))
            .unwrap();
        assert_same_projection(label, inc.as_ref(), fresh.as_ref());
    }
    // Deletion in an earlier paragraph shifts the bold/math paragraph (exercises
    // incremental `remap` + `MathOverlay` negative-delta shift) and must match fresh.
    let head_del_start = "# ".len();
    let head_del_end = "# За".len();
    let mut head_del_rope = gpui_component::Rope::from_str(seam_doc);
    head_del_rope.replace(head_del_start..head_del_end, "");
    let head_del_snap = SourceSnapshot {
        stamp: SourceStamp {
            document: 7003,
            generation: 2,
        },
        text: seam_snap
            .text
            .edited(head_del_rope, head_del_start..head_del_end, 0),
    };
    let head_del_active = ActiveSource {
        anchor: SourceByte(head_del_start),
        head: SourceByte(head_del_start),
        ..Default::default()
    };
    let p_hdel_inc = seam_prov
        .compose_with_syntax(
            &head_del_snap,
            &head_del_active,
            Some(colors),
            CODE_FONT,
            Some(&theme),
        )
        .unwrap();
    let p_hdel_fresh = CachedProvider::classify(head_del_snap.clone())
        .compose_with_syntax(
            &head_del_snap,
            &head_del_active,
            Some(colors),
            CODE_FONT,
            Some(&theme),
        )
        .unwrap();
    assert_same_projection(
        "deletion shifting bold and math paragraph",
        p_hdel_inc.as_ref(),
        p_hdel_fresh.as_ref(),
    );

    // Deletion directly inside a bold seam: reusing classification matches fresh.
    let del_start = bold_at + 2;
    let del_end = bold_at + 2 + "жир".len();
    let mut del_rope = gpui_component::Rope::from_str(seam_doc);
    del_rope.replace(del_start..del_end, "");
    let del_snap = SourceSnapshot {
        stamp: SourceStamp {
            document: 7003,
            generation: 3,
        },
        text: seam_snap.text.edited(del_rope, del_start..del_end, 0),
    };
    let del_active = ActiveSource {
        anchor: SourceByte(del_start),
        head: SourceByte(del_start),
        ..Default::default()
    };
    let del_base = CachedProvider::classify(seam_snap.clone());
    let del_reused = CachedProvider::from_links_reusing(
        del_snap.clone(),
        parse_links(&del_snap),
        Some(&del_base),
    );
    let p_del_inc = del_reused
        .compose_with_syntax(
            &del_snap,
            &del_active,
            Some(colors),
            CODE_FONT,
            Some(&theme),
        )
        .unwrap();
    let p_del_fresh = CachedProvider::classify(del_snap.clone())
        .compose_with_syntax(
            &del_snap,
            &del_active,
            Some(colors),
            CODE_FONT,
            Some(&theme),
        )
        .unwrap();
    assert_same_projection(
        "deletion inside bold seam",
        p_del_inc.as_ref(),
        p_del_fresh.as_ref(),
    );

    // 4. Verbatim main (1696c79c9) O(N^2) MathOverlay::new_persistent oracle
    //    over inserts, deletes, reveal/hide, and CRLF math seams.
    let main_oracle_math_text = |display: &okilum_core::source_projection::revision::Text,
                                 formulas: &[(Range<usize>, Arc<tex::Linear>)],
                                 previous: Option<&MathOverlay>|
     -> okilum_core::source_projection::revision::Text {
        let mut segments = Vec::with_capacity(formulas.len());
        let mut core_at = 0;
        let mut shown_at = 0;
        for (core, rendered) in formulas {
            shown_at += core.start - core_at;
            let shown = shown_at..shown_at + rendered.text.len();
            core_at = core.end;
            shown_at = shown.end;
            segments.push((core.clone(), shown, rendered.text.clone()));
        }
        if let Some((old, edit)) =
            previous.and_then(|old| display.edit_since(old.core.id()).map(|edit| (old, edit)))
        {
            let mut start = edit.old.start;
            let mut end = edit.old.end;
            let mut dirty = !edit.old.is_empty() || edit.inserted != 0;
            let moved = |r: &Range<usize>| {
                if r.end <= edit.old.start {
                    Some(r.clone())
                } else if r.start >= edit.old.end {
                    Some(edit.forward(r.start)..edit.forward(r.end))
                } else {
                    None
                }
            };
            for item in &old.segments {
                if !segments.iter().any(|(core, _, text)| {
                    moved(&item.core).as_ref() == Some(core) && item.rendered.text == *text
                }) {
                    if dirty {
                        start = start.min(item.core.start);
                        end = end.max(item.core.end);
                    } else {
                        start = item.core.start;
                        end = item.core.end;
                        dirty = true;
                    }
                }
            }
            for (core, _, text) in &segments {
                if !old.segments.iter().any(|old| {
                    moved(&old.core).as_ref() == Some(core) && old.rendered.text == *text
                }) {
                    let range = edit.backward(core.start)..edit.backward(core.end);
                    if dirty {
                        start = start.min(range.start);
                        end = end.max(range.end);
                    } else {
                        start = range.start;
                        end = range.end;
                        dirty = true;
                    }
                }
            }
            for item in &old.segments {
                if item.core.start < start && start < item.core.end {
                    start = item.core.start;
                }
                if item.core.start < end && end < item.core.end {
                    end = item.core.end;
                }
            }
            let new_end = edit.forward(end);
            let mut fragment = String::new();
            let mut at = start;
            for (core, _, text) in segments
                .iter()
                .filter(|(core, _, _)| start <= core.start && core.end <= new_end)
            {
                fragment.push_str(&display.slice(at..core.start));
                fragment.push_str(text);
                at = core.end;
            }
            fragment.push_str(&display.slice(at..new_end));
            let range = old.forward(start, ConcealBias::Left)..old.forward(end, ConcealBias::Right);
            if range.is_empty() && fragment.is_empty() {
                old.text.clone()
            } else {
                old.text.replace(range, &fragment)
            }
        } else {
            let mut text = display.clone();
            for (core, _, rendered) in segments.iter().rev() {
                text = text.replace(core.clone(), rendered);
            }
            text
        }
    };

    let lin_a = Arc::new(tex::linear("x^2 + y^2").unwrap());
    let lin_b = Arc::new(tex::linear("\\alpha + \\beta").unwrap());
    let base_disp = okilum_core::source_projection::revision::Text::from(
        "Intro\r\n\r\nx^2 + y^2 and \\alpha + \\beta end\r\n",
    );
    let f0 = vec![(9..18, lin_a.clone()), (23..38, lin_b.clone())];
    let ov0 = MathOverlay::new_persistent(&base_disp, f0.clone(), None);
    assert_eq!(
        &*ov0.text,
        &*main_oracle_math_text(&base_disp, &f0, None),
        "MathOverlay initial CRLF build must match main oracle"
    );
    // Insert before first formula, then delete across prefix, then drop first formula (reveal).
    let disp_ins = base_disp.replace(0..0, "Prefix ");
    let f_ins = vec![(16..25, lin_a.clone()), (30..45, lin_b.clone())];
    let ov_ins = MathOverlay::new_persistent(&disp_ins, f_ins.clone(), Some(&ov0));
    assert_eq!(
        &*ov_ins.text,
        &*main_oracle_math_text(&disp_ins, &f_ins, Some(&ov0)),
        "MathOverlay insert shift must match main oracle"
    );
    let disp_del = disp_ins.replace(0..7, "");
    let f_del = vec![(9..18, lin_a.clone()), (23..38, lin_b.clone())];
    let ov_del = MathOverlay::new_persistent(&disp_del, f_del.clone(), Some(&ov_ins));
    assert_eq!(
        &*ov_del.text,
        &*main_oracle_math_text(&disp_del, &f_del, Some(&ov_ins)),
        "MathOverlay delete shift must match main oracle"
    );
    let f_rev = vec![(23..38, lin_b.clone())];
    let ov_rev = MathOverlay::new_persistent(&disp_del, f_rev.clone(), Some(&ov_del));
    assert_eq!(
        &*ov_rev.text,
        &*main_oracle_math_text(&disp_del, &f_rev, Some(&ov_del)),
        "MathOverlay reveal diff must match main oracle"
    );

    // 5. CRLF multi-paragraph fixture: insert, delete, selection, and IME across
    //    headings, bold, math, entities, quotes, and lists.
    let crlf_doc = concat!(
        "# Заголовок\r\n\r\n",
        "Текст **жирный** и $x^2 + y^2$ и &#x2014; и &#x0002014; -- \"кавычки\".\r\n\r\n",
        "- [x] задача с *курсивом* и `код`.\r\n\r\n",
        "```text\r\nalpha\r\n```\r\n",
    );
    let mut crlf_rope = gpui_component::Rope::from_str(crlf_doc);
    let mut crlf_text = SourceText::from_rope(crlf_rope.clone());
    let crlf_snap0 = SourceSnapshot {
        stamp: SourceStamp {
            document: 7004,
            generation: 1,
        },
        text: crlf_text.clone(),
    };
    let crlf_prov = CachedProvider::classify(crlf_snap0.clone());
    let crlf_steps: [(usize, usize, &str); 3] = [
        (0, 0, " "),
        (0, 1, ""),
        (crlf_doc.len(), crlf_doc.len(), " tail\r\n"),
    ];
    let mut cur_crlf = crlf_doc.to_owned();
    for (idx, (from, to, ins)) in crlf_steps.into_iter().enumerate() {
        cur_crlf.replace_range(from..to, ins);
        crlf_rope.replace(from..to, ins);
        crlf_text = crlf_text.edited(crlf_rope.clone(), from..to, ins.len());
        let snap = SourceSnapshot {
            stamp: SourceStamp {
                document: 7004,
                generation: idx as u64 + 2,
            },
            text: crlf_text.clone(),
        };
        let reused =
            CachedProvider::from_links_reusing(snap.clone(), parse_links(&snap), Some(&crlf_prov));
        let fresh = CachedProvider::classify(snap.clone());
        for caret in [0, from + ins.len(), cur_crlf.len()] {
            let active = ActiveSource {
                anchor: SourceByte(caret),
                head: SourceByte(caret),
                ..Default::default()
            };
            let p_reused = reused
                .compose_with_syntax(&snap, &active, Some(colors), CODE_FONT, Some(&theme))
                .unwrap();
            let p_fresh = fresh
                .compose_with_syntax(&snap, &active, Some(colors), CODE_FONT, Some(&theme))
                .unwrap();
            assert_same_projection(
                &format!("crlf step={idx} caret={caret}"),
                p_reused.as_ref(),
                p_fresh.as_ref(),
            );
        }
    }
}
