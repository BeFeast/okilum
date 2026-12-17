//! Code-preview helpers shared by unit tests still in `reader_code_file` and
//! the moved `tests/reader_code_file::view_tests` harness (#4000, epic #3241).
use super::*;
use gpui_component::Root;
use std::time::Duration;

#[cfg_attr(test, allow(dead_code))]
pub(super) fn fixture<'a>(
    cx: &'a mut TestAppContext,
    name: &str,
    text: &str,
) -> (
    Entity<CodePreview>,
    &'a mut VisualTestContext,
    tempfile::TempDir,
) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join(name);
    std::fs::write(&path, text).unwrap();
    cx.update(|cx| {
        crate::test_init(cx);
        crate::bind_keys(cx);
    });
    let mut preview = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| CodePreview::new(temp.path().into(), name.into(), path, window, cx));
        preview = Some(view.clone());
        Root::new(cx.new(|_| Surface(view)), window, cx)
    });
    visual.simulate_resize(size(px(1100.), px(700.)));
    visual.run_until_parked();
    (preview.unwrap(), visual, temp)
}

pub(super) fn settle(visual: &mut VisualTestContext) {
    for _ in 0..3 {
        visual.run_until_parked();
        visual.executor().advance_clock(Duration::from_millis(70));
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    visual.run_until_parked();
}
