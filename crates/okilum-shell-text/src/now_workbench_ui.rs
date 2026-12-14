//! Now/Tree workbench clock, manifest discovery, index updates, and GPUI
//! widgets below the okilum app crate (epic #3241). Nothing here knows
//! `Reader`.
#![allow(clippy::type_complexity)]
use crate::prelude::*;
use crate::reader_view_query_index::Index as ViewQueryIndex;
use chrono::{Datelike as _, TimeZone as _};
use gpui_component::menu::{DropdownMenu as _, PopupMenuItem};
use okilum_core::workbench::{self, Activity, Index, Unit};
use okilum_shell_kit::brand;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::Rc;

pub fn clock() -> (u64, u64, u64) {
    let now = chrono::Local::now();
    let date = now.date_naive();
    let boundary = |date: chrono::NaiveDate| {
        chrono::Local
            .with_ymd_and_hms(date.year(), date.month(), date.day(), 0, 0, 0)
            .earliest()
            .map_or(now.timestamp(), |t| t.timestamp())
            .max(0) as u64
    };
    (
        now.timestamp().max(0) as u64,
        boundary(date),
        boundary(date.pred_opt().unwrap_or(date)),
    )
}

/// Manifest IO remains on the loading worker, never in render or mode switching.
pub fn units(root: &Path) -> Vec<Unit> {
    let discovery = okilum_t3::projects::discover(root);
    discovery
        .projects
        .into_iter()
        .filter_map(|project| {
            let path = project
                .folder
                .strip_prefix(root)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            let doc = okilum_t3::area_files::read(&project.folder, "project")
                .ok()
                .flatten()
                .map(|doc| doc.value)
                .unwrap_or_default();
            let terminal = ["status", "lifecycle"].iter().any(|key| {
                doc.get(*key)
                    .and_then(serde_yaml::Value::as_str)
                    .is_some_and(workbench::terminal)
            });
            let status = doc
                .get("status")
                .and_then(serde_yaml::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            // Manifests park a project with `status` or its delivery `profile`.
            let parked = ["status", "profile"].iter().any(|key| {
                doc.get(*key)
                    .and_then(serde_yaml::Value::as_str)
                    .is_some_and(|value| value.trim().eq_ignore_ascii_case("parked"))
            });
            let name = doc
                .get("slug")
                .and_then(serde_yaml::Value::as_str)
                .or_else(|| {
                    doc.get("repo")
                        .and_then(|r| r.get("name"))
                        .and_then(serde_yaml::Value::as_str)
                })
                .unwrap_or(&project.name);
            Some(Unit {
                title: workbench::short_project_name(&path, name),
                path,
                terminal,
                status,
                manager: matches!(project.manager, okilum_t3::projects::Manager::Thread(_)),
                parked,
            })
        })
        .collect()
}

pub fn from_snapshot(
    snapshot: &okilum_core::vault::warm::Snapshot,
    root: &Path,
    projection: &ViewQueryIndex,
) -> Arc<Index> {
    let (now, midnight, yesterday) = clock();
    Arc::new(Index::from_snapshot(
        snapshot,
        units(root),
        projection.projection.as_deref().ok(),
        now,
        midnight,
        yesterday,
    ))
}

pub fn update_index(
    index: &mut Index,
    snapshot: &okilum_core::vault::warm::Snapshot,
    projection: &ViewQueryIndex,
    removed: &BTreeSet<String>,
    changed: &BTreeSet<String>,
) {
    index.apply_snapshot(
        snapshot,
        projection.projection.as_deref().ok(),
        removed,
        changed,
    );
    let (now, midnight, yesterday) = clock();
    index.observed_at = now;
    index.refresh(now, midnight, yesterday);
}

pub fn shown_time(seconds: u64) -> String {
    chrono::Local
        .timestamp_opt(seconds.min(i64::MAX as u64) as i64, 0)
        .single()
        .map(|time| time.format("%H:%M").to_string())
        .unwrap_or_else(|| "—".into())
}

pub fn location(path: &str) -> String {
    path.trim_end_matches(".md").replace('/', " › ")
}

pub fn render_now_offer(
    on_enable: Rc<dyn Fn(&mut Window, &mut App)>,
    on_dismiss: Rc<dyn Fn(&mut App)>,
) -> AnyElement {
    h_flex()
        .id("second-brain-offer")
        .debug_selector(|| "second-brain-offer".into())
        .px_3()
        .py_1()
        .gap_1()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(11.))
                .child("Make Now your default view?"),
        )
        .child(
            Button::new("second-brain-enable")
                .ghost()
                .small()
                .label("Use Now")
                .tooltip("Show Now for this vault")
                .debug_selector(|| "second-brain-enable".into())
                .on_click(move |_, window, cx| on_enable(window, cx)),
        )
        .child(
            Button::new("second-brain-dismiss")
                .ghost()
                .small()
                .label("Not now")
                .debug_selector(|| "second-brain-dismiss".into())
                .on_click(move |_, _, cx| on_dismiss(cx)),
        )
        .into_any_element()
}

