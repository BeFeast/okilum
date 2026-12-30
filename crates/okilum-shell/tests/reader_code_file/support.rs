//! Helpers shared by the code file viewer tests, as in the app's
//! `reader_code_file::view_tests`.
use gpui::*;
use gpui_component::Root;
use okilum_shell::reader_file_viewer_fixture as harness;
use okilum_shell_viewers::reader_code_file::{CodePreview, Surface};

/// A code preview hosted alone in a window, without a Reader.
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
    cx.update(harness::test_init);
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
        visual
            .executor()
            .advance_clock(std::time::Duration::from_millis(70));
        visual.update(|window, cx| window.draw(cx).clear(cx));
    }
    visual.run_until_parked();
}
