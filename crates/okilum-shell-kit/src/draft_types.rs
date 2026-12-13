//! Types a scratch draft can have (#3474): the type table, the recently
//! chosen types and the picker that offers them. A draft's type is its
//! document's extension (`Untitled.md`, `Untitled.js` …). Creating and
//! renaming drafts stays in the app crate (`reader_untitled::types`); the
//! picker only reports the chosen type to its owner.
use gpui::{
    div, prelude::*, px, App, Context, Entity, IntoElement, KeyBinding, Render, ScrollHandle,
    Subscription, Window,
};
use gpui_base::ElementExt as _;
use gpui_component::{
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex, Icon, IconName, Sizable as _,
};
use std::path::Path;
use std::rc::Rc;

use crate::brand;

gpui::actions!(
    draft_type,
    [
        NewDraftOfType,
        ChangeDraftType,
        TypeAccept,
        TypeNext,
        TypePrevious,
        CloseTypePicker
    ]
);

/// Every draft document is named `Untitled.<extension>`.
pub const STEM: &str = "Untitled";
pub const DISCARD_LABEL: &str = "Discard draft…";
pub const CHANGE_LABEL: &str = "Change type…";
pub const NEW_LABEL: &str = "New draft of type…";
#[cfg(any(windows, test))]
pub const NEW_OF_TYPE_KEY_WINDOWS: &str = "alt-t";
#[cfg(target_os = "macos")]
pub const NEW_OF_TYPE_KEY: &str = "cmd-alt-shift-n";
/// Alt+Shift switches the input language on Windows, Ctrl+Shift+B/F are
/// taken by Microsoft Pinyin, Ctrl+Shift+N is New Window, and Ctrl+Alt is
/// AltGr: Alt+T pairs with Alt+N (New scratch) and is free on Windows.
#[cfg(windows)]
pub const NEW_OF_TYPE_KEY: &str = NEW_OF_TYPE_KEY_WINDOWS;
#[cfg(not(any(target_os = "macos", windows)))]
pub const NEW_OF_TYPE_KEY: &str = "alt-shift-n";
/// Recently chosen types, newest first, one extension per line.
const RECENT: &str = "untitled-types";
const RECENT_KEPT: usize = 5;

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(NEW_OF_TYPE_KEY, NewDraftOfType, None),
        KeyBinding::new("enter", TypeAccept, Some("DraftTypePicker > Input")),
        KeyBinding::new("down", TypeNext, Some("DraftTypePicker > Input")),
        KeyBinding::new("up", TypePrevious, Some("DraftTypePicker > Input")),
        KeyBinding::new("escape", CloseTypePicker, Some("DraftTypePicker > Input")),
    ]);
}

/// One type a draft can have.
#[derive(Debug, PartialEq, Eq)]
pub struct DraftType {
    pub extension: &'static str,
    pub name: &'static str,
    /// Other words that find it: languages and their common extensions.
    pub aliases: &'static [&'static str],
}

impl DraftType {
    /// The draft document's file name for this type.
    pub fn file_name(&self) -> String {
        format!("{STEM}.{}", self.extension)
    }

    pub fn label(&self) -> String {
        format!("{} (.{})", self.name, self.extension)
    }

    /// Typing filters by extension, name or alias; a leading dot is allowed.
    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().trim_start_matches('.').to_lowercase();
        query.is_empty()
            || self.extension.starts_with(&query)
            || self.name.to_lowercase().contains(&query)
            || self.aliases.iter().any(|alias| alias.starts_with(&query))
    }
}

pub const MARKDOWN: DraftType = DraftType {
    extension: "md",
    name: "Markdown",
    aliases: &["markdown", "note"],
};

const fn kind(
    extension: &'static str,
    name: &'static str,
    aliases: &'static [&'static str],
) -> DraftType {
    DraftType {
        extension,
        name,
        aliases,
    }
}

