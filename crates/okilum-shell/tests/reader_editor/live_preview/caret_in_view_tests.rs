//! #4276: whatever moves the caret in Live Preview, the caret is on screen
//! once the frames that asks for are drawn, with no other event. A note
//! scrolled by hand stays where it was put.
use super::tests::viewport;
use super::typing_cost_tests::{open_note, Note};
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::input::clipboard::{
    ClipboardReadError, ClipboardReadRequest, ExactClipboardProvider,
};
use okilum_core::open_diagnostics::capture;
use std::sync::Arc;
use std::time::Duration;

#[cfg(target_os = "macos")]
mod keys {
    pub const UNDO: &str = "cmd-z";
    pub const REDO: &str = "cmd-shift-z";
    pub const PASTE: &str = "cmd-v";
    pub const BOLD: &str = "cmd-b";
    pub const NOTE_END: &str = "cmd-down";
    pub const NOTE_START: &str = "cmd-up";
}
#[cfg(not(target_os = "macos"))]
mod keys {
    pub const UNDO: &str = "ctrl-z";
    pub const REDO: &str = "ctrl-y";
    pub const PASTE: &str = "ctrl-v";
    pub const BOLD: &str = "ctrl-b";
    pub const NOTE_END: &str = "ctrl-end";
    pub const NOTE_START: &str = "ctrl-home";
}

/// One line of each kind, for the middle of a note; every kind ends with `here`.
const KINDS: [(&str, &str); 7] = [
    ("paragraph", "words here"),
    ("list", "- item here"),
    ("numbered list", "1. item here"),
    ("task", "- [ ] task here"),
    ("quote", "> words here"),
    ("code", "```rust\nfn a() {\n    here"),
    ("nested list", "- item\n  - item here"),
];

/// `kind` between two parts that are each higher than the view.
fn note_with(kind: &str) -> String {
    let lines = |name: &str| -> String { (0..25).map(|n| format!("{name} {n}\n\n")).collect() };
    let close = if kind.starts_with("```") {
        "\n}\n```"
    } else {
        ""
    };
    format!("{}{kind}{close}\n\n{}", lines("before"), lines("after"))
}

/// Frames the editor drew in `f`.
fn frames(f: impl FnOnce()) -> u64 {
    let ((), report) = capture(f);
    let drawn = report.phases.get("live_prepaint");
    drawn.map_or(0, |phase| phase.calls)
}

impl Note<'_> {
    fn viewport(&self) -> Bounds<Pixels> {
        viewport::input_bounds(&self.reader, self.visual)
    }

    fn offset(&self) -> Pixels {
        viewport::scroll_offset(&self.reader, self.visual).y
    }

    fn caret_row(&self) -> Option<Bounds<Pixels>> {
        let at = self.reader.read_with(self.visual, |reader, cx| {
            reader.editing_input().read(cx).cursor()
        });
        viewport::range_to_bounds(&self.reader, self.visual, &(at..at))
    }

    /// Whether the caret's whole row was in view in the last frame.
    fn shows_caret(&self) -> bool {
        let view = self.viewport();
        self.caret_row()
            .is_some_and(|row| row.top() >= view.top() && row.bottom() <= view.bottom())
    }

    fn scroll_to(&mut self, y: Pixels) {
        viewport::set_scroll_offset(&self.reader, self.visual, point(px(0.), y));
        for _ in 0..2 {
            self.visual.run_until_parked();
        }
    }

    /// The caret after `here`, on the last row of the view.
    fn caret_on_last_row(&mut self) {
        let at = self.text().find("here").unwrap() + "here".len();
        self.place_caret(at);
        let line = self.text()[..at].matches('\n').count();
        for _ in 0..4 {
            viewport::scroll_line_to_top(&self.reader, self.visual, line - 3);
            self.visual.run_until_parked();
            self.visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
        self.visual.run_until_parked();
        let row = self.caret_row().expect("the caret's row near the top");
        let view = self.viewport();
        self.scroll_to(self.offset() + view.bottom() - px(2.) - row.bottom());
        assert!(self.shows_caret(), "control: on the last row");
        assert!(self.caret_row().unwrap().bottom() > view.bottom() - px(4.));
    }

    fn focus(&mut self) {
        let host = self
            .reader
            .read_with(self.visual, |reader, _| reader.editing_live_host());
        self.visual.update(|window, cx| {
            let focus = host.read(cx).focus_handle(cx);
            focus.focus(window, cx);
        });
        self.visual.run_until_parked();
    }

    fn key(&mut self, key: &str) {
        self.visual.simulate_keystrokes(key);
        self.visual.run_until_parked();
    }

    fn state(&self) -> (String, ::std::ops::Range<usize>) {
        let selection = self.reader.read_with(self.visual, |reader, cx| {
            reader.editing_input().read(cx).selected_range()
        });
        (self.text(), selection)
    }

    /// Undoes what one key did, so that the note serves for the next key.
    fn restore(&mut self, text: &str) {
        for _ in 0..4 {
            if self.text() != text {
                self.key(keys::UNDO);
            }
        }
        assert_eq!(self.text(), text, "control: undone");
    }

    /// An open window is drawn on with every other one.
    fn close(self) {
        self.visual.update(|window, _| window.remove_window());
        self.visual.run_until_parked();
    }

    /// `what`, if the caret is out of view or the editor goes on drawing.
    fn fault(&mut self, what: String) -> Option<String> {
        let shown = self.shows_caret();
        let idle = frames(|| self.visual.run_until_parked());
        (!shown || idle > 0).then(|| {
            let (row, view) = (self.caret_row(), self.viewport());
            format!("{what}: {row:?} in {view:?}, {idle} idle frames")
        })
    }
}

