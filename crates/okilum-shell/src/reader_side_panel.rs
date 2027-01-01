//! The side panels as cached views (#1290): the Notes tree and «On this page»
//! are reused unchanged on every scroll frame instead of being rebuilt, laid
//! out and painted again (about half of a frame's cost on the 24k-line note).
//!
//! A cached gpui view is redrawn only when its own entity is notified, so a
//! panel observes the Reader: every Reader `cx.notify()` redraws it, as every
//! frame did before. Scrolling the note does not notify the Reader; what the
//! panels show of the scroll position, the current section in the outline, is
//! checked on each Reader render and redraws the right panel, in the frame
//! after, when it changes.
use super::*;
use okilum_shell_kit::reader_side_panel::{
    apply_content_status, panel_body, panel_wrapper, should_clear_file_outline,
    should_hold_outline_section, update_outline_section, HarWatchState, PanelBody, PanelSide,
    PanelWrapper,
};

pub(super) use okilum_shell_kit::reader_side_panel::cache_panels;
#[cfg(any(test, feature = "reader-test-support"))]
pub(crate) use okilum_shell_kit::reader_side_panel::set_cache_in_tests;

pub(crate) struct SidePanel {
    reader: WeakEntity<Reader>,
    side: PanelSide,
    _reader: Subscription,
    pub(super) file_outline: Option<Entity<reader_right_panel::file_outline::View>>,
    _outline: Option<Subscription>,
    /// The open HAR view, observed by the right panel for its Overview
    /// (#2932), and what the panel last showed of it: the panel redraws only
    /// when that changes, not on every list scroll or Find keystroke.
    _har: Option<Subscription>,
    har_watch: HarWatchState<EntityId, reader_har::overview::Key>,
}

impl SidePanel {
    /// Both panels, made with the Reader and outside any draw: a view first
    /// created during a draw is not tracked by the window from the next frame
    /// on (it was already "accessed" before its first render), so a notify
    /// could never redraw it and the panel would stay frozen.
    pub(crate) fn pair(cx: &mut Context<Reader>) -> [Option<Entity<Self>>; 2] {
        let reader = cx.entity();
        PanelSide::PAIR.map(|side| Some(cx.new(|cx| Self::new(&reader, side, cx))))
    }

    fn new(reader: &Entity<Reader>, side: PanelSide, cx: &mut Context<Self>) -> Self {
        let file_outline = side
            .is_right()
            .then(|| cx.new(|_| reader_right_panel::file_outline::View::default()));
        let outline_observer = file_outline
            .as_ref()
            .map(|outline| cx.observe(outline, |_, _, cx| cx.notify()));
        Self {
            reader: reader.downgrade(),
            side,
            _reader: cx.observe(reader, |this, reader, cx| {
                let clear = should_clear_file_outline(
                    reader.read(cx).pane.file_preview.is_some(),
                    reader.read(cx).panels.backlinks,
                );
                if clear {
                    if let Some(outline) = &this.file_outline {
                        outline.update(cx, |outline, cx| outline.clear(cx));
                    }
                }
                if this.side.is_right() {
                    this.watch_har(&reader, cx);
                }
                cx.notify();
            }),
            file_outline,
            _outline: outline_observer,
            _har: None,
            har_watch: HarWatchState::default(),
        }
    }

    /// Follows the open file's HAR view, if any (#2932).
    fn watch_har(&mut self, reader: &Entity<Reader>, cx: &mut Context<Self>) {
        let har = reader
            .read(cx)
            .pane
            .file_preview
            .as_ref()
            .and_then(|preview| preview.har.clone());
        if !self
            .har_watch
            .sync_target(har.as_ref().map(Entity::entity_id))
        {
            return;
        }
        self._har = har.map(|har| {
            cx.observe(&har, |this, har, cx| {
                let key = reader_har::overview::key(har.read(cx), cx);
                if this.har_watch.observe_key(key) {
                    cx.notify();
                }
            })
        });
    }
}

#[cfg(test)]
thread_local! {
    /// Renders of the [left, right] panel, for the tests.
    static RENDERS: std::cell::Cell<[usize; 2]> = const { std::cell::Cell::new([0; 2]) };
}

