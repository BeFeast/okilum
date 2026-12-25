//! Right-panel rendering (Properties, Contents outline, Linked from backlinks)
//! below the app crate (#646, epic #3241).
use crate::prelude::*;
use crate::{reader_properties, text_ranges};
use gpui_component::menu::PopupMenu;
use okilum_core::document_links::HeadingEntry;
use okilum_core::properties::{Property, PropertyValue};
use okilum_core::vault::Backlink;
use okilum_shell_kit::{
    quick_open::NavEntry,
    reader_right_panel::{contents_empty, linked_from_empty, NO_NOTE},
};

pub const OUTLINE_ROW_HEIGHT: f32 = 27.;
pub const OUTLINE_PADDING_Y: f32 = 4.;
pub const BACKLINK_PLACES_SHOWN: usize = 3;
pub const READER_SLIDERS_ICON: &str = "icons/sliders.svg";

pub fn backlink_occurrence(
    b: &Backlink,
) -> (String, Option<std::ops::Range<usize>>, Option<String>) {
    let (mut context, mut link) = b.context_plain_with_link();
    // A frontmatter relation reads as «key: Target» (#386)
    // and lands at the top: frontmatter is not rendered.
    let property = b.property.is_some();
    if let Some(key) = &b.property {
        let target = link
            .clone()
            .and_then(|r| context.get(r).map(str::to_owned))
            .unwrap_or_else(|| b.link.clone());
        let prefix = format!("{key}: ");
        link = Some(prefix.len()..prefix.len() + target.len());
        context = prefix + &target;
    }
    // Where to land: the linking line itself, which tells
    // occurrences apart better than the link text.
    let jump = (!property).then(|| context.chars().take(48).collect::<String>());
    let (context, link) = text_ranges::snippet(context, link, 160);
    (context, link, jump)
}

/// The one muted line an empty right-panel section shows under its header
/// (#646), aligned with the section label.
pub fn panel_empty_line(color: Hsla, text: &'static str) -> AnyElement {
    div()
        .px_4()
        .py_1()
        .text_sm()
        .text_color(color)
        .child(text)
        .into_any_element()
}

