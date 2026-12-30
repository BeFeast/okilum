use super::support::settle;
use crate::file_viewer::fixture_with_files;
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell_editor::editor_ext::EditorSourceExt as _;
use okilum_shell_viewers::reader_code_file::View;
use std::sync::atomic::Ordering;

#[gpui::test]
fn code2810_edit_entry_cancels_tree_find_before_debounce(cx: &mut TestAppContext) {
    let (reader, visual, temp) = fixture_with_files(
        cx,
        "data.json",
        &[("data.json", r#"{"value":"needle other needle"}"#)],
    );
    let code = reader.read_with(visual, |r| r.code().unwrap());
    code.update_in(visual, |s, w, cx| s.set_view(View::Tree, w, cx));
    let target = code.read_with(visual, |s, cx| s.find_target(code.clone(), cx));
    visual.update(|w, cx| target.set_query("other", w, cx));
    settle(visual);
    let before = code.read_with(visual, |s, _| {
        assert_eq!(
            s.matches.len(),
            1,
            "positive control: real search installed"
        );
        (
            s.search_scans_started.load(Ordering::SeqCst),
            s.search_installs,
        )
    });
    visual.update(|w, cx| target.set_query("needle", w, cx));
    visual.run_until_parked();
    code.read_with(visual, |s, _| {
        assert!(s.searching && s.search_task.is_some())
    });
    reader.update(visual, |r| r.toggle_source());
    settle(visual);
    assert!(
        reader.read_with(visual, |r| r.editing_input().is_some()),
        "real Edit entry completed"
    );
    code.read_with(visual, |s, _| {
        assert!(!s.read_active);
        assert_eq!(
            s.search_scans_started.load(Ordering::SeqCst),
            before.0,
            "Edit before debounce must start zero scans"
        );
        assert_eq!(
            s.search_installs, before.1,
            "suspended preview installs zero results"
        );
        assert!(!s.searching);
        assert!(s.search_task.is_none());
        assert!(s.matches.is_empty());
    });
    // The real retained-preview exit must restart the pending query in Read.
    reader.update(visual, |r| {
        let input = r.editing_input().unwrap();
        let (w, cx) = r.window_and_app();
        input.update(cx, |input, cx| input.replace_source_range(0..0, " ", w, cx));
        std::fs::write(
            temp.path().join("vault/data.json"),
            r#"{"incoming":"needle other needle"}"#,
        )
        .unwrap();
        assert!(!r.save_source(), "real conflict enables draft parking");
    });
    settle(visual);
    let park = visual
        .debug_bounds("source-park")
        .expect("real draft-park button")
        .center();
    visual.simulate_click(park, Modifiers::default());
    settle(visual);
    reader.read_with(visual, |r| {
        assert!(
            r.editing_input().is_none(),
            "draft park did not exit Edit: notice={:?}, bounds={park:?}",
            r.link_notice()
        );
    });
    code.read_with(visual, |s, _| {
        assert!(s.read_active);
        assert_eq!(s.search_scans_started.load(Ordering::SeqCst), before.0 + 1);
        assert_eq!(s.search_installs, before.1 + 1);
        assert_eq!(
            s.matches.len(),
            2,
            "Read resumes the retained pending query"
        );
    });
    // A completed search, unlike a pending one, must retain its current hit.
    code.update_in(visual, |s, w, cx| s.step_match(1, w, cx));
    reader.update(visual, |r| {
        r.toggle_source();
        let input = r.editing_input().unwrap();
        let (w, cx) = r.window_and_app();
        input.update(cx, |input, cx| input.replace_source_range(0..0, " ", w, cx));
        std::fs::write(
            temp.path().join("vault/data.json"),
            r#"{"later":"needle other needle"}"#,
        )
        .unwrap();
        assert!(!r.save_source());
    });
    settle(visual);
    let park = visual.debug_bounds("source-park").unwrap().center();
    visual.simulate_click(park, Modifiers::default());
    settle(visual);
    code.read_with(visual, |s, _| {
        assert_eq!(
            s.search_scans_started.load(Ordering::SeqCst),
            before.0 + 1,
            "completed query is not rescanned on retained Read exit"
        );
        assert_eq!(s.match_index, 1, "completed Find keeps its current hit");
    });
}
