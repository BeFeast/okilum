//! Document typography. The application chrome keeps the branded UI font.
use crate::prelude::*;
use gpui_component::select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState};
use okilum_shell_kit::settings_row::setting_row;
use std::cell::{Cell, OnceCell};

#[cfg(test)]
mod list_layout_tests;

pub use okilum_shell_kit::font_role::Role;

const LAZY_CATALOG: bool = cfg!(target_os = "macos");

struct Catalog(Vec<SharedString>);
impl Catalog {
    fn new(names: Vec<String>) -> Self {
        let mut names = names;
        names.extend([brand::SANS_FONT.into(), brand::MONO_FONT.into()]);
        names.retain(|name| !name.trim().is_empty());
        names.sort_by_cached_key(|name| name.to_lowercase());
        names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        Self(names.into_iter().map(SharedString::from).collect())
    }
    fn resolve(&self, selected: &str, role: Role) -> SharedString {
        self.0
            .iter()
            .find(|name| name.eq_ignore_ascii_case(selected))
            .cloned()
            .unwrap_or_else(|| role.default_family().into())
    }
}

#[derive(Default)]
struct DocumentFonts {
    catalog: OnceCell<Catalog>,
    pending: Cell<Option<Task<Catalog>>>,
}

impl Global for DocumentFonts {}

impl DocumentFonts {
    fn catalog(&self, cx: &App) -> &Catalog {
        self.catalog.get_or_init(|| match self.pending.take() {
            Some(pending) => futures::executor::block_on(pending),
            None => Catalog::new(cx.text_system().all_font_names()),
        })
    }
}

fn embedded_family(selected: &str) -> Option<&'static str> {
    [brand::SANS_FONT, brand::MONO_FONT]
        .into_iter()
        .find(|name| name.eq_ignore_ascii_case(selected))
}

fn resolve_lazy<'a>(
    selected: &str,
    role: Role,
    catalog: impl FnOnce() -> &'a Catalog,
) -> SharedString {
    match embedded_family(selected) {
        Some(name) => name.into(),
        None => catalog().resolve(selected, role),
    }
}

/// Overlap CoreText enumeration with the rest of startup only when saved
/// preferences need a system family. Bundled selections never wait for it.
pub fn prepare_catalog(cx: &mut App) {
    if LAZY_CATALOG
        && [Role::Note, Role::Code]
            .into_iter()
            .any(|role| embedded_family(reader_ui_state::selected_font(role, cx)).is_none())
    {
        let text = cx.text_system().clone();
        let pending = cx
            .background_executor()
            .spawn(async move { Catalog::new(text.all_font_names()) });
        // Catalog::new includes both bundled families even if this task
        // enumerates before brand::load_fonts registers their faces.
        cx.default_global::<DocumentFonts>()
            .pending
            .set(Some(pending));
    }
}

/// Keep eager enumeration after font registration on Linux and Windows.
/// On macOS, only a system selection or the Settings picker needs the list.
pub fn install(cx: &mut App) {
    if !cx.has_global::<DocumentFonts>() {
        cx.set_global(DocumentFonts::default());
    }
    if !LAZY_CATALOG {
        cx.global::<DocumentFonts>().catalog(cx);
    }
}

pub fn family(role: Role, cx: &App) -> SharedString {
    let Some(fonts) = cx.try_global::<DocumentFonts>() else {
        return role.default_family().into();
    };
    let selected = reader_ui_state::selected_font(role, cx);
    if LAZY_CATALOG {
        resolve_lazy(selected, role, || fonts.catalog(cx))
    } else {
        fonts.catalog(cx).resolve(selected, role)
    }
}
pub fn note(cx: &App) -> SharedString {
    family(Role::Note, cx)
}
/// Document styles shared by notes, rendered Live blocks and hover previews.
pub fn text_style(cx: &App) -> TextViewStyle {
    let mut style = reader_text_style(cx.theme());
    // Match the existing nested-list step, once before the outer marker (#2239).
    style.root_list_indent = rems(1.);
    style.inline_code_font_family = Some(code(cx));
    style.code_block.text.font_family = Some(code(cx));
    style
}
/// Scale fenced code with the document's configured text size and zoom.
pub fn document_style(cx: &App) -> TextViewStyle {
    let mut style = text_style(cx);
    style.code_block.text.font_size = Some(reader_text_zoom::code_block_font_size(cx).into());
    style
}
pub fn code(cx: &App) -> SharedString {
    family(Role::Code, cx)
}

