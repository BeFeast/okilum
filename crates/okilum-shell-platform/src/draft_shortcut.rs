//! The system shortcut for New draft (#3473): its saved preference, the desktop
//! or agent that holds the key, and the Settings panel. The app passes in how a
//! draft opens.
#[cfg(target_os = "macos")]
use crate::after_first_frame;
use crate::prelude::*;
use gpui_component::{
    button::Button,
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use okilum_shell_kit::reader_history;

#[cfg(target_os = "linux")]
mod hyprland;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
pub use hyprland::{
    owned_for_uninstall as hyprland_binding_files, remove_for_uninstall as remove_hyprland_binding,
};
#[cfg(target_os = "linux")]
pub use wayland::activate_wayland;

#[cfg(target_os = "macos")]
use okilum_draft_shortcut::{BindingStatus, Preference};

use crate::draft_shortcut_keys::Shortcut;
#[cfg(target_os = "linux")]
use crate::draft_shortcut_keys::{read_preference, Preference};
#[cfg(target_os = "linux")]
use crate::{draft_shortcut_gnome as gnome, draft_shortcut_kde as kde};

#[cfg(target_os = "linux")]
use crate::draft_shortcut_uninstall::{Desktop, Kind, PersistentBinding, Removal};

struct State {
    path: PathBuf,
    preference: Preference,
    busy: bool,
    error: Option<String>,
    #[cfg(target_os = "macos")]
    macos: BindingStatus,
    #[cfg(target_os = "linux")]
    output: async_channel::Sender<Event>,
    #[cfg(target_os = "linux")]
    portal: Option<std::sync::Arc<linux::Portal>>,
    #[cfg(target_os = "linux")]
    portal_description: String,
    #[cfg(target_os = "linux")]
    listener: Option<Task<()>>,
}

impl gpui::Global for State {}

#[cfg(target_os = "linux")]
enum Event {
    Open(Option<String>),
    PortalDescription(String),
}

/// Opens a new draft for a session directory, with the desktop's activation token.
pub type OpenDraft = fn(Option<PathBuf>, Option<String>, &mut App);

pub fn install(session: Option<PathBuf>, open: OpenDraft, cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        let (send, receive) = async_channel::unbounded();
        macos::install(send, session.clone(), open, cx);
        let session = session.clone();
        cx.spawn(async move |cx| {
            while let Ok(token) = receive.recv().await {
                cx.update(|cx| open(session.clone(), token, cx));
            }
        })
        .detach();
    }

    #[cfg(target_os = "macos")]
    let isolated = session.is_some() || reader_history::isolated_state_directory().is_some();
    let Some(directory) = session
        .clone()
        .or_else(|| reader_history::state_directory().ok())
    else {
        return;
    };
    let path = directory.join("draft-shortcut.json");
    #[cfg(target_os = "macos")]
    let loaded = okilum_draft_shortcut::load(&path);
    #[cfg(target_os = "linux")]
    let loaded = read_preference(&path);
    let (preference, error) = match loaded {
        Ok(preference) => (preference, None),
        Err(error) => (Preference::default(), Some(error.to_string())),
    };
    #[cfg(target_os = "linux")]
    let (output, input) = async_channel::unbounded();
    cx.set_global(State {
        path,
        preference: preference.clone(),
        busy: false,
        error,
        #[cfg(target_os = "macos")]
        macos: BindingStatus::new(isolated),
        #[cfg(target_os = "linux")]
        output,
        #[cfg(target_os = "linux")]
        portal: None,
        #[cfg(target_os = "linux")]
        portal_description: String::new(),
        #[cfg(target_os = "linux")]
        listener: None,
    });
    #[cfg(target_os = "linux")]
    cx.spawn(async move |cx| {
        while let Ok(event) = input.recv().await {
            cx.update(|cx| match event {
                Event::Open(token) if cx.global::<State>().portal.is_some() => {
                    open(session.clone(), token, cx)
                }
                Event::Open(_) => (),
                Event::PortalDescription(description) => {
                    cx.global_mut::<State>().portal_description = description
                }
            });
        }
    })
    .detach();
    #[cfg(target_os = "linux")]
    if preference.enabled || preference.backend.is_some() {
        apply(preference, false, cx);
    }
    #[cfg(target_os = "macos")]
    after_first_frame::run_once(after_first_frame::Moment::FirstFrame, cx, macos::start);
}

