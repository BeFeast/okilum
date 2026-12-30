//! Pure Tasks query, heading detection, presentation, and calendar-day helpers
//! extracted from `okilum-shell::reader_tasks` (epic #3241).
use okilum_core::tasks::{Group, Index, Query, Task};
use std::sync::Arc;

pub fn from_snapshot(snapshot: &okilum_core::vault::warm::Snapshot) -> Arc<Index> {
    let mut index = Index::default();
    for path in snapshot.source_paths() {
        if let Some(source) = snapshot.source(path) {
            index.replace(path, &source);
        }
    }
    Arc::new(index)
}

// Only attach counts to an immediately preceding, standalone heading. The
// heading itself remains a native Markdown part (links, selection and find).
pub fn preceding_heading(source: &str) -> Option<usize> {
    let trimmed = source.trim_end();
    let start = trimmed.rfind('\n').map_or(0, |i| i + 1);
    let line = &trimmed[start..];
    let atx = line.trim_start_matches(' ');
    let hashes = atx.chars().take_while(|&c| c == '#').count();
    if line.len() - atx.len() <= 3
        && (1..=6).contains(&hashes)
        && atx[hashes..].chars().next().is_none_or(char::is_whitespace)
    {
        return Some(start);
    }
    let underline = line.trim();
    if !underline.is_empty()
        && (underline.chars().all(|c| c == '=') || underline.chars().all(|c| c == '-'))
    {
        let previous = source[..start]
            .strip_suffix('\n')?
            .strip_suffix('\r')
            .unwrap_or(source[..start].strip_suffix('\n')?);
        let previous_start = previous.rfind('\n').map_or(0, |i| i + 1);
        let standalone = previous_start == 0
            || previous[..previous_start].ends_with("\n\n")
            || previous[..previous_start].ends_with("\r\n\r\n");
        if standalone && !previous[previous_start..].trim().is_empty() {
            return Some(previous_start);
        }
    }
    None
}

pub fn following_tasks(source: &str, end: usize) -> Option<String> {
    let mut lines = source
        .get(end..)?
        .lines()
        .skip_while(|line| line.trim().is_empty());
    let raw_opener = lines.next()?;
    let opener = raw_opener.trim_start_matches(' ');
    if raw_opener.len() - opener.len() > 3 {
        return None;
    }
    let marker = opener.chars().next()?;
    if !matches!(marker, '`' | '~') {
        return None;
    }
    let length = opener.chars().take_while(|&c| c == marker).count();
    if length < 3 || opener[length..].split_whitespace().next() != Some("tasks") {
        return None;
    }
    if marker == '`' && opener[length..].contains('`') {
        return None;
    }
    let mut query = Vec::new();
    for line in lines {
        let fence = line.trim_start_matches(' ');
        if line.len() - fence.len() <= 3
            && fence.trim_end().len() >= length
            && fence.trim_end().chars().all(|c| c == marker)
        {
            break;
        }
        query.push(line);
    }
    Some(query.join("\n"))
}

pub fn query_source_markdown(source: &str) -> String {
    let longest = source.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat((longest + 1).max(3));
    format!("{fence}text\n{source}\n{fence}")
}

/// «2 tasks · 1 note»: the rows shown and the distinct notes they come
/// from. The second number used to be the task total, read as notes (#1082).
pub fn count_text(rows: usize, tasks: &[Task]) -> String {
    let notes = tasks
        .iter()
        .map(|task| task.path.as_str())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    format!(
        "{} · {}",
        okilum_shell_kit::count_label::count_label(rows, "task", "tasks"),
        okilum_shell_kit::count_label::count_label(notes, "note", "notes")
    )
}

pub struct Results {
    pub search: String,
    pub case_sensitive: bool,
    pub index: Arc<Index>,
    pub today: time::Date,
    pub query: String,
    pub tasks: Vec<Task>,
    pub rows: Vec<Vec<usize>>,
    pub unsupported: Vec<String>,
    pub groups: Vec<Group>,
    pub explicit_groups: bool,
    pub grouping: okilum_core::typed_view::layout::Grouping,
    pub expanded: std::collections::BTreeSet<(String, usize)>,
    pub shown: usize,
}

