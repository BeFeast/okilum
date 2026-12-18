//! Focus and typewriter modes of the note editor (#1643). Pure focus-block
//! scanning lives in `okilum_shell_text::writing_modes` (#3241).
use super::*;
use gpui_base::input::FocusMode;
#[cfg(test)]
use gpui_component::input::RopeExt as _;
pub(crate) use okilum_shell_text::writing_modes::focus_lines;
use okilum_shell_text::writing_modes::WASH;

impl Reader {
    /// Turn the editor's focus and typewriter modes on or off to match the
    /// settings. Called on every render; it changes the editor only when a
    /// setting or the theme changed.
    pub(super) fn apply_writing_modes(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = &self.pane.editing else {
            return;
        };
        let typewriter = reader_ui_state::typewriter_mode(cx);
        let wash = reader_ui_state::focus_mode(cx).then(|| cx.theme().background.opacity(WASH));
        let bottom = reader_toast::bottom_space(window, cx);
        editing.input.update(cx, |input, cx| {
            // Use measured leading rather than accumulating an estimated row-height error.
            let line_height = f32::from(input.line_height().unwrap_or(px(20.))).max(1.);
            let mut rows = (f32::from(bottom) / line_height).ceil() as usize;
            // Room below the last line to bring it to the middle of the view.
            if typewriter {
                let half = f32::from(input.input_bounds().size.height) / 2.;
                rows = rows.max((half / line_height).ceil() as usize);
            }
            input.set_scroll_beyond_last_line(Some(rows), window, cx);
            if input.is_typewriter() != typewriter {
                input.set_typewriter(typewriter, cx);
            }
            if input.focus_wash() != wash {
                input.set_focus_mode(wash.map(|wash| FocusMode::new(wash, focus_lines)), cx);
            }
        });
        // Live Preview paints the note in its host, which centres the caret
        // itself (#4007).
        editing.live_host.update(cx, |host, cx| {
            if host.is_typewriter() != typewriter {
                host.set_typewriter(typewriter, cx);
            }
        });
    }
}

/// One app-wide, remembered toggle; every editor follows it.
pub(crate) fn toggle_focus_mode(cx: &mut App) {
    reader_ui_state::set_focus_mode(!reader_ui_state::focus_mode(cx), cx);
    refresh_menus(cx);
}

/// One app-wide, remembered toggle; every editor follows it.
pub(crate) fn toggle_typewriter_mode(cx: &mut App) {
    reader_ui_state::set_typewriter_mode(!reader_ui_state::typewriter_mode(cx), cx);
    refresh_menus(cx);
}

