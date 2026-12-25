//! Collapsible Live Logs panel beside the Feedback form (#3802).
//! Displays the exact bounded diagnostic tail that Feedback attaches,
//! filtered by Okilum's existing log categories, with Copy Diagnostics
//! and Open Logs Folder.
use crate::prelude::*;
use gpui_component::Selectable as _;
use okilum_shell_feedback::{
    live_logs::{Category, FileStamp, LiveLogSnapshot},
    model::LogSelection,
};

const POLL_INTERVAL: Duration = Duration::from_secs(1);

pub type OpenLogsFolder = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct FeedbackLiveLogsView {
    log_path: Option<PathBuf>,
    max_bytes: usize,
    /// The first attempt's lines while a retry repeats them (#4135).
    repeated: Option<LogSelection>,
    /// Whether `snapshot` holds those lines; the log may have lost them.
    shows_repeated: bool,
    open: bool,
    selected: Option<Category>,
    snapshot: LiveLogSnapshot,
    stamp: Option<FileStamp>,
    error: Option<String>,
    copied_note: Option<String>,
    open_logs_folder: OpenLogsFolder,
    _poll: Option<Task<()>>,
}

impl FeedbackLiveLogsView {
    pub fn new(
        log_path: Option<PathBuf>,
        max_bytes: usize,
        open_logs_folder: OpenLogsFolder,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            log_path,
            max_bytes,
            repeated: None,
            shows_repeated: false,
            open: true,
            selected: None,
            snapshot: LiveLogSnapshot::default(),
            stamp: None,
            error: None,
            copied_note: None,
            open_logs_folder,
            _poll: None,
        };
        this.refresh_now();
        this.start_polling(cx);
        this
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.open = !self.open;
        if self.open {
            self.refresh_now();
        }
        cx.notify();
    }

    pub fn set_max_bytes(&mut self, max_bytes: usize, cx: &mut Context<Self>) {
        if self.max_bytes != max_bytes {
            self.max_bytes = max_bytes;
            self.stamp = None;
            self.refresh_now();
            cx.notify();
        }
    }

    /// Shows the lines a retry repeats, or the live tail for `None`.
    pub fn set_repeated(&mut self, repeated: Option<LogSelection>, cx: &mut Context<Self>) {
        if self.repeated != repeated {
            self.repeated = repeated;
            self.refresh_now();
            cx.notify();
        }
    }

    pub fn select_category(&mut self, category: Option<Category>, cx: &mut Context<Self>) {
        self.selected = category;
        cx.notify();
    }

    pub fn selected_category(&self) -> Option<Category> {
        self.selected
    }

    pub fn snapshot(&self) -> &LiveLogSnapshot {
        &self.snapshot
    }

    /// Whether the panel shows the first attempt's lines, not the live tail.
    pub fn shows_repeated(&self) -> bool {
        self.shows_repeated
    }

    pub fn title(&self) -> &'static str {
        if self.shows_repeated {
            "Logs of the first attempt"
        } else {
            "Live Logs"
        }
    }

    pub fn refresh_now(&mut self) {
        self.shows_repeated = false;
        let Some(path) = self.log_path.as_deref() else {
            self.snapshot = LiveLogSnapshot::default();
            self.stamp = None;
            self.error = Some("Diagnostic log unavailable.".into());
            return;
        };
        let stamp = FileStamp::of(path);
        match LiveLogSnapshot::load_selection(path, self.max_bytes, self.repeated.as_ref()) {
            Ok((snapshot, shows_repeated)) => {
                self.snapshot = snapshot;
                self.shows_repeated = shows_repeated;
                self.stamp = stamp;
                self.error = None;
            }
            Err(error) => {
                self.snapshot = LiveLogSnapshot::default();
                self.stamp = stamp;
                self.error = Some(error.to_string());
            }
        }
    }

    pub fn copy_diagnostics(&mut self, cx: &mut Context<Self>) {
        let showed_repeated = self.shows_repeated;
        self.refresh_now();
        if self.error.is_some() {
            self.copied_note = None;
            cx.notify();
            return;
        }
        if showed_repeated && !self.shows_repeated {
            self.copied_note =
                Some("Not copied: the log changed. Review it and copy again.".into());
            cx.notify();
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(
            self.snapshot.attachment_text.clone(),
        ));
        self.copied_note = Some("Copied diagnostics".into());
        cx.notify();
    }

    fn start_polling(&mut self, cx: &mut Context<Self>) {
        self._poll = Some(cx.spawn(async move |this: WeakEntity<Self>, cx| loop {
            cx.background_executor().timer(POLL_INTERVAL).await;
            let Some(params) = this
                .read_with(cx, |view, _| {
                    view.open.then(|| {
                        (
                            view.log_path.clone(),
                            view.max_bytes,
                            view.stamp,
                            view.repeated.clone(),
                        )
                    })
                })
                .ok()
                .flatten()
            else {
                if this.upgrade().is_none() {
                    break;
                }
                continue;
            };
            let (Some(path), max_bytes, previous_stamp, repeated) = params else {
                continue;
            };
            let selection = repeated.clone();
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let stamp = FileStamp::of(&path);
                    if stamp.is_some() && stamp == previous_stamp {
                        return None;
                    }
                    let loaded =
                        LiveLogSnapshot::load_selection(&path, max_bytes, selection.as_ref());
                    Some((stamp, loaded))
                })
                .await;
            let Some((stamp, result)) = loaded else {
                continue;
            };
            let updated = this.update(cx, |view, cx| {
                // Read for another selection: the next poll reads again.
                if view.repeated != repeated || view.max_bytes != max_bytes {
                    return;
                }
                view.stamp = stamp;
                match result {
                    Ok((snapshot, shows_repeated)) => {
                        if view.snapshot != snapshot
                            || view.shows_repeated != shows_repeated
                            || view.error.is_some()
                        {
                            view.snapshot = snapshot;
                            view.shows_repeated = shows_repeated;
                            view.error = None;
                            cx.notify();
                        }
                    }
                    Err(error) => {
                        let message = error.to_string();
                        if view.error.as_deref() != Some(message.as_str()) {
                            view.snapshot = LiveLogSnapshot::default();
                            view.shows_repeated = false;
                            view.error = Some(message);
                            cx.notify();
                        }
                    }
                }
            });
            if updated.is_err() {
                break;
            }
        }));
    }

    pub fn toggle_button(entity: Entity<Self>, busy: bool, cx: &App) -> impl IntoElement {
        let open = entity.read(cx).is_open();
        Button::new("feedback-toggle-live-logs")
            .debug_selector(|| "feedback-toggle-live-logs".into())
            .small()
            .ghost()
            .disabled(busy)
            .label(if open { "Hide Live Logs" } else { "Live Logs" })
            .on_click(move |_, _, cx| {
                entity.update(cx, |view, cx| view.toggle(cx));
            })
    }
}