/// Host surface needed to render the right panel (Properties, Contents, Linked from).
pub trait RightPanelHost: Sized + 'static {
    fn backlink_group(&self, gx: usize) -> Option<&[Backlink]>;
    fn backlink_title(&self, path: &str) -> (String, Option<String>);
    fn current_rel(&self) -> &str;
    fn is_backlink_expanded(&self, path: &str) -> bool;
    fn expand_backlink(&mut self, path: String, gx: usize, cx: &mut Context<Self>);
    fn list_preview_entry(&self, path: &str, title: String) -> NavEntry;
    fn wrap_backlink_hover(&self, element: Stateful<Div>, entry: NavEntry) -> AnyElement;
    fn scrolled_backlinks(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn select_backlink_note(
        &mut self,
        rel: &str,
        jump: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
    fn has_file_preview(&self) -> bool;
    fn backlinks_empty(&self) -> bool;
    fn backlink_groups_empty(&self) -> bool;
    fn inventory_scanned(&self) -> bool;
    fn inventory_complete(&self) -> bool;
    fn backlinks_list(&self) -> ListState;
    fn active_timeline_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement>;
    fn selected_file(&self) -> &str;
    fn linked_from_title(&self) -> String;
    fn has_properties(&self) -> bool;
    fn properties(&self) -> &Result<Vec<Property>, String>;
    fn properties_section_collapsed(&self) -> bool;
    fn toggle_properties_section(&mut self, cx: &mut Context<Self>);
    fn properties_strip_visible(&self) -> bool;
    fn properties_open(&self) -> bool;
    fn toggle_properties_open(&mut self, cx: &mut Context<Self>);
    fn show_hidden_properties(&self) -> bool;
    fn toggle_show_hidden_properties(&mut self, cx: &mut Context<Self>);
    fn is_property_link_missing(&self, target: &str) -> bool;
    fn open_property_link(&mut self, target: &str, window: &mut Window, cx: &mut Context<Self>);
    fn typed_view_outline(&self, cx: &mut Context<Self>) -> Option<AnyElement>;
    fn visible_outline(&self) -> &[HeadingEntry];
    fn outline_heading_label(&self, heading: &HeadingEntry) -> String;
    fn current_section(&self, cx: &App) -> Option<usize>;
    fn outline_list(&self) -> ListState;
    fn open_outline_heading(
        &mut self,
        target: HeadingEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
    fn heading_context_menu(weak: WeakEntity<Self>, menu: PopupMenu, text: String) -> PopupMenu;
}

/// One card of the «Linked from» list: a source note and its places. Called only for the
/// cards in view (#1135): a hub note can have thousands of them.
pub fn render_backlink_group<H: RightPanelHost>(
    host: &H,
    gx: usize,
    cx: &mut Context<H>,
) -> AnyElement {
    let Some(links) = host.backlink_group(gx).filter(|links| !links.is_empty()) else {
        return div().into_any_element();
    };
    let muted = cx.theme().muted_foreground;
    let current_bg = cx.theme().accent;
    let hover_bg = brand::reader_palette(cx).hover;
    let p = brand::palette(cx);
    let faint = brand::reader_palette(cx).text_faint;
    let mark = p.accent.opacity(0.18);

    let head = &links[0];
    let (title, location) = host.backlink_title(&head.path);
    // Ambiguity is per link, but the flag is worth one word on the
    // card when any link in the group carries it.
    let any_ambiguous = links.iter().any(|b| b.ambiguous);
    let is_current = head.path == host.current_rel();
    let via: Vec<String> = links
        .iter()
        .filter_map(|b| b.property.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let occurrences: Vec<_> = links
        .iter()
        .map(|b| {
            let (context, link, jump) = backlink_occurrence(b);
            let external = if b.property.is_none() {
                prepared_links::snippet_links(&b.context, &context)
            } else {
                Vec::new()
            };
            let (context, link, external) =
                prepared_links::decorate_snippet(context, link, external);
            (context, link, jump, external)
        })
        .collect();
    let count = occurrences.len();
    let expanded = host.is_backlink_expanded(&head.path);
    let shown = if expanded {
        count
    } else {
        count.min(BACKLINK_PLACES_SHOWN)
    };

    let card_rel = head.path.clone();
    let more_rel = head.path.clone();
    let group = SharedString::from(format!("bl-card-{gx}"));
    // #394 (variant A): the header is the source note — bold title
    // with its folder right beside it, place count, ↗ on hover —
    // and opens it. The rows below are places inside it: indented
    // under a rule, muted, this note's name bold on a light mark,
    // never link-blue. Each place opens the source there.
    let entry = host.list_preview_entry(&head.path, title.clone());
    let title_box = h_flex()
        .id(SharedString::from(format!("bl-title-{gx}")))
        .debug_selector(move || format!("backlink-title-{gx}"))
        .flex_none()
        .max_w(relative(0.6))
        .min_w_0()
        .gap_1p5()
        .child(
            Icon::new(if any_ambiguous {
                IconName::TriangleAlert
            } else {
                IconName::FileText
            })
            .small()
            .text_color(if any_ambiguous {
                cx.theme().warning
            } else {
                p.text_muted
            }),
        )
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(title),
        );
    let header = h_flex()
        .id(SharedString::from(format!("bl-source-{gx}")))
        .group(group.clone())
        .gap_1p5()
        .px_2()
        .py_1p5()
        .rounded(px(8.))
        .cursor_pointer()
        .when(is_current, |s| s.bg(current_bg))
        .hover(move |s| s.bg(hover_bg))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.select_backlink_note(&card_rel, None, window, cx)
        }))
        .child(host.wrap_backlink_hover(title_box, entry))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_xs()
                .text_color(faint)
                .children(location),
        )
        .children(via.into_iter().map(|key| {
            div()
                .flex_none()
                .px_1()
                .rounded(px(4.))
                .border_1()
                .border_color(p.border_subtle)
                .text_size(px(10.5))
                .text_color(faint)
                .child(key)
        }))
        .when(any_ambiguous, |row| {
            // Ambiguity is surfaced, never resolved silently.
            row.child(
                div()
                    .flex_none()
                    .px_1p5()
                    .rounded(px(4.))
                    .text_size(px(10.5))
                    .bg(cx.theme().warning.opacity(0.15))
                    .text_color(cx.theme().warning)
                    .child("ambiguous"),
            )
        })
        .child(
            div()
                .flex_none()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(faint)
                .child(count.to_string()),
        )
        .child(
            div()
                .flex_none()
                .opacity(0.)
                .group_hover(group.clone(), |s| s.opacity(1.))
                .child(
                    Icon::default()
                        .path(brand::READER_OPEN_ICON)
                        .small()
                        .text_color(p.text_muted),
                ),
        );
    let rows = occurrences
        .into_iter()
        .take(shown)
        .enumerate()
        .map(|(lx, (context, link, jump, external))| {
            let rel = head.path.clone();
            let highlight = link
                .and_then(|r| text_ranges::safe_highlight(&context, r))
                .map(|r| {
                    (
                        r,
                        HighlightStyle {
                            background_color: Some(mark),
                            color: Some(p.text),
                            font_weight: Some(FontWeight::SEMIBOLD),
                            ..Default::default()
                        },
                    )
                });
            let mut highlights: Vec<_> = highlight.into_iter().collect();
            highlights.extend(external.iter().map(|(range, _)| {
                (
                    range.clone(),
                    HighlightStyle {
                        color: Some(p.link),
                        ..Default::default()
                    },
                )
            }));
            highlights.sort_by_key(|(range, _)| range.start);
            let ranges = external.iter().map(|(range, _)| range.clone()).collect();
            let text = InteractiveText::new(
                ("bl-context", lx),
                StyledText::new(context).with_highlights(highlights),
            )
            .on_click(ranges, move |ix, _, cx| {
                cx.stop_propagation();
                cx.open_url(&external[ix].1);
            });
            div()
                .id(SharedString::from(format!("bl-{gx}-{lx}")))
                .debug_selector(move || format!("backlink-place-{gx}-{lx}"))
                .px_2()
                .py_1()
                .rounded(px(6.))
                .text_size(px(12.5))
                .line_height(px(18.))
                .text_color(muted)
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.select_backlink_note(&rel, jump.as_deref(), window, cx)
                }))
                .child(text)
        })
        .collect::<Vec<_>>();
    let card = v_flex().child(header).child(
        v_flex()
            .ml(px(15.))
            .pl_2()
            .border_l_2()
            .border_color(p.border_subtle)
            .children(rows)
            .when(shown < count, |places| {
                places.child(
                    div()
                        .id(SharedString::from(format!("bl-more-{gx}")))
                        .debug_selector(move || format!("bl-more-{gx}"))
                        .px_2()
                        .py_0p5()
                        .text_xs()
                        .text_color(faint)
                        .cursor_pointer()
                        .hover(move |s| s.text_color(muted))
                        .child(format!("Show {} more", count - shown))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.expand_backlink(more_rel.clone(), gx, cx);
                        })),
                )
            }),
    );
    // A list measures the element, not its margins: the spacing is the item's padding.
    div()
        .debug_selector(move || format!("bl-card-{gx}"))
        .px_1()
        .pb_1p5()
        .child(card)
        .into_any_element()
}

