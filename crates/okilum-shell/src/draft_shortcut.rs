use super::*;
use gpui_component::{
    button::Button,
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use serde::{Deserialize, Serialize};
use std::io::Write as _;

#[cfg(target_os = "linux")]
mod gnome;
#[cfg(target_os = "linux")]
mod hyprland;
#[cfg(target_os = "linux")]
mod kde;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
pub(crate) use hyprland::{
    owned_for_uninstall as hyprland_binding_files, remove_for_uninstall as remove_hyprland_binding,
};
#[cfg(target_os = "linux")]
pub(crate) use wayland::activate_wayland;

#[cfg(target_os = "linux")]
const DEFAULT: &str = "Ctrl+Alt+N";
#[cfg(target_os = "macos")]
const DEFAULT: &str = "Ctrl+Alt+Cmd+N";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Shortcut {
    control: bool,
    alt: bool,
    shift: bool,
    super_key: bool,
    key: u8,
}

impl Shortcut {
    fn parse(text: &str) -> anyhow::Result<Self> {
        let mut parts = text.split('+').map(str::trim);
        let key = parts.next_back().unwrap_or_default().as_bytes();
        let [key] = key else {
            anyhow::bail!("Use one letter or digit as the last key")
        };
        anyhow::ensure!(
            key.is_ascii_alphanumeric(),
            "Use one letter or digit as the last key"
        );
        let mut shortcut = Self {
            control: false,
            alt: false,
            shift: false,
            super_key: false,
            key: key.to_ascii_uppercase(),
        };
        for modifier in parts {
            let flag = match modifier.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => &mut shortcut.control,
                "alt" | "option" => &mut shortcut.alt,
                "shift" => &mut shortcut.shift,
                "cmd" | "command" | "super" | "meta" => &mut shortcut.super_key,
                _ => anyhow::bail!("Use Ctrl, Alt, Shift or {}", super_label()),
            };
            anyhow::ensure!(!*flag, "Use each modifier once");
            *flag = true;
        }
        anyhow::ensure!(
            shortcut.control || shortcut.alt || shortcut.super_key,
            "Include Ctrl, Alt or {}",
            super_label()
        );
        Ok(shortcut)
    }

    fn format(self, modifiers: [&str; 4], separator: &str, lower: bool) -> String {
        let key = char::from(if lower {
            self.key.to_ascii_lowercase()
        } else {
            self.key
        })
        .to_string();
        [self.control, self.alt, self.shift, self.super_key]
            .into_iter()
            .zip(modifiers)
            .filter_map(|(active, name)| active.then_some(name))
            .chain(std::iter::once(key.as_str()))
            .collect::<Vec<_>>()
            .join(separator)
    }

    fn label(self) -> String {
        self.format(["Ctrl", "Alt", "Shift", super_label()], "+", false)
    }

    #[cfg(target_os = "linux")]
    fn gnome(self) -> String {
        self.format(["<Control>", "<Alt>", "<Shift>", "<Super>"], "", true)
    }

    #[cfg(target_os = "linux")]
    fn portal(self) -> String {
        self.format(["CTRL", "ALT", "SHIFT", "LOGO"], "+", true)
    }

    #[cfg(target_os = "linux")]
    fn kde(self) -> i32 {
        // Qt::KeyboardModifier | Qt::Key, serialized as QKeySequence.
        i32::from(self.key)
            | (i32::from(self.shift) << 25)
            | (i32::from(self.control) << 26)
            | (i32::from(self.alt) << 27)
            | (i32::from(self.super_key) << 28)
    }
}

const fn super_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Super"
    }
}

#[cfg(target_os = "linux")]
use okilum_shell_platform::draft_shortcut_uninstall::{Desktop, Kind, PersistentBinding, Removal};

#[derive(Clone, Deserialize, Serialize)]
struct Preference {
    enabled: bool,
    combination: String,
    #[cfg(target_os = "linux")]
    backend: Option<Kind>,
}

impl Default for Preference {
    fn default() -> Self {
        Self {
            enabled: false,
            combination: DEFAULT.into(),
            #[cfg(target_os = "linux")]
            backend: None,
        }
    }
}

