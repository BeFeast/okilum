//! Toolbar path (#3669, #3720) state and UI rendering below the app crate (epic #3241).
use crate::prelude::*;
use crate::reader_shortcuts;
use gpui_component::menu::{DropdownMenu as _, PopupMenu};
use okilum_shell_kit::{
    projects_picker, quick_open::NavEntry as Entry, reader_chrome::header_controls, vault_name,
};
use std::cell::Cell;

gpui::actions!(
    title_nav,
    [
        NavMenuNext,
        NavMenuPrevious,
        NavMenuCycleNext,
        NavMenuCyclePrevious,
        NavMenuOpen
    ]
);

pub const MENU_CONTEXT: &str = "TitleNavMenu";
/// Below this width the toolbar uses its compact controls.
pub const COMPACT_BELOW: f32 = 960.;
const MENU_WIDTH: f32 = 350.;
/// The Recent footer's words after its key caps (#1517).
const CYCLE_HINT: &str = "cycles recent";
/// The switcher's avatar inside a project.
pub const SWITCHER_AVATAR: f32 = 16.;

pub fn bind_menu_keys(cx: &mut App) {
    cx.bind_keys([
        // The open menu owns Ctrl+Tab, the key its footer names (#1517): without
        // these the Reader-wide recent switcher took it behind the menu.
        gpui::key_binding("ctrl-tab", NavMenuCycleNext, Some(MENU_CONTEXT)),
        gpui::key_binding("ctrl-shift-tab", NavMenuCyclePrevious, Some(MENU_CONTEXT)),
        gpui::key_binding("down", NavMenuNext, Some(MENU_CONTEXT)),
        gpui::key_binding("up", NavMenuPrevious, Some(MENU_CONTEXT)),
        gpui::key_binding("enter", NavMenuOpen, Some(MENU_CONTEXT)),
    ]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
    Recent,
    Pinned,
}

impl Menu {
    pub fn id(self) -> &'static str {
        match self {
            Menu::Recent => "recent",
            Menu::Pinned => "pinned",
        }
    }
}

/// What Recent and Pinned list inside a project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Project,
    Vault,
}

#[derive(Clone, Copy, Default)]
pub struct Triggers {
    pub switcher: Bounds<Pixels>,
    pub recent: Bounds<Pixels>,
    pub pinned: Bounds<Pixels>,
}

#[derive(Default)]
pub struct State {
    pub menu: Option<Menu>,
    pub selected: usize,
    pub show_all: bool,
    pub switcher_open: bool,
    pub switcher_origin: Point<Pixels>,
    /// Painted trigger bounds: menus open below them, and a press on a
    /// trigger is the trigger's click, not an outside press.
    pub triggers: Rc<Cell<Triggers>>,
    pub focus: Option<FocusHandle>,
    pub scroll: ScrollHandle,
}

impl State {
    pub fn close(&mut self) {
        self.menu = None;
        self.switcher_open = false;
        self.show_all = false;
    }

    pub fn on_switcher(&self, position: Point<Pixels>) -> bool {
        self.triggers.get().switcher.contains(&position)
    }

    pub fn on_trigger(&self, position: Point<Pixels>) -> bool {
        let t = self.triggers.get();
        [t.switcher, t.recent, t.pinned]
            .iter()
            .any(|bounds| bounds.contains(&position))
    }
}

/// The switcher's label, icon and tooltip. Inside a project the picture is
/// the project's avatar (#1627), drawn by the caller; no icon here.
pub fn switcher_face(
    active: Option<&okilum_t3::projects::Project>,
) -> (SharedString, Option<Icon>, &'static str) {
    use okilum_shell_kit::projects_picker::PROJECTS_ICON;
    match active {
        Some(project) => (project.name.clone().into(), None, "Switch or leave project"),
        None => (
            "Projects".into(),
            Some(Icon::default().path(PROJECTS_ICON)),
            "Projects",
        ),
    }
}

