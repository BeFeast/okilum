//! Contextual, folder-scoped offers in the sidebar footer.
use super::*;
use reader_features::Feature;

#[derive(Default)]
pub(super) struct Offer {
    root: Option<PathBuf>,
    relevant: bool,
    /// A relevance check for `root` is running off the UI thread.
    checking: bool,
    generation: u64,
    rules: Option<RulesUi>,
}

#[derive(Default)]
pub(super) struct LogsOffer {
    root: Option<PathBuf>,
    relevant: bool,
    _check: Option<Task<()>>,
}

/// Pending `okilum://logs` link awaiting inline user confirmation while Logs is
/// off (#3599).
pub(super) struct LogsLinkOffer {
    pub(super) root: PathBuf,
    pub(super) link: okilum_core::remote_log::link::RemoteLink,
}

struct RulesUi {
    // A returning worker belongs to this mounted offer, not a later reopen of
    // the same vault/project that happens to reuse its ProjectView entity.
    lease: Arc<()>,
    root: PathBuf,
    project: Entity<project::ProjectView>,
    refresh: okilum_t3::rules_refresh::RulesRefresh,
    /// Latest saved in-scope source; an offer exists only while connected.
    saved: okilum_t3::rules_refresh::RulesRevision,
    busy: bool,
    status: Option<String>,
}

impl Reader {
    pub(super) fn refresh_agents_offer(&mut self, cx: &mut Context<Self>) {
        if self.single_file
            || reader_features::enabled(reader_features::Feature::Agents, cx)
            || self.sidebar.agents_offer_answered
            || self.agents_offer.root.as_ref() == Some(&self.vault_root)
        {
            return;
        }
        let rules = self.agents_offer.rules.take();
        self.agents_offer = Offer {
            rules,
            root: Some(self.vault_root.clone()),
            generation: self.agents_offer.generation,
            ..Default::default()
        };
        self.check_agents_offer(cx);
    }

    /// Window activation: a plain vault opened before local T3 started gets
    /// one more local look. A positive, answered or still running check is
    /// left alone, so each activation starts at most one background check.
    pub(super) fn recheck_agents_offer(&mut self, cx: &mut Context<Self>) {
        if self.single_file
            || reader_features::enabled(reader_features::Feature::Agents, cx)
            || !should_recheck(
                &self.agents_offer,
                &self.vault_root,
                self.sidebar.agents_offer_answered,
            )
        {
            return;
        }
        self.check_agents_offer(cx);
    }

