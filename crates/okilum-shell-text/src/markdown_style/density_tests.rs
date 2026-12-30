//! #4343: every density has its documented space around headings.
use super::*;
use ::core::prelude::v1::test;
use gpui::{TestAppContext, VisualTestContext};
use ReadingDensity::{Comfortable, Compact, Spacious};

struct Document(Entity<TextViewState>);

impl Render for Document {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let style = with_reading_density(reader_text_style(cx.theme()), cx);
        div()
            .size_full()
            .child(TextView::new(&self.0).style(style).scrollable(true))
    }
}

/// The heights of the H1, H2 and H3 with the space around them, in rem.
fn headings(density: ReadingDensity, cx: &mut TestAppContext) -> [f32; 3] {
    let temp = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        crate::test_init(cx);
        reader_ui_state::install(temp.path(), cx);
        reader_ui_state::set_reading_density(density, cx);
        assert_eq!(reader_ui_state::reading_density(cx), density, "control");
    });
    let source = "# One\n\nText.\n\n## Two\n\nText.\n\n### Three\n\nText.\n";
    let mut text = None;
    let (_, visual): (_, &mut VisualTestContext) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| TextViewState::markdown(source, cx));
        text = Some(state.clone());
        let document = cx.new(|_| Document(state));
        Root::new(document, window, cx)
    });
    visual.simulate_resize(size(px(800.), px(1200.)));
    visual.run_until_parked();
    let rem = visual.update(|window, _| window.rem_size());
    text.unwrap().read_with(visual, |text, _| {
        [0, 2, 4].map(|item| {
            let bounds = text.list_state().bounds_for_item(item);
            bounds.expect("the heading is laid out").size.height / rem
        })
    })
}

#[gpui::test]
fn headings_have_the_documented_space(cx: &mut TestAppContext) {
    let compact = headings(Compact, cx);
    // More than Compact, whose headings have 0 rem above and 0.30 rem below.
    for (density, above, below) in [(Comfortable, 0.65, 0.50), (Spacious, 0.90, 0.65)] {
        let other = headings(density, cx);
        let below = below - 0.30;
        for (level, more) in [below, above + below, above + below]
            .into_iter()
            .enumerate()
        {
            let measured = other[level] - compact[level];
            assert!(
                (measured - more).abs() < 0.04,
                "{density:?} H{}: {measured} rem more than Compact, expected {more}",
                level + 1
            );
        }
    }
}