/// «Linked from»: the cards in view only.
pub fn render_backlinks<H: RightPanelHost>(host: &H, cx: &mut Context<H>) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    if host.has_file_preview() && host.backlinks_empty() {
        return panel_empty_line(muted, "—");
    }
    let empty = (host.backlink_groups_empty() || !host.inventory_scanned())
        .then(|| linked_from_empty(host.inventory_scanned(), host.inventory_complete()));
    v_flex()
        .id("backlinks")
        .debug_selector(|| "backlinks-list".into())
        .flex_1()
        .min_h(px(96.))
        .overflow_hidden()
        // Scrolling wins over previews (#1101); the list scrolls itself.
        .on_scroll(cx.listener(|this, _: &ScrollEvent, window, cx| {
            this.scrolled_backlinks(window, cx);
        }))
        .py_1()
        .when_some(empty, |panel, line| {
            panel.child(panel_empty_line(muted, line))
        })
        .when(empty.is_none(), |panel| {
            panel.px_1().child(
                list(
                    host.backlinks_list(),
                    cx.processor(|this, gx, _window, cx| render_backlink_group(this, gx, cx)),
                )
                .size_full(),
            )
        })
        .into_any_element()
}

/// docs/design/reader.md §Right panel: Contents above «Linked from», each
/// scrolling on its own so neither can hide the other.
pub fn render_right_panel<H: RightPanelHost>(host: &H, cx: &mut Context<H>) -> AnyElement {
    if let Some(timeline) = host.active_timeline_panel(cx) {
        return timeline;
    }
    let p = brand::palette(cx);
    // No note is open (a new or empty vault): one line about what the
    // panel shows, not two sections of dashes (#1349).
    if host.selected_file().is_empty() {
        return div()
            .w_full()
            .h_full()
            .px_4()
            .pt_3()
            .text_size(px(brand::READER_CHROME_FONT_SIZE))
            .text_color(p.text_muted)
            .debug_selector(|| "right-panel-no-note".into())
            .child(NO_NOTE)
            .into_any_element();
    }
    let faint = brand::reader_palette(cx).text_faint;
    let section = |icon: &'static str, label: String| {
        h_flex()
            .flex_none()
            .gap_1p5()
            .px_4()
            .pt_3()
            .pb_1p5()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(faint)
            .child(Icon::default().path(icon).xsmall().text_color(faint))
            .child(label)
    };
    let linked = host.linked_from_title();
    v_flex()
        .w_full()
        .h_full()
        .flex_none()
        .text_size(px(brand::READER_CHROME_FONT_SIZE))
        .when_some(render_properties_section(host, cx), |panel, props| {
            panel.child(props).child(
                div()
                    .flex_none()
                    .h(px(1.))
                    .mx_4()
                    .my_1()
                    .bg(p.border_subtle),
            )
        })
        .child(
            section("icons/list.svg", "Contents".into())
                .debug_selector(|| "right-contents-heading".into()),
        )
        .child(render_outline(host, cx))
        .child(
            div()
                .flex_none()
                .h(px(1.))
                .mx_4()
                .my_1()
                .bg(p.border_subtle),
        )
        .child(
            section("icons/link.svg", linked).debug_selector(|| "right-linked-from-heading".into()),
        )
        .child(render_backlinks(host, cx))
        .into_any_element()
}