    fn check_agents_offer(&mut self, cx: &mut Context<Self>) {
        let root = self.vault_root.clone();
        let generation = self.agents_offer.generation.wrapping_add(1);
        self.agents_offer.generation = generation;
        self.agents_offer.checking = true;
        cx.spawn(async move |this, cx| {
            let folder = root.clone();
            let relevant = cx
                .background_executor()
                .spawn(async move {
                    reader_agents_context::project_folder(&folder)
                        || reader_agents_context::local_t3_running()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.vault_root == root
                    && this.agents_offer.root.as_ref() == Some(&root)
                    && this.agents_offer.generation == generation
                {
                    this.agents_offer.checking = false;
                    this.agents_offer.relevant = relevant;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn agents_offer_slot(&self, cx: &App) -> bool {
        self.has_rules_offer(cx)
            || (!self.single_file
                && !reader_features::enabled(reader_features::Feature::Agents, cx))
    }

    fn show_agents_offer(&self, cx: &App) -> bool {
        self.has_rules_offer(cx)
            || (self.agents_offer_slot(cx)
                && !self.sidebar.agents_offer_answered
                && self.agents_offer.root.as_ref() == Some(&self.vault_root)
                && self.agents_offer.relevant)
    }

    pub(super) fn refresh_logs_offer(&mut self, cx: &mut Context<Self>) {
        let enabled = reader_features::enabled(Feature::Logs, cx);
        if enabled || self.logs_offer.root.as_ref() != Some(&self.vault_root) {
            self.logs_offer = LogsOffer::default();
        }
        if enabled
            || self.single_file
            || self.sidebar.logs_offer_answered
            || self.logs_offer.root.as_ref() == Some(&self.vault_root)
        {
            return;
        }
        let Ok(state) = reader_ui_state::state_directory(cx) else {
            return;
        };
        let root = self.vault_root.clone();
        let folder = root.clone();
        let check = cx.background_executor().spawn(async move {
            okilum_shell_logs::reader_log::has_saved_remote_sources(&state, &folder)
        });
        self.logs_offer = LogsOffer {
            root: Some(root.clone()),
            relevant: false,
            _check: Some(cx.spawn(async move |this, cx| {
                let relevant = check.await;
                let _ = this.update(cx, |this, cx| {
                    if this.vault_root == root && this.logs_offer.root.as_ref() == Some(&root) {
                        this.logs_offer.relevant = relevant;
                        cx.notify();
                    }
                });
            })),
        };
    }

    pub(super) fn contextual_offer_slot(&self, cx: &App) -> bool {
        self.agents_offer_slot(cx)
            || (!self.single_file
                && (!reader_features::enabled(Feature::Logs, cx)
                    || self.sidebar.logs_offer_answered))
    }

    fn show_logs_offer(&self, cx: &App) -> bool {
        !self.single_file
            && !reader_features::enabled(Feature::Logs, cx)
            && !self.sidebar.logs_offer_answered
            && self.logs_offer.root.as_ref() == Some(&self.vault_root)
            && self.logs_offer.relevant
    }

    pub(super) fn render_contextual_offer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.has_rules_offer(cx) {
            return Some(self.render_rules_offer(cx));
        }
        let (feature, id, label_id, enable_id, dismiss_id, question, action, hint) =
            if self.show_agents_offer(cx) {
                (
                    Feature::Agents,
                    "agents-offer",
                    "agents-offer-label",
                    "agents-offer-enable",
                    "agents-offer-dismiss",
                    "Enable Projects?",
                    "Enable",
                    "Show Projects in the title bar. Connect to T3 when you first use it.",
                )
            } else if self.show_logs_offer(cx) {
                (
                    Feature::Logs,
                    "logs-offer",
                    "logs-offer-label",
                    "logs-offer-enable",
                    "logs-offer-dismiss",
                    "Turn on Logs?",
                    "Turn on",
                    "Show Logs in the menu to access this vault's saved log sources.",
                )
            } else {
                return None;
            };
        Some(
            h_flex()
                .id(id)
                .debug_selector(move || id.into())
                .w_full()
                .h(px(32.))
                .px_2()
                .gap_1()
                .items_center()
                .bg(cx.theme().sidebar)
                .child(
                    div()
                        .id(label_id)
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.))
                        .truncate()
                        .child(question)
                        .tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(hint).build(window, cx)
                        }),
                )
                .child(
                    Button::new(enable_id)
                        .debug_selector(move || enable_id.into())
                        .ghost()
                        .small()
                        .label(action)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.enable_contextual_offer(feature, window, cx);
                        })),
                )
                .child(
                    Button::new(dismiss_id)
                        .debug_selector(move || dismiss_id.into())
                        .ghost()
                        .small()
                        .label("Not now")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.answer_contextual_offer(feature, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    /// Whether a save of this absolute path belongs to the open project's
    /// rules scope. Pure path check on the UI thread; no I/O.
    pub(super) fn in_rules_scope(&self, source: &Path, cx: &App) -> bool {
        if self.single_file || !reader_features::enabled(reader_features::Feature::Agents, cx) {
            return false;
        }
        self.project.as_ref().is_some_and(|project| {
            project
                .read(cx)
                .rules_source(&self.vault_root, source, "scope")
                .is_some()
        }) || (!self.project_navigation.t3.entries.is_empty()
            && (source.starts_with(&self.vault_root)
                || self
                    .vault_root
                    .canonicalize()
                    .ok()
                    .zip(source.canonicalize().ok())
                    .is_some_and(|(root, path)| path.starts_with(root))))
    }

    /// Parent save completion hook: pass the successfully saved absolute path
    /// and revision receipt. Never call for buffer changes, conflicts, external
    /// refreshes, unchanged saves or failed saves. No network/I/O occurs here.
    pub(super) fn agents_rules_saved(
        &mut self,
        source: &Path,
        revision: &str,
        cx: &mut Context<Self>,
    ) {
        if self.single_file || !reader_features::enabled(reader_features::Feature::Agents, cx) {
            return;
        }
        self.note_t3_dashboard_rules_saved(source, cx);
        let Some(project) = self.project.clone() else {
            return;
        };
        let Some(saved) = project
            .read(cx)
            .rules_source(&self.vault_root, source, revision)
        else {
            return;
        };
        // Connected: record the offer now. Offline: keep the saved source so
        // the notice explains why nothing can be sent yet.
        let offer = project.read(cx).rules_offer_for(&saved).ok();
        if let Some(ui) = &mut self.agents_offer.rules {
            if ui.root == self.vault_root && ui.project == project {
                if ui.saved == saved {
                    return;
                }
                ui.saved = saved;
                ui.status = None;
                if let Some(offer) = offer {
                    let _ = ui.refresh.saved(offer);
                }
                cx.notify();
                return;
            }
        }
        let mut refresh = okilum_t3::rules_refresh::RulesRefresh::default();
        if let Some(offer) = offer {
            if refresh.saved(offer).is_err() {
                return;
            }
        }
        self.agents_offer.rules = Some(RulesUi {
            lease: Arc::new(()),
            root: self.vault_root.clone(),
            project,
            refresh,
            saved,
            busy: false,
            status: None,
        });
        cx.notify();
    }

    fn has_rules_offer(&self, cx: &App) -> bool {
        !self.single_file
            && reader_features::enabled(reader_features::Feature::Agents, cx)
            && self.agents_offer.rules.as_ref().is_some_and(|ui| {
                ui.root == self.vault_root && self.project.as_ref() == Some(&ui.project)
            })
    }

    /// Mount in the Reader-owned project layout, outside the sidebar (the
    /// sidebar is intentionally absent for an active project). Returns no node
    /// for a different vault/project or when Agents is disabled.
    pub(super) fn render_agents_rules_offer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.has_rules_offer(cx)
            .then(|| self.render_rules_offer(cx))
    }

    fn render_rules_offer(&self, cx: &mut Context<Self>) -> AnyElement {
        let ui = self
            .agents_offer
            .rules
            .as_ref()
            .expect("visible rules offer");
        let readiness = ui.project.read(cx).rules_offer_for(&ui.saved);
        let acknowledged = ui
            .refresh
            .acknowledged()
            .is_some_and(|r| r.offer.source == ui.saved);
        let pending = ui.refresh.pending().is_some();
        let label = ui.status.clone().unwrap_or_else(|| {
            rules_notice(
                &ui.saved.path,
                readiness.as_ref().err().copied(),
                ui.refresh
                    .pending()
                    .is_some_and(|receipt| receipt.offer.source != ui.saved),
            )
        });
        let action = match readiness {
            _ if pending => Some(("Retry", "rules-refresh-send")),
            Ok(_) => Some(("Tell Manager", "rules-refresh-send")),
            Err(project::RulesUnready::Offline) => Some(("Connect", "rules-refresh-connect")),
            Err(project::RulesUnready::NoManager) => None,
        };
        h_flex()
            .id("rules-refresh-offer")
            .debug_selector(|| "rules-refresh-offer".into())
            .w_full()
            .px_2()
            .gap_1()
            .items_center()
            .child(
                div()
                    .id("rules-refresh-label")
                    .debug_selector(|| "rules-refresh-label".into())
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .whitespace_normal()
                    .child(label),
            )
            .when_some(action, |view, (label, id)| {
                view.child(
                    Button::new(id)
                        .debug_selector(move || id.into())
                        .ghost()
                        .small()
                        .label(label)
                        .disabled(ui.busy || (acknowledged && !pending))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.send_rules_offer(window, cx)),
                        ),
                )
            })
            .into_any_element()
    }

    fn send_rules_offer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_rules_offer(cx) {
            return;
        }
        let ui = self
            .agents_offer
            .rules
            .as_mut()
            .expect("visible rules offer");
        if ui.busy {
            return;
        }
        // Resolve the original ambiguous operation first, even if another
        // source revision was saved meanwhile. Never retry with new contents.
        let clicked = match ui.refresh.pending() {
            Some(receipt) => receipt.offer.clone(),
            None => match ui.project.read(cx).rules_offer_for(&ui.saved) {
                Ok(offer) => {
                    // A save made while offline becomes an offer once the
                    // Manager identity is confirmed.
                    let _ = ui.refresh.saved(offer.clone());
                    offer
                }
                Err(project::RulesUnready::Offline) => {
                    ui.status = None;
                    let project = ui.project.clone();
                    project.update(cx, |project, cx| project.connect_for_rules(window, cx));
                    cx.notify();
                    return;
                }
                Err(project::RulesUnready::NoManager) => return,
            },
        };
        let job = match ui
            .project
            .read(cx)
            .rules_send_job(&ui.refresh, &clicked, cx)
        {
            Ok(job) => job,
            Err(error) => {
                ui.status = Some(error.into());
                cx.notify();
                return;
            }
        };
        if let Err(error) = ui.refresh.begin_delivery(&clicked) {
            ui.status = Some(error.into());
            cx.notify();
            return;
        }
        ui.busy = true;
        let root = ui.root.clone();
        let project = ui.project.clone();
        let lease = ui.lease.clone();
        cx.spawn_in(window, async move |this, cx| {
            let delivery = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update_in(cx, |this, _window, cx| {
                let Some(ui) = this.agents_offer.rules.as_mut() else {
                    return;
                };
                if ui.root != root || ui.project != project || !Arc::ptr_eq(&ui.lease, &lease) {
                    return;
                }
                ui.busy = false;
                // Apply only the complete captured durable identity. This also
                // settles a known old pending request after a newer source save.
                if let Some(receipt) = &delivery.receipt {
                    ui.refresh.record_delivery(receipt, delivery.acknowledged);
                }
                ui.refresh.end_delivery(&clicked);
                if ui.refresh.offer() != Some(&clicked) {
                    cx.notify();
                    return;
                }
                ui.status = Some(match delivery.error {
                    Some(error) => {
                        format!("{error}. Delivery is unconfirmed; retry the retained request.")
                    }
                    None => {
                        "Manager accepted the message. Rules reload is not yet confirmed.".into()
                    }
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn enable_contextual_offer(
        &mut self,
        feature: Feature,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let module = match feature {
            Feature::Agents if self.show_agents_offer(cx) => "Agents",
            Feature::Logs if self.show_logs_offer(cx) => "Logs",
            _ => return,
        };
        reader_features::set_enabled(feature, true, cx);
        if !reader_features::enabled(feature, cx) {
            reader_toast::error(
                format!("Could not enable {module}. Check Settings → Features."),
                window,
                cx,
            );
            return;
        }
        self.answer_contextual_offer(feature, cx);
    }

    fn answer_contextual_offer(&mut self, feature: Feature, cx: &mut Context<Self>) {
        match feature {
            Feature::Agents => self.sidebar.agents_offer_answered = true,
            Feature::Logs => self.sidebar.logs_offer_answered = true,
            _ => return,
        }
        self.save_sidebar(cx);
        cx.notify();
    }

    pub(super) fn offer_logs_link(
        &mut self,
        root: PathBuf,
        link: okilum_core::remote_log::link::RemoteLink,
        cx: &mut Context<Self>,
    ) {
        self.logs_link_offer = Some(LogsLinkOffer { root, link });
        cx.notify();
    }

    pub(super) fn show_logs_link_offer(&self, cx: &App) -> bool {
        !reader_features::enabled(Feature::Logs, cx) && self.logs_link_offer.is_some()
    }

    pub(super) fn render_logs_link_offer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.show_logs_link_offer(cx) {
            return None;
        }
        Some(
            h_flex()
                .id("logs-link-offer")
                .debug_selector(|| "logs-link-offer".into())
                .w_full()
                .flex_none()
                .px_4()
                .py_2()
                .gap_2()
                .items_center()
                .border_b_1()
                .border_color(brand::palette(cx).border_subtle)
                .bg(cx.theme().secondary)
                .text_sm()
                .text_color(cx.theme().foreground)
                .child(
                    div()
                        .id("logs-link-offer-label")
                        .debug_selector(|| "logs-link-offer-label".into())
                        .flex_1()
                        .min_w_0()
                        .child("Logs is off. Turn on Logs to open this link."),
                )
                .child(
                    Button::new("logs-link-offer-enable")
                        .debug_selector(|| "logs-link-offer-enable".into())
                        .primary()
                        .small()
                        .label("Turn on Logs")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.accept_logs_link_offer(window, cx);
                        })),
                )
                .child(
                    Button::new("logs-link-offer-dismiss")
                        .debug_selector(|| "logs-link-offer-dismiss".into())
                        .ghost()
                        .small()
                        .label("Not now")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.dismiss_logs_link_offer(cx);
                        })),
                )
                .into_any_element(),
        )
    }

    fn accept_logs_link_offer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.logs_link_offer.is_none() {
            return;
        }
        reader_features::set_enabled(Feature::Logs, true, cx);
        if !reader_features::enabled(Feature::Logs, cx) {
            reader_toast::error(
                "Could not enable Logs. Check Settings \u{2192} Features.",
                window,
                cx,
            );
            return;
        }
        let Some(offer) = self.logs_link_offer.take() else {
            return;
        };
        self.logs_offer = LogsOffer::default();
        cx.notify();
        reader_log::remote::show_link(offer.root, offer.link, crate::linux_sprint::app_id(), cx);
    }

    fn dismiss_logs_link_offer(&mut self, cx: &mut Context<Self>) {
        if self.logs_link_offer.take().is_some() {
            cx.notify();
        }
    }
}