#[derive(Clone)]
struct FontItem(SharedString);
impl SelectItem for FontItem {
    type Value = SharedString;
    fn title(&self) -> SharedString {
        self.0.clone()
    }
    fn value(&self) -> &SharedString {
        &self.0
    }
    fn render(&self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .font_family(self.0.clone())
            .truncate()
            .child(format!("{} · Aa 0123", self.0))
    }
}
type Choice = SelectState<SearchableVec<FontItem>>;

#[derive(Default)]
pub struct Picker {
    choices: Option<[Entity<Choice>; 2]>,
    subscriptions: Vec<Subscription>,
}
impl Picker {
    fn init(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.choices.is_some() {
            return;
        }
        install(cx);
        self.choices = Some([Role::Note, Role::Code].map(|role| {
            let catalog = cx.global::<DocumentFonts>().catalog(cx);
            let selected = catalog.resolve(reader_ui_state::selected_font(role, cx), role);
            let items = catalog.0.iter().cloned().map(FontItem).collect::<Vec<_>>();
            let index = items
                .iter()
                .position(|item| item.0 == selected)
                .map(|row| gpui_component::IndexPath::default().row(row));
            let choice = cx.new(|cx| {
                SelectState::new(SearchableVec::new(items), index, window, cx).searchable(true)
            });
            self.subscriptions
                .push(cx.subscribe(&choice, move |_, _, event, cx| {
                    if let SelectEvent::Confirm(Some(value)) = event {
                        reader_ui_state::set_selected_font(role, value, cx);
                    }
                }));
            choice
        }));
    }
    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for role in [Role::Note, Role::Code] {
            reader_ui_state::set_selected_font(role, role.default_family(), cx);
            if let Some(choices) = &self.choices {
                choices[role.index()].update(cx, |choice, cx| {
                    choice.set_selected_value(&role.default_family().into(), window, cx);
                });
            }
        }
        cx.notify();
    }
}
impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.init(window, cx);
        let choices = self.choices.as_ref().unwrap();
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child("Document fonts")
                    .child(
                        Button::new("document-fonts-default")
                            .debug_selector(|| "document-fonts-default".into())
                            .ghost()
                            .icon(IconName::Undo2)
                            .accessibility_label("Restore default fonts")
                            .tooltip("Default fonts: Noto Sans and Cascadia Code")
                            .on_click(cx.listener(|this, _, window, cx| this.reset(window, cx))),
                    ),
            )
            .children(
                [
                    (
                        Role::Note,
                        "Note text",
                        "Reader, Live Preview and tables.",
                        "note-font",
                    ),
                    (
                        Role::Code,
                        "Code",
                        "Source, code files and code spans.",
                        "code-font",
                    ),
                ]
                .map(|(role, label, help, id)| {
                    setting_row(
                        label,
                        help,
                        div().debug_selector(move || id.into()).child(
                            Select::new(&choices[role.index()])
                                .w(px(240.))
                                .menu_width(px(360.))
                                .menu_max_h(px(280.))
                                .accessibility_label(label),
                        ),
                        cx,
                    )
                }),
            )
            .child(
                div()
                    .font_family(note(cx))
                    .child("The quick brown fox · אבג · 😀"),
            )
            .child(div().font_family(code(cx)).child("let answer = 42; // 😀"))
    }
}

#[cfg(test)]
mod tests;
