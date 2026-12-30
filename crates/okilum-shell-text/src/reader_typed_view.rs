//! Pure typed-view selection, filtering, cache, and heading-section landing
//! helpers extracted from `okilum-shell::reader_typed_view` (epic #3241).
use okilum_core::typed_view::{self, layout, Preferences, Selection};
use std::sync::Arc;

/// Resolve only headings actually represented by the native surface. Duplicate
/// labels remain ambiguous rather than landing on an arbitrary query.
pub fn section_target(sections: &[(usize, String)], title: &str) -> Option<usize> {
    let mut matches = sections
        .iter()
        .enumerate()
        .filter(|(_, (_, label))| label == title);
    let (index, _) = matches.next()?;
    matches.next().is_none().then_some(index + 1)
}

#[derive(Clone)]
pub enum View {
    Markdown,
    Tasks(Arc<layout::Dashboard>),
    Query,
    Fallback(String),
}

/// The chips of a native Tasks view, by the value `Cached::filter` holds. The
/// missed-reminders view opens on `FILTER_OVERDUE`, so it names the chip instead
/// of repeating a position.
pub const FILTER_ALL: usize = 0;
pub const FILTER_OPEN: usize = 1;
pub const FILTER_OVERDUE: usize = 2;
pub const FILTER_UPCOMING: usize = 3;

pub fn filtered_query(source: &str, filter: usize) -> String {
    match filter {
        FILTER_OPEN => format!("{source}\nnot done"),
        FILTER_OVERDUE => format!("{source}\nnot done\ndue before today"),
        FILTER_UPCOMING => format!("{source}\nnot done\ndue after today"),
        _ => source.to_owned(),
    }
}

pub struct Cached {
    pub source: Arc<str>,
    pub preferences: Preferences,
    pub today: time::Date,
    pub view: View,
    pub filter: usize,
    pub grouping: Option<layout::Grouping>,
}

impl Cached {
    pub fn new(source: Arc<str>, preferences: Preferences, today: time::Date) -> Self {
        let view = match typed_view::select(&source, &preferences.mappings) {
            Selection::Markdown => View::Markdown,
            Selection::Fallback(reason) => View::Fallback(reason),
            Selection::Native(typed_view::QUERY) => View::Query,
            Selection::Native(_) => match layout::parse(&source, today, preferences.tasks) {
                Ok(dashboard) => View::Tasks(Arc::new(dashboard)),
                Err(reason) => View::Fallback(reason),
            },
        };
        Self {
            source,
            preferences,
            today,
            view,
            filter: FILTER_ALL,
            grouping: None,
        }
    }

