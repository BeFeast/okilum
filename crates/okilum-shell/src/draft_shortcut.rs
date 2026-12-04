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
mod kde;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod wayland;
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
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
enum Kind {
    Portal,
    Gnome,
    Kde,
}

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

/// A desktop-owned New draft binding that outlives Okilum, which
/// `--uninstall-data` removes before it purges the preference recording it.
#[cfg(target_os = "linux")]
pub(crate) struct PersistentBinding {
    file: PathBuf,
    recorded: Recorded,
}

#[cfg(target_os = "linux")]
enum Recorded {
    Gnome,
    Kde,
    /// Malformed, or written by a build with a backend this one lacks.
    Unreadable(String),
}

/// What removing a [`PersistentBinding`] did, for the uninstall report.
#[cfg(target_os = "linux")]
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Removal {
    pub(crate) removed: Vec<String>,
    pub(crate) warnings: Vec<String>,
}

#[cfg(target_os = "linux")]
const GNOME_ITEM: &str = "New draft shortcut in GNOME (custom shortcut \"Okilum: New draft\")";

#[cfg(target_os = "linux")]
fn kde_item(path: &Path) -> String {
    format!("{} (New draft shortcut in KDE)", path.display())
}

/// The binding recorded in `state`. A portal binding has nothing for
/// Okilum to remove: the portal keeps its own record and offers no unbind.
#[cfg(target_os = "linux")]
pub(crate) fn persistent_binding(state: &Path) -> Option<PersistentBinding> {
    let file = state.join("draft-shortcut.json");
    let recorded = match read_preference(&file) {
        Ok(preference) => match preference.backend {
            Some(Kind::Gnome) => Recorded::Gnome,
            Some(Kind::Kde) => Recorded::Kde,
            Some(Kind::Portal) | None => return None,
        },
        Err(error) => Recorded::Unreadable(format!("{error:#}")),
    };
    Some(PersistentBinding { file, recorded })
}

#[cfg(target_os = "linux")]
trait Desktop {
    /// True when Okilum's custom shortcut was there.
    fn remove_gnome(&mut self) -> anyhow::Result<bool>;
    /// The marker-bearing file that was removed, if any.
    fn remove_kde(&mut self) -> anyhow::Result<Option<PathBuf>>;
}

#[cfg(target_os = "linux")]
struct SystemDesktop;

