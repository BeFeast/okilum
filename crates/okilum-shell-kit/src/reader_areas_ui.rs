//! The sidebar's areas: one calm row per area, with the open area's topics
//! in place under it. Nothing here knows `Reader`.
use crate::{brand, project_avatar};
use chrono::{Datelike as _, TimeZone as _};
use gpui::{
    div, prelude::*, px, rgb, AnyElement, App, Div, FontWeight, Hsla, ScrollHandle, SharedString,
    Stateful, Window,
};
use gpui_component::{h_flex, v_flex, ActiveTheme as _, Icon};
use okilum_core::records::areas::{Area, Areas, Topic};
use okilum_t3::projects::icon::IconColor;
use std::rc::Rc;

/// Topics listed before «N more».
const TOPICS_SHOWN: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    ToggleArea(String),
    AllTopics,
    /// Open a note: a topic's page, or the area's page from its waiting count.
    Open(String),
    Now,
    Inbox,
    AllFiles,
    Areas,
}

pub type Dispatch = Rc<dyn Fn(&Op, &mut Window, &mut App)>;

pub struct AreasProps<'a> {
    pub areas: &'a Areas,
    pub open: Option<&'a str>,
    pub all_topics: bool,
    /// The area and topic of the open note.
    pub current: Option<(&'a str, Option<&'a str>)>,
    pub now: bool,
    pub scroll: &'a ScrollHandle,
    pub dispatch: Dispatch,
}

/// A recognizable glyph and colour for the usual areas; any other area gets a
/// folder in a colour that depends only on its id.
fn look(id: &str) -> (&'static str, IconColor) {
    match id {
        "ai" => ("sparkles", IconColor::Violet),
        "business" | "work" => ("briefcase", IconColor::Amber),
        "dev" => ("code-xml", IconColor::Blue),
        "finance" => ("wallet", IconColor::Emerald),
        "health" => ("heart-pulse", IconColor::Rose),
        "homelab" => ("server", IconColor::Gray),
        "life" | "home" => ("house", IconColor::Orange),
        "music" => ("guitar", IconColor::Fuchsia),
        "video" => ("clapperboard", IconColor::Cyan),
        _ => {
            let hash = id.bytes().fold(0usize, |hash, byte| {
                hash.wrapping_mul(31).wrapping_add(byte.into())
            });
            ("folder", IconColor::ALL[1 + hash % 17])
        }
    }
}

/// «12:38» today, «20 Dec» this year, «20 Dec 2025» before.
fn when(seconds: u64) -> String {
    let now = chrono::Local::now();
    let Some(time) = chrono::Local
        .timestamp_opt(seconds.min(i64::MAX as u64) as i64, 0)
        .single()
        .filter(|_| seconds > 0)
    else {
        return String::new();
    };
    if time.date_naive() == now.date_naive() {
        time.format("%H:%M").to_string()
    } else if time.year() == now.year() {
        time.format("%-d %b").to_string()
    } else {
        time.format("%-d %b %Y").to_string()
    }
}

/// The newest topics, plus the open note's topic wherever it ranks.
fn shown<'a>(topics: &'a [Topic], all: bool, current: Option<&str>) -> Vec<&'a Topic> {
    topics
        .iter()
        .enumerate()
        .filter(|(index, topic)| {
            all || *index < TOPICS_SHOWN || current == Some(topic.name.as_str())
        })
        .map(|(_, topic)| topic)
        .collect()
}

fn click(row: Stateful<Div>, dispatch: &Dispatch, op: Op) -> Stateful<Div> {
    let dispatch = dispatch.clone();
    row.cursor_pointer().on_click(move |_, window, cx| {
        cx.stop_propagation();
        dispatch(&op, window, cx)
    })
}

fn ellipsis(text: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .child(text.into())
}