/// Every type offered, Markdown first. Each extension is one the code viewer
/// recognises (`reader_code_file::language`), so the draft is highlighted.
pub const TYPES: &[DraftType] = &[
    MARKDOWN,
    kind("txt", "Plain text", &["text", "plain"]),
    kind("js", "JavaScript", &["javascript", "node", "ecmascript"]),
    kind("ts", "TypeScript", &["typescript"]),
    kind("json", "JSON", &[]),
    kind("py", "Python", &["python"]),
    kind("sh", "Shell", &["bash", "shell", "zsh"]),
    kind("html", "HTML", &["htm"]),
    kind("css", "CSS", &[]),
    kind("yaml", "YAML", &["yml"]),
    kind("toml", "TOML", &[]),
    kind("xml", "XML", &[]),
    kind("sql", "SQL", &[]),
    kind("csv", "CSV", &[]),
    kind("rs", "Rust", &["rust"]),
    kind("go", "Go", &["golang"]),
    kind("java", "Java", &[]),
    kind("c", "C", &[]),
    kind("cpp", "C++", &["cplusplus", "cxx", "cc"]),
    kind("cs", "C#", &["csharp"]),
    kind("swift", "Swift", &[]),
    kind("kt", "Kotlin", &["kotlin"]),
    kind("rb", "Ruby", &["ruby"]),
    kind("php", "PHP", &[]),
    kind("lua", "Lua", &[]),
    kind("diff", "Diff", &["patch"]),
];

/// The type with exactly this extension, as draft documents are named.
pub fn by_extension(extension: &str) -> Option<&'static DraftType> {
    TYPES.iter().find(|kind| kind.extension == extension)
}

/// Recently chosen types first, then the rest in list order.
pub fn ordered(session: &Path) -> Vec<&'static DraftType> {
    let recent: Vec<&'static DraftType> = std::fs::read_to_string(session.join(RECENT))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| by_extension(line.trim()))
        .take(RECENT_KEPT)
        .collect();
    let mut all = Vec::with_capacity(TYPES.len());
    for kind in recent.into_iter().chain(TYPES.iter()) {
        if !all.contains(&kind) {
            all.push(kind);
        }
    }
    all
}

/// Remember a chosen type for the picker. Losing this list loses nothing else.
pub fn remember(session: &Path, kind: &DraftType) -> anyhow::Result<()> {
    use std::io::Write as _;
    let mut kept = vec![kind.extension];
    for listed in ordered(session).into_iter().take(RECENT_KEPT) {
        if !kept.contains(&listed.extension) {
            kept.push(listed.extension);
        }
    }
    kept.truncate(RECENT_KEPT);
    let mut next = tempfile::NamedTempFile::new_in(session)?;
    for extension in kept {
        writeln!(next, "{extension}")?;
    }
    next.persist(session.join(RECENT))?;
    Ok(())
}

/// Called once the picker is done: `Some` with the chosen type, `None` when
/// it was dismissed. The owner closes the picker.
pub type OnDone = Rc<dyn Fn(Option<&'static DraftType>, &mut Window, &mut App)>;

pub struct TypePicker {
    title: &'static str,
    on_done: OnDone,
    types: Vec<&'static DraftType>,
    matches: Vec<&'static DraftType>,
    current: Option<&'static DraftType>,
    selected: usize,
    scroll: ScrollHandle,
    focus_on_mount: bool,
    input: Entity<InputState>,
    _subscription: Subscription,
}

impl TypePicker {
    pub fn new(
        title: &'static str,
        types: Vec<&'static DraftType>,
        current: Option<&'static DraftType>,
        on_done: OnDone,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Type or extension…"));
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::Change => {
                    this.filter(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.accept(window, cx),
                _ => {}
            });
        Self {
            title,
            on_done,
            matches: types.clone(),
            types,
            current,
            selected: 0,
            scroll: ScrollHandle::new(),
            focus_on_mount: true,
            input,
            _subscription: subscription,
        }
    }

    fn filter(&mut self, cx: &App) {
        let query = self.input.read(cx).value().to_string();
        self.matches = self
            .types
            .iter()
            .copied()
            .filter(|kind| kind.matches(&query))
            .collect();
        self.selected = 0;
        self.scroll.scroll_to_top_of_item(0);
    }

    pub fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        if !self.matches.is_empty() {
            self.selected = self
                .selected
                .saturating_add_signed(delta)
                .min(self.matches.len() - 1);
        }
        self.scroll.scroll_to_item(self.selected);
        cx.notify();
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        let on_done = self.on_done.clone();
        on_done(None, window, cx);
    }

    pub fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(&kind) = self.matches.get(self.selected) else {
            return;
        };
        let on_done = self.on_done.clone();
        on_done(Some(kind), window, cx);
    }
}