/// Recheck only a finished negative observation of this same root that the
/// user has not answered.
fn should_recheck(offer: &Offer, root: &Path, answered: bool) -> bool {
    offer.root.as_deref() == Some(root) && !offer.relevant && !offer.checking && !answered
}

/// Plain copy for the saved-rules notice. It never claims the Manager was told.
pub(super) fn rules_notice(
    path: &str,
    unready: Option<project::RulesUnready>,
    older_pending: bool,
) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    if older_pending {
        return "An earlier rules request is unconfirmed. Retry it before sending the latest saved rules.".into();
    }
    let start = format!("{name} saved. The running Manager reads its rules only when it starts.");
    match unready {
        None => format!("{start} Ask it to re-read them?"),
        Some(project::RulesUnready::Offline) => {
            format!(
                "{start} It is not connected, so it was not told. Connect to ask it to re-read."
            )
        }
        Some(project::RulesUnready::NoManager) => {
            format!("{start} This project has no Manager set up, so nobody was told.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn activation_rechecks_only_a_settled_negative_for_the_same_root() {
        let root = Path::new("/notes");
        let settled = settled_like(root);
        assert!(should_recheck(&settled, root, false), "positive control");
        assert!(!should_recheck(&settled, root, true), "answered");
        assert!(
            !should_recheck(&settled, Path::new("/other"), false),
            "other root"
        );
        assert!(
            !should_recheck(&Offer::default(), root, false),
            "first check not started"
        );
        for offer in [
            Offer {
                relevant: true,
                ..settled_like(root)
            },
            Offer {
                checking: true,
                ..settled_like(root)
            },
        ] {
            assert!(!should_recheck(&offer, root, false));
        }
    }

    fn settled_like(root: &Path) -> Offer {
        Offer {
            root: Some(root.into()),
            ..Default::default()
        }
    }

    #[gpui::test]
    fn offer_keeps_tree_geometry_and_answers_survive_reopen(cx: &mut TestAppContext) {
        for accept in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("checkout");
            let state = temp.path().join("state");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join(".git"), "gitdir: /unused-worktree-control").unwrap();
            let source = b"# Note\r\nKeep exact bytes.\r\n";
            std::fs::write(root.join("note.md"), source).unwrap();
            cx.update(|cx| {
                crate::test_init(cx);
                reader_features::install(&state, cx);
            });
            let mut entity = None;
            let (_, visual) = cx.add_window_view(|window, cx| {
                let view = cx.new(|cx| {
                    Reader::new(
                        Opts {
                            defer_loading: true,
                            vault: Some(root.clone()),
                            session_directory: Some(state.clone()),
                            ..Default::default()
                        },
                        window,
                        cx,
                    )
                });
                view.update(cx, |view, cx| {
                    view.loading = None;
                    view.vault_root = root.clone();
                    view.vault = Arc::new(Vault::from_note_paths(["note.md".into()]));
                    view.panels.open(reader_layout::Panel::Notes);
                    view.sync_tree();
                    view.load_sidebar_state();
                    // Hold the result so the test observes the exact arrival boundary.
                    view.agents_offer = Offer {
                        root: Some(root.clone()),
                        ..Default::default()
                    };
                    cx.notify();
                });
                entity = Some(view.clone());
                Root::new(view, window, cx)
            });
            visual.run_until_parked();
            assert!(visual.debug_bounds("agents-offer").is_none());
            let before = visual.debug_bounds("sidebar-tree-body").unwrap();
            let reader = entity.unwrap();
            reader.update(visual, |reader, cx| {
                reader.agents_offer.relevant = reader_agents_context::project_folder(&root);
                cx.notify();
            });
            visual.run_until_parked();
            assert!(
                visual.debug_bounds("agents-offer").is_some(),
                "checkout positive control"
            );
            assert_eq!(
                visual.debug_bounds("sidebar-tree-body"),
                Some(before),
                "arrival cannot move the tree"
            );
            assert!(
                !root.join("ops").exists(),
                "an offer never writes project metadata"
            );
            assert!(!reader.read_with(visual, |_, cx| reader_features::enabled(
                reader_features::Feature::Agents,
                cx
            )));
            let button = visual
                .debug_bounds(if accept {
                    "agents-offer-enable"
                } else {
                    "agents-offer-dismiss"
                })
                .unwrap();
            visual.simulate_click(button.center(), Modifiers::default());
            visual.run_until_parked();
            let saved = reader_sidebar::State::load(&reader_sidebar::State::path(&state, &root));
            assert!(saved.agents_offer_answered);
            assert!(visual.debug_bounds("agents-offer").is_none());
            assert_eq!(std::fs::read(root.join("note.md")).unwrap(), source);
            assert_eq!(
                reader.read_with(visual, |_, cx| reader_features::enabled(
                    reader_features::Feature::Agents,
                    cx
                )),
                accept
            );
            assert!(!root.join(".okilum").exists());
            assert!(!root.join("ops").exists());
            if !accept {
                assert_eq!(
                    visual.debug_bounds("sidebar-tree-body"),
                    Some(before),
                    "dismissal cannot move the tree"
                );
            }
            reader.update(visual, |reader, cx| {
                reader.sidebar = saved;
                cx.notify();
            });
            visual.run_until_parked();
            assert!(
                visual.debug_bounds("agents-offer").is_none(),
                "one answer per folder"
            );
            assert!(
                !reader_sidebar::State::load(&reader_sidebar::State::path(
                    &state,
                    &temp.path().join("another-folder")
                ))
                .agents_offer_answered,
                "answer is not shared with a different folder"
            );
        }
    }
}