fn area_row(area: &Area, open: bool, props: &AreasProps<'_>, cx: &App) -> AnyElement {
    let tokens = brand::palette(cx);
    let hover = brand::reader_palette(cx).hover;
    let (glyph, color) = look(&area.id);
    let color: Hsla = rgb(color.glyph(cx.theme().is_dark())).into();
    let id = area.id.clone();
    let row = h_flex()
        .id(SharedString::from(format!("area-{id}")))
        .debug_selector(move || format!("area-{id}"))
        .h(px(38.))
        .flex_none()
        .px(px(8.))
        .gap(px(10.))
        .rounded(px(8.))
        .when(!open, |row| row.hover(move |style| style.bg(hover)))
        .child(
            div()
                .size(px(26.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(7.))
                .bg(color.opacity(0.13))
                .child(
                    project_avatar::lucide(glyph, cx)
                        .size(px(16.))
                        .text_color(color),
                ),
        )
        .child(ellipsis(area.name.clone()).font_weight(if open {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        }))
        .when(area.waiting > 0, |row| {
            let pill = h_flex()
                .id(SharedString::from(format!("area-waiting-{}", area.id)))
                .flex_none()
                .h(px(18.))
                .min_w(px(20.))
                .justify_center()
                .px(px(6.))
                .rounded_full()
                .bg(tokens.warning.opacity(0.15))
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(tokens.warning)
                .tooltip({
                    let text = format!("{} waiting", area.waiting);
                    move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(text.clone()).build(window, cx)
                    }
                })
                .child(area.waiting.to_string());
            row.child(match &area.home {
                Some(home) => click(pill, &props.dispatch, Op::Open(home.clone())),
                None => pill,
            })
        });
    click(row, &props.dispatch, Op::ToggleArea(area.id.clone())).into_any_element()
}

fn topic_row(topic: &Topic, selected: bool, props: &AreasProps<'_>, cx: &App) -> AnyElement {
    let tokens = brand::palette(cx);
    let hover = brand::reader_palette(cx).hover;
    let name = topic.name.clone();
    let row = h_flex()
        .id(SharedString::from(format!("topic-{name}")))
        .debug_selector(move || format!("topic-{name}"))
        .h(px(30.))
        .flex_none()
        .px(px(9.))
        .gap(px(8.))
        .rounded(px(7.))
        .when(selected, |row| {
            row.bg(tokens.accent.opacity(0.12))
                .text_color(tokens.link)
                .font_weight(FontWeight::MEDIUM)
        })
        .when(!selected, |row| row.hover(move |style| style.bg(hover)))
        .child(ellipsis(topic.name.clone()))
        .child(
            div()
                .flex_none()
                .text_size(px(11.5))
                .when(!selected, |date| date.text_color(tokens.text_muted))
                .child(when(topic.modified)),
        );
    match topic.target() {
        Some(target) => click(row, &props.dispatch, Op::Open(target.to_owned())).into_any_element(),
        None => row.into_any_element(),
    }
}

fn open_area(area: &Area, props: &AreasProps<'_>, cx: &App) -> AnyElement {
    let tokens = brand::palette(cx);
    let hover = brand::reader_palette(cx).hover;
    let current = props
        .current
        .filter(|(id, _)| *id == area.id)
        .and_then(|(_, topic)| topic);
    let topics = shown(&area.topics, props.all_topics, current);
    let more = area.topics.len() - topics.len();
    let fewer = props.all_topics && area.topics.len() > TOPICS_SHOWN;
    v_flex()
        .flex_none()
        .my(px(2.))
        .pb(px(if area.topics.is_empty() { 0. } else { 6. }))
        .rounded(px(10.))
        .border_1()
        .border_color(tokens.border_subtle)
        .bg(tokens.canvas)
        .child(area_row(area, true, props, cx))
        .child(
            v_flex()
                .pl(px(35.))
                .pr(px(6.))
                .children(
                    topics.into_iter().map(|topic| {
                        topic_row(topic, current == Some(topic.name.as_str()), props, cx)
                    }),
                )
                .when(more > 0 || fewer, |list| {
                    list.child(click(
                        h_flex()
                            .id("area-more-topics")
                            .debug_selector(|| "area-more-topics".into())
                            .h(px(30.))
                            .px(px(9.))
                            .rounded(px(7.))
                            .hover(move |style| style.bg(hover))
                            .text_color(tokens.text_muted)
                            .child(if fewer {
                                "Show fewer".to_owned()
                            } else {
                                format!("{more} more")
                            }),
                        &props.dispatch,
                        Op::AllTopics,
                    ))
                }),
        )
        .into_any_element()
}