/// Properties in the right panel (#386): above Contents, collapsible.
pub fn render_properties_section<H: RightPanelHost>(
    host: &H,
    cx: &mut Context<H>,
) -> Option<AnyElement> {
    if !host.has_properties() {
        return None;
    }
    let faint = brand::reader_palette(cx).text_faint;
    let collapsed = host.properties_section_collapsed();
    let summary = match host.properties() {
        Ok(props) => reader_properties::summary(props),
        Err(_) => "unreadable".into(),
    };
    Some(
        v_flex()
            .flex_none()
            .max_h(relative(0.45))
            .child(
                h_flex()
                    .id("properties-section")
                    .debug_selector(|| "properties-section".into())
                    .gap_1p5()
                    .px_4()
                    .pt_3()
                    .pb_1p5()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(faint)
                    .cursor_pointer()
                    .child(
                        Icon::new(if collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .xsmall(),
                    )
                    .child(Icon::default().path(READER_SLIDERS_ICON).xsmall())
                    .child("Properties")
                    .when(collapsed, |row| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .font_weight(FontWeight::NORMAL)
                                .child(summary),
                        )
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_properties_section(cx))),
            )
            .when(!collapsed, |section| {
                section.child(
                    div()
                        .id("properties-body")
                        .overflow_y_scroll()
                        .px_4()
                        .pb_2()
                        .child(render_properties_grid(
                            host,
                            ShownProperties {
                                properties: host.properties(),
                                open: true,
                                show_hidden: host.show_hidden_properties(),
                            },
                            cx,
                        )),
                )
            })
            .into_any_element(),
    )
}

/// The properties of one document, and how much of them is shown.
#[derive(Clone, Copy)]
pub struct ShownProperties<'a> {
    pub properties: &'a Result<Vec<Property>, String>,
    pub open: bool,
    pub show_hidden: bool,
}

