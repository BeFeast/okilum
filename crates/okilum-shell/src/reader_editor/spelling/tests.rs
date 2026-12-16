use super::*;
use ::core::prelude::v1::test;
use gpui::TestAppContext;
use gpui_component::input::Undo;
use okilum_core::spellcheck::languagetool::Match;

const NOTE: &str = "# Spelling\n\nIntro line.\n\nA speling here.\n";

struct Note {
    reader: Entity<Reader>,
    input: Entity<EditorState>,
    _directory: tempfile::TempDir,
}

fn settings(show: bool, correct: bool) -> Settings {
    let mut settings = Settings {
        enabled: true,
        // Nothing listens here: a request that leaves the app fails fast.
        endpoint: "http://127.0.0.1:9/v2/check".into(),
        ..Settings::default()
    };
    settings.edit.show = show;
    settings.edit.correct = correct;
    settings
}

fn open(cx: &mut TestAppContext, initial: Settings) -> (Note, &mut gpui::VisualTestContext) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("vault");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("note.md"), NOTE).unwrap();
    let state = directory.path().join("state");
    cx.update(|cx| {
        crate::test_init(cx);
        crate::bind_keys(cx);
        reader_ui_state::install(&state, cx);
        reader_ui_state::set_spellcheck(initial, cx);
    });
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
    visual.run_until_parked();
    reader.update_in(visual, |reader, window, cx| {
        reader.toggle_source(window, cx)
    });
    visual.run_until_parked();
    let input = reader.read_with(visual, |reader, _| {
        reader.pane.editing.as_ref().unwrap().input.clone()
    });
    (
        Note {
            reader,
            input,
            _directory: directory,
        },
        visual,
    )
}

fn sent(note: &Note, visual: &mut gpui::VisualTestContext) -> Vec<(SourceStamp, Range<usize>)> {
    note.reader.read_with(visual, |reader, _| {
        reader.pane.editing.as_ref().unwrap().spelling.sent.clone()
    })
}

fn mistake(text: &str, word: &str, fix: &str) -> Match {
    let start = text.find(word).unwrap();
    Match {
        range: start..start + word.len(),
        message: "Possible spelling mistake found.".into(),
        short_message: "Spelling mistake".into(),
        replacements: vec![fix.into()],
        rule_id: "MORFOLOGIK_RULE_EN_US".into(),
        issue_type: "misspelling".into(),
        category: "Possible Typo".into(),
    }
}

/// Deliver a server answer for the last request, as the check task would.
fn answer(note: &Note, visual: &mut gpui::VisualTestContext, matches: Vec<Match>) {
    let (stamp, range) = sent(note, visual).last().cloned().unwrap();
    note.reader.update(visual, |reader, cx| {
        reader.pane.editing.as_mut().unwrap().spelling.request = None;
        reader.spelling_result(
            stamp,
            range,
            Ok(Some(Checked {
                matches,
                ..Checked::default()
            })),
            cx,
        )
    });
    visual.run_until_parked();
}

fn underlined(note: &Note, visual: &mut gpui::VisualTestContext) -> Vec<String> {
    note.reader.read_with(visual, |reader, cx| {
        let editing = reader.pane.editing.as_ref().unwrap();
        let text = editing.input.read(cx).text().to_string();
        editing
            .spelling
            .decorations
            .as_ref()
            .map(|d| d.get_ranges(cx))
            .unwrap_or_default()
            .into_iter()
            .map(|range| text[range].to_string())
            .collect()
    })
}

fn offered(note: &Note, visual: &mut gpui::VisualTestContext, word: &str) -> Option<Offer> {
    note.reader.read_with(visual, |reader, cx| {
        let editing = reader.pane.editing.as_ref().unwrap();
        let state = editing.input.read(cx);
        let at = state.text().to_string().find(word)? + 1;
        corrections(
            &editing.spelling.shared.borrow(),
            Some((state.source_stamp(), at)),
        )
    })
}