/// Enter at the end of the last row in view, in every kind of line.
#[gpui::test]
fn enter_on_the_last_row_shows_the_new_line(cx: &mut TestAppContext) {
    let mut faults = Vec::new();
    for (name, kind) in KINDS {
        let mut note = open_note(&note_with(kind), true, cx);
        note.focus();
        note.caret_on_last_row();
        for press in 0..2 {
            let (length, words) = (note.text().len(), "go");
            note.key("enter");
            assert!(note.text().len() > length, "control: {name}");
            faults.extend(note.fault(format!("{name}, Enter {press}")));
            note.visual.simulate_input(words);
            note.visual.run_until_parked();
            faults.extend(note.fault(format!("{name}, words {press}")));
        }
        note.close();
    }
    assert_eq!(faults, Vec::<String>::new());
}

/// The frame of a key may come while the caret blinks out.
#[gpui::test]
fn a_caret_that_blinks_out_is_followed(cx: &mut TestAppContext) {
    let mut faults = Vec::new();
    for kind in ["words here", "- item here"] {
        let text = note_with(kind);
        let mut note = open_note(&text, true, cx);
        note.focus();
        for key in ["x", "enter", "backspace", keys::UNDO] {
            for phase in ["shown", "blinked out"] {
                note.caret_on_last_row();
                note.key("x");
                note.scroll_to(px(0.));
                // A move starts the blink with the caret shown.
                note.key("left");
                note.key("right");
                note.scroll_to(px(0.));
                assert!(!note.shows_caret(), "control: scrolled away");
                if phase == "blinked out" {
                    let half = Duration::from_millis(500);
                    note.visual.executor().advance_clock(half);
                    note.visual.run_until_parked();
                }
                note.key(key);
                faults.extend(note.fault(format!("{kind}, {key}, {phase}")));
                note.restore(&text);
            }
        }
        note.close();
    }
    assert_eq!(faults, Vec::<String>::new());
}

#[gpui::test]
fn moves_and_wrapping_text_on_the_last_row_are_shown(cx: &mut TestAppContext) {
    let mut faults = Vec::new();
    let mut note = open_note(
        &note_with(&format!("{}here", "words ".repeat(12))),
        true,
        cx,
    );
    note.focus();
    for key in [
        "down",
        "shift-down",
        "pagedown",
        keys::NOTE_END,
        keys::NOTE_START,
    ] {
        note.caret_on_last_row();
        note.key(key);
        faults.extend(note.fault(key.into()));
    }
    note.caret_on_last_row();
    let top = |note: &Note| note.caret_row().map(|row| row.top() - note.offset());
    let first_row = top(&note);
    for _ in 0..15 {
        note.visual.simulate_input(" typed");
        note.visual.run_until_parked();
        faults.extend(note.fault("typing over the row's end".into()));
    }
    assert!(top(&note) > first_row, "control: the line wraps");
    assert_eq!(faults, Vec::<String>::new());
}

