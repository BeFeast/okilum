//! Empty-vault start page and document surface layout wrappers below the
//! okilum app crate (epic #3241). Nothing here knows `Reader`.
#![allow(clippy::type_complexity)]
use crate::prelude::*;
use crate::reader_shortcuts;
use gpui_component::menu::{DropdownMenu as _, PopupMenu};
use okilum_shell_kit::{
    brand, quick_open,
    reader_actions::{NewNote, NewUntitled, QuickOpen, ToggleShortcutSheet},
    reader_chrome::reader_icon_button,
};
use std::rc::Rc;

pub struct EmptyVaultProps {
    pub scratch: bool,
    pub name: String,
    pub empty_new_vault: bool,
    pub has_notes: bool,
    pub shown: Vec<(String, String)>,
    pub decorate_recent: Rc<dyn Fn(Stateful<Div>, &str, &str) -> AnyElement>,
    pub on_open: Rc<dyn Fn(String, &mut Window, &mut App)>,
    pub on_clear_recents: Rc<dyn Fn(&mut Window, &mut App)>,
}

pub fn render_empty_vault(props: EmptyVaultProps, cx: &App) -> AnyElement {
    let p = brand::palette(cx);
    let scratch = props.scratch;
    let name = props.name;
    let mut recent = v_flex().w_full().min_w_0().gap_1();
    let has_recent = !props.shown.is_empty();
    let folders = quick_open::contexts(
        &props
            .shown
            .iter()
            .map(|(label, rel)| (label.as_str(), rel.as_str()))
            .collect::<Vec<_>>(),
        "",
    );
    for (ix, ((label, rel), folder)) in props.shown.into_iter().zip(folders).enumerate() {
        let on_open = props.on_open.clone();
        let open_rel = rel.clone();
        let hover_label = label.clone();
        let button = Button::new(("empty-recent", ix))
            .ghost()
            .w_full()
            .h(px(44.))
            .px_3()
            .rounded_md()
            .accessibility_label(label.clone())
            .debug_selector(move || format!("empty-recent-{ix}"))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_3()
                    .child(
                        Icon::new(IconName::FileText)
                            .small()
                            .text_color(p.text_muted),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .when_some(folder, |row, folder| {
                        row.child(
                            div()
                                .max_w(relative(0.4))
                                .min_w_0()
                                .truncate()
                                .text_right()
                                .text_size(px(12.))
                                .text_color(p.text_muted)
                                .child(folder),
                        )
                    }),
            )
            .on_click(move |_, window, cx| on_open(open_rel.clone(), window, cx));
        let row = div().id(("empty-recent-hover", ix)).w_full().child(button);
        recent = recent.child((props.decorate_recent)(row, &rel, &hover_label));
    }
    let on_clear = props.on_clear_recents;
    let page = v_flex()
        .w_full()
        .min_w_0()
        .max_w(px(560.))
        .items_start()
        .text_left()
        .gap_6()
        .child(
            h_flex()
                .gap_3()
                .child(
                    h_flex()
                        .size(px(48.))
                        .flex_none()
                        .justify_center()
                        .rounded_lg()
                        .bg(p.selected)
                        .child(
                            Icon::new(IconName::FolderOpen)
                                .size_6()
                                .text_color(p.accent),
                        ),
                )
                .child(
                    v_flex()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .debug_selector(|| "empty-vault-title".into())
                                .text_2xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(name.clone()),
                        )
                        .child(div().text_sm().text_color(p.text_muted).child(if scratch {
                            "Open Recent or create a new scratch draft."
                        } else {
                            "Create a note or pick up where you left off."
                        })),
                ),
        )
        // A vault without notes yet is new, not broken (#1123).
        .when(props.empty_new_vault, |view| {
            view.child(
                div()
                    .debug_selector(|| "reader-empty-vault-new".into())
                    .text_sm()
                    .text_color(p.text_muted)
                    .child("This folder has no notes yet. Create the first one."),
            )
        })
        .child(
            v_flex()
                .w_full()
                .gap_2()
                .when(scratch, |actions| {
                    actions.child(empty_action(
                        "empty-new-scratch",
                        "New scratch",
                        IconName::Plus,
                        Box::new(NewUntitled),
                        cx,
                    ))
                })
                .when(!scratch && cfg!(any(unix, windows)), |actions| {
                    actions.child(empty_action(
                        "empty-new-note",
                        "New note",
                        IconName::Plus,
                        Box::new(NewNote),
                        cx,
                    ))
                })
                .when(!scratch && props.has_notes, |actions| {
                    actions.child(empty_action(
                        "empty-search-notes",
                        "Search notes",
                        IconName::Search,
                        Box::new(QuickOpen),
                        cx,
                    ))
                })
                .child(empty_action(
                    "empty-shortcuts",
                    "Keyboard shortcuts",
                    IconName::BookOpen,
                    Box::new(ToggleShortcutSheet),
                    cx,
                )),
        )
        .when(has_recent, |view| {
            view.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_3()
                    .child(
                        h_flex()
                            .debug_selector(|| "empty-recent-heading".into())
                            .w_full()
                            .items_center()
                            .gap_2()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_muted)
                            .child(Icon::default().path(brand::READER_CLOCK_ICON).small())
                            .child(div().flex_1().child(if scratch {
                                "Recent".to_owned()
                            } else {
                                format!("Recent in {name}")
                            }))
                            .child(
                                Button::new("empty-recent-clear")
                                    .ghost()
                                    .small()
                                    .label("Clear")
                                    .tooltip("Clear recent notes")
                                    .debug_selector(|| "empty-recent-clear".into())
                                    .on_click(move |_, window, cx| on_clear(window, cx)),
                            ),
                    )
                    .child(recent),
            )
        });
    v_flex()
        .id("reader-empty-vault")
        .debug_selector(|| "reader-empty-vault".into())
        .size_full()
        .overflow_y_scroll()
        .items_center()
        .px_6()
        .pt_10()
        .pb_8()
        .child(page)
        .into_any_element()
}

