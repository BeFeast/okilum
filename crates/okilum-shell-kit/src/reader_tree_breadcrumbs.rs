//! Tree header and scroll-context breadcrumb strip (#3233, epic #3241).
use crate::prelude::*;
use crate::reader_chrome::toolbar_text_width;
use crate::reader_tree::Row;
use gpui_component::{
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
    Icon, IconName,
};

pub const HEIGHT: f32 = 28.;

const INDEX_CONTENT_HEIGHT: f32 = 20.;
const INDEX_GLYPH_SIZE: f32 = 14.;

/// Keep both ends; every omitted segment remains an explicit menu destination.
pub fn compact(widths: &[f32], available: f32) -> (Vec<usize>, Vec<usize>) {
    let total = widths.iter().sum::<f32>() + 16. * widths.len().saturating_sub(1) as f32;
    if widths.len() < 3 || total <= available {
        return ((0..widths.len()).collect(), vec![]);
    }
    let last = widths.len() - 1;
    let mut tail = last;
    let mut used = widths[0] + widths[last] + 60.;
    while tail > 2 && used + widths[tail - 1] + 16. <= available {
        tail -= 1;
        used += widths[tail] + 16.;
    }
    (
        std::iter::once(0).chain(tail..widths.len()).collect(),
        (1..tail).collect(),
    )
}

/// The same compact Contents SVG as Icon::small, with its actual paint bounds
/// exposed to the header regression. Inherit the button's normal/disabled tint.
#[derive(IntoElement)]
struct IndexGlyph;
impl RenderOnce for IndexGlyph {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        svg()
            .path("icons/list.svg")
            .size(px(INDEX_GLYPH_SIZE))
            .flex_none()
            .text_color(window.text_style().color)
            .debug_selector(|| "tree-vault-index-glyph".into())
    }
}

pub type TreePathWindowAction = Rc<dyn Fn(&str, &mut Window, &mut App)>;
pub type TreePathAppAction = Rc<dyn Fn(&str, &mut App)>;
pub type BreadcrumbSelectAction = Rc<dyn Fn(String, &mut App)>;

pub struct TreeHeaderProps {
    pub index_path: Option<String>,
    pub vault_root: PathBuf,
    pub pinned: bool,
    pub reveal_label: &'static str,
    pub on_open_index: TreePathWindowAction,
    pub on_reveal_index: TreePathWindowAction,
    pub on_toggle_pin: TreePathAppAction,
    pub rules_badge: Option<AnyElement>,
    pub actions: AnyElement,
}

pub fn render_tree_header(props: TreeHeaderProps) -> AnyElement {
    let path = props.index_path;
    let root = props.vault_root;
    let pinned = props.pinned;
    let reveal_label = props.reveal_label;
    let open_path = path.clone();
    let on_open_index = props.on_open_index;
    let tooltip = path.as_ref().map_or_else(
        || "No unambiguous index note in this vault".to_owned(),
        |path| format!("{path}\n{}", root.join(path).display()),
    );
    let title = Button::new("tree-vault-index")
        .ghost()
        .small()
        .accessibility_label("Vault Index")
        .w_full()
        .justify_start()
        .px(px(4.))
        // Button's built-in label centers itself in the available width.
        // A full-width start-aligned child keeps Contents + title at the tree inset.
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .h(px(INDEX_CONTENT_HEIGHT))
                .items_center()
                .justify_start()
                .gap_1()
                .child(
                    div()
                        .flex_none()
                        .w(px(16.))
                        .h(px(INDEX_CONTENT_HEIGHT))
                        .flex()
                        .items_center()
                        .justify_center()
                        .debug_selector(|| "tree-vault-index-icon".into())
                        .child(IndexGlyph),
                )
                .child(
                    div()
                        .min_w_0()
                        .h(px(INDEX_CONTENT_HEIGHT))
                        .line_height(px(INDEX_CONTENT_HEIGHT))
                        .text_ellipsis()
                        .debug_selector(|| "tree-vault-index-label".into())
                        .child("Vault Index"),
                ),
        )
        .tooltip(tooltip)
        .disabled(path.is_none())
        .min_w_0()
        .overflow_hidden()
        .debug_selector(|| "tree-vault-index".into())
        .on_click(move |_, window, cx| {
            let Some(path) = &open_path else { return };
            on_open_index(path, window, cx);
        });
    let on_reveal_index = props.on_reveal_index;
    let on_toggle_pin = props.on_toggle_pin;
    let title = h_flex()
        .justify_start()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .child(title)
        .context_menu(move |menu, _, _| {
            let Some(path) = path.clone() else {
                return menu;
            };
            let reveal_path = path.clone();
            let on_reveal = on_reveal_index.clone();
            let on_pin = on_toggle_pin.clone();
            menu.item(
                PopupMenuItem::new(reveal_label).on_click(move |_, window, cx| {
                    on_reveal(&reveal_path, window, cx);
                }),
            )
            .item(
                PopupMenuItem::new(if pinned { "Unpin" } else { "Pin" }).on_click(
                    move |_, _, cx| {
                        on_pin(&path, cx);
                    },
                ),
            )
        });
    h_flex()
        .debug_selector(|| "tree-index-header".into())
        .h(px(32.))
        .items_center()
        .flex_none()
        .w_full()
        .px_2()
        .gap_1()
        .child(title)
        .when_some(props.rules_badge, |row, badge| row.child(badge))
        .child(props.actions)
        .into_any_element()
}