fn footer_row(
    id: &'static str,
    glyph: &'static str,
    label: &'static str,
    count: Option<usize>,
    op: Op,
    dispatch: &Dispatch,
    cx: &App,
) -> AnyElement {
    let tokens = brand::palette(cx);
    let hover = brand::reader_palette(cx).hover;
    let icon: Icon = project_avatar::lucide(glyph, cx);
    click(
        h_flex()
            .id(id)
            .debug_selector(move || id.into())
            .h(px(32.))
            .px(px(13.))
            .gap(px(15.))
            .rounded(px(8.))
            .hover(move |style| style.bg(hover))
            .text_color(tokens.text_muted)
            .child(icon.size(px(16.)))
            .child(ellipsis(label))
            .children(count.map(|count| div().text_size(px(11.5)).child(count.to_string()))),
        dispatch,
        op,
    )
    .into_any_element()
}

fn footer(cx: &App) -> Div {
    v_flex()
        .flex_none()
        .mx(px(8.))
        .py(px(6.))
        .border_t_1()
        .border_color(brand::palette(cx).border_subtle)
}

pub fn render(props: AreasProps<'_>, cx: &App) -> AnyElement {
    let dispatch = &props.dispatch;
    v_flex()
        .size_full()
        .debug_selector(|| "sidebar-areas".into())
        .text_size(px(brand::READER_CHROME_FONT_SIZE))
        .child(
            v_flex()
                .id("sidebar-areas-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(props.scroll)
                .px(px(8.))
                .pt(px(8.))
                .children(props.areas.areas.iter().map(|area| {
                    if props.open == Some(area.id.as_str()) {
                        open_area(area, &props, cx)
                    } else {
                        area_row(area, false, &props, cx)
                    }
                })),
        )
        .child(
            footer(cx)
                .when(props.now, |footer| {
                    footer.child(footer_row(
                        "areas-now",
                        "clock",
                        "Now",
                        None,
                        Op::Now,
                        dispatch,
                        cx,
                    ))
                })
                .child(footer_row(
                    "areas-inbox",
                    "inbox",
                    "Inbox",
                    Some(props.areas.inbox),
                    Op::Inbox,
                    dispatch,
                    cx,
                ))
                .child(footer_row(
                    "areas-all-files",
                    "folder-tree",
                    "All files",
                    None,
                    Op::AllFiles,
                    dispatch,
                    cx,
                )),
        )
        .into_any_element()
}

/// The file tree with the way back to the areas under it.
pub fn with_return(tree: AnyElement, dispatch: Dispatch, cx: &App) -> AnyElement {
    v_flex()
        .size_full()
        .child(div().flex_1().min_h_0().w_full().child(tree))
        .child(footer(cx).child(footer_row(
            "tree-areas",
            "layout-grid",
            "Areas",
            None,
            Op::Areas,
            &dispatch,
            cx,
        )))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_open_topic_stays_listed_below_the_newest_ones() {
        let topics: Vec<Topic> = (0..9)
            .map(|index| Topic {
                name: format!("topic-{index}"),
                ..Topic::default()
            })
            .collect();
        let names = |all, current| -> Vec<&str> {
            shown(&topics, all, current)
                .into_iter()
                .map(|topic| topic.name.as_str())
                .collect()
        };
        assert_eq!(names(false, None).len(), TOPICS_SHOWN);
        assert_eq!(names(false, Some("topic-1")).len(), TOPICS_SHOWN);
        assert_eq!(names(false, Some("topic-8")).last(), Some(&"topic-8"));
        assert_eq!(names(true, None).len(), topics.len());
    }
}
