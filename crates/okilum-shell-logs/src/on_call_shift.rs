//! On-call shift digest (#22): one read-only refresh over configured Kubernetes
//! scopes and saved Kibana sources, incident cards and English handover copy.
use crate::kubernetes_workspace::backend::Reader;
use crate::prelude::*;
use gpui::ClipboardItem;
use okilum_core::kubernetes::Cancel;
use okilum_core::on_call_shift::{
    assemble, load_profile, render_handover, window_for_profile, IncidentCard, KibanaBinding,
    Profile, RefreshSnapshot, SourceStatus, SuggestedAction, TimeWindow, WindowPreset,
};
use okilum_core::remote_log::{self, transport::ApiKey, Source};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[cfg(feature = "on-call-ui-harness")]
static HARNESS_PANEL_AUTOSTOP_FIRED: AtomicBool = AtomicBool::new(false);

mod backend;
#[cfg(feature = "on-call-ui-harness")]
mod harness;

fn panel_profile(state: &Path, vault: &Path) -> (Profile, Option<String>) {
    #[cfg(feature = "on-call-ui-harness")]
    if std::env::var_os("OKILUM_ON_CALL_HARNESS").is_some()
        || std::env::var_os("OKILUM_ON_CALL_SYNTHETIC").is_some()
    {
        return (Profile::synthetic_pilot(), None);
    }
    match load_profile(state, vault) {
        Ok(profile) => (profile, None),
        Err(error) => {
            diagnostic_error!("Cannot load on-call profile: {error}");
            (
                Profile::empty(),
                Some("Unable to load the on-call profile.".into()),
            )
        }
    }
}

#[cfg(feature = "on-call-ui-harness")]
/// Opens a synthetic on-call window when `OKILUM_ON_CALL_HARNESS` is set.
pub fn harness_open(cx: &mut App) -> bool {
    let mode = match std::env::var("OKILUM_ON_CALL_HARNESS").ok() {
        Some(value) if !value.is_empty() => value,
        _ => return false,
    };
    std::env::set_var("OKILUM_ON_CALL_SYNTHETIC", &mode);
    let vault = std::env::var_os("OKILUM_VAULT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("on-call-ui-harness"));
    show(vault, cx);
    true
}

#[derive(Default)]
struct Windows(std::collections::BTreeMap<String, WindowHandle<Root>>);
impl Global for Windows {}

pub fn show(vault: PathBuf, cx: &mut App) {
    let scope = okilum_core::remote_log::vault_scope(&vault);
    if let Some(handle) = cx
        .try_global::<Windows>()
        .and_then(|w| w.0.get(&scope))
        .copied()
    {
        if handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
        {
            return;
        }
    }
    let state = match reader_ui_state::state_directory(cx) {
        Ok(state) => state,
        Err(error) => {
            diagnostic_error!("Cannot open on-call shift: {error}");
            return;
        }
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(window_state::default_bounds(
            size(px(1200.), px(860.)),
            cx,
        ))),
        window_min_size: Some(size(px(900.), px(600.))),
        ..TitleBar::window_options()
    };
    let key = scope.clone();
    if let Ok(handle) = cx.open_window(options, move |window, cx| {
        window.set_window_title("On-call shift");
        let panel = cx.new(|cx| Panel::new(vault, state, window, cx));
        cx.new(|cx| Root::new(panel, window, cx))
    }) {
        if cx.try_global::<Windows>().is_none() {
            cx.set_global(Windows::default());
        }
        cx.global_mut::<Windows>().0.insert(key, handle);
    }
}

struct Panel {
    vault: PathBuf,
    state: PathBuf,
    profile: Profile,
    reader: Arc<dyn Reader>,
    contexts: Option<Result<okilum_core::kubernetes::Contexts, okilum_core::kubernetes::Failure>>,
    kibana_sources: Vec<Source>,
    selected_k8s: BTreeSet<uuid::Uuid>,
    selected_kibana: BTreeSet<uuid::Uuid>,
    window_preset: WindowPreset,
    busy: bool,
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    k8s_cancel: Option<Cancel>,
    digest_window: Option<TimeWindow>,
    incidents: Vec<IncidentCard>,
    suggested: Vec<SuggestedAction>,
    handover_preview: String,
    status_line: String,
    notice: Option<String>,
    refresh_generation: u64,
    _tasks: Vec<Task<()>>,
}

