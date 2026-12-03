//! Unified cross-area feed in Now (#3296).
//! Snapshot reads run on the background executor. Render only draws the
//! accepted [`okilum_core::now_feed::NowFeed`].
mod actions;
use super::*;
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
    targets: okilum_core::now_actions::Targets,
    actions: actions::Actions,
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
            self.targets = Default::default();
            self.actions = Default::default();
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

    fn showing_now_feed(&self) -> bool {
        !self.single_file
            && !self.vault_root.as_os_str().is_empty()
            && self.sidebar.now_enabled()
            && self.sidebar.left_mode == reader_sidebar::LeftMode::Now
    }

    fn ensure_now_feed_freshness_timer(&mut self, cx: &mut Context<Self>) {
        if !self.showing_now_feed() || !self.now_feed_ready() {
            self.now_feed.freshness_timer = None;
            return;
        }
        if self.now_feed.freshness_timer.is_some() {
            return;
        }
        self.now_feed.freshness_timer = Some(cx.spawn(async move |this, cx| {
            loop {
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

    pub(super) fn render_now_feed(
        &self,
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
        let mut body = v_flex().w_full().min_w_0().pb_2();
        if let Some(banner) = stale_warning {
            body = body.child(widgets::warning(
                "now-feed-stale",
                banner.summary.clone(),
                banner.tooltip.clone(),
                cx,
            ));
        }
        if let Some(banner) = &presented.warnings {
            body = body.child(widgets::warning(
                "now-feed-warnings",
                banner.summary.clone(),
                banner.tooltip.clone(),
                cx,
            ));
        }
        if let Some(banner) = &presented.banner {
            body = body.child(widgets::warning(
                "now-feed-t3",
                banner.summary.clone(),
                banner.tooltip.clone(),
                cx,
            ));
        }
        if presented.is_empty() {
            body = body
                .child(self.feed_empty_state(stamp, cx))
                .child(self.now_intention_form(window, cx));
        } else {
            for group in &presented.groups {
                body = body.child(self.feed_group(group, window, cx));
            }
        }
        v_flex()
            .id("now-sidebar")
            .debug_selector(|| "now-feed".into())
            .w_full()
            .h_full()
            .min_h_0()
            .text_size(px(brand::READER_CHROME_FONT_SIZE))
            .child(self.now_toolbar(format!("Feed · snapshot {stamp}"), true, cx))
            .child(
                div()
                    .id("now-feed-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(self.now_tree_footer("Tree", cx))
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

    fn feed_empty_state(&self, stamp: &str, cx: &Context<Self>) -> AnyElement {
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
            .child(div().text_center().child("Nothing needs you now"))
            .child(
                div()
                    .text_center()
                    .text_size(px(10.))
                    .text_color(tokens.text_muted)
                    .child(format!("Snapshot {stamp}")),
            )
            .into_any_element()
    }

    fn feed_group(
        &self,
        group: &PresentedGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = format!("feed-{}", group.id);
        let open = !self.sidebar.now_collapsed.contains(&key);
        let mut section = v_flex().w_full().min_w_0().child(self.now_heading(
            key,
            group.title.to_owned(),
            group.count,
            false,
            cx,
        ));
        if !open {
            return section.into_any_element();
        }
        if group.id == "available" {
            section = section.child(self.now_intention_form(window, cx));
        }
        for block in &group.sections {
            if let Some(title) = block.title {
                section = section.child(
                    div()
                        .px_3()
                        .h(px(22.))
                        .text_size(px(10.))
                        .text_color(brand::palette(cx).text_muted)
                        .child(title.to_owned()),
                );
            }
            for row in &block.rows {
                section = section.child(self.feed_presented_row(row, window, cx));
            }
        }
        section = section.child(self.feed_hidden(group, window, cx));
        section.into_any_element()
    }

    fn feed_hidden(
        &self,
        group: &PresentedGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if group.id != "waiting" || group.hidden_count == 0 {
            return div().into_any_element();
        }
        let key = "feed-waiting-hidden";
        let expanded = self.sidebar.now_expanded.contains(key);
        if expanded && !group.hidden.is_empty() {
            let reader = cx.entity().downgrade();
            let mut list = v_flex().w_full().min_w_0();
            for item in &group.hidden {
                list = list.child(self.feed_item(item, "now-feed-hidden", window, cx));
            }
            list = list.child(
                div()
                    .id("now-feed-show-less")
                    .debug_selector(|| "now-feed-show-less".into())
                    .px_3()
                    .py_1()
                    .cursor_pointer()
                    .text_size(px(11.))
                    .text_color(brand::palette(cx).text_muted)
                    .on_click(move |_, _, cx| {
                        let _ = reader.update(cx, |this, cx| {
                            this.toggle_now_section(key, true, cx);
                        });
                    })
                    .child("Show less"),
            );
            return list.into_any_element();
        }
        let count = group.hidden_count;
        let expandable = !group.hidden.is_empty();
        let reader = cx.entity().downgrade();
        let label = format!("+{count} more");
        div()
            .id("now-feed-hidden-count")
            .debug_selector(|| "now-feed-hidden-count".into())
            .px_3()
            .py_1()
            .text_size(px(11.))
            .text_color(brand::palette(cx).text_muted)
            .when(expandable, |row| {
                row.cursor_pointer().on_click(move |_, _, cx| {
                    let _ = reader.update(cx, |this, cx| {
                        this.toggle_now_section(key, true, cx);
                    });
                })
            })
            .child(label)
            .into_any_element()
    }

    fn feed_presented_row(
        &self,
        row: &PresentedRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match row {
            PresentedRow::Item(item) => self.feed_item(item, "now-feed-row", window, cx),
            PresentedRow::Fold {
                project,
                count,
                items,
            } => {
                let key = format!("feed-fold-{project}");
                let open = self.sidebar.now_expanded.contains(&key);
                let reader = cx.entity().downgrade();
                let toggle_key = key.clone();
                let hover = brand::reader_palette(cx).hover;
                let mut block = v_flex().w_full().min_w_0().child(
                    div()
                        .id(SharedString::from(format!("now-feed-fold-{project}")))
                        .debug_selector(|| "now-feed-project".into())
                        .w_full()
                        .px_3()
                        .py_1()
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .on_click(move |_, _, cx| {
                            let key = toggle_key.clone();
                            let _ = reader.update(cx, |this, cx| {
                                this.toggle_now_section(&key, true, cx);
                            });
                        })
                        .child(format!("{project}: {count} items")),
                );
                if open {
                    for item in items {
                        block = block.child(self.feed_item(item, "now-feed-row", window, cx));
                    }
                }
                block.into_any_element()
            }
        }
    }

    fn feed_item(
        &self,
        item: &PresentedItem,
        selector: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = item.open.clone();
        let reader = cx.entity().downgrade();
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
        widgets::item(
            item,
            selector,
            control,
            move |_, window, cx| {
                let _ = reader.update(cx, |this, cx| this.open_feed(&open, window, cx));
            },
            cx,
        )
    }

    fn open_feed(&mut self, open: &FeedOpen, window: &mut Window, cx: &mut Context<Self>) {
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
