//! Integration coverage for Find in a mounted Reader.
use super::view_tests::settle;
use super::*;
use std::sync::atomic::Ordering;

#[gpui::test]
fn code2810_edit_entry_cancels_tree_find_before_debounce(cx: &mut TestAppContext) {
    let (reader, visual, temp) = crate::reader_viewer_chrome::tests::fixture_with_files(
        cx,
        "data.json",
        &[("data.json", r#"{"value":"needle other needle"}"#)],
    );
    let code = reader.read_with(visual, |r, _| {
        r.pane.file_preview.as_ref().unwrap().code.clone().unwrap()
    });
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
    reader.update_in(visual, |r, w, cx| r.toggle_source(w, cx));
    settle(visual);
    assert!(
        reader.read_with(visual, |r, _| r.pane.editing.is_some()),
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
    reader.update_in(visual, |r, w, cx| {
        let input = r.pane.editing.as_ref().unwrap().input().clone();
        input.update(cx, |input, cx| input.replace_source_range(0..0, " ", w, cx));
        std::fs::write(
            temp.path().join("vault/data.json"),
            r#"{"incoming":"needle other needle"}"#,
        )
        .unwrap();
        assert!(!r.save_source(cx), "real conflict enables draft parking");
    });
    settle(visual);
    let park = visual
        .debug_bounds("source-park")
        .expect("real draft-park button")
        .center();
    visual.simulate_click(park, Modifiers::default());
    settle(visual);
    reader.read_with(visual, |r, _| {
        assert!(
            r.pane.editing.is_none(),
            "draft park did not exit Edit: notice={:?}, bounds={park:?}",
            r.link_notice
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
    reader.update_in(visual, |r, w, cx| {
        r.toggle_source(w, cx);
        let input = r.pane.editing.as_ref().unwrap().input().clone();
        input.update(cx, |input, cx| input.replace_source_range(0..0, " ", w, cx));
        std::fs::write(
            temp.path().join("vault/data.json"),
            r#"{"later":"needle other needle"}"#,
        )
        .unwrap();
        assert!(!r.save_source(cx));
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
