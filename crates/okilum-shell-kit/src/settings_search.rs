//! Search over every Settings page (#3107): one entry per setting, so a query
//! finds the page and the row without opening pages first.
use crate::{prelude::*, reader_features::Feature, reader_settings::Section, settings_row::Reveal};
use gpui_component::{Icon, IconName};

pub struct Entry {
    pub section: Section,
    /// The row's own label; a found row with this label is highlighted.
    pub label: &'static str,
    /// Other words people use for it.
    pub words: &'static str,
}

const fn entry(section: Section, label: &'static str, words: &'static str) -> Entry {
    Entry {
        section,
        label,
        words,
    }
}

#[rustfmt::skip]
const ENTRIES: &[Entry] = &[
    entry(Section::Appearance, "Mode", "theme dark light system night"),
    entry(Section::Appearance, "Text size", "font zoom bigger smaller"),
    entry(Section::Appearance, "Normal note width", "column line length wide"),
    entry(Section::Appearance, "UI zoom step", "scale interface size"),
    entry(Section::Appearance, "Color theme", "colour palette nord paper graphite"),
    entry(Section::Appearance, "Fonts", "font typeface typography code"),
    entry(Section::Sidebar, "File tree labels", "file name title sidebar"),
    entry(Section::Sidebar, "Show the open note in the file tree", "reveal sidebar follow select"),
    entry(Section::Sidebar, "Show hidden files", "dotfiles tree sidebar"),
    entry(Section::Sidebar, "Show labels on toolbar buttons", "icons names"),
    entry(Section::Sidebar, "Show previews in Recent", "thumbnails switcher everywhere"),
    entry(Section::Editor, "Open notes in", "read edit mode default live preview source"),
    entry(Section::Editor, "Reading density", "line spacing paragraph compact"),
    entry(Section::Editor, "Line numbers in Edit", "gutter source rows note"),
    entry(Section::Editor, "Archive closed scratch drafts", "untitled days"),
    entry(Section::Editor, "Close brackets and quotes", "auto pair"),
    entry(Section::Editor, "Close Markdown marks", "auto pair bold italic"),
    entry(Section::Editor, "Close code fences", "backticks"),
    entry(Section::Files, "Convert images to WebP", "compress paste picture"),
    entry(Section::Files, "Image quality", "compress webp picture"),
    entry(Section::Files, "Keep original images", "webp picture"),
    entry(Section::Files, "Ask before copying files larger than", "paste drop big size limit"),
    entry(Section::Files, "Upload pasted and dropped files to pomoi.co", "share link image"),
    entry(Section::Files, "pomoi.co token", "upload share key"),
    entry(Section::Spelling, "Check spelling with LanguageTool", "grammar spellcheck"),
    entry(Section::Spelling, "Server", "languagetool url language"),
    entry(Section::Spelling, "Username and API key", "languagetool premium"),
    entry(Section::Vaults, "Now", "feed sidebar activity"),
    entry(Section::Vaults, "Vault colour", "color accent dot"),
    entry(Section::Vaults, "Custom colour", "color hex accent"),
    entry(Section::Vaults, "Tint title bar", "color colour window"),
    entry(Section::Vaults, "Templates folder", "new note"),
    entry(Section::Vaults, "Attachments folder", "images files paste"),
    entry(Section::Vaults, "Rename vault", "name"),
    entry(Section::AllVaults, "Open another vault", "window switch"),
    entry(Section::AllVaults, "Other vaults", "list default remove folder"),
    entry(Section::Daily, "Daily notes folder", "today journal"),
    entry(Section::Daily, "Daily note name", "today date format journal"),
    entry(Section::Daily, "Daily note template", "today journal"),
    entry(Section::Daily, "Later entries", "today time heading"),
    entry(Section::Daily, "Reminder time", "notification hour"),
    entry(Section::Daily, "Reminders note", "remind me tasks"),
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    entry(Section::Sync, "Sync", "share computer pair device syncthing vault"),
    entry(Section::Agents, "Agent write folders", "permission mcp allow"),
    entry(Section::Agents, "T3", "manager connection sign in projects"),
    entry(Section::Logs, "Open log source links in", "editor vs code cursor zed jetbrains"),
    entry(Section::Logs, "Log source paths", "build checkout stack"),
    entry(Section::Logs, "Remote log sources", "kibana https regex"),
    entry(Section::Keyboard, "Keyboard shortcuts", "keys hotkey keymap bindings"),
    entry(Section::Features, "Agents", "module enable projects manager t3"),
    entry(Section::Features, "Second brain", "module enable workspace"),
    entry(Section::Features, "Sync", "module enable turn on"),
    entry(Section::Features, "Logs", "module enable kibana remote"),
    entry(Section::Features, "Inbox", "phone capture"),
    entry(Section::About, "Updates", "check version beta stable channel upgrade download"),
    entry(Section::About, "Fallback DNS for updates", "network"),
    entry(Section::About, "About", "version build licence license"),
];

/// Entries where every typed word starts a word of the label, the page, the
/// group or the aliases. Label matches come first.
pub fn find(query: &str) -> Vec<&'static Entry> {
    let query = query.to_lowercase();
    let typed: Vec<_> = query.split_whitespace().collect();
    if typed.is_empty() {
        return Vec::new();
    }
    let has = |text: &str, word: &str| {
        text.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .any(|part| part.starts_with(word))
    };
    let mut found: Vec<_> = ENTRIES
        .iter()
        .filter(|entry| entry.label != "Fallback DNS for updates" || cfg!(target_os = "linux"))
        .filter(|entry| {
            typed.iter().all(|word| {
                has(entry.label, word)
                    || has(entry.words, word)
                    || has(entry.section.label(), word)
                    || has(entry.section.group(), word)
            })
        })
        .collect();
    found.sort_by_key(|entry| !typed.iter().all(|word| has(entry.label, word)));
    found
}