pub fn render_tree_breadcrumbs(
    rows: &[Row],
    earlier: &[Row],
    width: f32,
    on_select: BreadcrumbSelectAction,
    window: &Window,
    cx: &App,
) -> AnyElement {
    if rows.is_empty() && earlier.is_empty() {
        return div().into_any_element();
    }
    let widths: Vec<_> = rows
        .iter()
        .map(|row| toolbar_text_width(&row.label, FontWeight::NORMAL, window) + 12.)
        .collect();
    let indicator = format!("↑ {}", earlier.len());
    let lead = if earlier.is_empty() {
        0.
    } else {
        toolbar_text_width(&indicator, FontWeight::NORMAL, window) + 24.
    };
    let (visible, hidden) = compact(&widths, (width - 12. - lead).max(0.));
    let click = move |path: String| {
        let on_select = on_select.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            on_select(path.clone(), cx);
        }
    };
    let mut strip = h_flex()
        .id("tree-scroll-breadcrumbs")
        .debug_selector(|| "tree-scroll-breadcrumbs".into())
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(px(HEIGHT))
        .px_1()
        .gap_0p5()
        .overflow_hidden()
        .bg(brand::palette(cx).sidebar)
        .occlude()
        .text_size(px(12.));
    if !earlier.is_empty() {
        let tooltip = format!(
            "Earlier root folders\n{}",
            earlier
                .iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        );
        let destinations = earlier.to_vec();
        let click = click.clone();
        strip = strip
            .child(
                Button::new("tree-earlier-roots")
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .label(indicator)
                    .accessibility_label(format!("{} earlier root folders", earlier.len()))
                    .tooltip(tooltip)
                    .debug_selector(|| "tree-earlier-roots".into())
                    .dropdown_menu(move |menu, _, _| {
                        destinations.iter().fold(menu, |menu, row| {
                            menu.item(
                                PopupMenuItem::new(row.label.clone())
                                    .on_click(click(row.path.clone())),
                            )
                        })
                    }),
            )
            .when(!rows.is_empty(), |strip| {
                strip.child(
                    div()
                        .flex_none()
                        .text_color(brand::palette(cx).text_muted)
                        .child("·"),
                )
            });
    }
    for (position, index) in visible.iter().copied().enumerate() {
        if position > 0 {
            strip = strip.child(
                Icon::new(IconName::ChevronRight)
                    .xsmall()
                    .flex_none()
                    .text_color(brand::palette(cx).text_muted),
            );
        }
        if position == 1 && !hidden.is_empty() {
            let omitted: Vec<_> = hidden.iter().map(|&index| rows[index].clone()).collect();
            let click = click.clone();
            strip = strip
                .child(
                    Button::new("tree-breadcrumb-more")
                        .ghost()
                        .xsmall()
                        .label("…")
                        .tooltip("More parent folders")
                        .flex_none()
                        .debug_selector(|| "tree-breadcrumb-more".into())
                        .dropdown_menu(move |menu, _, _| {
                            omitted.iter().fold(menu, |menu, row| {
                                menu.item(
                                    PopupMenuItem::new(row.label.clone())
                                        .on_click(click(row.path.clone())),
                                )
                            })
                        }),
                )
                .child(
                    Icon::new(IconName::ChevronRight)
                        .xsmall()
                        .flex_none()
                        .text_color(brand::palette(cx).text_muted),
                );
        }
        let row = &rows[index];
        strip = strip.child(
            Button::new(SharedString::from(format!("tree-breadcrumb-{}", row.path)))
                .ghost()
                .xsmall()
                .label(row.label.clone())
                .tooltip(row.path.clone())
                .min_w_0()
                .overflow_hidden()
                .debug_selector({
                    let path = row.path.clone();
                    move || format!("tree-breadcrumb-{path}")
                })
                .on_click(click(row.path.clone())),
        );
    }
    strip.into_any_element()
}

#[cfg(test)]
mod compact_tests {
    use super::compact;
    use ::core::prelude::v1::test;

    #[test]
    fn narrow_breadcrumbs_keep_both_ends_and_every_middle_destination() {
        let (visible, hidden) = compact(&[60., 60., 60., 60., 60.], 220.);
        assert_eq!(visible, [0, 4]);
        assert_eq!(hidden, [1, 2, 3]);
        let (visible, hidden) = compact(&[60.; 5], 500.);
        assert_eq!(visible, [0, 1, 2, 3, 4]);
        assert!(hidden.is_empty());
    }
}