#[cfg(target_os = "linux")]
impl Desktop for SystemDesktop {
    fn remove_gnome(&mut self) -> anyhow::Result<bool> {
        gnome::remove()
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
impl PersistentBinding {
    pub(crate) fn file(&self) -> &Path {
        &self.file
    }

    /// One line for the uninstall confirmation list.
    pub(crate) fn describe(&self) -> String {
        match &self.recorded {
            Recorded::Gnome => GNOME_ITEM.into(),
            Recorded::Kde => kde::desktop_path().map_or_else(
                |_| "New draft shortcut in KDE".into(),
                |path| kde_item(&path),
            ),
            Recorded::Unreadable(reason) => format!(
                "Any Okilum New draft shortcut in GNOME or KDE ({} could not be read: {reason})",
                self.file.display()
            ),
        }
    }

    pub(crate) fn remove(&self) -> anyhow::Result<Removal> {
        self.remove_with(&mut SystemDesktop)
    }

    fn remove_with(&self, desktop: &mut impl Desktop) -> anyhow::Result<Removal> {
        let mut removal = Removal::default();
        match &self.recorded {
            Recorded::Gnome => {
                if desktop.remove_gnome()? {
                    removal.removed.push(GNOME_ITEM.into());
                }
            }
            Recorded::Kde => removal
                .removed
                .extend(desktop.remove_kde()?.as_deref().map(kde_item)),
            Recorded::Unreadable(reason) => {
                let file = self.file.display();
                // The backend is unknown. KDE's marker file proves an owned
                // binding exists, so a failure there stops uninstall.
                match desktop.remove_kde() {
                    Ok(path) => removal.removed.extend(path.as_deref().map(kde_item)),
                    Err(error) => anyhow::bail!(
                        "{file} could not be read ({reason}), and the KDE shortcut it may record could not be removed: {error:#}"
                    ),
                }
                // Without GNOME (no gsettings or schema) this check fails on
                // every other desktop, so it only warns.
                match desktop.remove_gnome() {
                    Ok(true) => removal.removed.push(GNOME_ITEM.into()),
                    Ok(false) => {}
                    Err(error) => removal.warnings.push(format!(
                        "{file} could not be read ({reason}), and GNOME could not be checked for an Okilum New draft shortcut: {error:#}. If GNOME Settings → Keyboard → Custom Shortcuts still lists \"Okilum: New draft\", remove it there."
                    )),
                }
            }
        }
        Ok(removal)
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
                Ok(portal) => {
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
) -> anyhow::Result<Option<std::sync::Arc<linux::Portal>>> {
    let key = Shortcut::parse(&next.combination)?;
    let backend = if next.enabled {
        if !user_change {
            // The desktop retains the binding. Update only its launch target.
            match previous.backend {
                Some(Kind::Gnome) => return gnome::refresh().map(|()| None),
                Some(Kind::Kde) => return kde::refresh().map(|()| None),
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
    if user_change {
        persist(path, next)?;
    }
    let result = match backend {
        Some(backend) => backend.bind(key).await,
        None => linux::disable(previous.backend, portal)
            .await
            .map(|()| None),
    };
    if result.is_err() && user_change {
        persist(path, previous)?;
    }
    if result.is_ok() && !next.enabled && next.backend.take().is_some() {
        // The disabled intent is already durable. A later launch can repeat
        // the removal if clearing the recorded backend failed.
        persist(path, next).unwrap_or_else(|error| {
            diagnostic_error!("Could not clear the shortcut backend: {error:#}");
        });
    }
    result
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
            Some(Kind::Gnome | Kind::Kde) => "This desktop shortcut can also start Okilum.",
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

    #[cfg(target_os = "linux")]
    #[derive(Default)]
    struct FakeDesktop {
        gnome: Option<anyhow::Result<bool>>,
        kde: Option<anyhow::Result<Option<PathBuf>>>,
        calls: Vec<&'static str>,
    }

    #[cfg(target_os = "linux")]
    impl Desktop for FakeDesktop {
        fn remove_gnome(&mut self) -> anyhow::Result<bool> {
            self.calls.push("gnome");
            self.gnome.take().expect("unexpected GNOME removal")
        }

        fn remove_kde(&mut self) -> anyhow::Result<Option<PathBuf>> {
            self.calls.push("kde");
            self.kde.take().expect("unexpected KDE removal")
        }
    }

    #[cfg(target_os = "linux")]
    fn state_with(json: Option<&str>) -> tempfile::TempDir {
        let state = tempfile::tempdir().unwrap();
        if let Some(json) = json {
            std::fs::write(state.path().join("draft-shortcut.json"), json).unwrap();
        }
        state
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn draft_shortcut_uninstall_skips_portal_and_absent_bindings() {
        for json in [
            None,
            Some(r#"{"enabled":true,"combination":"Ctrl+Alt+N","backend":"Portal"}"#),
            Some(r#"{"enabled":false,"combination":"Ctrl+Alt+N","backend":null}"#),
        ] {
            let state = state_with(json);
            assert!(persistent_binding(state.path()).is_none(), "{json:?}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn draft_shortcut_uninstall_removes_and_reports_the_recorded_binding() {
        let state = state_with(Some(
            r#"{"enabled":true,"combination":"Ctrl+Alt+N","backend":"Kde"}"#,
        ));
        let binding = persistent_binding(state.path()).unwrap();
        let kde = PathBuf::from("/home/u/.local/share/kglobalaccel/x.desktop");
        let mut desktop = FakeDesktop {
            kde: Some(Ok(Some(kde.clone()))),
            ..Default::default()
        };
        let removal = binding.remove_with(&mut desktop).unwrap();
        assert_eq!(desktop.calls, ["kde"]);
        assert_eq!(removal.removed, [kde_item(&kde)]);
        assert!(binding.describe().contains("New draft shortcut in KDE"));

        let state = state_with(Some(
            r#"{"enabled":true,"combination":"Ctrl+Alt+N","backend":"Gnome"}"#,
        ));
        let binding = persistent_binding(state.path()).unwrap();
        assert_eq!(binding.describe(), GNOME_ITEM);
        let mut desktop = FakeDesktop {
            gnome: Some(Ok(true)),
            ..Default::default()
        };
        let removal = binding.remove_with(&mut desktop).unwrap();
        assert_eq!(removal.removed, [GNOME_ITEM]);
        // An unreachable desktop is an error, so uninstall stops before purging.
        let mut desktop = FakeDesktop {
            gnome: Some(Err(anyhow::anyhow!("gsettings: no session bus"))),
            ..Default::default()
        };
        assert!(binding.remove_with(&mut desktop).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn draft_shortcut_uninstall_still_clears_an_unreadable_preference() {
        for json in [
            "{not json",
            r#"{"enabled":true,"combination":"Ctrl+Alt+N","backend":"Hyprland"}"#,
        ] {
            let state = state_with(Some(json));
            let binding = persistent_binding(state.path()).expect(json);
            let file = state.path().join("draft-shortcut.json");
            assert!(binding.describe().contains(&file.display().to_string()));

            let kde = PathBuf::from("/k/com.befeast.Okilum.NewDraft.desktop");
            let mut desktop = FakeDesktop {
                kde: Some(Ok(Some(kde.clone()))),
                gnome: Some(Err(anyhow::anyhow!("No such schema"))),
                ..Default::default()
            };
            let removal = binding.remove_with(&mut desktop).unwrap();
            assert_eq!(desktop.calls, ["kde", "gnome"]);
            assert_eq!(removal.removed, [kde_item(&kde)]);
            assert_eq!(removal.warnings.len(), 1);
            assert!(removal.warnings[0].contains(&file.display().to_string()));

            let mut desktop = FakeDesktop {
                kde: Some(Ok(None)),
                gnome: Some(Ok(true)),
                ..Default::default()
            };
            let removal = binding.remove_with(&mut desktop).unwrap();
            assert_eq!(removal.removed, [GNOME_ITEM]);
            assert!(removal.warnings.is_empty());

            let mut desktop = FakeDesktop {
                kde: Some(Err(anyhow::anyhow!("no session bus"))),
                ..Default::default()
            };
            let error = binding.remove_with(&mut desktop).unwrap_err().to_string();
            assert!(error.contains(&file.display().to_string()), "{error}");
        }
    }
}