#[derive(Default)]
pub struct Selection(usize);

impl Selection {
    pub fn reset(&mut self) {
        self.0 = 0;
    }

    pub fn index(&self) -> usize {
        self.0
    }

    pub fn move_by(&mut self, query: &str, delta: isize) -> bool {
        let count = find(query).len();
        if count == 0 {
            return false;
        }
        self.0 = (self.0.min(count - 1) as isize + delta).rem_euclid(count as isize) as usize;
        true
    }

    pub fn entry(&self, query: &str) -> Option<&'static Entry> {
        let found = find(query);
        found
            .get(self.0.min(found.len().saturating_sub(1)))
            .copied()
    }
}

/// Opening a result for a disabled module lands on its switch.
pub fn entry_target(
    entry: &Entry,
    mut enabled: impl FnMut(Feature) -> bool,
) -> (Section, &'static str) {
    if entry.section == Section::Agents && entry.label == "T3" && !enabled(Feature::Agents) {
        return (Section::Features, Feature::Agents.label());
    }
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    if entry.section == Section::Sync && !enabled(Feature::Sync) {
        return (Section::Features, entry.label);
    }
    (entry.section, entry.label)
}

pub type OpenEntry = Rc<dyn Fn(&'static Entry, &mut Window, &mut App)>;

pub fn results(
    query: &str,
    selected: usize,
    reveal: &Reveal,
    on_open: OpenEntry,
    cx: &App,
) -> AnyElement {
    let p = brand::palette(cx);
    let hover = cx.theme().list_hover;
    let found = find(query);
    v_flex()
        .gap_1()
        .debug_selector(|| "settings-search-results".into())
        .child(
            div()
                .pb_2()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child("Search results"),
        )
        .when(found.is_empty(), |list| {
            list.child(
                div()
                    .text_color(p.text_muted)
                    .child(format!("No settings match “{}”.", query.trim())),
            )
        })
        .children(found.into_iter().enumerate().map(|(index, entry)| {
            let on_open = on_open.clone();
            h_flex()
                .id(("settings-search-result", index))
                .debug_selector(move || format!("settings-search-result-{index}"))
                .w_full()
                .gap_3()
                .px_2()
                .py_1p5()
                .rounded(px(6.))
                .cursor_pointer()
                .relative()
                .when(index == selected, |row| {
                    row.bg(p.selected).child(reveal.marker())
                })
                .hover(move |row| row.bg(hover))
                .child(entry.section.icon().size_4().text_color(p.text_muted))
                .child(v_flex().flex_1().min_w_0().child(entry.label).child(
                    div().text_sm().text_color(p.text_muted).child(format!(
                        "{} › {}",
                        entry.section.group(),
                        entry.section.label()
                    )),
                ))
                .child(
                    Icon::new(IconName::ChevronRight)
                        .small()
                        .text_color(p.text_muted),
                )
                .on_click(move |_, window, cx| on_open(entry, window, cx))
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    fn labels(query: &str) -> Vec<&'static str> {
        find(query).into_iter().map(|entry| entry.label).collect()
    }

    #[test]
    fn issue3107_finds_settings_by_name_alias_and_page() {
        assert_eq!(labels("fences"), ["Close code fences"]);
        assert!(labels("dark").contains(&"Mode"), "alias");
        assert!(labels("daily template").contains(&"Daily note template"));
        assert!(
            labels("look sidebar").contains(&"File tree labels"),
            "group and page"
        );
        assert_eq!(labels("text size")[0], "Text size", "names come first");
        assert!(labels("zebra").is_empty());
        assert!(labels("  ").is_empty());
    }

    #[test]
    fn reader_settings_search_selection_wraps_and_clamps() {
        let mut selection = Selection::default();
        let query = "logs";
        let results = find(query);
        assert!(results.len() > 1);
        assert!(selection.move_by(query, -1));
        assert_eq!(
            selection.entry(query).unwrap().label,
            results.last().unwrap().label
        );
        assert_eq!(
            selection.entry("fences").unwrap().label,
            "Close code fences"
        );
        assert!(selection.move_by(query, 1));
        assert_eq!(selection.index(), 0);
        assert!(!selection.move_by("zebra", 1));
        assert!(selection.entry("zebra").is_none());
        assert!(selection.move_by(query, 1));
        selection.reset();
        assert_eq!(selection.index(), 0);
    }

    #[test]
    fn reader_settings_search_routes_only_disabled_module_entries_to_the_switch() {
        let t3 = find("T3")
            .into_iter()
            .find(|entry| entry.label == "T3")
            .unwrap();
        assert_eq!(entry_target(t3, |_| false), (Section::Features, "Agents"));
        assert_eq!(entry_target(t3, |_| true), (Section::Agents, "T3"));
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        {
            let sync = find("Sync")
                .into_iter()
                .find(|entry| entry.section == Section::Sync)
                .unwrap();
            assert_eq!(entry_target(sync, |_| false), (Section::Features, "Sync"));
            assert_eq!(entry_target(sync, |_| true), (Section::Sync, "Sync"));
        }
    }

    #[test]
    fn issue3107_every_page_can_be_found() {
        for section in Section::all() {
            assert!(
                ENTRIES.iter().any(|entry| entry.section == section),
                "{} has no search entry",
                section.label()
            );
        }
    }
}