fn refresh_menus(cx: &mut App) {
    #[cfg(all(unix, feature = "brain"))]
    crate::brain::app_quit::set_menus(cx);
    #[cfg(not(all(unix, feature = "brain")))]
    crate::reader_app_menu::set_menus(cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use gpui::{TestAppContext, VisualTestContext};

    /// A 1 MiB note of sections: headings, paragraphs, nested lists and code.
    fn large_note() -> String {
        // Long prose keeps this realistic large note within the classifier's
        // independent node budget; size alone must not silently imply raw mode.
        let section = |i: usize| {
            format!(
                "## Section {i}\n\nA paragraph of plain words that wraps in a narrow view, \
                 number {i}, with **bold** and `code` in it. {}\nIts second line.\n\n\
                 - item {i}\n  - nested {i}\n    - deeper {i}\n\n\
                 ```rust\nfn f{i}() {{}}\n\nfn g{i}() {{}}\n```\n\n",
                "words ".repeat(1400)
            )
        };
        let mut note = String::from("# Large note\n\n");
        let mut i = 0;
        // Leave 64 bytes for the edit/Enter/IME sequence under Live's 1 MiB
        // admission limit. The fixture stays projected throughout the edits.
        let bytes = (1 << 20) - 64;
        while note.len() + section(i).len() <= bytes {
            note.push_str(&section(i));
            i += 1;
        }
        note.push_str(&"z".repeat(bytes - note.len()));
        assert_eq!(note.len(), bytes);
        note
    }

    fn fixture<'a>(
        cx: &'a mut TestAppContext,
        text: &str,
    ) -> (Entity<Reader>, &'a mut VisualTestContext, tempfile::TempDir) {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join("state");
        cx.update(|cx| {
            crate::test_init(cx);
            bind_keys(cx);
            reader_ui_state::install(&state, cx);
        });
        let root = directory.path().join("vault");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("note.md"), text).unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.clone()),
                        open_path: Some(root.join("note.md")),
                        index_dir: Some(directory.path().join("index")),
                        session_directory: Some(state.clone()),
                        ..Default::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let reader = reader.unwrap();
        visual.simulate_resize(size(px(1000.), px(600.)));
        visual.run_until_parked();
        reader.update_in(visual, |r, window, cx| r.toggle_source(window, cx));
        visual.run_until_parked();
        (reader, visual, directory)
    }

    /// Draw one frame, as a slow machine would between a key and the next
    /// task, and say how far the caret's middle is from the view's middle,
    /// in rows; `None` when the caret is not in the view.
    /// Read from the painted editor: the native input in Source, the Live
    /// Preview host in Live Preview (#4007).
    fn off_centre(reader: &Entity<Reader>, visual: &mut VisualTestContext) -> Option<f32> {
        use crate::reader_editor::viewport::test_support as viewport;
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let cursor = reader.read_with(visual, |r, cx| {
            r.pane.editing.as_ref().unwrap().input.read(cx).cursor()
        });
        let caret = viewport::range_to_bounds(reader, visual, &(cursor..cursor))?;
        let view = viewport::input_bounds(reader, visual);
        let line = f32::from(viewport::cursor_layout(reader, visual)?.1);
        Some((f32::from(caret.center().y) - f32::from(view.center().y)) / line)
    }

    fn assert_centred(reader: &Entity<Reader>, visual: &mut VisualTestContext, what: &str) {
        let off = off_centre(reader, visual);
        assert!(
            off.is_some_and(|off| off.abs() <= 0.6),
            "{what}: the caret is {off:?} rows from the middle of the view"
        );
    }

    /// Real Reader + native projected layout acceptance (#1643). Every immediate
    /// edit and settled publication is measured in Source and Live Preview.
    #[gpui::test]
    fn typewriter_keeps_the_caret_line_centred_in_a_1_mib_note(cx: &mut TestAppContext) {
        writing_geometry(cx, large_note(), true);
    }

    #[gpui::test]
    fn typewriter_keeps_source_frames_centred_in_a_1_mib_note(cx: &mut TestAppContext) {
        writing_geometry(cx, large_note(), false);
    }

    #[gpui::test]
    fn typewriter_keeps_actual_projected_frames_centred(cx: &mut TestAppContext) {
        let large = large_note();
        let end = large[..48 * 1024].rfind("## Section").unwrap();
        writing_geometry(cx, large[..end].to_owned(), true);
    }

    fn writing_geometry(cx: &mut TestAppContext, note: String, live: bool) {
        let (reader, visual, _directory) = fixture(cx, &note);
        reader.update_in(visual, |r, window, cx| {
            r.pane
                .editing
                .as_ref()
                .unwrap()
                .input
                .update(cx, |input, _| {
                    input.enable_layout_diagnostics();
                });
            if r.pane.editing.as_ref().unwrap().live_preview.enabled != live {
                r.toggle_live_preview(window, cx);
            }
        });
        visual.run_until_parked();
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        // Mid-note, at the start of a paragraph line.
        let middle = note[note.len() / 2..].find("A paragraph").unwrap() + note.len() / 2;
        input.update(visual, |input, cx| {
            input.set_selected_range(middle..middle, cx)
        });
        off_centre(&reader, visual);
        visual.run_until_parked();
        // Positive control: without the mode the caret is not centred.
        let before = off_centre(&reader, visual);
        assert!(
            before.is_none_or(|off| off.abs() > 2.),
            "live={live}: control, the caret is {before:?} rows off without the mode"
        );
        visual.update(|_, cx| reader_ui_state::set_typewriter_mode(true, cx));
        assert!(visual.update(|_, cx| reader_ui_state::typewriter_mode(cx)));
        visual.run_until_parked();
        // The painted editor runs the mode, not just the setting.
        reader.read_with(visual, |r, cx| {
            let editing = r.pane.editing.as_ref().unwrap();
            if live {
                assert!(editing.live_host.read(cx).is_typewriter());
            } else {
                assert!(editing.input.read(cx).is_typewriter());
            }
        });
        if live {
            reader.read_with(visual, |r, _| {
                let concealed = r
                    .pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .live_preview
                    .concealed_text();
                assert!(
                    concealed.is_some_and(|display| display.len() < note.len()),
                    "the fixture must conceal Markdown, not merely enable Live"
                );
            });
        }
        visual.update(|_, cx| reader_ui_state::set_focus_mode(true, cx));
        visual.run_until_parked();
        assert!(visual.update(|_, cx| reader_ui_state::focus_mode(cx)));
        // Enabling either mode is presentation-only.
        assert_eq!(
            input.read_with(visual, |input, _| input.value().to_string()),
            note
        );
        assert_centred(&reader, visual, &format!("live={live}: turned on"));

        for (step, key) in ["x", "y", "z", "enter", "enter", "w"].iter().enumerate() {
            visual.update(|window, cx| {
                window.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
            });
            assert_centred(&reader, visual, &format!("live={live}: key {step} `{key}`"));
            visual.run_until_parked();
            assert_centred(&reader, visual, &format!("live={live}: key {step} settled"));
        }
        assert_ne!(
            input.read_with(visual, |input, _| input.value().len()),
            note.len()
        );
        for step in 0..6 {
            visual.dispatch_action(gpui_component::input::Undo);
            assert_centred(&reader, visual, &format!("live={live}: Undo {step}"));
            visual.run_until_parked();
            assert_centred(
                &reader,
                visual,
                &format!("live={live}: Undo {step} settled"),
            );
        }
        assert_eq!(
            input.read_with(visual, |input, _| input.value().to_string()),
            note,
            "live={live}: every edit undone without source mutation"
        );

        // IME uses the marked range's end as the caret and keeps exact Undo.
        reader.update_in(visual, |_, window, cx| {
            input.update(cx, |i, cx| {
                let at = i.text().byte_to_utf16_idx(i.cursor());
                i.replace_and_mark_text_in_range(Some(at..at), "中", Some(1..1), window, cx);
                assert!(i.marked_text_range(window, cx).is_some());
            });
        });
        assert_centred(&reader, visual, "IME marked caret");
        reader.update_in(visual, |_, window, cx| {
            input.update(cx, |i, cx| i.unmark_text(window, cx));
        });
        visual.run_until_parked();
        assert_centred(&reader, visual, "IME committed");
        visual.dispatch_action(gpui_component::input::Undo);
        visual.run_until_parked();
        assert_centred(&reader, visual, "IME Undo");
        assert_eq!(input.read_with(visual, |i, _| i.value().to_string()), note);

        // Rewrapping changes the caret's visual row without a selection
        // change. Typewriter must use the newly published row metrics.
        visual.simulate_resize(size(px(720.), px(640.)));
        visual.run_until_parked();
        assert_centred(&reader, visual, "rewrapped without moving the caret");

        visual.simulate_resize(size(px(720.), px(700.)));
        visual.run_until_parked();
        assert_centred(
            &reader,
            visual,
            "viewport height changed without moving the caret",
        );

        // Focus must follow the canonical block after a distant caret move,
        // rather than treating projected display rows as source rows.
        for needle in ["- deeper", "fn g", "A paragraph"] {
            let at = note[middle..].find(needle).unwrap() + middle;
            input.update(visual, |i, cx| i.set_selected_range(at..at, cx));
            visual.run_until_parked();
            assert_centred(&reader, visual, needle);
            input.read_with(visual, |i, _| {
                let expected = focus_lines(i.text(), i.cursor());
                if !live {
                    assert_eq!(i.focus_lines(), expected, "the painted wash keeps {needle}");
                    assert!(i.focus_wash().is_some());
                }
                assert!(
                    !expected.is_empty() && expected.iter().map(|r| r.len()).sum::<usize>() < 10
                );
            });
        }

        // End-of-note typing and Undo must retain geometry too.
        input.update(visual, |input, cx| {
            input.set_selected_range(note.len()..note.len(), cx)
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse("x").unwrap(), cx);
        });
        assert_centred(&reader, visual, "end of note typed");
        visual.run_until_parked();
        assert_centred(&reader, visual, "end of note typed and published");
        visual.dispatch_action(gpui_component::input::Undo);
        assert_centred(&reader, visual, "end of note Undo");
        visual.run_until_parked();
        assert_centred(&reader, visual, "end of note Undo and published");
        visual.simulate_resize(size(px(800.), px(700.)));
        visual.run_until_parked();
        assert_centred(&reader, visual, "end of note rewrapped");
        input.read_with(visual, |i, _| {
            let row = i.text().offset_to_point(i.cursor()).row;
            assert_eq!(
                focus_lines(i.text(), i.cursor()),
                vec![row..row + 1],
                "only the final paragraph stays bright"
            );
        });
        assert_eq!(
            input.read_with(visual, |input, _| input.value().to_string()),
            note
        );

        if live {
            let epoch = reader.read_with(visual, |r, cx| {
                r.pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .live_host
                    .read(cx)
                    .presentation_epoch()
            });
            assert!(epoch > 0, "the real Reader published Live Preview");
        }

        // Scroll toward the start: at EOF, scrolling farther down would
        // hit the extent and could not serve as an off-centre control.
        // Scrolling by hand is free until the caret moves again.
        let bounds = crate::reader_editor::viewport::test_support::input_bounds(&reader, visual);
        visual.simulate_event(ScrollEvent {
            position: bounds.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(200.))),
            ..Default::default()
        });
        visual.run_until_parked();
        let scrolled = off_centre(&reader, visual);
        assert!(
            scrolled.is_none_or(|off| off.abs() > 2.),
            "live={live}: the wheel scrolled, caret {scrolled:?} rows off"
        );
        // Idle frames, projection publications and a rewrap must not steal
        // the viewport back from a user who has scrolled away.
        if live {
            let provider = reader.read_with(visual, |r, _| {
                r.pane
                    .editing
                    .as_ref()
                    .unwrap()
                    .live_preview
                    .accepted_provider()
                    .unwrap()
            });
            let live_host = reader.read_with(visual, |r, _| {
                r.pane.editing.as_ref().unwrap().live_host.clone()
            });
            live_host.update(visual, |h, cx| {
                h.set_projection_provider(Some(provider), cx)
            });
            visual.run_until_parked();
        }
        visual.simulate_resize(size(px(760.), px(620.)));
        visual.run_until_parked();
        let paused = off_centre(&reader, visual);
        assert!(
            paused.is_none_or(|off| off.abs() > 2.),
            "manual scroll survives publication/rewrap: {paused:?}"
        );
        visual.update(|window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse("left").unwrap(), cx);
        });
        assert_centred(&reader, visual, "caret navigation after manual scroll");
        assert_eq!(
            input.read_with(visual, |i, _| i.value().to_string()),
            note,
            "caret navigation resumes following without a source edit"
        );
        visual.update(|window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse("v").unwrap(), cx);
        });
        assert_centred(
            &reader,
            visual,
            &format!("live={live}: typed after a scroll"),
        );
        visual.update(|_, cx| {
            reader_ui_state::set_typewriter_mode(false, cx);
            reader_ui_state::set_focus_mode(false, cx);
        });
        visual.run_until_parked();
    }

    /// The last line of a note comes to the middle too: typewriter adds
    /// room below it.
    #[gpui::test]
    fn typewriter_centres_the_last_line(cx: &mut TestAppContext) {
        let note: String = (0..200).map(|i| format!("line {i}\n")).collect();
        let (reader, visual, _directory) = fixture(cx, &note);
        visual.update(|_, cx| reader_ui_state::set_typewriter_mode(true, cx));
        visual.run_until_parked();
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        input.update(visual, |input, cx| {
            input.set_selected_range(note.len()..note.len(), cx)
        });
        visual.run_until_parked();
        visual.update(|window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse("x").unwrap(), cx);
        });
        visual.run_until_parked();
        assert_centred(&reader, visual, "the last line");
    }

    /// Focus mode keeps the caret's block and its parent items, follows the
    /// caret, and is off (nothing kept, nothing dimmed) until turned on.
    #[gpui::test]
    fn focus_mode_follows_the_caret_block(cx: &mut TestAppContext) {
        let note =
            "# Title\n\nFirst paragraph\nstill first\n\n- one\n  - two\n    - three\n\nLast\n";
        let (reader, visual, _directory) = fixture(cx, note);
        let input = reader.read_with(visual, |r, _| {
            r.pane.editing.as_ref().unwrap().input.clone()
        });
        let at = |needle: &str| note.find(needle).unwrap();
        input.update(visual, |input, cx| {
            input.set_selected_range(at("three")..at("three"), cx)
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            !visual.update(|_, cx| reader_ui_state::focus_mode(cx)),
            "off by default"
        );
        visual.update(|_, cx| reader_ui_state::set_focus_mode(true, cx));
        visual.run_until_parked();
        let kept = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| window.draw(cx).clear(cx));
            if visual.update(|_, cx| reader_ui_state::focus_mode(cx)) {
                input.read_with(visual, |input, _| focus_lines(input.text(), input.cursor()))
            } else {
                Vec::new()
            }
        };
        assert_eq!(kept(visual), vec![5..6, 6..7, 7..8]);
        input.update(visual, |input, cx| {
            input.set_selected_range(at("still")..at("still"), cx)
        });
        visual.run_until_parked();
        assert_eq!(kept(visual), vec![2..4]);
        visual.update(|_, cx| reader_ui_state::set_focus_mode(false, cx));
        visual.run_until_parked();
        assert!(kept(visual).is_empty(), "off again");
    }
}
