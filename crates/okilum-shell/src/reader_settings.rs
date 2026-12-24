//! Explicit, lazily opened user settings. No vault scans or startup reads.
use super::*;
use gpui_component::{
    color_picker::{ColorPickerEvent, ColorPickerState},
    WindowExt,
};
use okilum_core::log::source_link;

use okilum_shell_kit::settings_caption as caption;
use okilum_shell_kit::spelling_settings::SpellingSettings;

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;

gpui::actions!(
    okilum_settings,
    [
        OpenSettings,
        CloseSettings,
        FindSetting,
        NextFoundSetting,
        PreviousFoundSetting,
        LeaveSettingsSearch
    ]
);

#[derive(Default)]
struct SettingsWindow(Option<WindowHandle<Root>>);
impl Global for SettingsWindow {}

#[derive(Default)]
struct SettingsOwners(std::collections::HashMap<Option<WindowId>, WindowHandle<Root>>);
impl Global for SettingsOwners {}

pub(crate) fn install(cx: &mut App) {
    #[cfg(all(target_os = "linux", not(any(test, feature = "reader-test-support"))))]
    install_opaque_settings_rule(cx);
    cx.bind_keys([
        gpui::key_binding("secondary-,", OpenSettings, None),
        gpui::key_binding("secondary-w", CloseSettings, Some("OkilumSettings")),
        gpui::key_binding("escape", CloseSettings, Some("OkilumSettings")),
        gpui::key_binding("secondary-f", FindSetting, Some("OkilumSettings")),
        gpui::key_binding("secondary-f", FindSetting, Some("OkilumSettings > Input")),
        gpui::key_binding("down", NextFoundSetting, Some("SettingsSearch > Input")),
        gpui::key_binding("up", PreviousFoundSetting, Some("SettingsSearch > Input")),
        gpui::key_binding(
            "escape",
            LeaveSettingsSearch,
            Some("SettingsSearch > Input"),
        ),
    ]);
    cx.on_action(|_: &OpenSettings, cx| show(None, cx));
}

/// Omarchy gives every native window 98.5% active / 96% inactive opacity.
/// An opaque GPUI surface cannot counter compositor alpha. Opt Settings out
/// using its own app id; no user configuration file or Reader window changes.
#[cfg(all(target_os = "linux", not(any(test, feature = "reader-test-support"))))]
fn install_opaque_settings_rule(cx: &App) {
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        return;
    }
    cx.background_executor().spawn(async {
        let result = std::process::Command::new("hyprctl")
            .args([
                "eval",
                "if not _G.okilum_settings_opaque then _G.okilum_settings_opaque = hl.window_rule({ match = { class = '^okilum-settings$' }, opacity = '1 override 1 override' }) end",
            ])
            .output();
        match result {
            Ok(output) if output.status.success() && output.stdout == b"ok\n" => {}
            Ok(output) => diagnostic_error!("Could not request opaque Settings: {}", String::from_utf8_lossy(&output.stdout).trim()),
            Err(error) => diagnostic_error!("Could not request opaque Settings: {error}"),
        }
    }).detach();
}

pub(crate) fn show(reader: Option<WeakEntity<Reader>>, cx: &mut App) {
    show_section(reader, None, cx);
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) fn show_sync(window: &mut Window, cx: &mut App) {
    show_section_from(None, Some(Section::Sync), Some(window.window_handle()), cx);
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) fn show_sync_pairing(window: &mut Window, cx: &mut App) {
    reader_features::set_enabled(reader_features::Feature::Sync, true, cx);
    if reader_features::enabled(reader_features::Feature::Sync, cx) {
        reader_settings_sync::shared(window, cx).update(cx, |view, cx| view.receive(cx));
    }
    show_section_from(None, Some(Section::Sync), Some(window.window_handle()), cx);
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(super) const SHARE_SYNC_LABEL: &str = "Share with another computer…";

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(super) fn share_sync(reader: WeakEntity<Reader>, cx: &mut App) {
    show_section(Some(reader), Some(Section::Sync), cx);
}

pub(crate) fn show_features(cx: &mut App) {
    show_section(None, Some(Section::Features), cx);
}

pub(crate) fn show_t3(cx: &mut App) {
    show_section(None, Some(Section::Agents), cx);
}

#[cfg(any(target_os = "macos", all(feature = "reader-test-support", not(test))))]
pub(crate) fn show_updates(cx: &mut App) {
    show_section(None, Some(Section::About), cx);
}

/// Open the current vault card at the top of Vaults (#2572).
pub(crate) fn show_vault(reader: Option<WeakEntity<Reader>>, cx: &mut App) {
    show_section(reader, Some(Section::Vaults), cx);
}

#[cfg(any(
    target_os = "macos",
    test,
    feature = "reader-test-support",
    all(target_os = "linux", feature = "appimage-acceptance-harness")
))]
pub(crate) fn show_about(cx: &mut App) {
    show_section(None, Some(Section::About), cx);
}

fn show_section(reader: Option<WeakEntity<Reader>>, section: Option<Section>, cx: &mut App) {
    // An application-menu command can arrive with no active native window.
    // Reuse the last Settings family then; explicit desktop entries pass their
    // actual caller and must never switch to another Reader's family.
    let active = cx.active_window().or_else(|| {
        cx.try_global::<SettingsWindow>()
            .and_then(|latest| latest.0)
            .filter(|handle| cx.windows().contains(&(*handle).into()))
            .map(Into::into)
    });
    show_section_from(reader, section, active, cx);
}

pub(crate) fn show_about_in(window: &Window, cx: &mut App) {
    show_section_from(None, Some(Section::About), Some(window.window_handle()), cx);
}

fn window_options(owner: Option<AnyWindowHandle>, cx: &mut App) -> WindowOptions {
    let mut options = reader_owned_windows::options(
        owner,
        // Tall enough for the whole grouped list (#3107).
        size(px(780.), px(640.)),
        size(px(700.), px(440.)),
        cx,
    );
    options.app_id = Some("okilum-settings".into());
    options.window_background = gpui::WindowBackgroundAppearance::Opaque;
    #[cfg(target_os = "macos")]
    {
        // A single client caption replaces the rejected grey native strip.
        // Keep standard traffic lights, while the caption hands the original
        // press to AppKit instead of waiting for a later mouse-move (#2770).
        options.titlebar.as_mut().unwrap().title = Some("Okilum Settings".into());
        options.app_owns_titlebar_drag = true;
    }
    options
}