/// Right panel closed (or compact): one summary line above the document
/// that expands in place (#386).
pub fn render_properties_strip<H: RightPanelHost>(
    host: &H,
    shown: ShownProperties<'_>,
    cx: &mut Context<H>,
) -> AnyElement {
    let p = brand::palette(cx);
    let tokens = brand::reader_palette(cx);
    let summary = match shown.properties {
        Ok(props) => reader_properties::summary(props),
        Err(_) => "Properties could not be read".into(),
    };
    let open = shown.open;
    let header = h_flex()
        .id("properties-strip")
        .gap_2()
        .px_2p5()
        .py_1p5()
        .rounded(px(8.))
        .text_size(px(12.5))
        .text_color(p.text_muted)
        .cursor_pointer()
        .hover(move |d| d.bg(tokens.hover))
        .child(
            Icon::new(if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .xsmall()
            .text_color(tokens.text_faint),
        )
        .child(Icon::default().path(READER_SLIDERS_ICON).small())
        .child(if open {
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child("Properties")
        } else {
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(summary)
        })
        .on_click(cx.listener(|this, _, _, cx| this.toggle_properties_open(cx)));
    v_flex()
        .id("properties-inline")
        .flex_none()
        .mx(px(READER_SIDE_PADDING - 10.))
        .mt(px(16.))
        .max_h(relative(0.45))
        .when(open, |d| d.rounded(px(10.)).p_1())
        .child(header)
        .when(open, |d| {
            d.child(
                div()
                    .id("properties-inline-body")
                    .overflow_y_scroll()
                    .px_2p5()
                    .pb_2()
                    .text_size(px(brand::READER_CHROME_FONT_SIZE))
                    .child(render_properties_grid(host, shown, cx)),
            )
        })
        .into_any_element()
}

fn render_properties_grid<H: RightPanelHost>(
    host: &H,
    shown: ShownProperties<'_>,
    cx: &mut Context<H>,
) -> AnyElement {
    let tokens = brand::reader_palette(cx);
    let props = match shown.properties {
        Ok(props) => props,
        Err(error) => {
            let detail = format!("Frontmatter is not valid YAML: {error}");
            return div()
                .id("properties-read-error")
                .text_xs()
                .text_color(cx.theme().danger)
                .child("Properties could not be read")
                .tooltip(move |window, cx| {
                    let detail = detail.clone();
                    let width = (f32::from(window.viewport_size().width) - 64.).clamp(160., 360.);
                    gpui_component::tooltip::Tooltip::element(move |_, _| {
                        div().w(px(width)).whitespace_normal().child(detail.clone())
                    })
                    .build(window, cx)
                })
                .into_any_element();
        }
    };
    let hidden = props.iter().filter(|p| p.hidden()).count();
    let show_hidden = shown.show_hidden;
    let today = reader_properties::today();
    let rows = props
        .iter()
        .filter(|p| show_hidden || !p.hidden())
        .enumerate()
        .map(|(ix, property)| {
            h_flex()
                .items_start()
                .gap_2p5()
                .py(px(3.))
                .child(
                    div()
                        .w(px(92.))
                        .flex_none()
                        .pt(px(1.))
                        .text_color(tokens.text_faint)
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(property.key.clone()),
                )
                .child(div().flex_1().min_w_0().child(render_property_value(
                    host,
                    &property.key,
                    &property.value,
                    (ix, 0),
                    today,
                    cx,
                )))
        })
        .collect::<Vec<_>>();
    v_flex()
        .children(rows)
        .when(hidden > 0, |grid| {
            grid.child(
                div()
                    .id("properties-hidden-toggle")
                    .pt_1p5()
                    .text_xs()
                    .text_color(tokens.text_faint)
                    .cursor_pointer()
                    .child(if show_hidden {
                        format!("Hide system properties ({hidden})")
                    } else {
                        format!("Show system properties ({hidden})")
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_show_hidden_properties(cx))),
            )
        })
        .into_any_element()
}

fn render_property_value<H: RightPanelHost>(
    host: &H,
    key: &str,
    value: &PropertyValue,
    id: (usize, usize),
    today: i64,
    cx: &mut Context<H>,
) -> AnyElement {
    use PropertyValue as V;
    let p = brand::palette(cx);
    let tokens = brand::reader_palette(cx);
    let chip = |text: String, status: bool| {
        h_flex()
            .child(
                div()
                    .px_2()
                    .rounded_full()
                    .text_xs()
                    .when(status, |d| {
                        d.bg(p.accent.opacity(0.15))
                            .text_color(p.link)
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!status, |d| d.bg(p.surface_raised).text_color(p.text))
                    .child(text),
            )
            .into_any_element()
    };
    match value {
        V::Text(text) | V::Number(text) if reader_properties::chip_key(key) => {
            let text = if key.eq_ignore_ascii_case("tags") || key.eq_ignore_ascii_case("tag") {
                format!("#{}", text.trim_start_matches('#'))
            } else {
                text.clone()
            };
            chip(text, reader_properties::status_key(key))
        }
        V::Text(text) | V::Number(text) => div().child(text.clone()).into_any_element(),
        V::Bool(b) => div()
            .child(if *b { "yes" } else { "no" })
            .into_any_element(),
        V::Empty => div()
            .text_color(tokens.text_faint)
            .child("—")
            .into_any_element(),
        V::Date {
            year,
            month,
            day,
            time,
        } => div()
            .child(reader_properties::date_label(
                *year, *month, *day, *time, today,
            ))
            .into_any_element(),
        V::Url(url) => {
            let shown = url
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .trim_end_matches('/')
                .to_owned();
            let open = url.clone();
            let tooltip = prepared_links::external_tooltip(url).unwrap_or_else(|| url.clone());
            div()
                .id(SharedString::from(format!("prop-url-{}-{}", id.0, id.1)))
                .text_color(p.link)
                .cursor_pointer()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(format!("{shown} ↗"))
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                })
                .on_click(move |_, _, cx| cx.open_url(&open))
                .into_any_element()
        }
        V::Link { target, label } => {
            let missing = host.is_property_link_missing(target);
            let target = target.clone();
            div()
                .id(SharedString::from(format!("prop-link-{}-{}", id.0, id.1)))
                .text_color(if missing { tokens.missing_link } else { p.link })
                .cursor_pointer()
                .child(label.clone())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_property_link(&target, window, cx)
                }))
                .into_any_element()
        }
        V::List(items) => h_flex()
            .flex_wrap()
            .gap_1()
            .children(items.iter().enumerate().map(|(ix, item)| match item {
                V::Text(text) | V::Number(text) => chip(
                    if key.eq_ignore_ascii_case("tags") || key.eq_ignore_ascii_case("tag") {
                        format!("#{}", text.trim_start_matches('#'))
                    } else {
                        text.clone()
                    },
                    false,
                ),
                other => render_property_value(host, key, other, (id.0, ix + 1), today, cx),
            }))
            .into_any_element(),
    }
}

