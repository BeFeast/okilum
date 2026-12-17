//! Header Find in the code file viewer: typing renders no header slots and
//! notifies no side panel, and Find keeps the header controls in place.
use super::support::settle;
use crate::file_viewer::{fixture_with_files, measured_bounds};
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell::reader_file_viewer_fixture::{self as harness, CachedPanels};
use okilum_shell_kit::reader_ui_state;
use okilum_shell_viewers::reader_code_file::View;

#[gpui::test]
fn code2810_header_typing_renders_zero_slots_and_notifies_zero_panels(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let _cached = CachedPanels::on();
    let (reader, v, _temp) = fixture_with_files(
        cx,
        "guard.json",
        &[(
            "guard.json",
            "{\"a\":{\"value\":\"target\"},\"b\":\"TARGET\"}",
        )],
    );
    settle(v);
    let code = reader.read_with(v, |r| r.code().unwrap());
    let counts = std::rc::Rc::new(std::cell::Cell::new([0; 2]));
    let _watch = reader.observe_side_panels(v, {
        let counts = counts.clone();
        move |i| {
            let mut c = counts.get();
            c[i] += 1;
            counts.set(c);
        }
    });
    for view in [View::Tree, View::Formatted, View::Raw] {
        code.update_in(v, |s, w, cx| {
            reader_ui_state::remember_find_case_sensitive(false, cx);
            s.set_view(view, w, cx);
            s.open_find(w, cx);
        });
        settle(v);
        let target = reader.read_with(v, |r| r.viewer_chrome().find.unwrap());
        v.update(|w, cx| target.set_query("", w, cx));
        settle(v);
        v.simulate_keystrokes("home");
        settle(v);
        v.update(|w, cx| {
            assert!(
                target.input.focus_handle(cx).is_focused(w),
                "{view:?}: field focused before typing"
            )
        });
        let before = harness::header_renders(reader.entity_id());
        let cached_header = reader.read_with(v, |r| r.viewer_header().unwrap());
        assert!(before > 0);
        counts.set([0, 0]);
        for ch in "target".chars() {
            v.simulate_input(&ch.to_string());
            v.run_until_parked();
            v.executor()
                .advance_clock(std::time::Duration::from_millis(70));
            settle(v);
            v.update(|w, cx| {
                assert!(
                    target.input.focus_handle(cx).is_focused(w),
                    "{view:?}: Find keeps focus through worker completion"
                )
            });
            let current_header = reader.read_with(v, |r| r.viewer_header().unwrap());
            assert_eq!(
                current_header, cached_header,
                "{view:?}: typing does not change HeaderKey"
            );
            assert_eq!(
                harness::header_renders(reader.entity_id()),
                before,
                "{view:?}: no slot renders on Find typing"
            );
            assert_eq!(counts.get(), [0, 0]);
        }
        code.read_with(v, |s, cx| {
            let t = s.find_target(code.clone(), cx);
            assert_eq!(
                t.count.unwrap().as_ref(),
                "1 of 2",
                "positive control: actual query completed"
            );
        });
        let target = code.read_with(v, |s, cx| s.find_target(code.clone(), cx));
        v.update(|w, cx| (target.match_case.unwrap().1)(w, cx));
        v.run_until_parked();
        v.executor()
            .advance_clock(std::time::Duration::from_millis(70));
        settle(v);
        assert_eq!(
            harness::header_renders(reader.entity_id()),
            before,
            "case click does not render slots"
        );
        assert_eq!(counts.get(), [0, 0]);
        code.read_with(v, |s, cx| {
            assert_eq!(
                s.find_target(code.clone(), cx).count.unwrap().as_ref(),
                "1 of 1"
            )
        });
    }
}

#[gpui::test]
fn code2810_header_find_keeps_switch_buttons_content_and_navigation_bounds(
    cx: &mut TestAppContext,
) {
    let source = format!(
        "{{\"components\":{{\"description\":\"{}\"}},\"paths\":{{}}}}",
        "x".repeat(100_000)
    );
    let (reader, v, _temp) = fixture_with_files(cx, "file.json", &[("file.json", &source)]);
    for width in [1440., 700., 600.] {
        v.simulate_resize(size(px(width), px(800.)));
        settle(v);
        let header = measured_bounds(v, "document-header").unwrap();
        let ids = [
            "code-view-tree",
            "code-view-formatted",
            "code-view-raw",
            "document-more",
            "reader-code-file",
        ];
        let before = ids.map(|id| {
            v.debug_bounds(id)
                .unwrap_or_else(|| panic!("required {id}"))
        });
        reader.update(v, |r| r.open_find());
        settle(v);
        let field = measured_bounds(v, "viewer-find-field").unwrap();
        assert!(field.left() >= header.left() && field.right() <= header.right());
        for (id, before) in ids.into_iter().zip(before) {
            assert_eq!(
                v.debug_bounds(id).unwrap(),
                before,
                "{id} moves on Find focus at {width}"
            );
        }
        for id in ["reader-history-back", "reader-history-forward"] {
            let nav = v.debug_bounds(id).expect("navigation remains mounted");
            assert!(
                nav.right() <= field.left() || nav.left() >= field.right(),
                "Find covers navigation at {width}"
            );
        }
        v.simulate_keystrokes("escape");
        settle(v);
    }
}
