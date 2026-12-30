//! Lightweight confirmation dialog before inserting a reminder line (#724).
use super::*;
use std::rc::Rc;

pub(super) fn open(
    request: selection::Request,
    reader: &mut Reader,
    window: &mut Window,
    cx: &mut Context<Reader>,
) {
    if !request.preflight(reader, window, cx) {
        return;
    }
    let (sentence, heading) = request.default_sentence_and_heading(reader);
    let initial_date = request.date().to_string();
    let document = request.document().to_owned();
    let destination = request.destination().to_owned();
    let weak_reader = cx.weak_entity();
    okilum_shell_text::reader_reminder_confirm::open_dialog(
        initial_date,
        document,
        destination,
        sentence,
        heading,
        today,
        Rc::new(move |line, date, window, cx| {
            let _ = weak_reader.update(cx, |reader, cx| {
                request.apply_line(reader, line, date, window, cx);
            });
        }),
        window,
        cx,
    );
}
