//! Native view selection uses the accepted canonical snapshot, never UI-thread IO.
use super::*;
use okilum_core::typed_view::{layout, Preferences};
use okilum_shell_text::reader_typed_view::{filtered_query, Cached, View, FILTER_OVERDUE};
pub(super) use okilum_shell_text::reader_typed_view_ui::Navigation;

pub(super) fn land(reader: &Reader, block: usize) -> Result<(), &'static str> {
    let heading = reader
        .pane
        .outline
        .iter()
        .find(|heading| heading.target.block == block)
        .ok_or("This position is not represented in the Tasks view. Open Source to inspect it.")?;
    reader.pane.typed_navigation.land_on_heading(&heading.text)
}

pub(super) fn outline(reader: &Reader, cx: &mut Context<Reader>) -> Option<AnyElement> {
    let weak = cx.entity().downgrade();
    okilum_shell_text::reader_typed_view_ui::render_outline(
        &reader.pane.typed_navigation,
        Rc::new(move |line, window, cx| {
            let _ = weak.update(cx, |reader, cx| {
                reader.pane.typed_navigation.scroll_to_line(line);
                reader.focus_handle.focus(window, cx);
                cx.notify();
            });
        }),
    )
}

pub(super) fn is_area_home(reader: &Reader) -> bool {
    is_area_home_at(reader, reader.selected_file())
}

fn is_area_home_at(reader: &Reader, path: &str) -> bool {
    !reader.single_file
        && reader.vault.folders().layout().is_some_and(|layout| {
            okilum_core::records::area_home::Scope::for_path(layout, path).is_some()
        })
}

/// The page of the note in a pane without the focus. A native Tasks view is
/// drawn only in the active pane; the other one shows its note.
pub(super) fn inactive_page(
    reader: &Reader,
    surface: &reader_pane::Surface,
    window: &mut Window,
    cx: &mut Context<Reader>,
) -> reader_view_query::Page {
    use reader_view_query::Page;
    surface.query_navigation.begin_frame();
    if surface.file_preview.is_some() || surface.editing.is_some() {
        return Page::Note;
    }
    let Some(source) = surface.note_canonical_source.clone() else {
        return Page::Note;
    };
    if is_area_home_at(reader, &surface.current_rel) {
        return reader_view_query::page(reader, surface, source, true, window, cx);
    }
    let preferences = reader_ui_state::typed_views(cx);
    let today = reader_tasks::today();
    let cache = window.use_keyed_state(
        SharedString::from(format!("inactive-typed-view:{:?}", surface.id())),
        cx,
        |_, _| Cached::new(Arc::from(""), Preferences::default(), today),
    );
    let query = cache.update(cx, |cached, _| {
        cached.refresh(source.clone(), preferences, today);
        matches!(cached.view, View::Query)
    });
    if query {
        reader_view_query::page(reader, surface, source, false, window, cx)
    } else {
        Page::Note
    }
}

pub(super) fn render(
    reader: &Reader,
    window: &mut Window,
    cx: &mut Context<Reader>,
) -> Option<AnyElement> {
    // The reminders note can be shown through this same view (#919): its
    // generated Tasks source replaces the note text, opened on Overdue.
    let lens = reader.reminders_lens();
    let on_overdue = lens.is_some();
    let source = match lens {
        Some(source) => source,
        None => reader.pane.note_canonical_source.clone()?,
    };
    if is_area_home(reader) {
        return reader_view_query::render(reader, source, true, window, cx);
    }
    let preferences = reader_ui_state::typed_views(cx);
    let today = reader_tasks::today();
    let cache = window.use_keyed_state(
        SharedString::from(format!(
            "typed-view:{}:overdue-lens={}",
            reader.vault_root.join(reader.selected_file()).display(),
            on_overdue
        )),
        cx,
        |_, _| Cached::new(Arc::from(""), Preferences::default(), today),
    );
    let (view, changed, initial) = cache.update(cx, |cached, _| {
        let initial = cached.source.is_empty();
        let changed = cached.refresh(source.clone(), preferences, today);
        (cached.view.clone(), changed, initial)
    });
    if initial && on_overdue {
        cache.update(cx, |cached, _| cached.filter = FILTER_OVERDUE);
    }
    let dashboard = match view {
        View::Markdown => return None,
        View::Query => return reader_view_query::render(reader, source, false, window, cx),
        View::Fallback(reason) => {
            if changed {
                reader_toast::transient(reason, window, cx);
            }
            return None;
        }
        View::Tasks(dashboard) => dashboard,
    };
    // Navigation transfers Markdown focus to the replacement TextView. This
    // surface hides that view, so keep its keyboard dispatch on the visible
    // Reader instead. Find/sidebar focus must remain untouched.
    if reader
        .pane
        .content
        .read(cx)
        .focus_handle()
        .is_focused(window)
    {
        reader.focus_handle.focus(window, cx);
    }
    reader.pane.typed_navigation.active.set(true);
    *reader.pane.typed_navigation.sections.borrow_mut() = dashboard
        .layout
        .order
        .iter()
        .map(|&i| {
            let s = &dashboard.sections[i];
            (
                s.source_line,
                s.title.clone().unwrap_or_else(|| "Tasks".into()),
            )
        })
        .collect();
    let search = if reader.pane.find_open {
        reader.pane.find_input.read(cx).value().to_string()
    } else {
        String::new()
    };
    let weak = cx.entity().downgrade();
    let filter = cache.read(cx).filter;
    let grouping = cache.read(cx).grouping.unwrap_or(dashboard.layout.grouping);
    let layout = layout::Defaults {
        density: dashboard.layout.density,
        grouping,
    };
    let sections = dashboard
        .layout
        .order
        .iter()
        .map(|&index| {
            let section = &dashboard.sections[index];
            (
                section.source_line,
                reader_tasks::dashboard_section(
                    section.title.clone(),
                    filtered_query(&section.query_source, filter),
                    section.source_line,
                    layout,
                    search.clone(),
                    reader_ui_state::find_case_sensitive(cx),
                    weak.clone(),
                )
                .into_any_element(),
            )
        })
        .collect();
    let focus_reader = weak.clone();
    Some(
        okilum_shell_text::reader_typed_view_ui::render_dashboard_shell(
            &reader.focus_handle,
            &reader.pane.typed_navigation.scroll,
            cache,
            filter,
            grouping,
            Rc::new(move |window, cx| {
                let _ = focus_reader.update(cx, |reader, cx| reader.focus_handle.focus(window, cx));
            }),
            Rc::new(move |cx| {
                let _ = weak.update(cx, |_, cx| cx.notify());
            }),
            sections,
        ),
    )
}