fn text(note: &Note, visual: &mut gpui::VisualTestContext) -> String {
    note.input
        .read_with(visual, |input, _| input.value().to_string())
}

#[gpui::test]
fn a_mistake_is_underlined_corrected_and_undo_restores_it(cx: &mut TestAppContext) {
    let (note, visual) = open(cx, settings(true, true));
    // Opening the editor checks the whole note once.
    let requests = sent(&note, visual);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].1, 0..NOTE.len());
    answer(&note, visual, vec![mistake(NOTE, "speling", "spelling")]);
    assert_eq!(underlined(&note, visual), ["speling"]);
    let offer = offered(&note, visual, "speling").expect("corrections");
    assert_eq!(offer.category, "Possible Typo");
    assert_eq!(offer.message, "Possible spelling mistake found.");
    let corrections = offer.corrections;
    assert_eq!(corrections.len(), 1);
    assert!(offered(&note, visual, "Intro").is_none());

    note.reader.update_in(visual, |reader, window, cx| {
        reader.apply_spelling_correction(&corrections[0], window, cx)
    });
    visual.run_until_parked();
    assert_eq!(text(&note, visual), NOTE.replace("speling", "spelling"));
    // The corrected word is no longer marked, at once.
    assert!(underlined(&note, visual).is_empty());

    // Typing pause: only the edited paragraph is sent again.
    visual.executor().advance_clock(spellcheck::DEBOUNCE * 2);
    visual.run_until_parked();
    let requests = sent(&note, visual);
    assert_eq!(requests.len(), 2);
    let corrected = text(&note, visual);
    assert_eq!(&corrected[requests[1].1.clone()], "A spelling here.\n");
    answer(&note, visual, Vec::new());

    visual.dispatch_action(Undo);
    visual.run_until_parked();
    assert_eq!(text(&note, visual), NOTE, "one Undo restores the word");
    visual.executor().advance_clock(spellcheck::DEBOUNCE * 2);
    visual.run_until_parked();
    answer(&note, visual, vec![mistake(NOTE, "speling", "spelling")]);
    assert_eq!(underlined(&note, visual), ["speling"]);
}

#[gpui::test]
fn a_correction_for_a_word_that_changed_does_nothing(cx: &mut TestAppContext) {
    let (note, visual) = open(cx, settings(true, true));
    answer(&note, visual, vec![mistake(NOTE, "speling", "spelling")]);
    let corrections = offered(&note, visual, "speling").unwrap().corrections;
    let at = NOTE.find("speling").unwrap();
    note.input.update_in(visual, |input, window, cx| {
        assert!(input.replace_source_range(at..at + 7, "spel", window, cx));
    });
    note.reader.update_in(visual, |reader, window, cx| {
        reader.apply_spelling_correction(&corrections[0], window, cx)
    });
    visual.run_until_parked();
    assert_eq!(text(&note, visual), NOTE.replace("speling", "spel"));
}

#[gpui::test]
fn a_result_for_text_that_changed_meanwhile_is_dropped(cx: &mut TestAppContext) {
    let (note, visual) = open(cx, settings(true, true));
    let (stamp, range) = sent(&note, visual)[0].clone();
    // An edit lands while the first check is out.
    note.input.update_in(visual, |input, window, cx| {
        assert!(input.replace_source_range(0..0, "New first line.\n\n", window, cx));
    });
    visual.run_until_parked();
    note.reader.update(visual, |reader, cx| {
        reader.spelling_result(
            stamp,
            range,
            Ok(Some(Checked {
                matches: vec![mistake(NOTE, "speling", "spelling")],
                ..Checked::default()
            })),
            cx,
        )
    });
    visual.run_until_parked();
    assert!(underlined(&note, visual).is_empty(), "offsets of old text");
    assert!(offered(&note, visual, "speling").is_none());
    // The edit's own check covers the edited paragraph and the paragraph
    // the first check never answered for.
    visual.executor().advance_clock(spellcheck::DEBOUNCE * 2);
    visual.run_until_parked();
    let requests = sent(&note, visual);
    assert_eq!(requests.len(), 2);
    let now = text(&note, visual);
    assert_eq!(requests[1].1, 0..now.len());
    answer(&note, visual, vec![mistake(&now, "speling", "spelling")]);
    assert_eq!(underlined(&note, visual), ["speling"]);
}