/// The clipboard's text, now or after a while as on Linux and macOS.
struct Clipboard(bool);

impl ExactClipboardProvider for Clipboard {
    fn read_text_now(&self, _: &App) -> Option<Result<Option<String>, ClipboardReadError>> {
        self.0.then(|| Ok(Some(pasted())))
    }
    fn read_text(
        &self,
        _: ClipboardReadRequest,
        cx: &App,
    ) -> Task<Result<Option<String>, ClipboardReadError>> {
        let executor = cx.background_executor().clone();
        cx.background_executor().spawn(async move {
            executor.timer(Duration::from_millis(40)).await;
            Ok(Some(pasted()))
        })
    }
}

fn pasted() -> String {
    "\n\npasted".repeat(40)
}

/// Every key that edits or moves, with the caret scrolled out of view by hand.
#[gpui::test]
fn a_key_brings_back_a_caret_scrolled_out_of_view(cx: &mut TestAppContext) {
    let mut worked = ::std::collections::BTreeSet::new();
    let mut faults = Vec::new();
    for (n, (name, kind)) in KINDS.into_iter().enumerate() {
        let text = note_with(kind);
        let mut note = open_note(&text, true, cx);
        note.focus();
        for key in [
            "x",
            "enter",
            "tab",
            "shift-tab",
            "left",
            "right",
            "backspace",
            keys::BOLD,
            keys::UNDO,
            keys::REDO,
        ] {
            // Above and below the caret in turn.
            let away = [px(0.), px(-100_000.)][n % 2];
            note.caret_on_last_row();
            // Something to undo and to redo.
            if key == keys::UNDO || key == keys::REDO {
                note.key("x");
            }
            if key == keys::REDO {
                note.key(keys::UNDO);
            }
            note.scroll_to(away);
            assert!(!note.shows_caret(), "control: scrolled away");
            let before = note.state();
            note.key(key);
            // A key that does nothing here, as Shift+Tab without an
            // indent, leaves the view alone.
            if note.state() != before {
                worked.insert(key);
                faults.extend(note.fault(format!("{name}, {key} from {away:?}")));
            }
            note.restore(&text);
        }
        note.close();
    }
    assert_eq!(worked.len(), 10, "control: each key works somewhere");
    assert_eq!(faults, Vec::<String>::new());
}

#[gpui::test]
fn pasted_text_is_shown_when_it_arrives(cx: &mut TestAppContext) {
    for now in [true, false] {
        let mut note = open_note(&note_with("words here"), true, cx);
        note.focus();
        let input = note
            .reader
            .read_with(note.visual, |reader, _| reader.editing_input());
        input.update(note.visual, |input, cx| {
            input.set_exact_clipboard_provider(Some(Arc::new(Clipboard(now))), cx)
        });
        note.caret_on_last_row();
        let length = note.text().len();
        note.key(keys::PASTE);
        note.visual
            .executor()
            .advance_clock(Duration::from_millis(60));
        note.visual.run_until_parked();
        assert!(note.text().len() > length + 300, "control: pasted");
        assert_eq!(note.fault(format!("pasted, now: {now}")), None);
    }
}

