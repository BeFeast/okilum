//! Settings window section body below the app crate (epic #3241).
#![allow(clippy::type_complexity)]
use crate::reader_settings::{Section, INBOX_HELP};
use crate::reader_settings_ui::{
    appearance_section, editor_section, features_section, logs_section,
};
use crate::reader_settings_updates_ui as updates_ui;
use crate::{brand, reader_features};
use gpui::*;
use gpui_component::{v_flex, ThemeMode};
use std::path::PathBuf;
use std::rc::Rc;

pub type SetAppearance =
    Rc<dyn Fn(Option<ThemeMode>, Option<&std::path::Path>, &mut Window, &mut App)>;
pub type SetFeature = Rc<dyn Fn(reader_features::Feature, bool, &mut App)>;

pub struct AppearanceBody {
    pub current: Option<ThemeMode>,
    pub vault: Option<PathBuf>,
    pub theme_picker: AnyElement,
    pub font_picker: AnyElement,
    pub on_appearance: SetAppearance,
}

pub struct LogsBody {
    pub log_editor: AnyElement,
    pub vault_root: Option<PathBuf>,
    pub source_map: Option<AnyElement>,
    pub on_enable_logs: Rc<dyn Fn(&mut App)>,
    pub on_delete_regex: Rc<dyn Fn(&str, &mut App)>,
    pub on_https_sources: Rc<dyn Fn(&mut App)>,
    pub on_kibana_sources: Rc<dyn Fn(&mut App)>,
}

pub struct SettingsBody {
    pub section: Section,
    pub on_set_feature: SetFeature,
    pub keyboard: Vec<AnyElement>,
    pub spelling: Vec<AnyElement>,
    pub upload: AnyElement,
    pub appearance: AppearanceBody,
    pub vaults_card: AnyElement,
    pub vaults_list: Vec<AnyElement>,
    pub agents: Vec<AnyElement>,
    pub logs: LogsBody,
    pub updates: updates_ui::UpdatesSection,
    pub sync_panel: Option<Vec<AnyElement>>,
    pub t3: Vec<AnyElement>,
    pub about: AnyElement,
}

pub fn settings_body(body: SettingsBody, window: &mut Window, cx: &mut App) -> AnyElement {
    let p = brand::palette(cx);
    let content = v_flex().gap_4().child(
        div()
            .text_xl()
            .font_weight(FontWeight::SEMIBOLD)
            .child(body.section.label()),
    );
    match body.section {
        Section::Features => features_section(content, body.on_set_feature, cx),
        Section::Appearance => {
            let AppearanceBody {
                current,
                vault,
                theme_picker,
                font_picker,
                on_appearance,
            } = body.appearance;
            appearance_section(
                content,
                current,
                vault,
                theme_picker,
                font_picker,
                on_appearance,
                window,
                cx,
            )
        }
        Section::Reader => ui::reader_section(content, cx),
        Section::Keyboard => content.children(body.keyboard).into_any_element(),
        Section::Spelling => content.children(body.spelling).into_any_element(),
        Section::Editor => editor_section(content, body.upload, cx),
        Section::Vaults => content
            .child(body.vaults_card)
            .children(body.vaults_list)
            .into_any_element(),
        Section::Agents => content.children(body.agents).into_any_element(),
        Section::Logs => {
            let LogsBody {
                log_editor,
                vault_root,
                source_map,
                on_enable_logs,
                on_delete_regex,
                on_https_sources,
                on_kibana_sources,
            } = body.logs;
            logs_section(
                content,
                log_editor,
                vault_root,
                source_map,
                on_enable_logs,
                on_delete_regex,
                on_https_sources,
                on_kibana_sources,
                cx,
            )
        }
        Section::Updates => updates_ui::updates_section(content, body.updates, cx),
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        Section::Sync => div()
            .size_full()
            .children(body.sync_panel.unwrap_or_default())
            .into_any_element(),
        Section::T3 => content.children(body.t3).into_any_element(),
        Section::About => content.child(body.about).into_any_element(),
        Section::Inbox => content
            .child("Not connected")
            .child(div().text_sm().text_color(p.text_muted).child(INBOX_HELP))
            .into_any_element(),
    }
}

mod ui {
    pub use crate::reader_settings_ui::reader_section;
}