fn show_section_from(
    reader: Option<WeakEntity<Reader>>,
    section: Option<Section>,
    active: Option<AnyWindowHandle>,
    cx: &mut App,
) {
    // Native application-menu actions may bypass the Reader's action handler.
    // Menu dispatch can still hold the active Reader's update borrow.
    cx.defer(move |cx| {
        let owner = reader
            .as_ref()
            .and_then(|reader| reader.upgrade())
            .map(|reader| reader.read(cx).reader_window)
            .or(active)
            .map(|owner| reader_owned_windows::owner(owner, cx));
        let reader = reader.or_else(|| {
            let root = active?.downcast::<Root>()?;
            let reader = root
                .read(cx)
                .ok()?
                .view()
                .clone()
                .downcast::<Reader>()
                .ok()?;
            Some(reader.downgrade())
        });
        if let Some(reader) = reader.as_ref().and_then(|reader| reader.upgrade()) {
            reader.update(cx, |reader, _| reader.now_row_opening = None);
        }
        let owner_id = owner.map(|owner| owner.window_id());
        let alive: std::collections::HashSet<_> = cx
            .windows()
            .iter()
            .map(|window| window.window_id())
            .collect();
        if cx.has_global::<SettingsOwners>() {
            cx.global_mut::<SettingsOwners>()
                .0
                .retain(|_, handle| alive.contains(&handle.window_id()));
        }
        let existing = cx
            .try_global::<SettingsWindow>()
            .and_then(|latest| latest.0)
            .filter(|handle| {
                alive.contains(&handle.window_id())
                    && owner.is_some_and(|owner| {
                        reader_owned_windows::owner((*handle).into(), cx) == owner
                    })
            })
            .or_else(|| {
                cx.try_global::<SettingsOwners>()
                    .and_then(|windows| windows.0.get(&owner_id).copied())
            });
        if let Some(handle) = existing {
            if handle
                .update(cx, |root, window, cx| {
                    if let Ok(settings) = root.view().clone().downcast::<Settings>() {
                        settings.update(cx, |settings, cx| {
                            if let Some(reader) = reader.clone() {
                                settings.set_reader(Some(reader), cx);
                            }
                            if let Some(section) = section {
                                // Search results would cover the page asked for.
                                settings.clear_search(window, cx);
                                settings.show_entry_section(section, cx);
                            }
                        });
                    }
                    window.activate_window();
                })
                .is_ok()
            {
                cx.set_global(SettingsWindow(Some(handle)));
                return;
            }
        }
        let options = window_options(owner, cx);
        let opened = std::rc::Rc::new(std::cell::RefCell::new(None));
        let opened_in = opened.clone();
        let open_task = cx.open_window(options, move |window, cx| {
            window.set_window_title("Okilum Settings");
            reader_owned_windows::attach(owner, window, cx);
            let settings = cx.new(|cx| {
                let mut settings = Settings::new(reader, cx);
                if let Some(section) = section {
                    settings.show_entry_section(section, cx);
                }
                settings
            });
            let weak = settings.downgrade();
            window.on_window_should_close(cx, move |window, cx| {
                // The same blur/draw procedure as Close; it removes the window.
                weak.update(cx, |settings, cx| {
                    settings.close("native platform request", window, cx)
                })
                .ok();
                false
            });
            *opened_in.borrow_mut() = Some(settings.downgrade());
            settings.read(cx).focus.clone().focus(window, cx);
            cx.new(|cx| Root::new(settings, window, cx))
        });
        cx.spawn(async move |cx| match open_task.await {
            Ok(handle) => {
                cx.update(|cx| {
                    let weak = opened.borrow_mut().take().expect("opened Settings view");
                    reader_owned_windows::register(
                        owner,
                        handle.into(),
                        std::rc::Rc::new(move |window: &mut Window, cx: &mut App| {
                            weak.update(cx, |settings, cx| settings.close_procedure(window, cx))
                                .ok();
                        }),
                        cx,
                    );
                    if !cx.has_global::<SettingsOwners>() {
                        cx.set_global(SettingsOwners::default());
                    }
                    cx.global_mut::<SettingsOwners>().0.insert(owner_id, handle);
                    cx.set_global(SettingsWindow(Some(handle)));
                });
            }
            Err(error) => diagnostic_error!("Could not open Settings: {error}"),
        })
        .detach();
    });
}

use okilum_shell_kit::reader_settings::Section;
use okilum_shell_kit::reader_settings_body_ui as settings_body_ui;
use okilum_shell_kit::reader_settings_ui as ui;
use okilum_shell_kit::reader_settings_updates_ui as updates_ui;
use okilum_shell_kit::settings_row::{FoundSetting, Reveal};
use okilum_shell_kit::settings_search;
struct Settings {
    caption: caption::Caption,
    vaults: Option<Entity<reader_settings_vaults::Vaults>>,
    attachments: Option<Entity<okilum_shell_kit::attachment_settings::AttachmentFolderControl>>,
    agent_write_folders:
        Option<Entity<okilum_shell_kit::agent_write_settings::AgentWriteFoldersControl>>,
    _vaults_changes: Option<Subscription>,
    content_scroll: ScrollHandle,
    t3: Option<Entity<reader_t3_settings::T3Settings>>,
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    sync: Option<Entity<reader_settings_sync::SyncSettings>>,
    section: Section,
    /// Search over every page (#3107), made on the first render.
    search: Option<(Entity<InputState>, Subscription)>,
    search_selected: usize,
    /// The row the last search result opened, highlighted in this window only.
    found: FoundSetting,
    theme_picker: Entity<theme_picker::ThemePicker>,
    font_picker: Entity<reader_fonts::Picker>,
    keyboard: Option<Entity<reader_keymap::KeyboardSettings>>,
    spelling: Option<Entity<SpellingSettings>>,
    #[cfg(all(target_os = "linux", feature = "settings-ui-harness"))]
    preview_beta: Option<bool>,
    reader: Option<WeakEntity<Reader>>,
    focus: FocusHandle,
    _reader_changes: Option<Subscription>,
    _features: Subscription,
    #[cfg(any(unix, windows))]
    template_root: Option<PathBuf>,
    #[cfg(any(unix, windows))]
    template_folder: String,
    #[cfg(any(unix, windows))]
    template_error: Option<String>,
    #[cfg(any(unix, windows))]
    template_pending: bool,
    /// The templates folder is not in the vault yet (#1355).
    #[cfg(any(unix, windows))]
    template_missing: bool,
    #[cfg(any(unix, windows))]
    template_epoch: u64,
    /// The custom editor command line for log source links (#1165), made
    /// on first render because an input needs the window.
    editor_command: Option<(Entity<InputState>, Subscription)>,
    /// The build path of a new source-link mapping (#1165).
    map_from: Option<Entity<InputState>>,
    /// The typed custom vault colour (#1399), made on first render.
    vault_color_input: Option<(Entity<InputState>, Subscription)>,
    /// The text the last Apply rejected as not a `#RRGGBB` colour.
    vault_color_rejected: Option<SharedString>,
    vault_color_picker: Option<(Entity<ColorPickerState>, Subscription)>,
    /// The saved value the draft was opened against; presets and other windows
    /// reset the draft rather than leaving a picker for a different accent.
    vault_color_saved: Option<Option<brand::VaultColor>>,
    /// The upload token being typed (#1073), made on the first render of
    /// Editor. Never prefilled: a saved token stays in the OS credential store.
    upload_token: Option<Entity<InputState>>,
    /// Why the last token save or removal failed.
    upload_token_error: Option<String>,
}
impl Settings {
    fn close_button(&self, cx: &Context<Self>) -> Button {
        Button::new("settings-close")
            .debug_selector(|| "settings-close".into())
            .small()
            .ghost()
            .label("Close")
            .accessibility_label("Close Settings")
            .on_click(
                cx.listener(|this, _, window, cx| this.close("Settings Close button", window, cx)),
            )
    }