pub fn trigger_probe(
    triggers: Rc<Cell<Triggers>>,
    control: impl IntoElement,
    record: impl Fn(&mut Triggers, Bounds<Pixels>) + 'static,
) -> Div {
    div().relative().flex_none().child(control).child(
        canvas(
            |_, _, _| (),
            move |bounds, _, _, _| {
                let mut t = triggers.get();
                record(&mut t, bounds);
                triggers.set(t);
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full(),
    )
}

/// Host surface needed to render the title-bar navigation controls and popover.
pub trait TitleNavHost: Sized + 'static {
    fn title_nav_state(&self) -> &State;
    fn title_nav_state_mut(&mut self) -> &mut State;
    fn single_file(&self) -> bool;
    fn vault_root(&self) -> &Path;
    fn agents_enabled(&self, cx: &App) -> bool;
    fn active_project(&self) -> Option<&okilum_t3::projects::Project>;
    fn active_t3_id_present(&self) -> bool;
    fn active_t3_linked(&self) -> bool;
    fn switcher_picker(&self) -> Option<Entity<projects_picker::ProjectsPicker>>;
    fn wrap_entry_hover(&self, element: Stateful<Div>, entry: Entry) -> AnyElement;
    fn return_to_files_tooltip(&self, cx: &App) -> SharedString;
    fn show_project_files(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn build_vault_menu(
        weak: WeakEntity<Self>,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu;
    fn toggle_project_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn open_project_menu(
        &mut self,
        project: okilum_t3::projects::Project,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
    fn toggle_nav_menu(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>);
    fn close_nav_menu(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn move_nav_menu(&mut self, delta: isize, wrap: bool, cx: &mut Context<Self>);
    fn open_nav_entry(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>);
    fn nav_visible(&self, menu: Menu) -> (Vec<Entry>, bool);
    fn nav_scope(&self) -> Option<Scope>;
    fn set_nav_scope(&mut self, scope: Scope, cx: &mut Context<Self>);
    fn focus_nav_menu(&mut self, window: &mut Window, cx: &mut Context<Self>);
    /// The vault's Пульт (#3582): `None` when the vault has none, otherwise
    /// whether it is on screen.
    fn vault_dashboard(&self, _cx: &App) -> Option<bool> {
        None
    }
    fn vault_dashboard_tooltip(&self, _cx: &App) -> SharedString {
        VAULT_DASHBOARD_LABEL.into()
    }
    fn open_vault_dashboard(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
}

/// The title-bar button of the vault's Пульт (#3582).
pub const VAULT_DASHBOARD_LABEL: &str = "Dashboard";

pub fn render_title_nav<H: TitleNavHost>(host: &H, available: f32, cx: &mut Context<H>) -> Div {
    let compact = available < COMPACT_BELOW;
    let mut row = header_controls();
    if host.single_file() {
        return row;
    }
    row = row.child(render_title_vault(host, compact, cx));
    if host.agents_enabled(cx) {
        row = row.child(render_title_switcher(host, compact, cx));
        if let Some(active) = host.vault_dashboard(cx) {
            row = row.child(render_title_dashboard(host, active, cx));
        }
    }
    row.child(render_title_menu_button(
        host,
        Menu::Pinned,
        "Pinned",
        brand::READER_PIN_ICON,
        compact,
        cx,
    ))
}

/// Everywhere: recent across all vaults, the rightmost menu (#3720).
pub fn render_title_everywhere<H: TitleNavHost>(
    host: &H,
    available: f32,
    cx: &mut Context<H>,
) -> AnyElement {
    let compact = available < COMPACT_BELOW;
    render_title_menu_button(
        host,
        Menu::Recent,
        "Everywhere",
        brand::READER_CLOCK_ICON,
        compact,
        cx,
    )
}

#[inline(never)]
fn render_title_vault<H: TitleNavHost>(host: &H, compact: bool, cx: &mut Context<H>) -> AnyElement {
    let vault_root = host.vault_root();
    let title = vault_name::shown(vault_root, cx);
    let in_project = host.active_project().is_some();
    let icon = Icon::default().path(brand::READER_VAULT_ICON);
    let accent = reader_ui_state::vault_color(vault_root, cx);
    let face = Button::new("title-vault")
        .ghost()
        .h(px(28.))
        .max_w(px(if compact { 126. } else { 180. }))
        .overflow_hidden()
        .rounded(px(6.))
        .font_weight(FontWeight::SEMIBOLD)
        .debug_selector(|| "title-vault".into())
        .child(
            h_flex()
                .gap_1p5()
                .min_w_0()
                .child(
                    div()
                        .flex_none()
                        .when_some(accent, |icon, color| {
                            icon.text_color(color.color(cx))
                                .debug_selector(|| "title-vault-accent".into())
                        })
                        .child(icon.small()),
                )
                .child(div().min_w_0().truncate().child(title)),
        );
    if in_project {
        return face
            .tooltip(host.return_to_files_tooltip(cx))
            .on_click(cx.listener(|this, _, window, cx| this.show_project_files(window, cx)))
            .into_any_element();
    }
    let weak = cx.entity().downgrade();
    face.dropdown_caret(true)
        .tooltip(vault_name::path_tooltip(vault_root))
        .dropdown_menu(move |menu, window, cx| H::build_vault_menu(weak.clone(), menu, window, cx))
        .into_any_element()
}

/// «Пульт»: one click back to the vault's dashboard from any note or
/// project (#3582).
#[inline(never)]
fn render_title_dashboard<H: TitleNavHost>(
    host: &H,
    active: bool,
    cx: &mut Context<H>,
) -> AnyElement {
    Button::new("title-dashboard")
        .ghost()
        .label(VAULT_DASHBOARD_LABEL)
        .selected(active)
        .h(px(28.))
        .rounded(px(6.))
        .font_weight(FontWeight::SEMIBOLD)
        .tooltip(host.vault_dashboard_tooltip(cx))
        .debug_selector(|| "title-dashboard".into())
        .on_click(cx.listener(|this, _, window, cx| this.open_vault_dashboard(window, cx)))
        .into_any_element()
}

#[inline(never)]
fn render_title_switcher<H: TitleNavHost>(
    host: &H,
    compact: bool,
    cx: &mut Context<H>,
) -> AnyElement {
    // «Projects ▾» outside a project, «◆ <project> ▾» inside (#1519).
    let active = host.active_project();
    let (label, icon, tip) = switcher_face(active);
    let avatar = active.map(|project| {
        if host.active_t3_id_present() {
            projects_picker::t3_icon(project, SWITCHER_AVATAR, cx)
        } else {
            okilum_shell_kit::project_avatar::project_avatar(project, SWITCHER_AVATAR, cx)
        }
    });
    let face = match (icon, avatar) {
        (_, Some(avatar)) => Button::new("title-switcher").ghost().child(
            h_flex()
                .gap_1p5()
                .min_w_0()
                .child(
                    div()
                        .debug_selector(|| "title-switcher-avatar".into())
                        .flex_none()
                        .child(avatar),
                )
                .child(div().min_w_0().truncate().child(label)),
        ),
        (Some(icon), None) => Button::new("title-switcher")
            .ghost()
            .icon(icon)
            .label(label),
        (None, None) => Button::new("title-switcher").ghost().label(label),
    };
    trigger_probe(
        host.title_nav_state().triggers.clone(),
        face.dropdown_caret(true)
            .selected(host.title_nav_state().switcher_open)
            .h(px(28.))
            .max_w(px(if compact { 146. } else { 220. }))
            .overflow_hidden()
            .rounded(px(6.))
            .font_weight(FontWeight::SEMIBOLD)
            .tooltip(tip)
            .debug_selector(|| "title-switcher".into())
            .on_click(cx.listener(|this, _, window, cx| this.toggle_project_switcher(window, cx))),
        |t, b| t.switcher = b,
    )
    // Right-click on «◆ project ▾»: Change icon… (#1627).
    .on_mouse_down(
        MouseButton::Right,
        cx.listener(|this, _, window, cx| {
            if this.active_t3_linked() {
                return;
            }
            if let Some(project) = this
                .active_project()
                .cloned()
                .filter(|project| !project.folder.as_os_str().is_empty())
            {
                cx.stop_propagation();
                this.open_project_menu(project, window, cx);
            }
        }),
    )
    .into_any_element()
}

#[inline(never)]
fn render_title_menu_button<H: TitleNavHost>(
    host: &H,
    menu: Menu,
    label: &'static str,
    icon: &'static str,
    compact: bool,
    cx: &mut Context<H>,
) -> AnyElement {
    let selector = format!("title-{}", menu.id());
    let tooltip = match menu {
        Menu::Recent => "Everywhere · Recent across all vaults",
        Menu::Pinned => label,
    };
    let button = Button::new(SharedString::from(selector.clone()))
        .ghost()
        .icon(Icon::default().path(icon))
        .when(!compact, |b| b.label(label).dropdown_caret(true))
        .when(compact, |b| b.w(px(28.)))
        .selected(host.title_nav_state().menu == Some(menu))
        .h(px(28.))
        .rounded(px(6.))
        .tooltip(tooltip)
        .debug_selector(move || selector.clone())
        .on_click(cx.listener(move |this, _, window, cx| this.toggle_nav_menu(menu, window, cx)));
    trigger_probe(
        host.title_nav_state().triggers.clone(),
        button,
        move |t, b| match menu {
            Menu::Recent => t.recent = b,
            Menu::Pinned => t.pinned = b,
        },
    )
    .into_any_element()
}

/// The open switcher popover or menu, mounted over the window.
pub fn render_title_nav_overlay<H: TitleNavHost>(
    host: &H,
    cx: &mut Context<H>,
) -> Option<AnyElement> {
    let state = host.title_nav_state();
    if state.switcher_open {
        let picker = host.switcher_picker()?;
        return Some(projects_picker::mount(picker, state.switcher_origin).into_any_element());
    }
    let menu = state.menu?;
    let triggers = state.triggers.get();
    let trigger = match menu {
        Menu::Recent => triggers.recent,
        Menu::Pinned => triggers.pinned,
    };
    Some(
        anchored()
            .position(point(trigger.left(), trigger.bottom() + px(4.)))
            .snap_to_window_with_margin(px(12.))
            .child(render_nav_menu(host, menu, cx))
            .into_any_element(),
    )
}

fn render_nav_menu<H: TitleNavHost>(host: &H, menu: Menu, cx: &mut Context<H>) -> impl IntoElement {
    let p = brand::palette(cx);
    let theme = cx.theme();
    let (surface, foreground) = (theme.popover, theme.popover_foreground);
    let (active, hover, border) = (theme.list_active, theme.list_hover, theme.border);
    let muted = p.text_muted;
    let (entries, more) = host.nav_visible(menu);
    let state = host.title_nav_state();
    let selected = state.selected.min(entries.len().saturating_sub(1));
    let scope = host.nav_scope();
    let mut panel = v_flex()
        .id("title-nav-menu")
        .debug_selector(move || format!("title-nav-{}", menu.id()))
        .key_context(MENU_CONTEXT)
        .occlude()
        .w(px(MENU_WIDTH))
        .p_1()
        .gap_0p5()
        .rounded(px(10.))
        .bg(surface)
        .text_color(foreground)
        .text_size(px(13.))
        .border_1()
        .border_color(border)
        .shadow_lg()
        .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, window, cx| {
            if !this.title_nav_state().on_trigger(event.position) {
                this.close_nav_menu(window, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &NavMenuNext, _, cx| this.move_nav_menu(1, false, cx)))
        .on_action(
            cx.listener(|this, _: &NavMenuPrevious, _, cx| this.move_nav_menu(-1, false, cx)),
        )
        .on_action(cx.listener(|this, _: &NavMenuCycleNext, _, cx| this.move_nav_menu(1, true, cx)))
        .on_action(
            cx.listener(|this, _: &NavMenuCyclePrevious, _, cx| this.move_nav_menu(-1, true, cx)),
        )
        .on_action(cx.listener(|this, _: &NavMenuOpen, window, cx| {
            let selected = this.title_nav_state().selected;
            this.open_nav_entry(selected, window, cx);
        }));
    if let Some(focus) = &state.focus {
        panel = panel.track_focus(focus);
    }
    if let Some(scope) = scope {
        panel = panel.child(
            h_flex().p_1().child(
                gpui_component::button::ButtonGroup::new("title-nav-scope").children(
                    [
                        (Scope::Project, "This project"),
                        (Scope::Vault, "All vault"),
                    ]
                    .into_iter()
                    .map(|(choice, label)| {
                        let id = match choice {
                            Scope::Project => "title-nav-scope-project",
                            Scope::Vault => "title-nav-scope-vault",
                        };
                        Button::new(id)
                            .small()
                            .ghost()
                            .label(label)
                            .selected(scope == choice)
                            .debug_selector(move || id.into())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.set_nav_scope(choice, cx);
                                this.focus_nav_menu(window, cx);
                            }))
                    }),
                ),
            ),
        );
    }
    let empty = match menu {
        Menu::Recent => "Notes you open appear here.",
        Menu::Pinned => "Notes you pin appear here.",
    };
    panel = panel.child(
        v_flex()
            .id("title-nav-entries")
            .track_scroll(&state.scroll)
            .max_h(px(360.))
            .overflow_y_scroll()
            .when(entries.is_empty(), |list| {
                list.child(div().px_2().py_2().text_color(muted).child(empty))
            })
            .children(entries.into_iter().enumerate().map(|(index, entry)| {
                let current = index == selected;
                let preview = entry.clone();
                let row = h_flex()
                    .id(("title-nav-entry", index))
                    .debug_selector(move || format!("title-nav-entry-{index}"))
                    .w_full()
                    .min_w_0()
                    .h(px(if entry.location.is_some() { 42. } else { 30. }))
                    .flex_none()
                    .px_2()
                    .gap_2()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(current, |row| row.bg(active))
                    .hover(move |row| row.bg(hover))
                    .child(
                        (if entry.folder {
                            Icon::new(IconName::Folder)
                        } else {
                            okilum_shell_kit::file_glyph::for_path(&entry.path)
                        })
                        .small()
                        .text_color(muted),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().child(entry.label))
                            .when_some(entry.location, |column, location| {
                                column.child(
                                    div()
                                        .truncate()
                                        .text_size(px(12.))
                                        .text_color(muted)
                                        .child(location),
                                )
                            }),
                    )
                    .when_some(entry.age, |row, age| {
                        row.child(
                            div()
                                .flex_none()
                                .text_size(px(12.))
                                .text_color(muted)
                                .child(age),
                        )
                    })
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.title_nav_state().selected != index {
                            this.title_nav_state_mut().selected = index;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_nav_entry(index, window, cx)
                    }));
                host.wrap_entry_hover(row, preview)
            })),
    );
    if menu == Menu::Recent {
        // Names the key the open menu itself handles, not the
        // Reader-wide recent switcher it would otherwise fall through to.
        // The keys are caps, «Ctrl» «Tab» on every system (#1517): a
        // bare ⌃ in 12 px type read as a smudge.
        let tokens = brand::reader_palette(cx);
        let cycle = reader_shortcuts::shortcut_caps(&NavMenuCycleNext, cx).map(|caps| {
            h_flex()
                .id("title-nav-cycle-hint")
                .debug_selector(|| "title-nav-cycle-hint".into())
                .gap_1()
                .children(
                    caps.into_iter()
                        .map(|key| reader_shortcuts::key_cap(key, p, tokens)),
                )
                .child(CYCLE_HINT)
        });
        panel = panel.child(
            h_flex()
                .px_2()
                .pt_1()
                .h(px(28.))
                .border_t_1()
                .border_color(border)
                .text_size(px(12.))
                .text_color(muted)
                .children(cycle)
                .child(div().flex_1())
                .when(more, |footer| {
                    footer.child(
                        Button::new("title-nav-show-all")
                            .ghost()
                            .xsmall()
                            .label("Show all")
                            .debug_selector(|| "title-nav-show-all".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.title_nav_state_mut().show_all = true;
                                this.focus_nav_menu(window, cx);
                                cx.notify();
                            })),
                    )
                }),
        );
    }
    panel
}

#[cfg(test)]
mod vault_dashboard_label_tests {
    /// #3994: the title-bar button matches the English UI locale.
    #[test]
    fn title_dashboard_button_is_english() {
        assert_eq!(super::VAULT_DASHBOARD_LABEL, "Dashboard");
    }
}