impl Results {
    pub fn refresh(&mut self, index: Arc<Index>, now: time::Date, source: &str) {
        self.refresh_grouped(index, now, source, Default::default());
    }

    pub fn refresh_grouped(
        &mut self,
        index: Arc<Index>,
        now: time::Date,
        source: &str,
        grouping: okilum_core::typed_view::layout::Grouping,
    ) {
        self.refresh_filtered(index, now, source, grouping, "", false);
    }

    pub fn refresh_filtered(
        &mut self,
        index: Arc<Index>,
        now: time::Date,
        source: &str,
        grouping: okilum_core::typed_view::layout::Grouping,
        search: &str,
        case_sensitive: bool,
    ) {
        use okilum_core::typed_view::layout::Grouping;
        let search = search.trim();
        if !Arc::ptr_eq(&self.index, &index)
            || self.today != now
            || self.query != source
            || self.grouping != grouping
            || self.search != search
            || self.case_sensitive != case_sensitive
        {
            let query = Query::parse(source, now);
            self.tasks = index.query(&query);
            self.tasks.retain(|task| !task_label(task).is_empty());

            if !search.is_empty() {
                let needle = if case_sensitive {
                    search.to_owned()
                } else {
                    search.to_lowercase()
                };
                self.tasks.retain(|task| {
                    let text = format!("{} {}", task_label(task), source_label(task));
                    if case_sensitive {
                        text.contains(&needle)
                    } else {
                        text.to_lowercase().contains(&needle)
                    }
                });
            }
            self.search = search.to_owned();
            self.case_sensitive = case_sensitive;
            self.explicit_groups = grouping == Grouping::Note
                || (grouping == Grouping::Query && !query.groups.is_empty());
            self.groups = if query.groups.is_empty() {
                vec![Group::Filename]
            } else {
                query.groups
            };
            match grouping {
                Grouping::Note => self.groups = vec![Group::Filename],
                Grouping::None => self.groups.clear(),
                Grouping::Query => {}
            }
            self.grouping = grouping;
            // Stable grouping preserves the query ordering inside each group.
            self.tasks.sort_by_key(|task| group_key(task, &self.groups));
            self.rows = carried_rows(&self.tasks, &self.groups, self.explicit_groups);
            self.unsupported = query.unsupported;
            self.index = index;
            self.today = now;
            if self.query != source {
                self.shown = 20;
                self.expanded.clear();
            }
            self.query = source.to_owned();
        }
    }
}

// Include source identity in filename groups: equal stems never merge unrelated notes.
pub fn group_key(task: &Task, groups: &[Group]) -> Vec<String> {
    groups
        .iter()
        .map(|g| match g {
            Group::Filename => format!("{}\0{}", g.label(task), task.path),
            Group::Priority => task.priority.to_string(),
            _ => g.label(task),
        })
        .collect()
}

// Collapse exact carried copies, never different schedules/statuses or two tasks
// in the same note. Expansion retains every source action and its own identity.
pub fn carried_rows(tasks: &[Task], groups: &[Group], explicit: bool) -> Vec<Vec<usize>> {
    let mut keys = std::collections::BTreeMap::new();
    let mut rows: Vec<Vec<usize>> = Vec::new();
    for (ix, task) in tasks.iter().enumerate() {
        let key = (
            task.text.split_whitespace().collect::<Vec<_>>().join(" "),
            task.checked,
            task.due,
            task.scheduled,
            task.start,
            task.done,
            task.priority,
            if explicit {
                group_key(task, groups)
            } else {
                Vec::new()
            },
        );
        let candidates: &mut Vec<usize> = keys.entry(key).or_default();
        if let Some(row) = candidates
            .iter()
            .copied()
            .find(|&r| rows[r].iter().all(|&t| tasks[t].path != task.path))
        {
            rows[row].push(ix);
        } else {
            candidates.push(rows.len());
            rows.push(vec![ix]);
        }
    }
    rows
}