pub fn render_outline<H: RightPanelHost>(host: &H, cx: &mut Context<H>) -> AnyElement {
    if let Some(outline) = host.typed_view_outline(cx) {
        return outline;
    }
    let p = brand::palette(cx);
    if host.has_file_preview() || host.visible_outline().is_empty() {
        return div()
            .flex_none()
            .py_1()
            .child(panel_empty_line(
                p.text_muted,
                contents_empty(host.has_file_preview()),
            ))
            .into_any_element();
    }
    let hover = brand::reader_palette(cx).hover;
    let current = host.current_section(cx);
    let entity = cx.entity().downgrade();
    let base = host
        .visible_outline()
        .iter()
        .map(|h| h.level)
        .min()
        .unwrap_or(1);
    // Only the rows in view are built, so the panel costs the same for 32 and 436
    // headings (#1004). The list needs a height of its own: every row's, and
    // it may use what «Linked from» does not need (#2814), not only 60 %.
    let rows_height = host.visible_outline().len() as f32 * OUTLINE_ROW_HEIGHT;
    let full = rows_height + 2. * OUTLINE_PADDING_Y;
    v_flex()
        .id("reader-outline")
        .debug_selector(|| "reader-outline-list".into())
        .flex_shrink(1.)
        .h(px(full))
        .min_h(px(full.min(6. * OUTLINE_ROW_HEIGHT)))
        .py(px(OUTLINE_PADDING_Y))
        .child(
            list(
                host.outline_list(),
                cx.processor(move |this, ix: usize, _window, cx| {
                    let Some(heading) = this.visible_outline().get(ix) else {
                        return div().into_any_element();
                    };
                    let p = brand::palette(cx);
                    let target = heading.clone();
                    let label = this.outline_heading_label(heading);
                    let is_current = current == Some(ix);
                    let indent = f32::from(heading.level.saturating_sub(base)) * 12.;
                    div()
                        .id(("reader-outline-item", ix))
                        .debug_selector(move || format!("reader-outline-row-{ix}"))
                        // Never shrink a row below its text; the list scrolls.
                        .flex_none()
                        .h(px(OUTLINE_ROW_HEIGHT))
                        .pl(px(14. + indent))
                        .pr_3()
                        .py(px(3.))
                        .border_l_2()
                        .border_color(if is_current {
                            p.accent
                        } else {
                            gpui::transparent_black()
                        })
                        .text_color(if is_current { p.text } else { p.text_muted })
                        .when(is_current, |d| d.font_weight(FontWeight::MEDIUM))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .hover(move |d| d.bg(hover))
                        .child(
                            div()
                                .debug_selector(move || format!("reader-outline-text-{ix}"))
                                .text_ellipsis()
                                .child(label),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_outline_heading(target.clone(), window, cx);
                        }))
                        .context_menu({
                            let entity = entity.clone();
                            let text = heading.text.clone();
                            move |menu, _, _| {
                                H::heading_context_menu(entity.clone(), menu, text.clone())
                            }
                        })
                        .into_any_element()
                }),
            )
            .size_full(),
        )
        .into_any_element()
}