impl Panel {
    fn new(vault: PathBuf, state: PathBuf, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (profile, notice) = panel_profile(&state, &vault);
        let has_kubernetes = !profile.kubernetes.is_empty();
        let window_preset = profile.window;
        let status_line = if !has_kubernetes && profile.kibana.is_empty() {
            "No on-call sources configured. Add a profile in the app state."
        } else {
            "Not refreshed yet"
        };
        let selected_k8s = profile
            .kubernetes
            .iter()
            .filter(|s| s.enabled)
            .map(|s| s.id)
            .collect();
        let selected_kibana = profile
            .kibana
            .iter()
            .filter(|b| b.enabled)
            .map(|b| b.id)
            .collect();
        let reader = backend::reader();
        let mut panel = Self {
            vault,
            state,
            profile,
            reader: reader.clone(),
            contexts: None,
            kibana_sources: Vec::new(),
            selected_k8s,
            selected_kibana,
            window_preset,
            busy: false,
            cancel: None,
            k8s_cancel: None,
            digest_window: None,
            incidents: Vec::new(),
            suggested: Vec::new(),
            handover_preview: "Refresh to build the shift digest.".into(),
            status_line: status_line.into(),
            notice,
            refresh_generation: 0,
            _tasks: Vec::new(),
        };
        panel.reload_kibana_sources(cx);
        #[cfg(feature = "on-call-ui-harness")]
        if harness::synthetic_kibana_enabled() {
            let cancel = Cancel::new();
            panel.contexts = Some(panel.reader.clone().contexts(&cancel));
            panel.status_line = "Ready to refresh".into();
        }
        if has_kubernetes && panel.contexts.is_none() {
            let receiver = backend::load_contexts(reader);
            let executor = cx.background_executor().clone();
            panel._tasks.push(cx.spawn(async move |this, cx| {
                if let Some(batch) =
                    crate::kubernetes_workspace::backend::next_batch(&receiver, &executor).await
                {
                    if let Some(result) = batch.into_iter().next() {
                        let _ = this.update(cx, |this, cx| {
                            this.contexts = Some(result);
                            this.status_line = "Ready to refresh".into();
                            cx.notify();
                        });
                    }
                }
            }));
        }
        #[cfg(feature = "on-call-ui-harness")]
        panel.schedule_harness_autorefresh(cx);
        panel
    }

    #[cfg(feature = "on-call-ui-harness")]
    fn schedule_harness_autorefresh(&mut self, cx: &mut Context<Self>) {
        if !std::env::var_os("OKILUM_ON_CALL_HARNESS_AUTOREFRESH").is_some() {
            return;
        }
        self.schedule_harness_refresh_after(cx, std::time::Duration::from_millis(2_500));
    }