/// The start page uses native button affordances and the live keymap's caps.
pub fn empty_action(
    id: &'static str,
    label: &'static str,
    icon: IconName,
    action: Box<dyn Action>,
    cx: &App,
) -> Button {
    let p = brand::palette(cx);
    let tokens = brand::reader_palette(cx);
    let shortcut = reader_shortcuts::shortcut_caps(action.as_ref(), cx);
    Button::new(id)
        .secondary()
        .w_full()
        .h(px(56.))
        .px_4()
        .rounded_lg()
        .accessibility_label(label)
        .debug_selector(move || id.into())
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap_3()
                .child(Icon::new(icon).small().text_color(p.text_muted))
                .child(div().flex_1().min_w_0().truncate().child(label))
                .when_some(shortcut, |row, keys| {
                    row.child(
                        h_flex().flex_none().gap_1().children(
                            keys.into_iter()
                                .map(|key| reader_shortcuts::key_cap(key, p, tokens)),
                        ),
                    )
                }),
        )
        .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
}

#[inline(never)]
pub fn file_surface(main: AnyElement, status: Option<AnyElement>) -> AnyElement {
    v_flex()
        .size_full()
        .min_h_0()
        .child(div().flex_1().min_h_0().child(main))
        .children(status)
        .into_any_element()
}

#[inline(never)]
pub fn pinned_surface(pins: AnyElement, surface: AnyElement) -> AnyElement {
    v_flex()
        .size_full()
        .min_h_0()
        .child(pins)
        .child(div().flex_1().min_h_0().child(surface))
        .into_any_element()
}

#[inline(never)]
pub fn note_surface(
    header: impl IntoIterator<Item = Option<AnyElement>>,
    main: AnyElement,
) -> AnyElement {
    v_flex()
        .size_full()
        .min_h_0()
        .relative()
        .children(header.into_iter().flatten())
        .child(div().flex_1().min_h_0().child(main))
        .into_any_element()
}

/// One header icon button per short-lived frame. Unoptimized Button builder
/// temporaries otherwise stay reserved under every nested document draw on
/// the native main stack (#2825).
#[inline(never)]
pub fn header_icon_button(
    id: &'static str,
    icon: impl Into<Icon>,
    tooltip: SharedString,
    disabled: bool,
    selected: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    reader_icon_button(id, icon, tooltip, cx)
        .debug_selector(move || id.into())
        .disabled(disabled)
        .selected(selected)
        .on_click(on_click)
        .into_any_element()
}

#[inline(never)]
pub fn document_more_button(
    menu: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    cx: &App,
) -> AnyElement {
    reader_icon_button("document-more", IconName::Ellipsis, "Document actions", cx)
        .debug_selector(|| "document-more".into())
        .dropdown_menu_with_anchor(Anchor::TopRight, menu)
        .into_any_element()
}