pub fn now_heading_row(
    key: &str,
    title: String,
    count: usize,
    open: bool,
    cx: &App,
) -> Stateful<Div> {
    let selector = format!("now-heading-{key}");
    h_flex()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .w_full()
        .flex_none()
        .h(px(28.))
        .gap_1()
        .px_2()
        .cursor_pointer()
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(brand::palette(cx).text_muted)
        .child(
            Icon::new(if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .xsmall(),
        )
        .child(title)
        .child(div().flex_1())
        .child(count.to_string())
}

pub fn now_project_row(
    activity: &Activity,
    selected: bool,
    built_at: u64,
    on_open: Rc<dyn Fn(String, &mut Window, &mut App)>,
    decorate: Rc<dyn Fn(Stateful<Div>, &str, &str, bool) -> AnyElement>,
    cx: &App,
) -> AnyElement {
    let tokens = brand::palette(cx);
    let open = activity.open.clone();
    let selector = if selected {
        "now-current-project".to_owned()
    } else {
        format!("now-project-{}", activity.unit.path)
    };
    let status = activity.unit.status.to_ascii_lowercase();
    let color = match status.as_str() {
        "parked" | "paused" | "on-hold" | "blocked" => tokens.warning,
        "planned" | "planning" => tokens.text_muted,
        _ => tokens.accent,
    };
    let open_click = open.clone();
    let row = h_flex()
        .id(SharedString::from(format!(
            "now-project-{}",
            activity.unit.path
        )))
        .debug_selector(move || selector.clone())
        .w_full()
        .min_w_0()
        .h(px(26.))
        .px_3()
        .gap_1p5()
        .rounded(px(3.))
        .cursor_pointer()
        .when(selected, |row| row.bg(tokens.selected))
        .hover(|row| {
            row.bg(if selected {
                tokens.selected
            } else {
                brand::reader_palette(cx).hover
            })
        })
        .child(div().size(px(6.)).flex_none().rounded_full().bg(color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .child(activity.unit.title.clone()),
        )
        .when_some(activity.group.status.clone(), |row, status| {
            row.child(
                div()
                    .flex_none()
                    .text_size(px(10.))
                    .text_color(tokens.text_muted)
                    .child(status),
            )
        })
        .child(
            div()
                .flex_none()
                .text_size(px(10.))
                .text_color(tokens.text_muted)
                .child(activity.activity_label(built_at)),
        )
        .when(activity.unit.manager, |row| {
            row.child(
                div()
                    .flex_none()
                    .px_1()
                    .rounded(px(2.))
                    .text_size(px(9.))
                    .text_color(tokens.text_muted)
                    .bg(tokens.border_subtle)
                    .child("M")
                    .debug_selector(|| "now-manager-badge".into()),
            )
        })
        .on_click(move |_, window, cx| on_open(open_click.clone(), window, cx));
    decorate(row, &open, &activity.unit.title, false)
}

#[allow(clippy::too_many_arguments)]
pub fn now_note_row(
    path: &str,
    title: String,
    secondary: String,
    selected: bool,
    is_folder: bool,
    on_activate: Rc<dyn Fn(String, &mut Window, &mut App)>,
    decorate: Rc<dyn Fn(Stateful<Div>, &str, &str, bool) -> AnyElement>,
    cx: &App,
) -> AnyElement {
    let tooltip = location(path);
    let path_owned = path.to_owned();
    let click_path = path_owned.clone();
    let hover_title = title.clone();
    let row = v_flex()
        .id(SharedString::from(format!("now-note-{path_owned}")))
        .w_full()
        .min_w_0()
        .px_2()
        .py_1()
        .rounded(px(6.))
        .cursor_pointer()
        .when(selected, |row| row.bg(brand::palette(cx).selected))
        .debug_selector(move || {
            if selected {
                "now-current-note".into()
            } else {
                "now-note".into()
            }
        })
        .when(is_folder, |row| {
            row.tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
            })
        })
        .hover(|style| {
            style.bg(if selected {
                brand::palette(cx).selected
            } else {
                brand::reader_palette(cx).hover
            })
        })
        .child(
            div()
                .w_full()
                .overflow_hidden()
                .text_ellipsis()
                .child(title),
        )
        .when(!secondary.is_empty(), |row| {
            row.child(
                div()
                    .w_full()
                    .text_size(px(10.))
                    .text_color(brand::palette(cx).text_muted)
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(secondary),
            )
        })
        .on_click(move |_, window, cx| on_activate(click_path.clone(), window, cx));
    decorate(row, &path_owned, &hover_title, is_folder)
}

