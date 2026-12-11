//! Unified cross-area feed in Now (#3296).
//! Snapshot reads run on the background executor. Render only draws the
//! accepted [`okilum_core::now_feed::NowFeed`].
mod actions;
mod frame_probe;
mod navigation;
use super::*;
use navigation::{Entry, Key, Navigation, RowId};
use okilum_core::now_feed::{
    self, FeedOpen, LoadOutcome, PresentedGroup, PresentedItem, PresentedRow,
};
use okilum_shell_kit::{now_feed_widgets as widgets, now_ideas as ideas};
use std::collections::BTreeMap;

const FRESHNESS_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Cache {
    root: PathBuf,
    generation: u64,
    inflight: bool,
    phase: Phase,
    areas: BTreeMap<String, String>,
    role_names: BTreeMap<String, String>,
    freshness: Option<now_feed::SnapshotFreshness>,
    freshness_timer: Option<gpui::Task<()>>,
    /// The vault whose first painted feed `frame_probe` already stamped.
    frame_traced: Option<PathBuf>,
    warnings_open: bool,
    targets: okilum_core::now_actions::Targets,
    actions: actions::Actions,
    navigation: Navigation,
    pub(super) ideas: ideas::Panel,
}

#[derive(Clone, Debug, Default)]
enum Phase {
    #[default]
    Idle,
    Absent,
    Invalid(String),
    Ready(now_feed::NowFeed),
}

impl Cache {
    fn covers(&self, root: &Path) -> bool {
        self.root == root && (self.inflight || !matches!(self.phase, Phase::Idle))
    }