#[cfg(target_os = "linux")]
pub fn describe_binding(binding: &PersistentBinding) -> String {
    binding.describe(kde::desktop_path().ok().as_deref())
}

#[cfg(target_os = "linux")]
pub fn remove_binding(binding: &PersistentBinding) -> anyhow::Result<Removal> {
    binding.remove_with(&mut SystemDesktop)
}

#[cfg(target_os = "linux")]
struct SystemDesktop;

#[cfg(target_os = "linux")]
impl Desktop for SystemDesktop {
    fn remove_gnome(&mut self) -> anyhow::Result<bool> {
        gnome::remove(&mut gnome::GSettings)
    }

    fn remove_kde(&mut self) -> anyhow::Result<Option<PathBuf>> {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()?
            .block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(5), kde::remove()).await?
            })
    }
}

#[cfg(target_os = "linux")]
use crate::draft_shortcut_store::{reconcile, store, Applied};

#[cfg(target_os = "macos")]
use macos::apply;

#[cfg(target_os = "linux")]
fn apply(mut next: Preference, user_change: bool, cx: &mut App) {
    let state = cx.global_mut::<State>();
    if state.busy {
        return;
    }
    state.busy = true;
    state.error = None;
    let previous = state.preference.clone();
    let path = state.path.clone();
    let portal = state.portal.clone();
    let output = state.output.clone();
    let changing = cx.background_executor().spawn(async move {
        let result = apply_linux(&mut next, &previous, &path, portal.as_deref(), user_change).await;
        (next, result)
    });
    cx.spawn(async move |cx| {
        let (next, result) = changing.await;
        cx.update(|cx| {
            let state = cx.global_mut::<State>();
            state.busy = false;
            match result {
                Ok(Applied { portal, notice }) => {
                    let executor = cx.background_executor().clone();
                    let listener = portal.clone().map(|portal| {
                        executor.spawn(async move {
                            if let Err(error) = portal.listen(output).await {
                                diagnostic_error!("New draft shortcut portal: {error:#}");
                            }
                        })
                    });
                    let state = cx.global_mut::<State>();
                    state.preference = next;
                    state.error = notice;
                    state.portal_description = portal
                        .as_ref()
                        .map_or_else(String::new, |portal| portal.description.clone());
                    state.portal = portal;
                    state.listener = listener;
                }
                Err(error) => state.error = Some(error.to_string()),
            }
        });
    })
    .detach();
}

#[cfg(target_os = "linux")]
async fn apply_linux(
    next: &mut Preference,
    previous: &Preference,
    path: &Path,
    portal: Option<&linux::Portal>,
    user_change: bool,
) -> anyhow::Result<Applied<std::sync::Arc<linux::Portal>>> {
    let key = Shortcut::parse(&next.combination)?;
    let backend = if next.enabled {
        if !user_change {
            // The desktop retains the binding. Update only its launch target.
            let done = |()| Applied {
                portal: None,
                notice: None,
            };
            match previous.backend {
                Some(Kind::Gnome) => return gnome::refresh().map(done),
                Some(Kind::Kde) => return kde::refresh().map(done),
                Some(Kind::Hyprland) => {
                    reconcile(next, hyprland::installed(), path)?;
                    return Ok(Applied {
                        portal: None,
                        notice: hyprland::refresh(path).err().map(|error| error.to_string()),
                    });
                }
                _ => {}
            }
        }
        Some(linux::Backend::select(previous.backend).await?)
    } else {
        None
    };
    // Keep the backend in the disable intent until its owned binding has
    // been removed. A launch after interruption can then finish the removal.
    next.backend = backend
        .as_ref()
        .map_or(previous.backend, |backend| Some(backend.kind()));
    let recorded = previous.backend;
    let change = async move {
        match backend {
            Some(backend) => backend.bind(key, path).await,
            None => linux::disable(recorded, portal, path).await.map(|()| None),
        }
    };
    store(next, previous, path, user_change, change).await
}

pub struct Panel {
    input: Entity<InputState>,
}