impl Render for TypePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.focus_on_mount) {
            let input = self.input.clone();
            window.defer(cx, move |window, cx| {
                input.update(cx, |input, cx| input.focus(window, cx))
            });
        }
        let p = brand::palette(cx);
        let rows: Vec<(String, bool)> = self
            .matches
            .iter()
            .map(|kind| (kind.label(), Some(*kind) == self.current))
            .collect();
        v_flex()
            .id("draft-type-picker")
            .debug_selector(|| "draft-type-picker".into())
            .occlude()
            .on_prepaint(gpui_base::GlobalState::record_native_overlay)
            .w(px(320.))
            .p_2()
            .gap_2()
            .rounded_lg()
            .shadow_lg()
            .bg(p.surface)
            .text_color(p.text)
            .on_mouse_down_out(cx.listener(|this, _, window, cx| this.close(window, cx)))
            .key_context("DraftTypePicker")
            .on_action(cx.listener(|this, _: &TypeAccept, window, cx| this.accept(window, cx)))
            .on_action(cx.listener(|this, _: &TypeNext, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &TypePrevious, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &CloseTypePicker, window, cx| this.close(window, cx)))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(p.text_muted)
                    .child(self.title),
            )
            .child(Input::new(&self.input).prefix(Icon::new(IconName::Search).small()))
            .child(
                v_flex()
                    .id("draft-type-results")
                    .track_scroll(&self.scroll)
                    .max_h(px(300.))
                    .overflow_y_scroll()
                    .when(self.matches.is_empty(), |d| {
                        d.child(div().py_2().text_color(p.text_muted).child("—"))
                    })
                    .children(rows.into_iter().enumerate().map(|(i, (label, current))| {
                        h_flex()
                            .id(("draft-type", i))
                            .debug_selector(move || format!("draft-type-{i}"))
                            .px_2()
                            .py_1()
                            .gap_2()
                            .rounded_md()
                            .cursor_pointer()
                            .when(i == self.selected, |d| d.bg(p.selected))
                            .hover(move |d| d.bg(p.selected))
                            .child(div().flex_1().min_w_0().text_ellipsis().child(label))
                            .when(current, |d| d.child(Icon::new(IconName::Check).small()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.selected = i;
                                this.accept(window, cx);
                            }))
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_extensions_are_unique() {
        let mut extensions: Vec<_> = TYPES.iter().map(|kind| kind.extension).collect();
        extensions.sort_unstable();
        extensions.dedup();
        assert_eq!(extensions.len(), TYPES.len(), "extensions are unique");
    }

    #[test]
    fn typing_filters_by_extension_name_or_language() {
        let find = |query: &str| -> Vec<&str> {
            TYPES
                .iter()
                .filter(|kind| kind.matches(query))
                .map(|kind| kind.extension)
                .collect()
        };
        assert_eq!(find("javas"), ["js"]);
        assert_eq!(find(".py"), ["py"]);
        assert_eq!(find("yml"), ["yaml"]);
        assert_eq!(find("JSON"), ["json"]);
        assert_eq!(find("").len(), TYPES.len());
    }

    #[test]
    fn recent_types_come_first() {
        let temp = tempfile::tempdir().unwrap();
        let session = temp.path();
        assert_eq!(ordered(session)[0].extension, "md");
        remember(session, by_extension("json").unwrap()).unwrap();
        remember(session, by_extension("js").unwrap()).unwrap();
        let order: Vec<_> = ordered(session).iter().map(|k| k.extension).collect();
        assert_eq!(&order[..3], ["js", "json", "md"]);
        assert_eq!(order.len(), TYPES.len(), "no duplicates");
    }

    #[test]
    fn windows_default_shortcut_avoids_pinyin_and_reserved_chords() {
        assert_ne!(NEW_OF_TYPE_KEY_WINDOWS, "ctrl-shift-b");
        assert_ne!(NEW_OF_TYPE_KEY_WINDOWS, "ctrl-shift-f");
        assert_ne!(NEW_OF_TYPE_KEY_WINDOWS, "ctrl-shift-n");
        let stroke = gpui::Keystroke::parse(NEW_OF_TYPE_KEY_WINDOWS).unwrap();
        assert!(!(stroke.modifiers.control && stroke.modifiers.alt));
        assert!(!(stroke.modifiers.alt && stroke.modifiers.shift));
    }
}