    fn begin(&mut self, root: &Path) -> u64 {
        if self.root != root {
            self.phase = Phase::Idle;
            self.areas.clear();
            self.role_names.clear();
            self.freshness = None;
            self.freshness_timer = None;
            self.warnings_open = false;
            self.targets = Default::default();
            self.actions = Default::default();
            self.navigation = Default::default();
            self.ideas = Default::default();
            self.root = root.to_owned();
        }
        self.inflight = true;
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    fn accept(
        &mut self,
        root: &Path,
        generation: u64,
        loaded: now_feed::LoadedSnapshot,
        targets: okilum_core::now_actions::Targets,
        ideas: Option<ideas::Loaded>,
    ) -> bool {
        if self.root != root || self.generation != generation {
            return false;
        }
        self.inflight = false;
        self.areas = loaded.areas;
        self.role_names = loaded.role_names;
        self.targets = targets;
        self.ideas.loaded = ideas;
        if !matches!((&self.phase, &loaded.outcome),
            (Phase::Ready(old), LoadOutcome::Ready(new)) if old == new)
        {
            self.actions.accept_snapshot();
        }
        self.freshness = match &loaded.outcome {
            LoadOutcome::Ready(feed) => Some(now_feed::snapshot_freshness(
                &feed.generated_at,
                chrono::Local::now(),
            )),
            _ => None,
        };
        if !matches!(&loaded.outcome, LoadOutcome::Ready(feed) if !feed.warnings.is_empty()) {
            self.warnings_open = false;
        }
        self.phase = match loaded.outcome {
            LoadOutcome::Absent => Phase::Absent,
            LoadOutcome::Invalid(error) => Phase::Invalid(error),
            LoadOutcome::Ready(feed) => Phase::Ready(feed),
        };
        true
    }

    fn refresh_freshness(&mut self, now: chrono::DateTime<chrono::Local>) -> bool {
        let Phase::Ready(feed) = &self.phase else {
            return false;
        };
        let next = Some(now_feed::snapshot_freshness(&feed.generated_at, now));
        if self.freshness == next {
            return false;
        }
        self.freshness = next;
        true
    }
}

impl Reader {
    pub(super) fn now_ideas_button(&self, cx: &mut Context<Self>) -> Button {
        let open = self.now_feed.root == self.vault_root && self.now_feed.ideas.open;
        Button::new("now-ideas-toggle")
            .ghost()
            .xsmall()
            .label(if open { "Back to Now" } else { "Ideas" })
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.now_feed.root != this.vault_root {
                    this.refresh_now_feed(cx);
                }
                this.now_feed.ideas.open = !open;
                this.now_feed.ideas.loaded = None;
                this.refresh_now_feed(cx);
                cx.notify();
            }))
    }

    pub(super) fn render_now_ideas(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = &self.now_feed.ideas;
        if self.now_feed.root != self.vault_root || !panel.open {
            return None;
        }
        let select = std::rc::Rc::new(cx.listener(|this, id: &Option<String>, _, cx| {
            this.now_feed.ideas.selected = id.clone();
            if id.is_some() {
                this.refresh_now_feed(cx);
            }
            cx.notify();
        }));
        let reader = cx.weak_entity();
        let root = self.vault_root.clone();
        let toolbar = self.now_toolbar("Ideas".into(), false, cx);
        Some(panel.render(
            self.now_feed.inflight,
            &self.now_feed.actions.pending_notes,
            std::rc::Rc::new(move |id, window, cx| select(&id, window, cx)),
            std::rc::Rc::new(move |id, proposal, choice, window, cx| {
                let _ = reader.update(cx, |this, cx| {
                    if this.vault_root == root {
                        this.submit_idea_choice(id, proposal, choice, window, cx);
                    }
                });
            }),
            toolbar,
            cx,
        ))
    }

    /// Start a snapshot read when Now is showing and this root has no result yet.
    pub(super) fn ensure_now_feed(&mut self, cx: &mut Context<Self>) {
        self.start_now_feed(false, cx);
    }

    /// Vault load, Rescan, switching to Now, or a watch event for the snapshot.
    pub(super) fn refresh_now_feed(&mut self, cx: &mut Context<Self>) {
        self.start_now_feed(true, cx);
    }

    pub(super) fn showing_now_feed(&self) -> bool {
        !self.single_file
            && !self.vault_root.as_os_str().is_empty()
            && self.ui_state.now_page
            && self.ui_state.dashboard_restore_pending.is_none()
            && self.ui_state.workspace.is_none()
            && self.project_navigation.active.is_none()
            && self.project_navigation.section == reader_project_navigation::Section::Reader
    }

    fn ensure_now_feed_freshness_timer(&mut self, cx: &mut Context<Self>) {
        if !self.showing_now_feed() || !self.now_feed_ready() {
            self.now_feed.freshness_timer = None;
            return;
        }
        if self.now_feed.freshness_timer.is_some() {
            return;
        }
        self.now_feed.freshness_timer = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(FRESHNESS_CHECK_INTERVAL)
                .await;
            let keep_running = this.update(cx, |this, cx| {
                if !this.showing_now_feed() || !this.now_feed_ready() {
                    this.now_feed.freshness_timer = None;
                    return false;
                }
                if this.now_feed.refresh_freshness(chrono::Local::now()) {
                    cx.notify();
                }
                true
            });
            if !matches!(keep_running, Ok(true)) {
                break;
            }
        }));
    }

    fn start_now_feed(&mut self, force: bool, cx: &mut Context<Self>) {
        if !self.showing_now_feed() {
            self.now_feed.freshness_timer = None;
            return;
        }
        if !force && self.now_feed.covers(&self.vault_root) {
            self.ensure_now_feed_freshness_timer(cx);
            return;
        }
        let generation = self.now_feed.begin(&self.vault_root);
        let root = self.vault_root.clone();
        let ideas_selection = self
            .now_feed
            .ideas
            .open
            .then(|| self.now_feed.ideas.selected.clone());
        cx.spawn(async move |this, cx| {
            let load_root = root.clone();
            let (loaded, targets, ideas) = cx
                .background_executor()
                .spawn(async move {
                    let loaded = now_feed::load_presentation(&load_root);
                    let targets =
                        okilum_core::now_actions::load_targets(&load_root, &loaded.outcome);
                    let ideas = ideas_selection
                        .map(|selected| ideas::load(&load_root, selected.as_deref()));
                    (loaded, targets, ideas)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .now_feed
                    .accept(&root, generation, loaded, targets, ideas)
                {
                    this.ensure_now_feed_freshness_timer(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn now_feed_ready(&self) -> bool {
        self.now_feed.root == self.vault_root && matches!(self.now_feed.phase, Phase::Ready(_))
    }

    pub(super) fn now_feed_warning(&self) -> Option<String> {
        match &self.now_feed.phase {
            Phase::Invalid(error) if self.now_feed.root == self.vault_root => Some(error.clone()),
            _ => None,
        }
    }

    pub(super) fn can_focus_now_feed(&self) -> bool {
        self.showing_now_feed() && self.now_feed_ready() && !self.now_feed.ideas.open
    }

    pub(super) fn render_now_feed(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Phase::Ready(feed) = &self.now_feed.phase else {
            return div().into_any_element();
        };
        let feed = feed
            .without_answered_cases(&self.now_feed.actions.answered, &self.now_feed.actions.sent);
        let (questions, problems) = self.feed_live();
        let presented = now_feed::build_feed(
            &feed,
            &questions,
            &problems,
            &self.now_feed.areas,
            &self.now_feed.role_names,
        );
        let (stamp, stale_warning) = match &self.now_feed.freshness {
            Some(freshness) if !freshness.stamp.is_empty() => {
                (freshness.stamp.as_str(), freshness.warning.as_ref())
            }
            Some(freshness) => ("—", freshness.warning.as_ref()),
            None => ("—", None),
        };
        let mut banners = Vec::new();
        if let Some(banner) = stale_warning {
            banners.push(widgets::warning(
                "now-feed-stale",
                banner.summary.clone(),
                banner.tooltip.clone(),
                cx,
            ));
        }
        if let Some(banner) = &presented.warnings {
            banners.push(self.feed_snapshot_warnings(banner, cx));
        }
        if let Some(banner) = &presented.banner {
            banners.push(widgets::warning(
                "now-feed-t3",
                banner.summary.clone(),
                banner.tooltip.clone(),
                cx,
            ));
        }
        let entries = if presented.is_empty() {
            let message = if banners.is_empty() {
                "Nothing needs you now"
            } else {
                "Feed may be incomplete"
            };
            banners.push(self.feed_empty_state(message, stamp, cx));
            vec![Entry::Intention]
        } else {
            navigation::entries(&presented.groups, &self.sidebar)
        };
        let toolbar = self.now_toolbar(format!("Feed · snapshot {stamp}"), true, cx);
        self.trace_first_now_feed_frame(entries.len(), window, cx);
        self.now_feed.navigation.reconcile(
            entries
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| entry.stop(banners.len() + index))
                .collect(),
        );
        if self.now_feed_focus.is_focused(window) {
            self.now_feed.navigation.select_first();
        }
        let banner_count = banners.len();
        let mut body = v_flex()
            .id("now-feed-scroll")
            .flex_1()
            .min_h_0()
            .w_full()
            .min_w_0()
            .pb_2()
            .overflow_y_scroll()
            .track_scroll(&self.now_feed.navigation.scroll)
            .children(
                banners
                    .into_iter()
                    .map(|banner| div().flex_none().child(banner)),
            );
        for (index, entry) in entries.into_iter().enumerate() {
            body = body.child(div().flex_none().child(self.render_feed_entry(
                entry,
                banner_count + index,
                window,
                cx,
            )));
        }

        v_flex()
            .id("now-feed-pane")
            .debug_selector(|| "now-feed-pane".into())
            .key_context("NowFeed")
            .track_focus(&self.now_feed_focus)
            .on_action(
                cx.listener(|this, _: &FeedUp, window, cx| this.feed_key(Key::Up, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &FeedDown, window, cx| this.feed_key(Key::Down, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &FeedLeft, window, cx| this.feed_key(Key::Left, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &FeedRight, window, cx| {
                    this.feed_key(Key::Right, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &FeedOpenRow, window, cx| {
                this.feed_key(Key::Enter, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FeedFocusField, window, cx| {
                this.feed_key(Key::Tab, window, cx)
            }))
            .w_full()
            .h_full()
            .min_h_0()
            .text_size(px(brand::READER_CHROME_FONT_SIZE))
            .child(toolbar)
            .child(body)
            .child(self.now_tree_footer(reader_sidebar::LeftMode::Tree.label(), cx))
            .into_any_element()
    }

    pub(super) fn render_now_feed_warning(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let error = self.now_feed_warning()?;
        let line = error.chars().take(120).collect::<String>();
        Some(widgets::warning(
            "now-feed-invalid",
            format!("Feed snapshot: {line}"),
            error,
            cx,
        ))
    }

    fn feed_snapshot_warnings(
        &self,
        banner: &now_feed::T3Banner,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let tokens = brand::palette(cx);
        let open = self.now_feed.warnings_open;
        v_flex()
            .id("now-feed-warnings")
            .debug_selector(|| "now-feed-warnings".into())
            .w_full()
            .min_w_0()
            .child(
                Button::new("now-feed-warnings-toggle")
                    .ghost()
                    .xsmall()
                    .w_full()
                    .text_color(tokens.warning)
                    .accessibility_label(banner.summary.clone())
                    .toggled(open)
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .child(
                                Icon::new(if open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .xsmall(),
                            )
                            .child(banner.summary.clone()),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.now_feed.warnings_open = !this.now_feed.warnings_open;
                        cx.notify();
                    })),
            )
            .when(open, |panel| {
                panel.child(div().px_3().pb_1().min_w_0().text_size(px(11.)).child(
                    gpui_base::SelectableText::new(
                        "now-feed-warning-details",
                        banner.tooltip.clone(),
                    ),
                ))
            })
            .into_any_element()
    }

    fn feed_empty_state(
        &self,
        message: &'static str,
        stamp: &str,
        cx: &Context<Self>,
    ) -> AnyElement {
        let tokens = brand::palette(cx);
        v_flex()
            .id("now-feed-empty")
            .debug_selector(|| "now-feed-empty".into())
            .w_full()
            .min_w_0()
            .px_3()
            .pt_6()
            .pb_3()
            .items_center()
            .gap_1()
            .child(div().text_center().child(message))
            .child(
                div()
                    .text_center()
                    .text_size(px(10.))
                    .text_color(tokens.text_muted)
                    .child(format!("Snapshot {stamp}")),
            )
            .into_any_element()
    }

    fn render_feed_entry(
        &mut self,
        entry: Entry<'_>,
        child_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = entry.id();
        let selected = self.now_feed.navigation.is_selected(child_index);
        let tokens = brand::palette(cx);
        let hover = brand::reader_palette(cx).hover;
        let (row, expanded_store) = match entry {
            Entry::Heading(group, open) => (
                Self::now_heading_row(
                    &navigation::group_key(group),
                    group.title.to_owned(),
                    group.count,
                    open,
                    cx,
                ),
                false,
            ),
            Entry::Fold(project, count, _) => (
                div()
                    .id(SharedString::from(format!("now-feed-fold-{project}")))
                    .debug_selector(|| "now-feed-project".into())
                    .w_full()
                    .px_3()
                    .py_1()
                    .cursor_pointer()
                    .when(!selected, |row| row.hover(move |style| style.bg(hover)))
                    .child(format!("{project}: {count} items")),
                true,
            ),
            Entry::Hidden {
                count,
                expandable,
                open,
            } => (
                div()
                    .id(if open {
                        "now-feed-show-less"
                    } else {
                        "now-feed-hidden-count"
                    })
                    .debug_selector(move || {
                        if open {
                            "now-feed-show-less"
                        } else {
                            "now-feed-hidden-count"
                        }
                        .into()
                    })
                    .px_3()
                    .py_1()
                    .when(expandable, |row| row.cursor_pointer())
                    .text_size(px(11.))
                    .text_color(tokens.text_muted)
                    .child(if !expandable {
                        format!("{count} more waiting (details unavailable)")
                    } else if open {
                        "Show less".to_owned()
                    } else {
                        format!("+{count} more")
                    }),
                true,
            ),
            Entry::Item(item, _, selector) => {
                return self.feed_item(item, selector, child_index, selected, window, cx)
            }
            Entry::Label(title) => {
                return div()
                    .px_3()
                    .h(px(22.))
                    .text_size(px(10.))
                    .text_color(tokens.text_muted)
                    .child(title.to_owned())
                    .into_any_element()
            }
            Entry::Intention => return self.now_intention_form(window, cx),
        };
        if let Some(RowId::Section(key)) = id {
            row.when(selected, |row| row.bg(tokens.selected))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.select_feed_row(child_index, window, cx);
                    this.toggle_now_section(&key, expanded_store, cx);
                }))
                .into_any_element()
        } else {
            row.into_any_element()
        }
    }

    fn feed_item(
        &mut self,
        item: &PresentedItem,
        selector: &'static str,
        child_index: usize,
        selected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = item.open.clone();
        let control = match &item.open {
            FeedOpen::Live(id) => self
                .waiting
                .view()
                .rows
                .into_iter()
                .find(|row| reader_now_waiting::feed_id(row) == *id)
                .and_then(|row| self.now_live_form(row, window, cx)),
            FeedOpen::Note(_) => item
                .case_reply_path
                .as_deref()
                .and_then(|path| self.now_case_form(path, &item.id, window, cx))
                .or_else(|| self.now_manager_form(item, window, cx)),
        };
        let control = control.map(|form| {
            if let Some(field) = form.field {
                self.now_feed.navigation.set_field(child_index, field);
            }
            div()
                .on_action(cx.listener(
                    move |this, _: &gpui_component::input::Escape, window, cx| {
                        this.select_feed_row(child_index, window, cx);
                    },
                ))
                .child(form.element)
                .into_any_element()
        });
        widgets::item(
            item,
            selector,
            selected,
            control,
            cx.listener(move |this, _, window, cx| {
                this.select_feed_row(child_index, window, cx);
                this.activate_feed_item(&open, window, cx);
            }),
            cx,
            |row| match &item.open {
                FeedOpen::Note(path) => reader_recent::list_hover(
                    row,
                    &self.vault_root,
                    self.list_preview_entry(path, self.note_label(path)),
                )
                .segment(child_index)
                .into_any_element(),
                FeedOpen::Live(_) => row.into_any_element(),
            },
        )
    }

    fn activate_feed_item(&mut self, open: &FeedOpen, window: &mut Window, cx: &mut Context<Self>) {
        match open {
            FeedOpen::Note(path) => self.open_note(path, None, window, cx),
            FeedOpen::Live(id) => {
                let view = self.waiting.view();
                let Some(row) = view
                    .rows
                    .iter()
                    .find(|row| reader_now_waiting::feed_id(row) == *id)
                else {
                    return;
                };
                let source = row.source.clone();
                let request = row.request_id.clone();
                self.open_waiting(&source, Some(&request), window, cx);
            }
        }
    }
}