impl Render for SidePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let side = self.side;
        let file_outline = self.file_outline.clone();
        #[cfg(test)]
        RENDERS.with(|renders| {
            let mut counts = renders.get();
            counts[side.index()] += 1;
            renders.set(counts);
        });
        let body = self
            .reader
            .update(cx, |reader, cx| {
                match panel_body(
                    side,
                    reader.pane.file_preview.is_some(),
                    file_outline.is_some(),
                    reader.visible_right_dock_panel(),
                ) {
                    PanelBody::Sidebar => reader.render_sidebar(window, cx),
                    PanelBody::FileOutline => {
                        let outline = file_outline.expect("file outline checked by panel_body");
                        reader_right_panel::render_file(reader, outline, cx)
                    }
                    PanelBody::RightPanel => {
                        if let Some(outline) = &self.file_outline {
                            reader_right_panel::file_outline::bind(outline, reader, cx);
                        }
                        reader.render_right_panel(cx)
                    }
                }
            })
            .unwrap_or_else(|_| div().into_any_element());
        div().size_full().child(body)
    }
}

impl Reader {
    /// The panel's cached view (made with the Reader, see [`SidePanel::pair`]).
    pub(super) fn side_panel(&self, left: bool, window: &Window, cx: &App) -> AnyElement {
        let side = PanelSide::from_left(left);
        let Some(panel) = &self.side_panels[side.index()] else {
            return div().into_any_element();
        };
        let view = AnyView::from(panel.clone());
        let weak_panel = panel.downgrade();
        let panel = if cache_panels() {
            view.cached(StyleRefinement::default().size_full())
                .into_any_element()
        } else {
            view.into_any_element()
        };
        match panel_wrapper(side, self.shows_notes_sidebar()) {
            PanelWrapper::RightWithOutlineViewport => div()
                .size_full()
                .relative()
                .child(panel)
                .child(reader_right_panel::file_outline::View::track_viewport(
                    move |cx| weak_panel.upgrade()?.read(cx).file_outline.clone(),
                ))
                .into_any_element(),
            PanelWrapper::LeftWithOpenDrafts => v_flex()
                .size_full()
                .child(self.open_drafts_panel(window, cx))
                .child(div().flex_1().min_h_0().w_full().child(panel))
                .into_any_element(),
            PanelWrapper::Plain => panel,
        }
    }

    /// Called on every Reader render: the outline marks the section at the
    /// top of the note, which moves without a Reader notify while scrolling.
    pub(super) fn sync_outline_section(&mut self, cx: &mut Context<Self>) {
        let (editing, has_top_visible_line) = match &self.pane.editing {
            Some(editing) => (true, editing.top_visible_line(cx).is_some()),
            None => (false, false),
        };
        if should_hold_outline_section(
            editing,
            self.draft_outline.snapshot.is_pending(),
            has_top_visible_line,
        ) {
            return;
        }
        let section = self.current_section(cx);
        if !update_outline_section(&mut self.outline_section, section) {
            return;
        }
        // A notify inside a draw only takes effect at the next draw, and none
        // would be scheduled: after this one, it asks for its own frame.
        if let Some(panel) = self.side_panels[PanelSide::Right.index()].clone() {
            cx.defer(move |cx| panel.update(cx, |_, cx| cx.notify()));
        }
    }