impl Panel {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let value = cx.global::<State>().preference.combination.clone();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
        cx.observe_global::<State>(|_, cx| cx.notify()).detach();
        Self { input }
    }

    fn save(&self, enabled: bool, cx: &mut Context<Self>) {
        let mut next = cx.global::<State>().preference.clone();
        next.enabled = enabled;
        if enabled || !cx.global::<State>().preference.enabled {
            match Shortcut::parse(self.input.read(cx).value().as_str()) {
                Ok(shortcut) => next.combination = shortcut.label(),
                Err(error) => {
                    cx.global_mut::<State>().error = Some(error.to_string());
                    return;
                }
            }
        }
        apply(next, true, cx);
    }

    #[cfg(target_os = "linux")]
    fn configure(cx: &mut App) {
        let Some(portal) = cx.global::<State>().portal.clone() else {
            return;
        };
        let configuring = cx
            .background_executor()
            .spawn(async move { portal.configure().await });
        cx.spawn(async move |cx| {
            if let Err(error) = configuring.await {
                cx.update(|cx| cx.global_mut::<State>().error = Some(error.to_string()));
            }
        })
        .detach();
    }
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = cx.global::<State>();
        let enabled = state.preference.enabled;
        let busy = state.busy;
        #[cfg(target_os = "linux")]
        let portal = state.portal.clone();
        #[cfg(target_os = "linux")]
        let portal_description = state.portal_description.clone();
        #[cfg(target_os = "macos")]
        let description = state.macos.description(enabled);
        #[cfg(target_os = "linux")]
        let description = match state.preference.backend {
            Some(Kind::Portal) => {
                "The desktop portal handles this shortcut while Okilum is running."
            }
            Some(Kind::Gnome | Kind::Kde | Kind::Hyprland) => {
                "This desktop shortcut can also start Okilum."
            }
            None => "Opens a Markdown draft. Startup support depends on your desktop.",
        };
        #[cfg(target_os = "linux")]
        let editing = portal.is_none();
        #[cfg(target_os = "macos")]
        let editing = true;
        let value = self.input.read(cx).value();
        let combination_changed = value.as_str() != state.preference.combination;
        let error = state.error.clone();
        v_flex()
            .gap_2()
            .child("System shortcut for New draft")
            .child(description)
            .children(editing.then(|| Input::new(&self.input).disabled(busy)))
            .child(h_flex().gap_2()
                .child(Button::new("draft-shortcut-toggle")
                    .label(if enabled { "Turn off" } else { "Turn on" })
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, _, cx| this.save(!enabled, cx))))
                .children((editing && combination_changed).then(|| {
                    Button::new("draft-shortcut-save")
                        .label("Save combination")
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, _, cx| this.save(enabled, cx)))
                })))
            .children(error.map(|error| div().text_sm().child(error)))
            .children(busy.then_some("Updating system shortcut…"))
            .children({
                #[cfg(target_os = "linux")]
                { portal.map(|portal| {
                    v_flex().gap_2()
                        .child(portal_description)
                        .children(portal.can_configure().then(|| Button::new("draft-shortcut-configure")
                            .label("Change in desktop settings")
                            .disabled(busy)
                            .on_click(|_, _, cx| Self::configure(cx))))
                        .children((!portal.can_configure()).then_some("Change the combination in your desktop’s global shortcut settings."))
                }) }
                #[cfg(target_os = "macos")]
                { None::<gpui::Div> }
            })
    }
}

pub fn panel(window: &mut Window, cx: &mut App) -> Option<Entity<Panel>> {
    cx.has_global::<State>()
        .then(|| cx.new(|cx| Panel::new(window, cx)))
}

#[cfg(test)]
mod shortcut_tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn draft_shortcut_parses_aliases_and_requires_a_unique_modifier() {
        let shortcut = Shortcut::parse("option + Control + n").unwrap();
        assert_eq!(shortcut.label(), "Ctrl+Alt+N");
        for invalid in ["n", "Shift+n", "Ctrl+Control+n", "Ctrl+é", "Ctrl+F12"] {
            assert!(Shortcut::parse(invalid).is_err(), "{invalid}");
        }
    }
}