    pub fn refresh(
        &mut self,
        source: Arc<str>,
        preferences: Preferences,
        today: time::Date,
    ) -> bool {
        if self.source == source && self.preferences == preferences && self.today == today {
            return false;
        }
        // This cache belongs to one dashboard. Reparse relative dates and source
        // without discarding the user's current presentation choices.
        let filter = self.filter;
        let grouping = self.grouping;
        *self = Self::new(source, preferences, today);
        self.filter = filter;
        self.grouping = grouping;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn upcoming_keeps_scope_and_selection_across_refresh_and_date_boundary() {
        use okilum_core::tasks::{Index, Query};
        let day = time::macros::date!(2026 - 10 - 08);
        let source: Arc<str> =
            Arc::from("---\nview: tasks\n---\n## Work\n```tasks\npath includes Work\n```\n");
        let mut cache = Cached::new(source.clone(), Preferences::default(), day);
        cache.filter = FILTER_UPCOMING;
        cache.grouping = Some(layout::Grouping::Note);
        let mut index = Index::default();
        index.replace(
            "Work.md",
            concat!(
                "- [ ] Overdue 📅 2026-10-07\n",
                "- [ ] Today 📅 2026-10-08\n",
                "- [ ] Tomorrow 📅 2026-10-09\n",
                "- [x] Completed 📅 2026-10-09\n",
                "- [ ] No date\n",
            ),
        );
        index.replace("Other.md", "- [ ] Outside scope 📅 2026-10-09\n");
        let query_source = filtered_query("path includes Work", cache.filter);
        let query = Query::parse(&query_source, day);
        assert!(query.unsupported.is_empty());
        let rows = index.query(&query);
        assert_eq!(
            rows.len(),
            1,
            "positive control: future open task is visible"
        );
        assert_eq!(rows[0].line, 3);
        assert_eq!(rows[0].path, "Work.md");
        assert!(!cache.refresh(source.clone(), Preferences::default(), day));
        assert!(cache.refresh(
            Arc::from(format!("{source}\n")),
            Preferences::default(),
            day
        ));
        let mut preferences = Preferences::default();
        preferences.tasks.grouping = layout::Grouping::None;
        assert!(cache.refresh(source.clone(), preferences.clone(), day));
        assert!(cache.refresh(source, preferences, day.next_day().unwrap()));
        assert_eq!(cache.filter, FILTER_UPCOMING);
        assert_eq!(cache.grouping, Some(layout::Grouping::Note));
        let query = Query::parse(
            &filtered_query("path includes Work", cache.filter),
            cache.today,
        );
        assert!(
            index.query(&query).is_empty(),
            "tomorrow becomes today at the local date boundary"
        );
        // A westward timezone or clock correction can move local today back.
        assert!(cache.refresh(cache.source.clone(), cache.preferences.clone(), day));
        let query = Query::parse(
            &filtered_query("path includes Work", cache.filter),
            cache.today,
        );
        assert_eq!(cache.filter, FILTER_UPCOMING);
        assert_eq!(index.query(&query).len(), 1);
        index.replace("Work.md", "- [ ] Newly indexed 📅 2026-10-10\n");
        assert_eq!(
            index.query(&query).len(),
            1,
            "index refresh uses the retained filter"
        );
        assert_eq!(filtered_query("due today", FILTER_ALL), "due today");
    }

    #[test]
    fn accepted_frontmatter_and_preferences_select_views_without_stale_cache() {
        let day = time::macros::date!(2026 - 10 - 08);
        let source: Arc<str> = Arc::from(
            "---\ntype: dashboard\nview: tasks\n---\n## Today\n```tasks\nnot done\n```\n",
        );
        let mut cache = Cached::new(source.clone(), Preferences::default(), day);
        assert!(matches!(cache.view, View::Tasks(_)));
        assert!(!cache.refresh(source.clone(), Preferences::default(), day));
        assert!(cache.refresh(
            source.clone(),
            Preferences::default(),
            day.next_day().unwrap()
        ));
        assert!(cache.refresh(
            Arc::from(source.replace("view: tasks", "view: unavailable")),
            Preferences::default(),
            day
        ));
        assert!(matches!(cache.view, View::Fallback(_)));
        let mapped: Arc<str> = Arc::from(source.replace("view: tasks\n", ""));
        cache.refresh(mapped.clone(), Preferences::default(), day);
        assert!(matches!(cache.view, View::Markdown));
        let mut preferences = Preferences::default();
        preferences
            .mappings
            .insert("dashboard".into(), "tasks".into());
        cache.refresh(mapped, preferences, day);
        assert!(matches!(cache.view, View::Tasks(_)));
        cache.refresh(
            Arc::from(source.replace("not done", "unsupported query")),
            Preferences::default(),
            day,
        );
        assert!(matches!(cache.view, View::Fallback(_)));
    }

    #[test]
    fn heading_landing_uses_display_order_and_rejects_missing_or_duplicate_titles() {
        let sections = vec![(20, "Later".into()), (4, "Focus".into())];
        assert_eq!(section_target(&sections, "Focus"), Some(2));
        assert_eq!(section_target(&sections, "Later"), Some(1));
        assert_eq!(section_target(&sections, "Missing"), None);
        let duplicate = vec![(4, "Focus".into()), (20, "Focus".into())];
        assert_eq!(section_target(&duplicate, "Focus"), None);
    }
}