    /// Every close of Settings names its origin (#2805) and runs the same
    /// blur/draw procedure before removal.
    fn close(&mut self, origin: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        reader_diagnostics::window_close_requested(window, cx, origin);
        self.close_procedure(window, cx);
    }

    fn close_procedure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        reader_keymap::stop_recording(window, cx);
        window.blur(cx);
        // GPUI delivers focus/blur events during drawing. Let inputs and their
        // Blur subscribers finish before removing the window and its views.
        window.defer(cx, |window, cx| {
            window.draw(cx).clear(cx);
            window.defer(cx, |window, _| window.remove_window());
        });
    }

    fn enable_section(&mut self, _section: Section, _cx: &mut Context<Self>) -> bool {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        if _section == Section::Sync {
            reader_features::set_enabled(reader_features::Feature::Sync, true, _cx);
            if !reader_features::enabled(reader_features::Feature::Sync, _cx) {
                return false;
            }
        }
        true
    }

    fn query(&self, cx: &App) -> String {
        self.search
            .as_ref()
            .map(|(input, _)| input.read(cx).value().trim().to_owned())
            .unwrap_or_default()
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((input, _)) = &self.search {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.search_selected = 0;
        cx.notify();
    }

    fn move_found(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = settings_search::find(&self.query(cx)).len();
        if count > 0 {
            self.search_selected = (self.search_selected.min(count - 1) as isize + delta)
                .rem_euclid(count as isize) as usize;
            self.found.reveal.request();
            cx.notify();
        }
    }

    /// Open the page of a search result and point at its row. Finding a
    /// setting never turns a module on: Sync or T3 that is off shows the
    /// switch of its module.
    fn open_found(
        &mut self,
        entry: &'static settings_search::Entry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (mut section, mut label) = (entry.section, entry.label);
        if section == Section::Agents
            && label == "T3"
            && !reader_features::enabled(reader_features::Feature::Agents, cx)
        {
            section = Section::Features;
            label = reader_features::Feature::Agents.label();
        }
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        if section == Section::Sync && !reader_features::enabled(reader_features::Feature::Sync, cx)
        {
            section = Section::Features;
        }
        self.clear_search(window, cx);
        self.select_section(section, cx);
        self.found.label = Some(label);
        self.found.reveal.request();
        self.focus.clone().focus(window, cx);
    }

    fn select_section(&mut self, section: Section, cx: &mut Context<Self>) {
        self.found = FoundSetting {
            label: None,
            reveal: Reveal::new(self.content_scroll.clone()),
        };
        if section != Section::Keyboard {
            if let Some(keyboard) = &self.keyboard {
                keyboard.update(cx, |keyboard, cx| keyboard.deactivate(cx));
            }
        }
        if !self.enable_section(section, cx) {
            self.section = Section::Features;
            cx.notify();
            return;
        }
        self.content_scroll.set_offset(point(px(0.), px(0.)));
        self.section = section;
        if matches!(section, Section::Vaults | Section::AllVaults) {
            if let Some(vaults) = &self.vaults {
                vaults.update(cx, |vaults, cx| vaults.reload(cx));
            }
        }

        reader_ui_state::set_settings_section(section.key(), cx);
        cx.notify();
    }

    /// Explicit entries do not replace the pane chosen in the sidebar (#1496).
    fn show_entry_section(&mut self, section: Section, cx: &mut Context<Self>) {
        self.found.label = None;
        if section != Section::Keyboard {
            if let Some(keyboard) = &self.keyboard {
                keyboard.update(cx, |keyboard, cx| keyboard.deactivate(cx));
            }
        }
        if !self.enable_section(section, cx) {
            self.section = Section::Features;
            cx.notify();
            return;
        }
        self.content_scroll.set_offset(point(px(0.), px(0.)));
        self.section = section;
        cx.notify();
    }

    fn new(reader: Option<WeakEntity<Reader>>, cx: &mut Context<Self>) -> Self {
        let observer = reader
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .map(|reader| cx.observe(&reader, |_, _, cx| cx.notify()));
        let content_scroll = ScrollHandle::new();
        Self {
            caption: caption::Caption::default(),
            _features: cx.observe_global::<reader_features::Features>(|this, cx| {
                this.t3 = None;
                #[cfg(any(target_os = "linux", target_os = "macos", windows))]
                {
                    this.sync = None;
                    if this.section == Section::Sync
                        && !reader_features::enabled(reader_features::Feature::Sync, cx)
                    {
                        this.section = Section::Features;
                    }
                }
                cx.notify();
            }),
            vaults: None,
            attachments: None,
            agent_write_folders: None,
            _vaults_changes: None,
            content_scroll: content_scroll.clone(),

            t3: None,
            section: Section::remembered(cx),
            search: None,
            search_selected: 0,
            found: FoundSetting {
                label: None,
                reveal: Reveal::new(content_scroll),
            },
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            sync: None,
            theme_picker: cx.new(|cx| theme_picker::ThemePicker::new(None, cx)),
            font_picker: cx.new(|_| reader_fonts::Picker::default()),
            keyboard: None,
            spelling: None,
            #[cfg(all(target_os = "linux", feature = "settings-ui-harness"))]
            preview_beta: match std::env::var("OKILUM_DEBUG_UPDATER_UI").as_deref() {
                Ok("sparkle" | "velopack") => Some(false),
                _ => None,
            },
            reader,
            focus: cx.focus_handle(),
            _reader_changes: observer,
            editor_command: None,
            map_from: None,
            vault_color_input: None,
            vault_color_rejected: None,
            vault_color_picker: None,
            vault_color_saved: None,
            upload_token: None,
            upload_token_error: None,
            #[cfg(any(unix, windows))]
            template_root: None,
            #[cfg(any(unix, windows))]
            template_folder: reader_templates::DEFAULT_FOLDER.into(),
            #[cfg(any(unix, windows))]
            template_error: None,
            #[cfg(any(unix, windows))]
            template_pending: false,
            #[cfg(any(unix, windows))]
            template_missing: false,
            #[cfg(any(unix, windows))]
            template_epoch: 0,
        }
    }
    // The harness renders the production control tree, with in-memory actions.
    // It never initializes Sparkle/Velopack, changes preferences, or uses the network.
    fn preview_channel(&self) -> Option<bool> {
        #[cfg(all(target_os = "linux", feature = "settings-ui-harness"))]
        return self.preview_beta;
        #[cfg(not(all(target_os = "linux", feature = "settings-ui-harness")))]
        None
    }
    /// Harness only: report a fixed outcome instead of contacting a feed.
    fn preview_check(&mut self, cx: &mut Context<Self>) {
        #[cfg(all(target_os = "linux", feature = "settings-ui-harness"))]
        {
            use updater::status::{self, CheckStatus};
            status::set(
                match std::env::var("OKILUM_DEBUG_UPDATE_RESULT").as_deref() {
                    Ok("checking") => CheckStatus::Checking,
                    Ok("available") => CheckStatus::Available("0.1.9999".into()),
                    Ok("error") => {
                        CheckStatus::Failed("the update feed could not be reached".into())
                    }
                    _ => CheckStatus::UpToDate(std::time::SystemTime::now()),
                },
            );
            cx.refresh_windows();
        }
        let _ = cx;
    }
    fn select_update_channel(&mut self, beta: bool, cx: &mut Context<Self>) {
        #[cfg(all(target_os = "linux", feature = "settings-ui-harness"))]
        if let Some(value) = self.preview_beta.as_mut() {
            *value = beta;
            cx.notify();
            return;
        }
        updater::set_beta(beta, cx);
    }
    fn set_reader(&mut self, reader: Option<WeakEntity<Reader>>, cx: &mut Context<Self>) {
        self._reader_changes = reader
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .map(|reader| cx.observe(&reader, |_, _, cx| cx.notify()));
        self.reader = reader;
        self.t3 = None;
        self.vaults = None;
        self._vaults_changes = None;
        // Another vault: the field starts from that vault's own colour.
        self.vault_color_input = None;
        self.vault_color_picker = None;
        self.vault_color_saved = None;
        self.vault_color_rejected = None;
        cx.notify();
    }
    fn vault(&self, cx: &App) -> Option<Entity<Reader>> {
        self.reader
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .filter(|reader| {
                let state = reader.read(cx);
                !state.read_only && !state.vault_root.as_os_str().is_empty()
            })
    }
    #[cfg(any(unix, windows))]
    fn refresh_template_folder(&mut self, cx: &mut Context<Self>) {
        let current = self.vault(cx).map(|reader| {
            let reader = reader.read(cx);
            (reader.vault_root.clone(), reader.session_directory.clone())
        });
        let root = current.as_ref().map(|(root, _)| root.clone());
        if self.template_root == root {
            return;
        }
        self.template_root = root.clone();
        self.template_epoch += 1;
        self.template_folder = root
            .as_deref()
            .map(okilum_core::note_templates::default_folder)
            .unwrap_or(reader_templates::DEFAULT_FOLDER)
            .into();
        self.template_error = None;
        self.template_pending = false;
        self.template_missing = false;
        let Some((root, state)) = current else {
            return;
        };
        let Some(state) = state else {
            self.template_error = Some("No preference storage is available.".into());
            return;
        };
        let epoch = self.template_epoch;
        self.template_pending = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    reader_templates::load(&root, &state)
                        .map(|folder| (!root.join(&folder).is_dir(), folder))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.template_epoch != epoch {
                    return;
                }
                this.template_pending = false;
                match result {
                    Ok((missing, folder)) => {
                        this.template_missing = missing;
                        this.template_folder = folder;
                    }
                    Err(error) => {
                        // The error says what is wrong; no second message.
                        this.template_missing = false;
                        this.template_error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    #[cfg(any(unix, windows))]
    fn choose_template_folder(&mut self, cx: &mut Context<Self>) {
        let Some(reader) = self.vault(cx) else {
            return;
        };
        let root = reader.read(cx).vault_root.clone();
        let Some(state) = reader.read(cx).session_directory.clone() else {
            return;
        };
        let epoch = self.template_epoch;
        self.template_pending = true;
        cx.notify();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose templates folder inside this vault".into()),
        });
        cx.spawn(async move |this, cx| {
            let chosen = match picker.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let Some(chosen) = chosen else {
                let _ = this.update(cx, |this, cx| {
                    if this.template_epoch == epoch {
                        this.template_pending = false;
                        cx.notify();
                    }
                });
                return;
            };
            let valid = this
                .update(cx, |this, cx| {
                    this.template_epoch == epoch
                        && this
                            .vault(cx)
                            .is_some_and(|reader| reader.read(cx).vault_root == root)
                })
                .unwrap_or(false);
            if !valid {
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move { reader_templates::save(&root, &state, &chosen) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.template_epoch != epoch {
                    return;
                }
                this.template_pending = false;
                match result {
                    Ok(folder) => {
                        // Chosen in the picker, so it is there.
                        this.template_missing = false;
                        this.template_folder = folder;
                        this.template_error = None;
                    }
                    Err(error) => this.template_error = Some(format!("{error:#}")),
                }
                cx.notify();
            });
        })
        .detach();
    }
    /// Where log source locations open (#1165).
    fn log_editor_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let input = self.editor_command.as_ref().map(|(input, _)| input.clone());
        ui::log_editor_controls(input, cx)
    }

    /// #2202: the library picker and precise hex input edit one draft. Only
    /// Apply/Enter changes the saved accent; Cancel restores the saved value.
    fn custom_vault_color_row(&self, cx: &mut Context<Self>) -> AnyElement {
        let saved = self
            .vault(cx)
            .and_then(|reader| reader_ui_state::vault_color(&reader.read(cx).vault_root, cx));
        let picker = self.vault_color_picker.as_ref().map(|(picker, _)| picker);
        let input = self
            .vault_color_input
            .as_ref()
            .map(|(input, _)| input.clone());
        let apply = cx.entity().downgrade();
        let cancel = cx.entity().downgrade();
        ui::custom_vault_color_row(
            saved,
            self.vault_color_rejected.is_some(),
            picker,
            input,
            Rc::new(move |cx| {
                let _ = apply.update(cx, |this, cx| this.apply_custom_vault_color(cx));
            }),
            Rc::new(move |window, cx| {
                let _ = cancel.update(cx, |this, cx| this.reset_custom_vault_color(window, cx));
            }),
            cx,
        )
    }

    fn reset_custom_vault_color(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = self
            .vault(cx)
            .and_then(|reader| reader_ui_state::vault_color(&reader.read(cx).vault_root, cx));
        let text = saved
            .filter(|color| matches!(color, brand::VaultColor::Custom(_)))
            .map(|color| color.key().to_uppercase())
            .unwrap_or_default();
        let color = saved
            .map(|color| match color {
                brand::VaultColor::Custom([r, g, b]) => {
                    rgb(u32::from_be_bytes([0, r, g, b])).into()
                }
                preset => preset.color(cx),
            })
            .unwrap_or_else(|| brand::palette(cx).accent);
        if let Some((input, _)) = &self.vault_color_input {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        if let Some((picker, _)) = &self.vault_color_picker {
            picker.update(cx, |picker, cx| {
                picker.set_open(false, cx);
                picker.set_value(color, window, cx);
            });
        }
        self.vault_color_saved = Some(saved);
        self.vault_color_rejected = None;
        cx.notify();
    }

    fn apply_custom_vault_color(&mut self, cx: &mut Context<Self>) {
        let (Some(reader), Some((input, _))) = (self.vault(cx), self.vault_color_input.as_ref())
        else {
            return;
        };
        let root = reader.read(cx).vault_root.clone();
        let text = input.read(cx).value();
        match brand::VaultColor::from_hex(&text) {
            Some(color) => {
                self.vault_color_rejected = None;
                reader_ui_state::set_vault_color(&root, Some(color), cx);
            }
            None => self.vault_color_rejected = Some(text),
        }
        cx.notify();
    }

    /// Build paths of this vault's logs that open in a local checkout (#1165).
    fn source_map_controls(&self, root: &Path, cx: &mut Context<Self>) -> AnyElement {
        let add_root = root.to_owned();
        let owner = cx.entity().downgrade();
        ui::source_map_controls(
            root,
            self.map_from.as_ref(),
            Rc::new(move |cx| {
                let _ = owner.update(cx, |this, cx| this.add_source_map(add_root.clone(), cx));
            }),
            cx,
        )
    }

    /// The typed build path maps to a folder the user picks.
    fn add_source_map(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let Some(input) = self.map_from.clone() else {
            return;
        };
        let from = input.read(cx).value().trim().to_owned();
        if from.is_empty() {
            return;
        }
        let folder = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Local checkout".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = folder.await else {
                return;
            };
            let Some(to) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| this.push_source_map(&root, from, to, cx));
        })
        .detach();
    }

    fn push_source_map(&mut self, root: &Path, from: String, to: PathBuf, cx: &mut Context<Self>) {
        let mut maps = reader_ui_state::source_maps(root, cx);
        maps.retain(|map| map.from != from);
        maps.push(source_link::PathMap { from, to });
        reader_ui_state::set_source_maps(root, maps, cx);
        cx.notify();
    }

    /// Settings → Editor (#1073): optional upload of pasted and dropped
    /// files, and the provider token kept in the OS credential store.
    fn upload_settings(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::note_upload::TokenState;
        let saved = match crate::note_upload::token_state(cx) {
            TokenState::Known(token) => Some(token.is_some()),
            TokenState::Unread | TokenState::Reading => None,
        };
        let save = cx.entity().downgrade();
        let remove = cx.entity().downgrade();
        ui::upload_settings(
            saved,
            self.upload_token.as_ref(),
            self.upload_token_error.clone(),
            Rc::new(move |window, cx| {
                let _ = save.update(cx, |this, cx| this.save_upload_token(window, cx));
            }),
            Rc::new(move |window, cx| {
                let _ = remove.update(cx, |this, cx| this.remove_upload_token(window, cx));
            }),
            cx,
        )
    }

    fn save_upload_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.upload_token.clone() else {
            return;
        };
        let token = input.read(cx).value().trim().to_string();
        if token.is_empty() {
            return;
        }
        let key = crate::note_upload::provider().credential_key();
        let write = cx.write_credentials(key, "Okilum", token.as_bytes());
        cx.spawn_in(window, async move |this, cx| {
            let result = write.await;
            // The session's token follows the store even if Settings closed
            // meanwhile (#1073); only the field and message need the window.
            if result.is_ok() {
                gpui::AsyncApp::update(cx, |cx| crate::note_upload::set_token(Some(token), cx));
            }
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(()) => {
                        input.update(cx, |input, cx| input.set_value("", window, cx));
                        this.upload_token_error = None;
                    }
                    Err(error) => {
                        diagnostic_error!("Upload: token not saved ({error:#})");
                        this.upload_token_error = Some(
                            "The token couldn’t be saved in the system credential store.".into(),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn remove_upload_token(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = crate::note_upload::provider().credential_key();
        let delete = cx.delete_credentials(key);
        cx.spawn_in(window, async move |this, cx| {
            let result = delete.await;
            if result.is_ok() {
                gpui::AsyncApp::update(cx, |cx| crate::note_upload::set_token(None, cx));
            }
            let _ = this.update_in(cx, |this, _, cx| {
                match result {
                    Ok(()) => {
                        this.upload_token_error = None;
                    }
                    Err(error) => {
                        diagnostic_error!("Upload: token not removed ({error:#})");
                        this.upload_token_error = Some(
                            "The token couldn’t be removed from the system credential store."
                                .into(),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn template_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let has_storage = self
            .vault(cx)
            .is_some_and(|reader| reader.read(cx).session_directory.is_some());
        ui::template_controls(
            ui::TemplateControlsProps {
                template_folder: self.template_folder.clone(),
                template_pending: self.template_pending,
                template_missing: self.template_missing,
                template_error: self.template_error.clone(),
                has_storage,
                on_choose_folder: Rc::new({
                    let owner = cx.entity().downgrade();
                    move |cx| {
                        let _ = owner.update(cx, |this, cx| this.choose_template_folder(cx));
                    }
                }),
            },
            cx,
        )
    }
    fn body(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        settings_body_ui::settings_body(self.settings_body(window, cx), window, cx)
    }

    fn settings_body(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> settings_body_ui::SettingsBody {
        let current = cx.try_global::<AppearancePreference>().and_then(|p| p.0);
        let vault = self
            .vault(cx)
            .map(|reader| reader.read(cx).vault_root.clone());
        self.theme_picker
            .update(cx, |picker, cx| picker.set_vault(vault.clone(), cx));
        let vaults_card = if let Some(reader) = self.vault(cx) {
            let state = reader.read(cx);
            let root = state.vault_root.clone();
            let now_enabled = state.ui_state.now_page;
            let is_default = self
                .vaults
                .as_ref()
                .is_some_and(|vaults| vaults.read(cx).is_default(&root));
            let current_actions = self
                .vaults
                .as_ref()
                .map(|vaults| reader_settings_vaults::Vaults::current_actions(vaults, &root, cx));
            let stignore_row = reader_stignore::settings_row(&reader, cx);
            let now_reader = reader.downgrade();
            ui::current_vault_card(
                ui::CurrentVaultCardProps {
                    root,
                    now_enabled,
                    is_default,
                    current_actions,
                    stignore_row,
                    custom_color: self.custom_vault_color_row(cx),
                    templates: self.template_controls(cx),
                    attachments: self
                        .attachments
                        .clone()
                        .map(|entity| entity.into_any_element()),
                    on_rename: Rc::new(|root, window, cx| {
                        crate::vault_name::open_rename(root, window, cx)
                    }),
                    on_reveal: Rc::new(reader_files::reveal),
                    on_toggle_now: Rc::new(move |enabled, window, cx| {
                        let _ = now_reader
                            .update(cx, |reader, cx| reader.set_now_enabled(enabled, window, cx));
                    }),
                },
                cx,
            )
        } else {
            div()
                .child("Open a vault to change its name, colour and files.")
                .into_any_element()
        };
        let hidden_files = self.vault(cx).map(|reader| {
            let state = reader.read(cx);
            let weak = reader.downgrade();
            ui::HiddenFiles {
                vault: crate::vault_name::shown(&state.vault_root, cx),
                shown: state.sidebar.show_hidden,
                on_toggle: Rc::new(move |cx| {
                    let _ = weak.update(cx, |reader, cx| reader.toggle_hidden_files(cx));
                }),
            }
        });
        #[cfg(any(unix, windows))]
        let daily = match self.vault(cx) {
            Some(reader) => vec![
                reader_daily_notes::controls(&reader, cx),
                reader_reminder_settings::controls(&reader, cx),
            ],
            None => vec![div()
                .child("Open a vault to set up its daily notes and reminders.")
                .into_any_element()],
        };
        #[cfg(not(any(unix, windows)))]
        let daily = Vec::new();
        let log_root = self
            .vault(cx)
            .map(|reader| reader.read(cx).vault_root.clone());
        let source_map = log_root
            .as_ref()
            .filter(|_| reader_features::enabled(reader_features::Feature::Logs, cx))
            .map(|root| self.source_map_controls(root, cx));
        let owner_delete = cx.entity().downgrade();
        let owner_https = cx.entity().downgrade();
        let owner_kibana = cx.entity().downgrade();
        let version_line = format!(
            "Version {}{} · Build {} · Channel: {}",
            env!("OKILUM_RELEASE_VERSION"),
            crate::version_info::package_part(),
            env!("OKILUM_BUILD_VERSION"),
            match self.preview_channel() {
                Some(true) => "Beta",
                Some(false) => "Stable",
                None => updater::channel(),
            }
        );
        let controls = (self.preview_channel().is_some() || updater::available()).then(|| {
            let beta = self.preview_channel().or_else(|| match updater::channel() {
                "Beta" => Some(true),
                "Stable" => Some(false),
                _ => None,
            });
            updates_ui::UpdateControls {
                beta,
                in_flight: updater::status::in_flight(),
                action_label: updater::action_label(),
                on_channel: Rc::new(cx.listener(|this, value: &bool, _, cx| {
                    this.select_update_channel(*value, cx);
                })),
                on_check: Rc::new(cx.listener(|this, _, _, cx| {
                    if this.preview_channel().is_none() {
                        updater::activate(cx);
                    } else {
                        this.preview_check(cx);
                    }
                })),
                modes: updater::Mode::ALL
                    .map(|mode| updates_ui::ModeChoice {
                        key: format!("{mode:?}"),
                        label: mode.label(),
                        selected: updater::mode() == mode,
                        on_select: Rc::new(move |cx| updater::set_mode(mode, cx)),
                    })
                    .into(),
                fallback_dns: cfg!(target_os = "linux") && updater::fallback_dns_enabled(),
                on_fallback_dns: Rc::new(updater::set_fallback_dns_enabled),
                status_row: update_status_row("settings", cx),
            }
        });
        let repair = controls.is_none().then(updater::repair_needed).flatten();
        settings_body_ui::SettingsBody {
            section: self.section,
            on_set_feature: Rc::new(reader_features::set_enabled),
            keyboard: self
                .keyboard
                .clone()
                .map(|panel| vec![panel.into_any_element()])
                .unwrap_or_default(),
            spelling: self
                .spelling
                .clone()
                .map(|panel| vec![panel.into_any_element()])
                .unwrap_or_default(),
            upload: self.upload_settings(cx),
            appearance: settings_body_ui::AppearanceBody {
                current,
                vault,
                theme_picker: self.theme_picker.clone().into_any_element(),
                font_picker: self.font_picker.clone().into_any_element(),
                on_appearance: Rc::new(set_appearance),
            },
            hidden_files,
            daily,
            vaults_card,
            vaults_list: self
                .vaults
                .clone()
                .map(|vaults| vec![vaults.into_any_element()])
                .unwrap_or_default(),
            agents: match &self.agent_write_folders {
                Some(control) => vec![control.clone().into_any_element()],
                None => vec![div()
                    .child("Open a vault to configure agent write folders.")
                    .into_any_element()],
            },
            logs: settings_body_ui::LogsBody {
                log_editor: self.log_editor_controls(cx),
                vault_root: log_root,
                source_map,
                on_enable_logs: Rc::new(|cx| {
                    reader_features::set_enabled(reader_features::Feature::Logs, true, cx)
                }),
                on_delete_regex: Rc::new(move |name: &str, cx| {
                    let _ = owner_delete.update(cx, |_, cx| {
                        reader_ui_state::delete_log_regex(name, cx);
                        cx.notify();
                    });
                }),
                on_https_sources: Rc::new(move |cx| {
                    let _ = owner_https.update(cx, |this, cx| {
                        if let Some(reader) = this.vault(cx) {
                            let root = reader.read(cx).vault_root.clone();
                            reader_log::http::show(root, cx);
                        }
                    });
                }),
                on_kibana_sources: Rc::new(move |cx| {
                    let _ = owner_kibana.update(cx, |this, cx| {
                        if let Some(reader) = this.vault(cx) {
                            let root = reader.read(cx).vault_root.clone();
                            reader_log::remote::show(root, crate::linux_sprint::app_id(), cx);
                        }
                    });
                }),
            },
            updates: updates_ui::UpdatesSection {
                version_line,
                test_build: crate::version_info::test_build(),
                controls,
                repair,
                on_retry_repair: Rc::new(|cx| {
                    updater::retry_repair();
                    cx.refresh_windows();
                }),
            },
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            sync_panel: self
                .sync
                .clone()
                .map(|panel| vec![panel.into_any_element()]),
            #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
            sync_panel: None,
            t3: self
                .t3
                .clone()
                .map(|panel| vec![panel.into_any_element()])
                .unwrap_or_default(),
            about: about::content(cx).into_any_element(),
        }
    }
}
impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        if self.section == Section::Sync
            && !reader_features::enabled(reader_features::Feature::Sync, cx)
        {
            self.section = Section::Features;
        }
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        if self.section == Section::Sync
            && reader_features::enabled(reader_features::Feature::Sync, cx)
            && self.sync.is_none()
        {
            self.sync = Some(reader_settings_sync::shared(window, cx));
        }
        if self.search.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings"));
            let subscription =
                cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::Change => {
                            this.search_selected = 0;
                            this.content_scroll.set_offset(point(px(0.), px(0.)));
                            cx.notify();
                        }
                        InputEvent::PressEnter { .. } => {
                            let found = settings_search::find(&this.query(cx));
                            let selected = this.search_selected.min(found.len().saturating_sub(1));
                            if let Some(entry) = found.get(selected) {
                                this.open_found(entry, window, cx);
                            }
                        }
                        _ => {}
                    }
                });
            self.search = Some((input, subscription));
        }
        #[cfg(any(unix, windows))]
        self.refresh_template_folder(cx);
        // Daily notes rows show the vault's choice, read once (#3182).
        #[cfg(any(unix, windows))]
        if let Some(reader) = self.vault(cx) {
            reader.update(cx, |reader, _| reader.ensure_daily_prefs());
        }
        if self.section == Section::Spelling && self.spelling.is_none() {
            self.spelling = Some(cx.new(|cx| SpellingSettings::new(window, cx)));
        }
        if self.section == Section::Files && self.upload_token.is_none() {
            self.upload_token = Some(cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Paste a pomoi.co token")
                    .masked(true)
            }));
            // Settings is opened on request: reading the store here is
            // expected, and it shows whether a token is saved.
            crate::note_upload::ensure_token(cx);
        }
        if self.editor_command.is_none() {
            let command = match reader_ui_state::log_editor(cx) {
                source_link::Editor::Custom(command) => command,
                _ => String::new(),
            };
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("code --goto {file}:{line}:{col}")
                    .default_value(command)
            });
            let subscription = cx.subscribe(&input, |_, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let command = input.read(cx).value().to_string();
                    reader_ui_state::set_log_editor(&source_link::Editor::Custom(command), cx);
                    cx.notify();
                }
            });
            self.editor_command = Some((input, subscription));
        }
        if self.vault_color_picker.is_none() {
            let picker = cx.new(|cx| ColorPickerState::new(window, cx));
            let subscription = cx.subscribe_in(&picker, window, |this, _, event, window, cx| {
                let ColorPickerEvent::Change(Some(color)) = event else {
                    return;
                };
                // Accents are opaque RGB. The reusable picker also supports alpha,
                // which does not change the accent's existing #RRGGBB contract.
                let rgb = color.to_rgb();
                let text = format!(
                    "#{:02X}{:02X}{:02X}",
                    (rgb.r * 255.).round() as u8,
                    (rgb.g * 255.).round() as u8,
                    (rgb.b * 255.).round() as u8
                );
                if let Some((input, _)) = &this.vault_color_input {
                    input.update(cx, |input, cx| input.set_value(text, window, cx));
                }
                this.vault_color_rejected = None;
                cx.notify();
            });
            self.vault_color_picker = Some((picker, subscription));
        }
        if self.vault_color_input.is_none() {
            let current = self
                .vault(cx)
                .and_then(|reader| reader_ui_state::vault_color(&reader.read(cx).vault_root, cx))
                .filter(|color| matches!(color, brand::VaultColor::Custom(_)))
                .map(|color| color.key().to_uppercase())
                .unwrap_or_default();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("#RRGGBB")
                    .default_value(current)
            });
            let subscription = cx.subscribe_in(
                &input,
                window,
                |this, input, event: &InputEvent, window, cx| {
                    match event {
                        InputEvent::PressEnter { .. } => this.apply_custom_vault_color(cx),
                        // Editing the rejected text clears the complaint; nothing
                        // is applied while typing. Enter also reports a change
                        // without editing, so compare the text itself.
                        InputEvent::Change => {
                            let text = input.read(cx).value();
                            if this
                                .vault_color_rejected
                                .as_ref()
                                .is_some_and(|rejected| *rejected != text)
                            {
                                this.vault_color_rejected = None;
                            }
                            if let Some(brand::VaultColor::Custom([r, g, b])) =
                                brand::VaultColor::from_hex(&text)
                            {
                                if let Some((picker, _)) = &this.vault_color_picker {
                                    picker.update(cx, |picker, cx| {
                                        picker.set_value(
                                            rgb(u32::from_be_bytes([0, r, g, b])),
                                            window,
                                            cx,
                                        )
                                    });
                                }
                            }
                            cx.notify();
                        }
                        _ => {}
                    }
                },
            );
            self.vault_color_input = Some((input, subscription));
        }
        let saved = self
            .vault(cx)
            .and_then(|reader| reader_ui_state::vault_color(&reader.read(cx).vault_root, cx));
        if self.vault_color_saved != Some(saved) {
            self.reset_custom_vault_color(window, cx);
        }
        if self.map_from.is_none() {
            self.map_from =
                Some(cx.new(|cx| {
                    InputState::new(window, cx).placeholder("Build path, e.g. /src/ordgw")
                }));
        }
        if self.section == Section::Agents
            && reader_features::enabled(reader_features::Feature::Agents, cx)
            && self.t3.is_none()
        {
            let reader = self.reader.as_ref().and_then(WeakEntity::upgrade);
            let project = reader
                .as_ref()
                .and_then(|r| r.read(cx).project_navigation.active.clone());
            let state = reader
                .as_ref()
                .and_then(|r| r.read(cx).session_directory.clone());
            self.t3 =
                Some(cx.new(|cx| reader_t3_settings::T3Settings::new(project, state, window, cx)));
        }
        if self.section == Section::Vaults {
            let root = self.vault(cx).map(|r| r.read(cx).vault_root.clone());
            okilum_shell_kit::attachment_settings::AttachmentFolderControl::sync_slot(
                &mut self.attachments,
                root,
                window,
                cx,
            );
        }
        if self.section == Section::Agents {
            let root = self.vault(cx).map(|r| r.read(cx).vault_root.clone());
            let state_dir = self
                .reader
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .and_then(|reader| reader.read(cx).session_directory.clone())
                .or_else(|| reader_ui_state::state_directory(cx).ok());
            okilum_shell_kit::agent_write_settings::AgentWriteFoldersControl::sync_slot(
                &mut self.agent_write_folders,
                root,
                state_dir,
                window,
                cx,
            );
        }
        if matches!(self.section, Section::Vaults | Section::AllVaults) && self.vaults.is_none() {
            let directory = self
                .reader
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .and_then(|reader| reader.read(cx).session_directory.clone())
                .map(Ok)
                .unwrap_or_else(|| reader_ui_state::state_directory(cx));
            let vaults =
                cx.new(|cx| reader_settings_vaults::new(directory, self.reader.clone(), cx));
            self._vaults_changes = Some(cx.observe(&vaults, |_, _, cx| cx.notify()));
            self.vaults = Some(vaults);
        }
        if self.section == Section::Keyboard && self.keyboard.is_none() {
            self.keyboard =
                Some(cx.new(|cx| reader_keymap::panel::new(self.reader.clone(), window, cx)));
        }
        cx.set_global(self.found.clone());
        let query = self.query(cx);
        let searching = !query.is_empty();
        let body = if searching {
            let owner = cx.entity().downgrade();
            settings_search::results(
                &query,
                self.search_selected,
                &self.found.reveal,
                Rc::new(move |entry, window, cx| {
                    let _ = owner.update(cx, |this, cx| this.open_found(entry, window, cx));
                }),
                cx,
            )
        } else {
            self.body(window, cx)
        };
        let owner = cx.entity().downgrade();
        let content = ui::settings_content_pane(ui::SettingsContentPaneProps {
            section_key: if searching {
                "search"
            } else {
                self.section.key()
            },
            navigation: ui::navigation_sidebar(
                self.section,
                self.search.as_ref().map(|(input, _)| input),
                window,
                Rc::new(move |section, window, cx| {
                    let _ = owner.update(cx, |this, cx| {
                        this.clear_search(window, cx);
                        this.select_section(section, cx)
                    });
                }),
                cx,
            ),
            body,
            scroll: self.content_scroll.clone(),
            on_key_down: Rc::new(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if reader_keymap::is_recording(window, cx) {
                    return;
                }
                if event.keystroke.key == "escape"
                    && event.keystroke.modifiers == Modifiers::default()
                    && !window.has_active_dialog(cx)
                {
                    this.close("Escape in Settings", window, cx);
                    cx.stop_propagation();
                }
            })),
        });
        let p = brand::palette(cx);
        v_flex()
            .size_full()
            .bg(p.surface)
            .text_color(p.text)
            .key_context("OkilumSettings")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &CloseSettings, window, cx| {
                this.close("Close Settings command", window, cx)
            }))
            .on_action(cx.listener(|this, _: &FindSetting, window, cx| {
                if let Some((input, _)) = &this.search {
                    input.update(cx, |input, cx| input.focus(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &NextFoundSetting, _, cx| this.move_found(1, cx)))
            .on_action(cx.listener(|this, _: &PreviousFoundSetting, _, cx| this.move_found(-1, cx)))
            .on_action(cx.listener(|this, _: &LeaveSettingsSearch, window, cx| {
                if this.query(cx).is_empty() {
                    cx.propagate();
                } else {
                    this.clear_search(window, cx);
                }
            }))
            .on_action(cx.listener(|_, _: &OpenSettings, window, cx| {
                window.activate_window();
                cx.stop_propagation();
            }))
            .when(!cfg!(target_os = "macos"), |view| {
                let close_target = cx.entity().downgrade();
                view.child(
                    TitleBar::new()
                        .on_close_window(move |_, window, cx| {
                            close_target
                                .update(cx, |settings, cx| {
                                    settings.close("title bar close button", window, cx)
                                })
                                .ok();
                        })
                        .child("Settings")
                        .child(
                            h_flex()
                                .h_full()
                                .items_center()
                                .pr_3()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(self.close_button(cx)),
                        ),
                )
            })
            .when(cfg!(target_os = "macos"), |view| {
                let close = self.close_button(cx);
                view.child(self.caption.render(close, window, cx))
            })
            .child(content)
            .children({
                #[cfg(any(target_os = "linux", target_os = "macos", windows))]
                {
                    (self.section != Section::Sync)
                        .then(|| reader_settings_sync::presentation::approval_banner(cx))
                }
                #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
                {
                    None::<AnyElement>
                }
            })
    }
}

/// The last check's outcome, inline next to the check button (#995). A found
/// update offers its install action here instead of a modal.
pub(crate) fn update_status_row(id: &'static str, cx: &App) -> Option<AnyElement> {
    render_update_status(id, updater::status::get(), updater::restart_now, cx)
}

pub(crate) fn render_update_status(
    id: &'static str,
    status: updater::status::CheckStatus,
    restart: impl Fn(&mut App) + 'static,
    cx: &App,
) -> Option<AnyElement> {
    let restart = std::rc::Rc::new(restart);
    let line = updater::status::text_with_dns(
        &status,
        updater::status::fallback_dns(),
        std::time::SystemTime::now(),
    )?;
    let progress = updater::status::progress(&status);
    let available = matches!(status, updater::status::CheckStatus::Available(_));
    let retry = updater::status::can_retry(&status);
    Some(updates_ui::update_status(
        id,
        updates_ui::UpdateStatus {
            line,
            progress: progress.map(|progress| (progress.percent, progress.restart)),
            cancel: matches!(status, updater::status::CheckStatus::Downloading(_))
                || updater::can_cancel_update(),
            retry,
            available,
            on_restart: restart,
            on_cancel: std::rc::Rc::new(|_| updater::cancel_update()),
            on_retry: std::rc::Rc::new(|cx| {
                updater::check();
                cx.refresh_windows();
            }),
            on_install: std::rc::Rc::new(|_| updater::install_update()),
        },
        cx,
    ))
}

// Native QA uses the exact Settings methods/actions, without preview status or
// channel fixtures. These adapters are absent from normal product builds.
#[cfg(all(target_os = "linux", feature = "appimage-acceptance-harness"))]
pub(crate) fn acceptance_show(cx: &mut App) {
    show_section(None, Some(Section::About), cx);
}
#[cfg(all(target_os = "linux", feature = "appimage-acceptance-harness"))]
pub(crate) fn acceptance_channel(beta: bool, cx: &mut App) -> anyhow::Result<()> {
    let handle = cx
        .try_global::<SettingsWindow>()
        .and_then(|s| s.0)
        .ok_or_else(|| anyhow::anyhow!("Open native Settings first"))?;
    handle.update(cx, |root, _, cx| {
        let settings = root
            .view()
            .clone()
            .downcast::<Settings>()
            .map_err(|_| anyhow::anyhow!("Not native Settings"))?;
        settings.update(cx, |settings, cx| settings.select_update_channel(beta, cx));
        Ok(())
    })?
}
#[cfg(all(target_os = "linux", feature = "appimage-acceptance-harness"))]
pub(crate) fn acceptance_activate(cx: &mut App) -> anyhow::Result<()> {
    anyhow::ensure!(
        cx.try_global::<SettingsWindow>()
            .and_then(|s| s.0)
            .is_some(),
        "Open native Settings first"
    );
    updater::activate(cx);
    Ok(())
}
#[cfg(all(target_os = "linux", feature = "appimage-acceptance-harness"))]
pub(crate) fn acceptance_section(cx: &mut App) -> Option<String> {
    let handle = cx.try_global::<SettingsWindow>()?.0?;
    handle
        .update(cx, |root, _, cx| {
            let settings = root.view().clone().downcast::<Settings>().ok()?;
            Some(settings.read(cx).section.label().to_string())
        })
        .ok()
        .flatten()
}