    #[cfg(feature = "on-call-ui-harness")]
    fn schedule_harness_refresh_after(
        &mut self,
        cx: &mut Context<Self>,
        delay: std::time::Duration,
    ) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| this.start_refresh(cx)).ok();
        })
        .detach();
    }

    #[cfg(feature = "on-call-ui-harness")]
    fn schedule_harness_restart(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            this.update(cx, |this, cx| {
                std::env::set_var("OKILUM_ON_CALL_SYNTHETIC", "pilot");
                this.start_refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    fn reload_kibana_sources(&mut self, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let vault = self.vault.clone();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let sources = executor
                .spawn(async move { remote_log::load_sources(&state, &vault).unwrap_or_default() })
                .await;
            this.update(cx, |this, cx| {
                this.kibana_sources = sources;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn toggle_k8s(&mut self, id: uuid::Uuid, cx: &mut Context<Self>) {
        if self.selected_k8s.contains(&id) {
            self.selected_k8s.remove(&id);
        } else {
            self.selected_k8s.insert(id);
        }
        cx.notify();
    }

    fn toggle_kibana(&mut self, id: uuid::Uuid, cx: &mut Context<Self>) {
        if self.selected_kibana.contains(&id) {
            self.selected_kibana.remove(&id);
        } else {
            self.selected_kibana.insert(id);
        }
        cx.notify();
    }

    fn refresh(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.start_refresh(cx);
    }

    fn start_refresh(&mut self, cx: &mut Context<Self>) {
        if self.busy || (self.selected_k8s.is_empty() && self.selected_kibana.is_empty()) {
            return;
        }
        let contexts = self.contexts.clone();
        self.refresh_generation = self.refresh_generation.wrapping_add(1);
        let generation = self.refresh_generation;
        self.busy = true;
        self.status_line = "Refreshing…".into();
        self.notice = None;
        let cancel = backend::cancellation_flag();
        let k8s_cancel = Cancel::new();
        self.cancel = Some(cancel.clone());
        self.k8s_cancel = Some(k8s_cancel.clone());
        let mut profile = self.profile.clone();
        profile.window = self.window_preset;
        let window_bounds = window_for_profile(&profile, time::OffsetDateTime::now_utc());
        self.digest_window = Some(window_bounds.clone());
        let k8s_ids = self.selected_k8s.clone();
        let kibana_ids = self.selected_kibana.clone();
        #[cfg(feature = "on-call-ui-harness")]
        let reader = backend::reader();
        #[cfg(not(feature = "on-call-ui-harness"))]
        let reader = self.reader.clone();
        self.reader = reader.clone();
        let kibana_sources = self.kibana_sources.clone();
        let vault = self.vault.clone();
        let kibana_plan: Vec<(KibanaBinding, Source)> = self
            .profile
            .kibana
            .iter()
            .filter(|b| kibana_ids.contains(&b.id))
            .filter_map(|binding| {
                self.kibana_sources
                    .iter()
                    .find(|s| s.id == binding.source_id)
                    .map(|saved| (binding.clone(), saved.clone()))
            })
            .collect();
        let executor = cx.background_executor().clone();
        cx.notify();
        #[cfg(feature = "on-call-ui-harness")]
        if let Some(ms) = std::env::var("OKILUM_ON_CALL_HARNESS_AUTOSTOP_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|_| !HARNESS_PANEL_AUTOSTOP_FIRED.swap(true, Ordering::SeqCst))
        {
            self._tasks.push(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(ms))
                    .await;
                this.update(cx, |this, cx| {
                    if this.busy && generation == this.refresh_generation {
                        this.stop_refresh(cx);
                    }
                })
                .ok();
            }));
        }
        self._tasks.push(cx.spawn(async move |this, cx| {
            let mut kibana_jobs = Vec::new();
            #[cfg(feature = "on-call-ui-harness")]
            let synthetic_kibana = harness::synthetic_kibana_enabled();
            #[cfg(not(feature = "on-call-ui-harness"))]
            let synthetic_kibana = false;
            if !synthetic_kibana {
                for (binding, saved) in kibana_plan {
                    let identity = saved.credential_url(&vault);
                    let Some(credentials) =
                        this.update(cx, |_, cx| cx.read_credentials(&identity)).ok()
                    else {
                        continue;
                    };
                    if let Ok(Some((_, bytes))) = credentials.await {
                        if let Ok(key) = ApiKey::new(bytes) {
                            kibana_jobs.push((binding, saved, key));
                        }
                    }
                }
            }
            let mut snapshot = RefreshSnapshot::default();
            for source in profile
                .kubernetes
                .iter()
                .filter(|s| k8s_ids.contains(&s.id))
            {
                if k8s_cancel.is_cancelled() || cancel.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                let outcome = match &contexts {
                    Some(Ok(contexts)) => {
                        backend::refresh_kubernetes(
                            reader.clone(),
                            contexts,
                            source,
                            &k8s_cancel,
                            &cancel,
                            &executor,
                        )
                        .await
                    }
                    Some(Err(failure)) => Err(failure.clone()),
                    None => {
                        snapshot.findings.push(
                            okilum_core::on_call_shift::RawFinding::unknown_kubernetes(
                                &source.region,
                                &source.label,
                                "Kubernetes contexts are not loaded yet",
                            ),
                        );
                        continue;
                    }
                };
                match outcome {
                    Ok(outcome) => {
                        snapshot.kubernetes.push(outcome.digest);
                        snapshot.findings.extend(outcome.findings);
                    }
                    Err(failure) => {
                        if matches!(failure, okilum_core::kubernetes::Failure::Cancelled) {
                            cancel.store(true, std::sync::atomic::Ordering::Release);
                            k8s_cancel.cancel();
                            break;
                        }
                        snapshot.findings.push(
                            okilum_core::on_call_shift::RawFinding::unknown_kubernetes(
                                &source.region,
                                &source.label,
                                SourceStatus::from_kubernetes_failure(&failure).label(),
                            ),
                        );
                    }
                }
            }
            for binding in profile.kibana.iter().filter(|b| kibana_ids.contains(&b.id)) {
                if cancel.load(std::sync::atomic::Ordering::Acquire) || k8s_cancel.is_cancelled() {
                    break;
                }
                let outcome = if synthetic_kibana {
                    Ok(harness::refresh_kibana(binding, &profile, &window_bounds))
                } else {
                    let Some((_, saved, key)) =
                        kibana_jobs.iter().find(|(job, _, _)| job.id == binding.id)
                    else {
                        snapshot.findings.push(
                            okilum_core::on_call_shift::RawFinding::unknown_kibana(
                                &binding.region,
                                if kibana_sources.iter().any(|s| s.id == binding.source_id) {
                                    "Authentication required"
                                } else {
                                    "Unavailable"
                                },
                            ),
                        );
                        continue;
                    };
                    backend::refresh_kibana(
                        saved,
                        binding,
                        &profile,
                        key.clone(),
                        &window_bounds,
                        cancel.clone(),
                        &executor,
                    )
                    .await
                };
                match outcome {
                    Ok(outcome) => {
                        snapshot.kibana.push(outcome.digest);
                        snapshot.findings.extend(outcome.findings);
                    }
                    Err(error) => {
                        if error.to_string().contains("cancelled") {
                            break;
                        }
                        snapshot.findings.push(
                            okilum_core::on_call_shift::RawFinding::unknown_kibana(
                                &binding.region,
                                &error.to_string(),
                            ),
                        );
                    }
                }
            }
            if cancel.load(std::sync::atomic::Ordering::Acquire) || k8s_cancel.is_cancelled() {
                let _ = this.update(cx, |this, cx| {
                    if generation != this.refresh_generation {
                        return;
                    }
                    this.busy = false;
                    this.cancel = None;
                    this.k8s_cancel = None;
                    this.status_line = "Refresh cancelled".into();
                    cx.notify();
                });
                return;
            }
            let now = time::OffsetDateTime::now_utc();
            let (digest, incidents, suggested) = assemble(&profile, snapshot, now);
            let handover = render_handover(&digest, &incidents);
            let status = format!(
                "Refreshed · {} Kubernetes · {} Kibana · {} incidents",
                digest.kubernetes.len(),
                digest.kibana.len(),
                incidents.len()
            );
            let _ = this.update(cx, |this, cx| {
                if generation != this.refresh_generation {
                    return;
                }
                this.busy = false;
                this.cancel = None;
                this.k8s_cancel = None;
                this.incidents = incidents;
                this.suggested = suggested;
                this.handover_preview = handover;
                this.status_line = status;
                cx.notify();
                #[cfg(feature = "on-call-ui-harness")]
                if let Some(path) =
                    std::env::var_os("OKILUM_ON_CALL_HARNESS_READY").map(PathBuf::from)
                {
                    let _ = std::fs::write(path, b"ready\n");
                }
            });
        }));
    }

    fn stop_refresh(&mut self, cx: &mut Context<Self>) {
        self.refresh_generation = self.refresh_generation.wrapping_add(1);
        if let Some(flag) = &self.cancel {
            backend::cancel(flag);
        }
        if let Some(cancel) = self.k8s_cancel.take() {
            cancel.cancel();
        }
        if self.busy {
            self.busy = false;
            self.cancel = None;
            self.status_line = "Refresh cancelled".into();
            cx.notify();
            #[cfg(feature = "on-call-ui-harness")]
            if std::env::var_os("OKILUM_ON_CALL_HARNESS_RESTART").is_some() {
                self.schedule_harness_restart(cx);
            }
        }
    }

    fn copy_handover(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.handover_preview.clone()));
        self.status_line = "Handover copied".into();
        cx.notify();
    }
}

impl Render for Panel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tokens = brand::palette(cx);
        let sources = v_flex()
            .gap_2()
            .p_3()
            .border_b_1()
            .border_color(tokens.border_subtle)
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Sources"),
            )
            .children(self.profile.kubernetes.iter().map(|source| {
                let id = source.id;
                let selected = self.selected_k8s.contains(&id);
                Button::new(format!("k8s-{}", id))
                    .ghost()
                    .label(format!(
                        "Kubernetes · {} · {} / {} / {}",
                        source.label, source.region, source.context, source.namespace
                    ))
                    .selected(selected)
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_k8s(id, cx)))
            }))
            .children(self.profile.kibana.iter().map(|binding| {
                let id = binding.id;
                let selected = self.selected_kibana.contains(&id);
                Button::new(format!("kibana-{}", id))
                    .ghost()
                    .label(format!("Kibana · region {}", binding.region))
                    .selected(selected)
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_kibana(id, cx)))
            }));
        let window_row = h_flex()
            .gap_2()
            .p_3()
            .children(WindowPreset::ALL.map(|preset| {
                let active = self.window_preset == preset;
                kubernetes_workspace::segment(
                    Button::new(preset.label())
                        .label(preset.label())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.window_preset = preset;
                            cx.notify();
                        })),
                    active,
                    cx,
                )
            }));
        let actions = h_flex()
            .gap_2()
            .p_3()
            .child(
                Button::new("refresh")
                    .label(if self.busy {
                        "Refreshing…"
                    } else {
                        "Refresh"
                    })
                    .disabled(
                        self.busy
                            || (self.selected_k8s.is_empty() && self.selected_kibana.is_empty()),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.refresh(window, cx))),
            )
            .child(
                Button::new("stop")
                    .label("Stop")
                    .disabled(!self.busy)
                    .on_click(cx.listener(|this, _, _, cx| this.stop_refresh(cx))),
            )
            .child(
                Button::new("copy-handover")
                    .label("Copy handover")
                    .on_click(cx.listener(|this, _, _, cx| this.copy_handover(cx))),
            );
        let incidents = v_flex()
            .gap_2()
            .p_3()
            .children(self.incidents.iter().enumerate().map(|(index, card)| {
                div()
                    .id(("incident", index))
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(tokens.border_subtle)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{} · {}", card.service, card.region)),
                    )
                    .child(div().text_sm().child(card.impact.clone()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(tokens.text_muted)
                            .child(format!("Next: {}", card.next_action)),
                    )
            }));
        let suggested = v_flex()
            .gap_1()
            .p_3()
            .children(self.suggested.iter().enumerate().map(|(index, action)| {
                div().id(("action", index)).child(
                    div()
                        .text_sm()
                        .child(format!("{} — {}", action.label, action.target)),
                )
            }));
        v_flex()
            .size_full()
            .bg(tokens.surface)
            .text_color(tokens.text)
            .when(cfg!(feature = "on-call-ui-harness"), |panel| {
                panel.capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    let plain = !event.keystroke.modifiers.control
                        && !event.keystroke.modifiers.platform
                        && !event.keystroke.modifiers.alt
                        && !event.keystroke.modifiers.shift;
                    match event.keystroke.key.as_str() {
                        "r" if plain => {
                            this.start_refresh(cx);
                            cx.stop_propagation();
                        }
                        "s" if plain => {
                            this.stop_refresh(cx);
                            cx.stop_propagation();
                        }
                        _ => {}
                    }
                }))
            })
            .child(TitleBar::new().child("On-call shift"))
            .child(sources)
            .child(window_row)
            .child(actions)
            .child(
                div()
                    .px_3()
                    .text_sm()
                    .text_color(tokens.text_muted)
                    .child(self.status_line.clone()),
            )
            .children(self.notice.as_ref().map(|n| {
                div()
                    .px_3()
                    .pb_2()
                    .text_color(tokens.danger)
                    .child(n.clone())
            }))
            .child(
                div()
                    .id("on-call-digest")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .child(
                                div()
                                    .p_3()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Incident cards"),
                            )
                            .child(incidents)
                            .child(
                                div()
                                    .p_3()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Suggested actions (manual only)"),
                            )
                            .child(suggested)
                            .child(
                                div()
                                    .p_3()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Handover preview"),
                            )
                            .child(
                                div()
                                    .px_3()
                                    .pb_4()
                                    .text_sm()
                                    .child(self.handover_preview.clone()),
                            ),
                    ),
            )
    }
}