struct State {
    path: PathBuf,
    preference: Preference,
    busy: bool,
    error: Option<String>,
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

pub(crate) fn install(session: Option<PathBuf>, cx: &mut App) {
    #[cfg(target_os = "macos")]
    {
        let (send, receive) = async_channel::unbounded();
        macos::install(send, session.clone(), cx);
        let session = session.clone();
        cx.spawn(async move |cx| {
            while let Ok(token) = receive.recv().await {
                cx.update(|cx| open(session.clone(), token, cx));
            }
        })
        .detach();
    }

    let Some(directory) = session
        .clone()
        .or_else(|| reader_history::state_directory().ok())
    else {
        return;
    };
    let path = directory.join("draft-shortcut.json");
    let (preference, error) = match read_preference(&path) {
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
    let needs_setup = preference.enabled;
    #[cfg(target_os = "linux")]
    let needs_setup = needs_setup || preference.backend.is_some();
    if needs_setup {
        apply(preference, false, cx);
    }
}

fn read_preference(path: &Path) -> anyhow::Result<Preference> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Preference::default()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn describe_binding(binding: &PersistentBinding) -> String {
    binding.describe(kde::desktop_path().ok().as_deref())
}

#[cfg(target_os = "linux")]
pub(crate) fn remove_binding(binding: &PersistentBinding) -> anyhow::Result<Removal> {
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

fn open(session_directory: Option<PathBuf>, token: Option<String>, cx: &mut App) {
    reader_startup::open_new_draft(
        Opts {
            session_directory,
            draft_activation_token: token,
            ..Default::default()
        },
        cx,
    );
}

fn persist(path: &Path, value: &Preference) -> anyhow::Result<()> {
    use anyhow::Context as _;
    let parent = path
        .parent()
        .context("Shortcut settings folder is unavailable")?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn apply(next: Preference, user_change: bool, cx: &mut App) {
    let state = cx.global_mut::<State>();
    let previous = state.preference.clone();
    let result = (|| -> anyhow::Result<()> {
        let key = Shortcut::parse(&next.combination)?;
        if user_change {
            persist(&state.path, &next)?;
        }
        if let Err(error) = macos::set(next.enabled.then_some(key)) {
            if user_change {
                persist(&state.path, &previous)?;
            }
            return Err(error);
        }
        Ok(())
    })();
    match result {
        Ok(()) => {
            state.preference = next;
            state.error = None;
        }
        Err(error) => state.error = Some(error.to_string()),
    }
}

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

/// What a Linux change leaves for Settings.
#[cfg(target_os = "linux")]
struct Applied {
    portal: Option<std::sync::Arc<linux::Portal>>,
    /// Shown in place of success: the change is stored but not active yet.
    notice: Option<String>,
}

#[cfg(target_os = "linux")]
async fn apply_linux(
    next: &mut Preference,
    previous: &Preference,
    path: &Path,
    portal: Option<&linux::Portal>,
    user_change: bool,
) -> anyhow::Result<Applied> {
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

/// A Save interrupted after the Hyprland binding changed but before the
/// setting was stored leaves the binding newer than `draft-shortcut.json`.
/// The binding is what the key does, so the setting follows it.
#[cfg(target_os = "linux")]
fn reconcile(
    next: &mut Preference,
    installed: Option<Shortcut>,
    path: &Path,
) -> anyhow::Result<()> {
    if let Some(key) = installed {
        if Shortcut::parse(&next.combination).ok() != Some(key) {
            next.combination = key.label();
            persist(path, next)?;
        }
    }
    Ok(())
}

/// Runs the binding `change` and stores `draft-shortcut.json` around it, so
/// the stored combination never names a key the binding does not have:
/// - Enable and key change store `next` only after `change` applied it. A
///   Hyprland [`hyprland::reload_is_pending`] result counts as applied: the
///   binding has the new key, the reload record stays, and its message is
///   the notice. Before the change only a new backend is recorded, with the
///   previous combination, so a launch after an interruption still finds
///   (and for a disabled shortcut removes) what was written. A failure
///   stores `previous` again, unless an incomplete Hyprland rollback left
///   files changed; then the recorded backend stays and the next launch
///   reports or removes what is left.
/// - Disable stores its intent (`enabled: false`, backend kept) first, so an
///   interrupted removal is finished at the next launch, and clears the
///   backend once the binding is gone. A pending Hyprland reload keeps the
///   backend so the next launch can check that the removal took effect.
#[cfg(target_os = "linux")]
async fn store(
    next: &mut Preference,
    previous: &Preference,
    path: &Path,
    user_change: bool,
    change: impl std::future::Future<Output = anyhow::Result<Option<std::sync::Arc<linux::Portal>>>>,
) -> anyhow::Result<Applied> {
    let intent = match user_change {
        false => None,
        true if next.enabled => (previous.backend != next.backend).then(|| Preference {
            backend: next.backend,
            ..previous.clone()
        }),
        true => Some(next.clone()),
    };
    if let Some(intent) = &intent {
        persist(path, intent)?;
    }
    let (portal, notice) = match change.await {
        Ok(portal) => (portal, None),
        Err(error) if hyprland::reload_is_pending(&error) => (None, Some(error.to_string())),
        Err(error) => {
            if intent.is_some() && !hyprland::rollback_incomplete(&error) {
                persist(path, previous)?;
            }
            return Err(error);
        }
    };
    if user_change && next.enabled {
        persist(path, next).map_err(|error| {
            anyhow::anyhow!(
                "The shortcut changed, but Okilum could not save the setting: {error:#}"
            )
        })?;
    }
    if !next.enabled && notice.is_none() && next.backend.take().is_some() {
        // The disabled intent is already durable. A later launch can repeat
        // the removal if clearing the recorded backend failed.
        persist(path, next).unwrap_or_else(|error| {
            diagnostic_error!("Could not clear the shortcut backend: {error:#}");
        });
    }
    Ok(Applied { portal, notice })
}

pub(crate) struct Panel {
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
        let description = "Opens a Markdown draft while Okilum is running.";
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

pub(crate) fn panel(window: &mut Window, cx: &mut App) -> Option<Entity<Panel>> {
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

/// Review 105767 finding 2: `draft-shortcut.json` never names a key the
/// binding does not have, whatever moment Okilum stops at.
#[cfg(all(test, target_os = "linux"))]
mod store_tests {
    use super::*;
    use ::core::prelude::v1::test;
    use okilum_shell_platform::draft_shortcut_hyprland::ReloadPending;

    fn preference(enabled: bool, combination: &str, backend: Option<Kind>) -> Preference {
        Preference {
            enabled,
            combination: combination.into(),
            backend,
        }
    }

    fn stored(path: &Path) -> (bool, String, Option<Kind>) {
        let value = read_preference(path).unwrap();
        (value.enabled, value.combination, value.backend)
    }

    type Change = anyhow::Result<Option<std::sync::Arc<linux::Portal>>>;

    /// Runs `store` for `next` over `previous` (already stored). `change`
    /// sees what is stored at the moment the binding changes, as a launch
    /// after a crash there would.
    fn run(
        previous: &Preference,
        mut next: Preference,
        change: impl FnOnce(&Path) -> Change,
    ) -> (anyhow::Result<Applied>, (bool, String, Option<Kind>)) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("draft-shortcut.json");
        persist(&path, previous).unwrap();
        let result = futures::executor::block_on(store(&mut next, previous, &path, true, async {
            change(&path)
        }));
        (result, stored(&path))
    }

    #[test]
    fn draft_shortcut_key_change_is_stored_after_the_binding_changed() {
        let previous = preference(true, "Ctrl+Alt+N", Some(Kind::Hyprland));
        let next = preference(true, "Ctrl+Alt+M", Some(Kind::Hyprland));
        let old = (true, "Ctrl+Alt+N".to_owned(), Some(Kind::Hyprland));
        let new = (true, "Ctrl+Alt+M".to_owned(), Some(Kind::Hyprland));

        // Applied: stored afterwards; before the change the old key is stored.
        let (result, after) = run(&previous, next.clone(), |path| {
            assert_eq!(stored(path), old, "stored before the binding changed");
            Ok(None)
        });
        assert!(result.unwrap().notice.is_none());
        assert_eq!(after, new);

        // Failed or undone: the old key stays and the error is shown.
        let (result, after) = run(&previous, next.clone(), |_| Err(anyhow::anyhow!("busy")));
        assert!(result.is_err());
        assert_eq!(after, old);

        // Written, reload pending: the new key is stored and the pending
        // message is shown instead of success.
        let (result, after) = run(&previous, next, |_| Err(ReloadPending.into()));
        let notice = result.unwrap().notice.unwrap();
        assert!(notice.contains("after Hyprland reloads"), "{notice}");
        assert_eq!(after, new);
    }

    #[test]
    fn draft_shortcut_first_enable_records_only_the_backend_before_the_change() {
        let previous = preference(false, "Ctrl+Alt+N", None);
        let next = preference(true, "Ctrl+Alt+M", Some(Kind::Hyprland));
        let intent = (false, "Ctrl+Alt+N".to_owned(), Some(Kind::Hyprland));
        let (result, after) = run(&previous, next.clone(), |path| {
            // A crash here: the next launch removes what was written.
            assert_eq!(stored(path), intent);
            Err(anyhow::anyhow!("busy"))
        });
        assert!(result.is_err());
        assert_eq!(after, (false, "Ctrl+Alt+N".to_owned(), None));
        let (result, after) = run(&previous, next, |_| Ok(None));
        assert!(result.is_ok());
        assert_eq!(after, (true, "Ctrl+Alt+M".to_owned(), Some(Kind::Hyprland)));
    }

    #[test]
    fn draft_shortcut_disable_keeps_hyprland_backend_until_checked() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("draft-shortcut.json");
        let previous = preference(true, "Ctrl+Alt+N", Some(Kind::Hyprland));
        let mut next = preference(false, "Ctrl+Alt+N", Some(Kind::Hyprland));
        let intent = (false, "Ctrl+Alt+N".to_owned(), Some(Kind::Hyprland));
        persist(&path, &previous).unwrap();
        let result = futures::executor::block_on(store(&mut next, &previous, &path, true, async {
            assert_eq!(stored(&path), intent);
            Err(ReloadPending.into())
        }));
        assert!(result.unwrap().notice.is_some());
        assert_eq!(next.backend, Some(Kind::Hyprland));
        assert_eq!(stored(&path), intent);

        let previous = read_preference(&path).unwrap();
        let mut next = previous.clone();
        let result =
            futures::executor::block_on(store(&mut next, &previous, &path, false, async {
                Err(anyhow::anyhow!("Hyprland kept the binding"))
            }));
        assert!(result.is_err());
        assert_eq!(stored(&path), intent);

        let result =
            futures::executor::block_on(store(&mut next, &previous, &path, false, async {
                Ok(None)
            }));
        assert!(result.unwrap().notice.is_none());
        assert_eq!(next.backend, None);
        assert_eq!(stored(&path), (false, "Ctrl+Alt+N".to_owned(), None));
    }

    #[test]
    fn draft_shortcut_refresh_adopts_the_installed_key() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("draft-shortcut.json");
        let mut next = preference(true, "Ctrl+Alt+N", Some(Kind::Hyprland));
        persist(&path, &next).unwrap();
        reconcile(&mut next, None, &path).unwrap();
        reconcile(
            &mut next,
            Some(Shortcut::parse("ctrl+alt+n").unwrap()),
            &path,
        )
        .unwrap();
        assert_eq!(stored(&path).1, "Ctrl+Alt+N");
        // Stopped after the binding became M but before the setting was stored.
        reconcile(
            &mut next,
            Some(Shortcut::parse("Ctrl+Alt+M").unwrap()),
            &path,
        )
        .unwrap();
        assert_eq!(next.combination, "Ctrl+Alt+M");
        assert_eq!(stored(&path).1, "Ctrl+Alt+M");
    }
}