/// Nothing but the caret's own moves takes the view back from a wheel.
#[gpui::test]
fn a_view_scrolled_by_hand_stays(cx: &mut TestAppContext) {
    let mut note = open_note(&note_with("- item here"), true, cx);
    note.focus();
    note.caret_on_last_row();
    note.key("enter");
    note.visual.simulate_input("words");
    note.visual.run_until_parked();
    let center = note.viewport().center();
    for lines in [30., -80.] {
        note.visual.simulate_event(ScrollEvent {
            position: center,
            delta: ScrollDelta::Pixels(point(px(0.), px(lines * 20.))),
            ..Default::default()
        });
        note.visual.run_until_parked();
        let put = note.offset();
        assert!(!note.shows_caret(), "control: scrolled away");
        // The caret blinks, the note is saved and classified again.
        for _ in 0..8 {
            note.visual
                .executor()
                .advance_clock(Duration::from_millis(500));
            note.visual.run_until_parked();
            assert_eq!(note.offset(), put, "the view stays");
        }
        let idle = frames(|| note.visual.run_until_parked());
        assert_eq!(idle, 0, "nothing moved");
    }
}

impl Note<'_> {
    fn show_live(&mut self, live: bool) {
        self.reader.update_in(self.visual, |reader, window| {
            reader.set_live_preview(live, window)
        });
        for _ in 0..3 {
            self.visual.run_until_parked();
            self.visual.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
            });
        }
        self.visual.run_until_parked();
    }
}

/// An edit made in Source is no reason for Live Preview to open at the caret.
#[gpui::test]
fn a_paste_in_source_does_not_move_live_preview(cx: &mut TestAppContext) {
    for now in [true, false] {
        let mut note = open_note(&note_with("words here"), true, cx);
        note.focus();
        let input = note
            .reader
            .read_with(note.visual, |reader, _| reader.editing_input());
        input.update(note.visual, |input, cx| {
            input.set_exact_clipboard_provider(Some(Arc::new(Clipboard(now))), cx)
        });
        note.caret_on_last_row();
        note.scroll_to(px(-200.));
        assert!(!note.shows_caret(), "control: away from the caret");
        note.show_live(false);
        let length = note.text().len();
        note.key(keys::PASTE);
        note.visual
            .executor()
            .advance_clock(Duration::from_millis(60));
        note.visual.run_until_parked();
        assert!(note.text().len() > length + 300, "control: pasted");
        note.scroll_to(px(-400.));
        note.show_live(true);
        assert_eq!(note.offset(), px(-200.), "pasted, now: {now}");
        assert!(!note.shows_caret());
        note.close();
    }
}

/// A caret asked for right before the host was hidden is not shown later.
#[gpui::test]
fn live_preview_opens_again_where_it_was(cx: &mut TestAppContext) {
    for find in [false, true] {
        let mut note = open_note(&note_with("words here"), true, cx);
        note.focus();
        note.caret_on_last_row();
        note.scroll_to(px(-200.));
        let (input, host) = note.reader.read_with(note.visual, |reader, _| {
            (reader.editing_input(), reader.editing_live_host())
        });
        note.reader.update_in(note.visual, |reader, window| {
            host.update(reader.cx(), |host, cx| host.reveal_caret(cx));
            if find {
                reader.open_source_find();
            } else {
                reader.set_live_preview(false, window);
            }
        });
        note.visual.run_until_parked();
        let live = |note: &Note| {
            note.reader
                .read_with(note.visual, |reader, _| reader.live_preview_enabled())
        };
        assert!(!live(&note), "control: Source is shown, find: {find}");
        if find {
            input.update(note.visual, |input, cx| input.close_search(cx));
            note.visual.run_until_parked();
        }
        note.show_live(true);
        assert!(live(&note));
        assert_eq!(note.offset(), px(-200.), "find: {find}");
        note.close();
    }
}

/// Toggle task shows the task it changed and leaves the view alone elsewhere.
#[gpui::test]
fn toggle_task_moves_the_view_only_with_a_task(cx: &mut TestAppContext) {
    for (kind, task) in [("words here", false), ("- [ ] task here", true)] {
        let mut note = open_note(&note_with(kind), true, cx);
        note.focus();
        note.caret_on_last_row();
        note.scroll_to(px(-200.));
        assert!(!note.shows_caret(), "control: scrolled away");
        let before = note.text();
        note.key("secondary-l");
        assert_eq!(note.text() != before, task, "control: {kind}");
        assert_eq!(note.shows_caret(), task, "{kind}");
        assert_eq!(note.offset() == px(-200.), !task, "{kind}");
        note.close();
    }
}
