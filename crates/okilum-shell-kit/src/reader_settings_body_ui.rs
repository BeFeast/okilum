//! Settings window section body below the app crate (epic #3241).
#![allow(clippy::type_complexity)]
use crate::reader_features;
use crate::reader_settings::Section;
use crate::reader_settings_ui::{
    appearance_section, editor_section, features_section, files_section, logs_section,
    open_vault_setting, sidebar_section, HiddenFiles,
};
use crate::reader_settings_updates_ui as updates_ui;
use gpui::prelude::FluentBuilder as _;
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
    pub hidden_files: Option<HiddenFiles>,
    pub vaults_card: AnyElement,
    pub vaults_list: Vec<AnyElement>,
    pub daily: Vec<AnyElement>,
    pub agents: Vec<AnyElement>,
    pub logs: LogsBody,
    pub updates: updates_ui::UpdatesSection,
    pub sync_panel: Option<Vec<AnyElement>>,
    pub t3: Vec<AnyElement>,
    pub about: AnyElement,
}

pub fn settings_body(body: SettingsBody, window: &mut Window, cx: &mut App) -> AnyElement {
    let content = v_flex().gap_4().child(
        div()
            .text_xl()
            .font_weight(FontWeight::SEMIBOLD)
            .child(body.section.label()),
    );
    let heading = |label: &'static str| {
        div()
            .pt_4()
            .text_lg()
            .font_weight(FontWeight::SEMIBOLD)
            .child(label)
    };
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
        Section::Sidebar => sidebar_section(content, body.hidden_files, cx),
        Section::Keyboard => content.children(body.keyboard).into_any_element(),
        Section::Spelling => content.children(body.spelling).into_any_element(),
        Section::Editor => editor_section(content, cx),
        Section::Files => files_section(content, body.upload, cx),
        Section::Vaults => content.child(body.vaults_card).into_any_element(),
        Section::AllVaults => content
            .child(open_vault_setting(cx))
            .children(body.vaults_list)
            .into_any_element(),
        Section::Daily => content.children(body.daily).into_any_element(),
        Section::Agents => content
            .children(body.agents)
            .when(!body.t3.is_empty(), |content| {
                content
                    .child(heading("T3").debug_selector(|| "settings-agents-t3".into()))
                    .children(body.t3)
            })
            .into_any_element(),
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
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        Section::Sync => div()
            .size_full()
            .children(body.sync_panel.unwrap_or_default())
            .into_any_element(),
        Section::About => content
            .child(updates_ui::updates_section(
                v_flex().gap_4(),
                body.updates,
                cx,
            ))
            .child(heading("About"))
            .child(body.about)
            .into_any_element(),
    }
}
