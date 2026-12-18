use gpui::*;
use okilum_shell_editor::live_preview_host::LivePreviewHost;

/// Where the editor drew, read right after a draw.
pub struct Frame {
    pub view: Bounds<Pixels>,
    pub caret: Option<Bounds<Pixels>>,
    pub reference: Option<Pixels>,
    pub line: Pixels,
}

/// Draw one frame, as a slow machine would between a key and the next task.
/// Kit 1.0 (#4007): the Live Preview host paints the projection, so it is
/// the editor measured here.
pub fn draw(
    host: &Entity<LivePreviewHost>,
    reference: usize,
    visual: &mut VisualTestContext,
) -> Frame {
    visual.update(|window, cx| window.draw(cx).clear(cx));
    host.read_with(visual, |host, cx| {
        let cursor = host.input().read(cx).cursor();
        Frame {
            view: host.input_bounds(),
            caret: host.range_to_bounds(&(cursor..cursor)),
            reference: host
                .range_to_bounds(&(reference..reference))
                .map(|bounds| bounds.top()),
            line: host.cursor_layout(cx).expect("a painted caret").1,
        }
    })
}

/// The row at `reference`, above the edit, stays where it was or moves up
/// one row as the view follows the caret; the caret moves down at most one
/// row and stays inside the view.
pub fn assert_held(before: &Frame, after: &Frame, what: &str) {
    let near = |a: Pixels, b: Pixels| (f32::from(a) - f32::from(b)).abs() < 0.5;
    let line = after.line;
    let (Some(old), Some(new)) = (before.reference, after.reference) else {
        panic!("{what}: the row above the edit left the view");
    };
    let moved = new - old;
    assert!(
        near(moved, px(0.)) || near(moved, -line),
        "{what}: the rows above the edit moved by {moved:?} (one row is {line:?})"
    );
    let caret = after
        .caret
        .unwrap_or_else(|| panic!("{what}: the caret left the view"));
    assert!(
        caret.top() >= after.view.top() - px(0.5)
            && caret.bottom() <= after.view.bottom() + px(0.5),
        "{what}: the caret {caret:?} is outside the view {:?}",
        after.view
    );
    if let Some(old) = before.caret {
        let down = caret.top() - old.top();
        assert!(
            near(down, px(0.)) || near(down, line),
            "{what}: the caret moved by {down:?} (one row is {line:?})"
        );
    }
}