pub struct NowToolbarProps {
    pub label: String,
    pub live: bool,
    pub ideas_button: AnyElement,
    pub on_rescan: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_new_note: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_daily_note: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_reveal: Rc<dyn Fn(&mut Window, &mut App)>,
    pub on_collapse: Rc<dyn Fn(&mut App)>,
    pub on_vault_settings: Rc<dyn Fn(&mut App)>,
}

pub fn now_toolbar(props: NowToolbarProps, cx: &App) -> AnyElement {
    let tokens = brand::palette(cx);
    let on_rescan = props.on_rescan;
    let on_new_note = props.on_new_note;
    let on_daily_note = props.on_daily_note;
    let on_reveal = props.on_reveal;
    let on_collapse = props.on_collapse;
    let on_vault_settings = props.on_vault_settings;
    h_flex()
        .w_full()
        .flex_none()
        .h(px(28.))
        .px_3()
        .gap_1()
        .text_size(px(10.))
        .text_color(tokens.text_muted)
        .child(div().size(px(5.)).rounded_full().bg(if props.live {
            tokens.success
        } else {
            tokens.text_muted
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .child(props.label),
        )
        .child(props.ideas_button)
        .child(
            Button::new("now-rescan")
                .ghost()
                .xsmall()
                .label("Rescan")
                .debug_selector(|| "now-rescan".into())
                .on_click(move |_, window, cx| on_rescan(window, cx)),
        )
        .child(
            Button::new("now-menu")
                .ghost()
                .xsmall()
                .icon(IconName::Ellipsis)
                .tooltip("Now actions")
                .debug_selector(|| "now-menu".into())
                .dropdown_menu(move |menu, _, _| {
                    let on_new_note = on_new_note.clone();
                    let on_daily_note = on_daily_note.clone();
                    let on_reveal = on_reveal.clone();
                    let on_collapse = on_collapse.clone();
                    let on_vault_settings = on_vault_settings.clone();
                    menu.item(
                        PopupMenuItem::new("New note")
                            .on_click(move |_, window, cx| on_new_note(window, cx)),
                    )
                    .item(
                        PopupMenuItem::new("Today's note")
                            .on_click(move |_, window, cx| on_daily_note(window, cx)),
                    )
                    .item(
                        PopupMenuItem::new("Reveal current note in Tree")
                            .on_click(move |_, window, cx| on_reveal(window, cx)),
                    )
                    .item(
                        PopupMenuItem::new("Collapse sections")
                            .on_click(move |_, _, cx| on_collapse(cx)),
                    )
                    .item(
                        PopupMenuItem::new("Vault settings")
                            .on_click(move |_, _, cx| on_vault_settings(cx)),
                    )
                }),
        )
        .into_any_element()
}

pub struct WorkbenchBodyProps<'a> {
    pub index: &'a Index,
    pub t3_activity: &'a BTreeMap<String, u64>,
    pub current_rel: &'a str,
    pub now_expanded: &'a BTreeSet<String>,
    pub now_collapsed: &'a BTreeSet<String>,
    pub pinned_rows: Vec<(String, String, bool)>,
    pub scroll: &'a ScrollHandle,
    pub freshness: AnyElement,
    pub warning: Option<AnyElement>,
    pub waiting: Option<AnyElement>,
    pub footer: AnyElement,
    pub format_time: &'a dyn Fn(u64) -> String,
    pub is_directory: &'a dyn Fn(&str) -> bool,
    pub on_toggle_section: Rc<dyn Fn(String, bool, &mut App)>,
    pub on_open_project: Rc<dyn Fn(String, &mut Window, &mut App)>,
    pub on_activate_note: Rc<dyn Fn(String, &mut Window, &mut App)>,
    pub decorate: Rc<dyn Fn(Stateful<Div>, &str, &str, bool) -> AnyElement>,
}

pub fn render_workbench_body(props: WorkbenchBodyProps<'_>, cx: &App) -> AnyElement {
    let tokens = brand::palette(cx);
    let view = &props.index.view;
    let built_at = view.built_at;
    let current_unit = props.index.unit_for(props.current_rel);
    let order = view.ordered(props.t3_activity);
    let heading = |key: String, title: String, count: usize, expanded: bool| -> AnyElement {
        let open = if expanded {
            props.now_expanded.contains(&key)
        } else {
            !props.now_collapsed.contains(&key)
        };
        let on_toggle = props.on_toggle_section.clone();
        let click_key = key.clone();
        now_heading_row(&key, title, count, open, cx)
            .on_click(move |_, _, cx| on_toggle(click_key.clone(), expanded, cx))
            .into_any_element()
    };
    type GroupKey<'a> = (&'a str, Option<(&'a str, &'a str)>);
    let mut groups: Vec<(GroupKey, Vec<&Activity>)> = Vec::new();
    for activity in &order.active {
        let group = if view.managed {
            match props.index.activity_context(activity) {
                Some((context, domain)) => (context.name, Some((domain, context.domain))),
                None => ("—", None),
            }
        } else {
            (activity.legacy_domain(), None)
        };
        match groups.iter_mut().find(|(key, _)| *key == group) {
            Some((_, rows)) => rows.push(activity),
            None => groups.push((group, vec![activity])),
        }
    }
    groups.sort_by(|(a, a_rows), (b, b_rows)| {
        let tie =
            |&(label, domain): &GroupKey| (view.managed && domain.is_none(), String::from(label));
        b_rows[0]
            .modified
            .cmp(&a_rows[0].modified)
            .then_with(|| tie(a).cmp(&tie(b)))
    });
    let mut active = v_flex().w_full().min_w_0().pb_2();
    for ((label, domain), rows) in groups {
        active = active.child(
            h_flex()
                .px_3()
                .h(px(24.))
                .gap_1()
                .text_size(px(10.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(tokens.text_muted)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(label.to_owned()),
                )
                .when_some(domain, |header, (name, _)| {
                    header.child(
                        div()
                            .flex_none()
                            .max_w(px(100.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(name.to_owned()),
                    )
                })
                .child(rows.len().to_string()),
        );
        let key = if let Some((_, domain_id)) = domain {
            format!("active-context-{domain_id}:{label}")
        } else if view.managed {
            "active-context-unassigned".into()
        } else {
            format!("domain-{label}")
        };
        let shown = if props.now_expanded.contains(&key) {
            rows.len()
        } else {
            4
        };
        for row in rows.iter().take(shown) {
            active = active.child(now_project_row(
                row,
                current_unit == Some(row.unit.path.as_str()),
                built_at,
                props.on_open_project.clone(),
                props.decorate.clone(),
                cx,
            ));
        }
        if let Some(row) = rows
            .iter()
            .skip(shown)
            .find(|row| current_unit == Some(row.unit.path.as_str()))
        {
            active = active.child(now_project_row(
                row,
                true,
                built_at,
                props.on_open_project.clone(),
                props.decorate.clone(),
                cx,
            ));
        }
        if rows.len() > shown {
            let on_toggle = props.on_toggle_section.clone();
            let names = rows
                .iter()
                .skip(shown)
                .take(3)
                .map(|row| row.unit.title.as_str())
                .collect::<Vec<_>>()
                .join(" · ");
            let preview: String = names.chars().take(30).collect();
            let preview = if names.chars().count() > 30 {
                format!("{preview}…")
            } else {
                preview
            };
            active = active.child(
                Button::new(SharedString::from(key.clone()))
                    .ghost()
                    .small()
                    .w_full()
                    .label(format!("{preview}  +{}", rows.len() - shown))
                    .tooltip(names)
                    .text_size(px(10.))
                    .debug_selector(|| "now-more-projects".into())
                    .on_click(move |_, _, cx| on_toggle(key.clone(), true, cx)),
            );
        }
    }
    if order.active.is_empty() {
        active = active.child(
            div()
                .px_3()
                .py_2()
                .text_size(px(11.))
                .text_color(tokens.text_muted)
                .child(if view.managed {
                    "No context activity this week"
                } else {
                    "No project activity this week"
                }),
        );
    }
    if !order.older.is_empty() {
        active = active.child(heading(
            "older".into(),
            "More in the last 14 days".into(),
            order.older.len(),
            true,
        ));
        if props.now_expanded.contains("older") {
            for row in &order.older {
                active = active.child(now_project_row(
                    row,
                    current_unit == Some(row.unit.path.as_str()),
                    built_at,
                    props.on_open_project.clone(),
                    props.decorate.clone(),
                    cx,
                ));
            }
        }
    }
    if !order.other.is_empty() {
        active = active.child(heading(
            "other".into(),
            "OTHER".into(),
            order.other.len(),
            true,
        ));
        if props.now_expanded.contains("other") {
            for row in &order.other {
                active = active.child(now_project_row(
                    row,
                    current_unit == Some(row.unit.path.as_str()),
                    built_at,
                    props.on_open_project.clone(),
                    props.decorate.clone(),
                    cx,
                ));
            }
        }
    }
    let mut changes = v_flex().w_full().min_w_0().pb_2();
    for period in &view.days {
        let key = format!("day-{}", period.label);
        changes = changes.child(heading(
            key.clone(),
            period.label.into(),
            period.count,
            false,
        ));
        if props.now_collapsed.contains(&key) {
            continue;
        }
        let more = format!("more-{}", period.label);
        let shown = if props.now_expanded.contains(&more) {
            period.groups.len()
        } else {
            8
        };
        for group in period.groups.iter().take(shown) {
            let (key, title) = if let Some(path) = &group.legacy_path {
                (
                    format!("place-{}-{path}", period.label),
                    path.rsplit('/').next().unwrap_or(path).to_owned(),
                )
            } else {
                let title = group.group.label();
                (format!("change-group-{}-{title}", period.label), title)
            };
            changes = changes.child(heading(key.clone(), title, group.count, true));
            if props.now_expanded.contains(&key) {
                for row in &group.rows {
                    let title = if row.count > 1 {
                        format!("{} · {} files", row.title, row.count)
                    } else {
                        row.title.clone()
                    };
                    changes = changes.child(now_note_row(
                        &row.path,
                        title,
                        format!(
                            "{} · {}",
                            (props.format_time)(row.modified),
                            location(group.legacy_path.as_deref().unwrap_or_else(|| {
                                row.path.rsplit_once('/').map_or("", |(parent, _)| parent)
                            }))
                        ),
                        row.path == props.current_rel,
                        (props.is_directory)(&row.path),
                        props.on_activate_note.clone(),
                        props.decorate.clone(),
                        cx,
                    ));
                }
            }
        }
        if period.groups.len() > shown {
            let on_toggle = props.on_toggle_section.clone();
            changes = changes.child(
                Button::new(SharedString::from(more.clone()))
                    .ghost()
                    .small()
                    .label(format!(
                        "+{} {}",
                        period.groups.len() - shown,
                        if view.managed { "groups" } else { "places" }
                    ))
                    .on_click(move |_, _, cx| on_toggle(more.clone(), true, cx)),
            );
        }
    }
    let pin_count = props.pinned_rows.len();
    let mut pins = v_flex().w_full().min_w_0().pb_2();
    for (path, title, is_folder) in props.pinned_rows {
        pins = pins.child(now_note_row(
            &path,
            title,
            String::new(),
            path == props.current_rel,
            is_folder,
            props.on_activate_note.clone(),
            props.decorate.clone(),
            cx,
        ));
    }
    v_flex()
        .id("now-feed-pane")
        .debug_selector(|| "now-feed-pane".into())
        .w_full()
        .h_full()
        .min_h_0()
        .text_size(px(brand::READER_CHROME_FONT_SIZE))
        .child(props.freshness)
        .children(props.warning)
        .children(props.waiting)
        .child(heading(
            "active".into(),
            "IN PROGRESS".into(),
            order.active.len(),
            false,
        ))
        .when(!props.now_collapsed.contains("active"), |panel| {
            panel.child(
                div()
                    .id("now-project-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(props.scroll)
                    .child(active),
            )
        })
        .child(heading(
            "changes".into(),
            "CHANGES".into(),
            view.days.iter().map(|p| p.count).sum(),
            false,
        ))
        .when(!props.now_collapsed.contains("changes"), |panel| {
            panel.child(
                div()
                    .id("now-change-scroll")
                    .min_h_0()
                    .max_h(px(200.))
                    .overflow_y_scroll()
                    .child(changes),
            )
        })
        .child(heading("pins".into(), "PINNED".into(), pin_count, false))
        .when(!props.now_collapsed.contains("pins"), |panel| {
            panel.child(
                div()
                    .id("now-pin-scroll")
                    .min_h_0()
                    .max_h(px(120.))
                    .overflow_y_scroll()
                    .child(pins),
            )
        })
        .when(props.now_collapsed.contains("active"), |panel| {
            panel.child(div().flex_1())
        })
        .child(props.footer)
        .into_any_element()
}