pub fn task_label(task: &Task) -> String {
    let mut text = task
        .display
        .clone()
        .unwrap_or_else(|| okilum_core::render::strip_inline_markdown(&task.text));
    static DATES: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let dates = DATES.get_or_init(|| {
        regex::Regex::new(r"[📅⏳🛫✅]\u{fe0f}?\s*([0-9]{4}-[0-9]{2}-[0-9]{2})").unwrap()
    });
    text = dates
        .replace_all(&text, |capture: &regex::Captures<'_>| {
            if time::Date::parse(
                &capture[1],
                &time::macros::format_description!("[year]-[month]-[day]"),
            )
            .is_ok()
            {
                String::new()
            } else {
                capture[0].to_owned()
            }
        })
        .into_owned();
    for marker in ['🔺', '⏫', '🔼', '🔽', '⏬'] {
        text = text.replace(marker, "");
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn source_label(task: &Task) -> String {
    let stem = Group::Filename.label(task);
    time::Date::parse(
        &stem,
        &time::macros::format_description!("[year]-[month]-[day]"),
    )
    .ok()
    .and_then(|date| {
        date.format(&time::macros::format_description!(
            "[weekday repr:short] [day padding:none] [month repr:short] [year]"
        ))
        .ok()
    })
    .unwrap_or(stem)
}

pub fn group_label(group: Group, task: &Task) -> String {
    if group == Group::Filename {
        source_label(task)
    } else {
        group.label(task)
    }
}

/// A timezone change can move today's boundary before a previously scheduled
/// midnight timer fires. Sample the local clock at a bounded interval, but only
/// invalidate the window when its calendar date or UTC offset changes.
pub const CALENDAR_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalendarDay {
    pub date: time::Date,
    pub utc_offset: i32,
}

impl CalendarDay {
    pub fn at(now: chrono::DateTime<chrono::FixedOffset>) -> Self {
        use chrono::Datelike;
        Self {
            date: time::Date::from_calendar_date(
                now.year(),
                (now.month() as u8).try_into().unwrap(),
                now.day() as u8,
            )
            .unwrap(),
            utc_offset: now.offset().local_minus_utc(),
        }
    }

    pub fn now() -> Self {
        Self::at(chrono::Local::now().fixed_offset())
    }

    pub fn update(&mut self, current: Self) -> bool {
        if *self == current {
            return false;
        }
        *self = current;
        true
    }
}

pub fn today() -> time::Date {
    CalendarDay::now().date
}

/// The task toggle for the line holding `caret`: a bullet or ordered task,
/// possibly indented or quoted (#1051). The same edit as a click on its box.
pub fn caret_task_toggle(
    source: &str,
    caret: usize,
) -> Option<(std::ops::Range<usize>, &'static str)> {
    let caret = caret.min(source.len());
    let start = source.get(..caret)?.rfind('\n').map_or(0, |at| at + 1);
    let end = source[start..]
        .find('\n')
        .map_or(source.len(), |at| start + at);
    let line = &source[start..end];
    let mut at = 0;
    let bytes = line.as_bytes();
    // Indentation and quote markers.
    while at < bytes.len() && matches!(bytes[at], b' ' | b'\t' | b'>') {
        at += 1;
    }
    let marker = at;
    let digits = bytes[at..]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    at += match bytes.get(at) {
        Some(b'-' | b'+' | b'*') => 1,
        Some(b'0'..=b'9') if matches!(bytes.get(at + digits), Some(b'.' | b')')) => digits + 1,
        _ => return None,
    };
    let gap = bytes[at..]
        .iter()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count();
    if gap == 0 || bytes.get(at + gap) != Some(&b'[') {
        return None;
    }
    task_toggle(source, start + marker..start + at + gap + 3)
}

/// The edit that toggles the task checkbox whose marker (`- [ ]`) is at
/// `marker`: the byte between the brackets becomes `x` or a space.
pub fn task_toggle(
    source: &str,
    marker: std::ops::Range<usize>,
) -> Option<(std::ops::Range<usize>, &'static str)> {
    let text = source.get(marker.clone())?;
    let open = text.find('[')?;
    let at = marker.start + open + 1;
    if source.as_bytes().get(at + 1) != Some(&b']') {
        return None;
    }
    match source.as_bytes()[at] {
        b' ' => Some((at..at + 1, "x")),
        b'x' | b'X' => Some((at..at + 1, " ")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn calendar_refresh_detects_date_timezone_and_dst_without_idle_invalidations() {
        fn at(value: &str) -> CalendarDay {
            CalendarDay::at(chrono::DateTime::parse_from_rfc3339(value).unwrap())
        }
        let mut clock = at("2026-10-08T23:59:59+03:00");
        assert!(!clock.update(at("2026-10-08T23:59:59+03:00")));
        assert!(clock.update(at("2026-10-09T00:00:00+03:00")));
        assert_eq!(clock.date, time::macros::date!(2026 - 10 - 09));
        // Same instant, westward timezone change: local today moves backwards.
        assert!(clock.update(at("2026-10-08T16:00:00-05:00")));
        assert_eq!(clock.date, time::macros::date!(2026 - 10 - 08));
        assert!(!clock.update(at("2026-10-08T18:30:00-05:00")));
        // DST changes offset even when the calendar date does not change.
        let mut dst = at("2026-11-01T01:59:59-04:00");
        assert!(dst.update(at("2026-11-01T01:00:00-05:00")));
        assert!(!dst.update(at("2026-11-01T01:30:00-05:00")));
        assert!(CALENDAR_CHECK_INTERVAL <= std::time::Duration::from_secs(60));
    }

    #[test]
    fn count_badge_counts_distinct_notes_not_tasks() {
        // #1082: two tasks in one note read «2 tasks · 1 note».
        let one = okilum_core::tasks::parse("Reminders.md", "- [ ] Call Dana\n- [ ] Pay rent\n");
        assert_eq!(one.len(), 2, "positive control: both tasks parsed");
        assert_eq!(count_text(2, &one), "2 tasks · 1 note");
        let mut two = one.clone();
        two.extend(okilum_core::tasks::parse("Work.md", "- [ ] Ship\n"));
        assert_eq!(count_text(3, &two), "3 tasks · 2 notes");
        // Equal file names in different folders are different notes.
        let mut same_stem = okilum_core::tasks::parse("a/Plan.md", "- [ ] One\n");
        same_stem.extend(okilum_core::tasks::parse("b/Plan.md", "- [ ] Two\n"));
        assert_eq!(count_text(2, &same_stem), "2 tasks · 2 notes");
        assert_eq!(count_text(1, &same_stem[..1]), "1 task · 1 note");
    }

    #[test]
    fn presentation_preserves_source_and_groups_without_merging_equal_stems() {
        let task =
            okilum_core::tasks::parse("a/Work.md", "- [ ] **Ship** 🔼 📅 2026-10-06 ⏳ 2026-10-05")
                .remove(0);
        assert_eq!(task_label(&task), "Ship");
        assert!(task.text.contains("📅"));
        assert_eq!(Group::Filename.label(&task), "Work");
        let mut other = task.clone();
        other.path = "b/Work.md".into();
        assert_ne!(
            group_key(&task, &[Group::Filename]),
            group_key(&other, &[Group::Filename])
        );
        assert_eq!(
            carried_rows(&[task.clone(), other.clone()], &[Group::Filename], false),
            vec![vec![0, 1]]
        );
        assert_eq!(
            carried_rows(&[task.clone(), other.clone()], &[Group::Filename], true),
            vec![vec![0], vec![1]]
        );
        other.due = None;
        assert_eq!(
            carried_rows(&[task.clone(), other], &[Group::Filename], false).len(),
            2
        );
        assert_eq!(
            carried_rows(&[task.clone(), task], &[Group::Filename], false).len(),
            2
        );
        let query = Query::parse("not done\ngroup by due\ngroup by filename", today());
        assert!(query.unsupported.is_empty());
        assert_eq!(query.groups, vec![Group::Due, Group::Filename]);
        assert!(!Query::parse("group by unknown", today())
            .unsupported
            .is_empty());
    }

    #[test]
    fn polish_source_labels_empty_tasks_and_fences() {
        let tasks = okilum_core::tasks::parse(
            "Daily/2025-10-27.md",
            "- [ ] Ship\n- [ ] \n- [ ] 🔼 📅2026-10-06",
        );
        assert_eq!(source_label(&tasks[0]), "Mon 27 Oct 2025");
        assert_eq!(
            tasks.iter().filter(|t| !task_label(t).is_empty()).count(),
            1
        );
        assert_eq!(
            following_tasks("## Open\n\n~~~tasks\nnot done\n~~~\n", 7).as_deref(),
            Some("not done")
        );
        assert_eq!(
            following_tasks("## Open\n\n    ```tasks\nnot done\n    ```", 7),
            None
        );
        assert_eq!(preceding_heading("Paragraph\n\n---\n\n"), None);
        assert_eq!(preceding_heading("Open\n====\n"), Some(0));
        assert_eq!(
            query_source_markdown("x\n```\ny"),
            "````text\nx\n```\ny\n````"
        );
    }

    #[test]
    fn index_refresh_keeps_expanded_pagination() {
        let mut results = Results {
            search: String::new(),
            case_sensitive: false,
            index: Arc::default(),
            today: today(),
            query: "not done".into(),
            tasks: Vec::new(),
            rows: Vec::new(),
            unsupported: Vec::new(),
            groups: vec![Group::Filename],
            explicit_groups: false,
            grouping: Default::default(),
            expanded: Default::default(),
            shown: 150,
        };
        results.expanded.insert(("old.md".into(), 1));
        let mut index = Index::default();
        index.replace("new.md", "- [ ] New task\n- [ ] ");
        index.replace("copy.md", "- [ ] New task");
        results.refresh(Arc::new(index), today(), "not done");
        assert_eq!(results.tasks.len(), 2);
        assert_eq!(
            results.rows.len(),
            1,
            "counts distinguish tasks from nonempty occurrences"
        );
        assert_eq!(results.shown, 150);
        assert!(results.expanded.contains(&("old.md".into(), 1)));
        results.refresh_grouped(
            results.index.clone(),
            today(),
            "not done\ngroup by filename",
            okilum_core::typed_view::layout::Grouping::Note,
        );
        assert!(results.explicit_groups);
        assert_eq!(results.rows.len(), 2);
        results.refresh_grouped(
            results.index.clone(),
            today(),
            "not done\ngroup by filename",
            okilum_core::typed_view::layout::Grouping::None,
        );
        assert!(!results.explicit_groups);
        assert!(results.groups.is_empty());
        assert_eq!(
            results.rows.len(),
            1,
            "ungrouped carried copies collapse again"
        );
        results.refresh(results.index.clone(), today(), "done");
        assert_eq!(results.shown, 20);
        assert!(results.expanded.is_empty());
    }

    #[test]
    fn task_toggle_flips_only_the_box_byte() {
        let source = "- [ ] open\n* [x] done\n+\t[X] tab\n- [y] odd\n";
        assert_eq!(super::task_toggle(source, 0..5), Some((3..4, "x")));
        assert_eq!(super::task_toggle(source, 11..16), Some((14..15, " ")));
        assert_eq!(super::task_toggle(source, 22..27), Some((25..26, " ")));
        assert_eq!(super::task_toggle(source, 32..37), None, "not a task box");
        assert_eq!(super::task_toggle(source, 0..99), None, "stale range");
    }

    #[test]
    fn caret_task_toggle_finds_the_box_on_the_caret_line() {
        let source = "# Plan\n- [ ] one\n  1. [x] two\n> 3) [ ] quoted\nplain line\n- [ ]tight\n";
        let at = |needle: &str| source.find(needle).unwrap();
        // Anywhere on the line, including inside the task text.
        assert_eq!(
            super::caret_task_toggle(source, at("one") + 2),
            Some((10..11, "x"))
        );
        assert_eq!(
            super::caret_task_toggle(source, at("- [ ] one")),
            Some((10..11, "x"))
        );
        // Ordered and indented, and inside a quote.
        let two = at("[x] two") + 1;
        assert_eq!(
            super::caret_task_toggle(source, at("two")),
            Some((two..two + 1, " "))
        );
        let quoted = at("[ ] quoted") + 1;
        assert_eq!(
            super::caret_task_toggle(source, at("quoted")),
            Some((quoted..quoted + 1, "x"))
        );
        // Positive controls: not a task line.
        assert_eq!(super::caret_task_toggle(source, at("plain")), None);
        assert_eq!(super::caret_task_toggle(source, at("# Plan")), None);
        assert_eq!(
            super::caret_task_toggle(source, source.len()),
            None,
            "end of text"
        );
    }
}