#[gpui::test]
fn the_switches_act_independently_and_off_sends_nothing(cx: &mut TestAppContext) {
    let (note, visual) = open(cx, settings(false, false));
    assert!(sent(&note, visual).is_empty(), "both Edit switches off");
    note.input.update_in(visual, |input, window, cx| {
        assert!(input.replace_source_range(0..0, "x", window, cx));
    });
    visual.executor().advance_clock(spellcheck::DEBOUNCE * 2);
    visual.run_until_parked();
    assert!(sent(&note, visual).is_empty(), "typing sends nothing");
    let text_now = text(&note, visual);

    // Correct without highlight: no underline, corrections at the caret.
    visual.update(|_, cx| reader_ui_state::set_spellcheck(settings(false, true), cx));
    visual.run_until_parked();
    assert_eq!(sent(&note, visual).len(), 1);
    answer(
        &note,
        visual,
        vec![mistake(&text_now, "speling", "spelling")],
    );
    assert!(underlined(&note, visual).is_empty());
    assert!(offered(&note, visual, "speling").is_some());

    // Highlight without correct: underline, no corrections.
    visual.update(|_, cx| reader_ui_state::set_spellcheck(settings(true, false), cx));
    visual.run_until_parked();
    assert_eq!(sent(&note, visual).len(), 1, "same server: no new request");
    assert_eq!(underlined(&note, visual), ["speling"]);
    assert!(offered(&note, visual, "speling").is_none());

    // The service off: marks and underline go, nothing more is sent.
    let mut off = settings(true, true);
    off.enabled = false;
    visual.update(|_, cx| reader_ui_state::set_spellcheck(off, cx));
    visual.run_until_parked();
    assert!(underlined(&note, visual).is_empty());
    note.input.update_in(visual, |input, window, cx| {
        assert!(input.replace_source_range(0..0, "y", window, cx));
    });
    visual.executor().advance_clock(spellcheck::DEBOUNCE * 2);
    visual.run_until_parked();
    assert_eq!(sent(&note, visual).len(), 1);
}

#[gpui::test]
fn ignore_unmarks_the_word_sends_nothing_and_holds_for_later_checks(cx: &mut TestAppContext) {
    let (note, visual) = open(cx, settings(true, true));
    answer(
        &note,
        visual,
        vec![
            mistake(NOTE, "speling", "spelling"),
            mistake(NOTE, "Intro", "Introduction"),
        ],
    );
    assert_eq!(underlined(&note, visual), ["Intro", "speling"]);
    let offer = offered(&note, visual, "speling").unwrap();
    assert_eq!(
        offer.ignore,
        IgnoreSpellingMatch {
            rule_id: "MORFOLOGIK_RULE_EN_US".into(),
            word: "speling".into(),
        }
    );
    note.reader.update(visual, |reader, cx| {
        reader.ignore_spelling_match(&offer.ignore, cx)
    });
    visual.run_until_parked();
    assert_eq!(underlined(&note, visual), ["Intro"]);
    assert!(offered(&note, visual, "speling").is_none());
    assert_eq!(text(&note, visual), NOTE, "Ignore does not edit");
    assert_eq!(sent(&note, visual).len(), 1, "Ignore sends nothing");
    // A later check of the same text leaves the ignored word out once the
    // service has filtered it; the marks follow what it returns.
    let mut again = Checked {
        matches: vec![mistake(NOTE, "speling", "spelling")],
        ..Checked::default()
    };
    visual
        .update(|_, cx| okilum_shell_kit::spellcheck_service::ignored(cx))
        .retain(&mut again, NOTE);
    assert!(again.matches.is_empty());
}