impl Render for FeedbackLiveLogsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = brand::palette(cx);
        let categories = self.snapshot.filter_categories(self.selected);
        let filtered = self.snapshot.filtered(self.selected);
        let total = self.snapshot.lines.len();
        let shown = filtered.len();
        let open_folder = self.open_logs_folder.clone();

        let mut list = v_flex()
            .id("feedback-live-logs-list")
            .debug_selector(|| "feedback-live-logs-list".into())
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_y_scroll()
            .rounded_md()
            .border_1()
            .border_color(p.border)
            .bg(Hsla {
                a: 1.,
                ..p.surface_raised
            })
            .p_2()
            .gap_1();

        if let Some(error) = &self.error {
            list = list.child(
                div()
                    .debug_selector(|| "feedback-live-logs-error".into())
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(error.clone()),
            );
        } else if filtered.is_empty() {
            list = list.child(
                div()
                    .debug_selector(|| "feedback-live-logs-empty".into())
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("No matching diagnostic log lines."),
            );
        } else {
            for (index, line) in filtered.into_iter().enumerate() {
                list = list.child(
                    h_flex()
                        .id(("feedback-live-log-row", index))
                        .w_full()
                        .gap_2()
                        .items_start()
                        .text_xs()
                        .font_family(brand::MONO_FONT)
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(p.text_muted)
                                .child(format!("[{}]", line.tag)),
                        )
                        .when(!line.summary.is_empty(), |row| {
                            row.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_color(p.text)
                                    .child(line.summary.clone()),
                            )
                        }),
                );
            }
        }

        v_flex()
            .id("feedback-live-logs")
            .debug_selector(|| "feedback-live-logs".into())
            .h_full()
            .w(px(400.))
            .flex_shrink_0()
            .border_l_1()
            .border_color(p.border)
            .pl_4()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.title()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(format!("{shown}/{total}")),
                    )
                    .child(
                        div().ml_auto().child(
                            Button::new("feedback-live-logs-hide")
                                .debug_selector(|| "feedback-live-logs-hide".into())
                                .xsmall()
                                .ghost()
                                .label("Hide")
                                .on_click(cx.listener(|this, _, _, cx| this.toggle(cx))),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        Button::new("feedback-log-filter-all")
                            .debug_selector(|| "feedback-log-filter-all".into())
                            .xsmall()
                            .ghost()
                            .selected(self.selected.is_none())
                            .label("All")
                            .on_click(cx.listener(|this, _, _, cx| this.select_category(None, cx))),
                    )
                    .children(categories.into_iter().map(|category| {
                        Button::new(("feedback-log-filter", category as usize))
                            .debug_selector(move || {
                                format!("feedback-log-filter-{}", category.id())
                            })
                            .xsmall()
                            .ghost()
                            .selected(self.selected == Some(category))
                            .label(category.label())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_category(Some(category), cx);
                            }))
                    })),
            )
            .child(list)
            .when_some(self.copied_note.clone(), |panel, note| {
                panel.child(
                    div()
                        .debug_selector(|| "feedback-diagnostics-copied".into())
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(note),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .gap_2()
                    .child(
                        Button::new("feedback-copy-diagnostics")
                            .debug_selector(|| "feedback-copy-diagnostics".into())
                            .small()
                            .ghost()
                            .label("Copy Diagnostics")
                            .on_click(cx.listener(|this, _, _, cx| this.copy_diagnostics(cx))),
                    )
                    .child(
                        Button::new("feedback-open-logs-folder")
                            .debug_selector(|| "feedback-open-logs-folder".into())
                            .small()
                            .ghost()
                            .label("Open Logs Folder")
                            .on_click(move |_, window, cx| open_folder(window, cx)),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[gpui::test]
    fn live_logs_filters_copies_and_toggles(cx: &mut TestAppContext) {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"{{"time":1,"phase":"network_error","details":{{"operation":"sync","error":"alpha-network-marker"}}}}"#
        )
        .unwrap();
        writeln!(
            file,
            r#"{{"time":2,"phase":"editor_frame_layout","details":{{"message":"beta-editor-marker"}}}}"#
        )
        .unwrap();
        let path = file.path().to_path_buf();
        let expected_attachment = okilum_shell_feedback::model::log_tail_with_limit(
            &path,
            okilum_shell_feedback::model::MAX_LOG,
        )
        .unwrap();

        let opened = Arc::new(AtomicUsize::new(0));
        let opened_counter = opened.clone();
        cx.update(crate::test_init);
        let (view, visual) = cx.add_window_view(|window, cx| {
            let panel = cx.new(|cx| {
                FeedbackLiveLogsView::new(
                    Some(path.clone()),
                    okilum_shell_feedback::model::MAX_LOG,
                    Rc::new(move |_, _| {
                        opened_counter.fetch_add(1, Ordering::SeqCst);
                    }),
                    cx,
                )
            });
            gpui_component::Root::new(panel, window, cx)
        });
        let panel = view.read_with(visual, |root, _| {
            root.view()
                .clone()
                .downcast::<FeedbackLiveLogsView>()
                .unwrap()
        });
        visual.simulate_resize(size(px(440.), px(600.)));
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));

        let click = |visual: &mut VisualTestContext, selector: &'static str| {
            let bounds = visual.debug_bounds(selector).expect(selector);
            visual.simulate_click(bounds.center(), Modifiers::default());
            visual.run_until_parked();
            visual.update(|window, cx| window.draw(cx).clear(cx));
        };

        panel.read_with(visual, |p, _| {
            assert_eq!(p.selected_category(), None);
            assert_eq!(p.snapshot().lines.len(), 2);
        });

        click(visual, "feedback-log-filter-network");
        panel.read_with(visual, |p, _| {
            assert_eq!(p.selected_category(), Some(Category::Network));
            let filtered = p.snapshot().filtered(p.selected_category());
            assert_eq!(filtered.len(), 1);
            assert!(filtered[0].summary.contains("alpha-network-marker"));
        });

        click(visual, "feedback-copy-diagnostics");
        visual.read(|cx| {
            let clip = cx.read_from_clipboard().expect("clipboard populated");
            assert_eq!(clip.text().as_deref(), Some(expected_attachment.as_str()));
        });

        click(visual, "feedback-open-logs-folder");
        assert_eq!(opened.load(Ordering::SeqCst), 1);

        click(visual, "feedback-live-logs-hide");
        panel.read_with(visual, |p, _| assert!(!p.is_open()));
    }
}