    /// The document notifies on every scroll frame. The Reader redraws with the
    /// window anyway; it notifies (and so redraws the cached panels) only when
    /// the document itself changed: a parse landed or failed.
    pub(super) fn content_changed(&mut self, cx: &mut Context<Self>) {
        let preparing = self.content_is_preparing(cx);
        let preparation_ok = (!preparing)
            .then(|| {
                self.pane
                    .content
                    .read(cx)
                    .preparation_status()
                    .map(|status| status.is_ok())
            })
            .flatten();
        let change = apply_content_status(
            &mut self.content_status,
            preparing,
            preparation_ok,
            self.pane.navigation.landing.position().is_some(),
        );
        if change.clear_loading_indicator {
            self.pane.loading_indicator_for = None;
            self.pane._loading_indicator_task = None;
        }
        if change.land_pending {
            self.try_land_pending(cx);
        }
        if change.notify {
            cx.notify();
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    pub(crate) use okilum_shell_kit::reader_side_panel::CachedPanels;

    fn renders() -> [usize; 2] {
        RENDERS.with(|renders| renders.get())
    }

    /// #1290: scrolling inside a section redraws neither panel; reaching the
    /// next section redraws «On this page» (its current row moves); a Reader
    /// change (another note) redraws both.
    #[gpui::test]
    fn scrolling_reuses_the_side_panels_until_what_they_show_changes(cx: &mut TestAppContext) {
        let _cache = CachedPanels::on();
        cx.update(|cx| {
            gpui_component::init(cx);
            bind_keys(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let body: String = (1..=40)
            .map(|i| format!("## Section {i}\n\n{}\n\n", "A line of text. ".repeat(40)))
            .collect();
        std::fs::write(root.path().join("long.md"), body).unwrap();
        std::fs::write(root.path().join("other.md"), "# Other\n\nShort.\n").unwrap();
        let mut reader = None;
        let (_, visual) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| {
                Reader::new(
                    Opts {
                        vault: Some(root.path().to_path_buf()),
                        note: Some("long.md".into()),
                        index_dir: Some(root.path().join(".index")),
                        ..Opts::default()
                    },
                    window,
                    cx,
                )
            });
            reader = Some(view.clone());
            Root::new(view, window, cx)
        });
        let view = reader.unwrap();
        visual.simulate_resize(size(px(1400.), px(800.)));
        visual.run_until_parked();
        view.update(visual, |v, cx| {
            assert_eq!(v.pane.outline.len(), 40, "outline positive control");
            v.panels.open(reader_layout::Panel::Notes);
            v.panels.open(reader_layout::Panel::Backlinks);
            cx.notify();
        });
        visual.run_until_parked();
        // The test platform does not draw a dirty window by itself; the app
        // gets the next frame from the display. Draw it, so a deferred redraw
        // shows up (and a missing one would be caught).
        let frame = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| window.draw(cx).clear(cx));
            visual.run_until_parked();
        };
        let section = |visual: &mut VisualTestContext| {
            view.read_with(visual, |v, cx| (v.current_section(cx), v.outline_section))
        };
        assert_eq!(section(visual), (Some(0), Some(0)));
        frame(visual);
        let opened = renders();
        assert!(
            opened[0] > 0 && opened[1] > 0,
            "both panels drawn: {opened:?}"
        );
        let document = visual
            .debug_bounds("reader-document")
            .expect("the document is drawn");
        let wheel = |visual: &mut VisualTestContext, pixels: f32| {
            visual.simulate_event(ScrollEvent {
                position: point(document.center().x, document.top() + px(200.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-pixels))),
                ..Default::default()
            });
            visual.run_until_parked();
            frame(visual);
        };

        // Inside the first section: the note moves, the panels are reused.
        let top = |visual: &mut VisualTestContext| {
            view.read_with(visual, |v, cx| {
                let top = v.pane.content.read(cx).list_state().logical_scroll_top();
                (top.item_ix, top.offset_in_item)
            })
        };
        let before = top(visual);
        wheel(visual, 30.);
        assert_ne!(top(visual), before, "positive control: the note scrolled");
        assert_eq!(section(visual), (Some(0), Some(0)));
        assert_eq!(
            renders(),
            opened,
            "a scroll inside a section redraws no panel"
        );

        // Into a later section: only «On this page» is drawn again, with its new current row.
        for _ in 0..40 {
            if section(visual).0 != Some(0) {
                break;
            }
            wheel(visual, 200.);
        }
        // The frame that met the new section asked for the next one.
        frame(visual);
        let (current, drawn) = section(visual);
        assert!(
            current.is_some_and(|s| s > 0),
            "scrolled into a later section: {current:?}"
        );
        assert_eq!(drawn, current, "the outline marks the section at the top");
        let moved = renders();
        assert_eq!(
            moved[0], opened[0],
            "the Notes tree does not depend on the scroll"
        );
        assert!(moved[1] > opened[1], "«On this page» was drawn again");

        // A Reader change redraws both panels.
        view.update_in(visual, |v, window, cx| {
            v.open_note("other.md", None, window, cx)
        });
        visual.run_until_parked();
        frame(visual);
        view.read_with(visual, |v, _| assert_eq!(v.pane.current_rel, "other.md"));
        let switched = renders();
        assert!(
            switched[0] > moved[0] && switched[1] > moved[1],
            "{moved:?} -> {switched:?}"
        );
    }
}
