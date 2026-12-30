//! What one project's Пульт shows from the fold (#3578): which projects belong
//! to a vault folder, the topic rows of «Waiting for you», «Done today» and
//! «Topics», and the ordered entries of the topic column. Pure functions over
//! [`Fold`], so render code does no IO and the rules are unit tested.
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use chrono::{DateTime, FixedOffset, NaiveDate};

use super::{Fold, FoldedItem, Item, Kind, Reply, Rollup, RollupProject, Status, TopicFold};

/// Host of `okilum://control-plane?v=1&topic=<topic id>` (the link the overseer
/// writes into every item's `links` as «тема в Пульте»).
pub const LINK_HOST: &str = "control-plane";

/// The project keys a vault folder's Пульт shows: the folder's own name and
/// every `project` written into its own `ops/items/` logs (the overseer can key
/// a folder by another slug, e.g. `state/dev/scribe-service` holds `scribe`).
/// The vault root (`folder` empty) shows every project.
pub fn folder_projects(fold: &Fold, folder: &Path) -> Option<BTreeSet<String>> {
    if folder.as_os_str().is_empty() {
        return None;
    }
    let own_logs = format!("{}/ops/items/", crate::vault::note_path(folder));
    let mut keys: BTreeSet<String> = folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .into_iter()
        .collect();
    keys.extend(
        fold.items()
            .filter(|item| item.path.starts_with(&own_logs))
            .map(|item| item.item.project.clone()),
    );
    Some(keys)
}

/// Keeps the projects of `folder` (see [`folder_projects`]).
pub fn retain_folder(fold: &mut Fold, folder: &Path) {
    if let Some(keys) = folder_projects(fold, folder) {
        fold.projects
            .retain(|project| keys.contains(&project.project));
    }
}

pub fn topics(fold: &Fold) -> impl Iterator<Item = &TopicFold> {
    fold.projects
        .iter()
        .flat_map(|project| project.topics.iter())
}

pub fn topic<'a>(fold: &'a Fold, id: &str) -> Option<&'a TopicFold> {
    topics(fold).find(|topic| topic.id == id)
}

pub fn topic_title(topic: &TopicFold) -> &str {
    topic.title.as_deref().unwrap_or(&topic.id)
}

/// Struck through in the topic column: replaced by a correction or marked
/// superseded by the overseer.
pub fn is_superseded(item: &FoldedItem) -> bool {
    item.item.status == Status::Superseded || !item.superseded_by.is_empty()
}

/// Needs Oleg: open and either blocking or a question, decision or incident.
pub fn overview_visible(item: &FoldedItem) -> bool {
    !is_superseded(item) && !matches!(item.item.status, Status::Resolved | Status::Withdrawn)
}

pub fn is_waiting(item: &FoldedItem) -> bool {
    item.item.status == Status::Open
        && overview_visible(item)
        && (item.item.blocking || !matches!(item.item.kind, Kind::Result))
}

/// Whether the item carries a concrete reply channel (a T3 thread or pending request).
pub fn has_reply_target(item: &Item) -> bool {
    match item.reply.as_ref() {
        Some(Reply::T3Thread { env, thread_id }) => {
            !env.trim().is_empty() && !thread_id.trim().is_empty()
        }
        Some(Reply::T3PendingRequest {
            env,
            thread_id,
            request_id,
            question_ids,
        }) => {
            !env.trim().is_empty()
                && !thread_id.trim().is_empty()
                && !request_id.trim().is_empty()
                && !question_ids.is_empty()
        }
        Some(Reply::None) | None => false,
    }
}

/// Non-actionable agent-to-assistant status confirmations (e.g. «Ответ Ассистенту:
/// ... решение Олега записано.») that must not clutter «Нужно от меня».
pub fn is_status_notice(item: &Item) -> bool {
    let lower = item.title.trim().to_lowercase();
    lower.starts_with("ответ ассистенту:")
        || lower.starts_with("overseer → ассистент:")
        || lower.starts_with("overseer -> ассистент:")
        || lower.starts_with("ассистенту:")
        || lower.contains("решение олега записано")
        || (!item.blocking
            && (lower.contains("ответ записан") || lower.contains("состояние записано")))
}

/// Concrete item that actually requires Oleg's action or decision in «Нужно от меня».
pub fn is_actionable_for_user(item: &FoldedItem) -> bool {
    if !is_waiting(item) || is_status_notice(&item.item) {
        return false;
    }
    if item.item.blocking {
        return true;
    }
    if !item.item.options.is_empty() {
        return matches!(item.item.kind, Kind::Question | Kind::Decision);
    }
    match item.item.kind {
        Kind::Decision => has_reply_target(&item.item),
        // A non-blocking question without options is a question only when it
        // asks one: a declarative acknowledgement or status update filed as
        // `question` stays in «Topics» / «В работе», not in «Нужно решение».
        Kind::Question => has_reply_target(&item.item) && asks_question(&item.item),
        Kind::Result | Kind::Incident => false,
    }
}

/// Whether the item's title or body contains a question mark.
pub fn asks_question(item: &Item) -> bool {
    [&item.title, &item.body_md]
        .iter()
        .any(|text| text.contains(['?', '？']))
}

/// Strips noisy machine routing prefixes from an item title for card display.
pub fn clean_display_title(title: &str) -> &str {
    let trimmed = title.trim();
    for prefix in ["OVERSEER: blocked-oleg ", "OVERSEER: "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let rest = rest.trim();
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    trimmed
}

/// Whether `url` is an internal bounce link (`okilum://control-plane` or `t3-thread://`)
/// that should stay collapsed inside «Подробности» by default.
pub fn is_bounce_link(url: &str) -> bool {
    parse_topic_link(url).is_some() || url.starts_with("t3-thread://")
}

pub fn parse_at(at: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(at).ok()
}

/// How far back the Grove Пульт's first screen looks (#3582, Oleg 18.12: «две
/// трети экрана занимают сообщения недельной давности»). Older open items stay
/// one click away behind a counted line; nothing is resolved or hidden for good.
pub const FRESH_HOURS: i64 = 48;

/// Whether `at` (RFC 3339) lies within [`FRESH_HOURS`] of `now`. A future or
/// unparseable time counts as fresh, so a bad clock never hides an item.
pub fn is_fresh(at: &str, now: DateTime<FixedOffset>) -> bool {
    parse_at(at).is_none_or(|at| now.signed_duration_since(at).num_hours() < FRESH_HOURS)
}

/// The Russian short age of `at` for a one-line row: «5 мин», «3 ч», «6 дн».
pub fn short_age(at: &str, now: DateTime<FixedOffset>) -> Option<String> {
    let minutes = now.signed_duration_since(parse_at(at)?).num_minutes();
    Some(match minutes {
        ..=0 => "сейчас".to_owned(),
        1..=59 => format!("{minutes} мин"),
        60..=1439 => format!("{} ч", minutes / 60),
        _ => format!("{} дн", minutes / 1440),
    })
}

/// Rows of «Нужно от меня» that say the same thing: the overseer files one
/// blocker again in another topic. The key is the project and the display
/// title, case- and space-insensitive.
pub fn duplicate_key(item: &Item) -> (String, String) {
    let title = clean_display_title(&item.title)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    (item.project.clone(), title)
}

/// A topic row of «Waiting for you»: blocking topics first, then the oldest
/// waiting item first.
pub struct WaitingTopic<'a> {
    pub topic: &'a TopicFold,
    pub waiting: usize,
    pub blocking: usize,
    /// The newest waiting item, shown under the topic title.
    pub latest: &'a FoldedItem,
}

pub fn waiting_topics(fold: &Fold) -> Vec<WaitingTopic<'_>> {
    waiting_topics_matching(fold, is_waiting)
}

/// Actionable topic rows for Grove's «Нужно от меня» card: only concrete items
/// that require Oleg's action or decision, excluding status notices and
/// non-actionable open items.
pub fn actionable_waiting_topics(fold: &Fold) -> Vec<WaitingTopic<'_>> {
    waiting_topics_matching(fold, is_actionable_for_user)
}

fn waiting_topics_matching<'a>(
    fold: &'a Fold,
    predicate: impl Fn(&FoldedItem) -> bool,
) -> Vec<WaitingTopic<'a>> {
    let mut rows: Vec<_> = topics(fold)
        .filter_map(|topic| {
            let waiting: Vec<_> = topic.items.iter().filter(|item| predicate(item)).collect();
            let latest = *waiting.last()?;
            let oldest = waiting.first().and_then(|item| parse_at(&item.item.at));
            Some((
                oldest,
                WaitingTopic {
                    topic,
                    waiting: waiting.len(),
                    blocking: waiting.iter().filter(|item| item.item.blocking).count(),
                    latest,
                },
            ))
        })
        .collect();
    rows.sort_by(|(a_at, a), (b_at, b)| {
        (b.blocking > 0)
            .cmp(&(a.blocking > 0))
            .then_with(|| a_at.cmp(b_at))
            .then_with(|| a.topic.id.cmp(&b.topic.id))
    });
    rows.into_iter().map(|(_, row)| row).collect()
}

/// An open non-blocking / in-progress topic that stays visible in «В работе»
/// even after its T3 session has ended, until resolved or closed.
pub struct InProgressTopic<'a> {
    pub topic: &'a TopicFold,
    pub open: usize,
    pub latest: &'a FoldedItem,
}

pub fn in_progress_topics(fold: &Fold) -> Vec<InProgressTopic<'_>> {
    let mut rows: Vec<_> = topics(fold)
        .filter_map(|topic| {
            if topic.items.iter().any(is_actionable_for_user) {
                return None;
            }
            let open: Vec<_> = topic
                .items
                .iter()
                .filter(|item| {
                    item.item.status == Status::Open
                        && overview_visible(item)
                        && !matches!(item.item.kind, Kind::Result)
                        && !is_status_notice(&item.item)
                })
                .collect();
            let latest = *open.last()?;
            Some(InProgressTopic {
                topic,
                open: open.len(),
                latest,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        parse_at(&b.latest.item.at)
            .cmp(&parse_at(&a.latest.item.at))
            .then_with(|| a.topic.id.cmp(&b.topic.id))
    });
    rows
}

/// A topic row of «Done today»: results written on `today` (local date of
/// `at` in `offset`), newest topic first. Superseded and withdrawn results
/// are left out; the correction counts instead. A `resolved` result is listed:
/// the overseer writes outcomes already resolved (#4147).
pub struct DoneTopic<'a> {
    pub topic: &'a TopicFold,
    pub results: usize,
    pub latest: &'a FoldedItem,
    /// Questions and decisions closed today without an answer
    /// ([`is_closed_unanswered`]), newest last.
    pub unanswered: Vec<&'a FoldedItem>,
}

/// A question or decision written `resolved` with no recorded answer (#4147):
/// the writer's status and kind disagree, since both kinds wait for Oleg's
/// answer. The status is kept as written (nothing is reopened), and the item
/// is listed in «Done today» with a visible marker instead of disappearing.
pub fn is_closed_unanswered(item: &FoldedItem) -> bool {
    matches!(item.item.kind, Kind::Question | Kind::Decision)
        && item.item.status == Status::Resolved
        && item.item.answer.is_none()
        && !is_superseded(item)
}

/// «Done today» for a project Пульт and the Grove overview alike, as the
/// design note says: superseded and withdrawn results are left out.
pub fn done_today<'a, Tz: chrono::TimeZone>(
    fold: &'a Fold,
    today: NaiveDate,
    tz: &Tz,
) -> Vec<DoneTopic<'a>> {
    let on_today = |item: &FoldedItem| {
        parse_at(&item.item.at).is_some_and(|at| at.with_timezone(tz).date_naive() == today)
    };
    let mut rows: Vec<_> = topics(fold)
        .filter_map(|topic| {
            let listed: Vec<_> = topic
                .items
                .iter()
                .filter(|item| on_today(item))
                .filter(|item| {
                    (item.item.kind == Kind::Result
                        && !is_superseded(item)
                        && item.item.status != Status::Withdrawn)
                        || is_closed_unanswered(item)
                })
                .collect();
            let latest = *listed.last()?;
            Some(DoneTopic {
                topic,
                results: listed
                    .iter()
                    .filter(|item| item.item.kind == Kind::Result)
                    .count(),
                latest,
                unanswered: listed
                    .into_iter()
                    .filter(|item| is_closed_unanswered(item))
                    .collect(),
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        parse_at(&b.latest.item.at)
            .cmp(&parse_at(&a.latest.item.at))
            .then_with(|| a.topic.id.cmp(&b.topic.id))
    });
    rows
}

/// One line for the Пульт when item log lines cannot be read (#4146): how
/// many, and where the first is. The healthy items are shown as usual; only
/// the items such a line may belong to hold their answers.
pub fn unreadable_summary(fold: &Fold) -> Option<String> {
    let first = fold.problems.first()?;
    Some(format!(
        "Журнал Пульта: не прочитано записей — {}. Первая: {}{}: {}",
        fold.problems.len(),
        first.path,
        first
            .line
            .map(|line| format!(":{line}"))
            .unwrap_or_default(),
        first.message
    ))
}

/// Every topic, last activity first (the «Topics» card).
pub fn recent_topics(fold: &Fold) -> Vec<&TopicFold> {
    let mut rows: Vec<_> = topics(fold).collect();
    rows.sort_by(|a, b| {
        parse_at(&b.last_at)
            .cmp(&parse_at(&a.last_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    rows
}

/// Whether `at` (RFC 3339) falls on `today` (or later) in `tz`. An
/// unparseable time counts as today, so a bad clock never hides an item.
pub fn is_on_day<Tz: chrono::TimeZone>(at: &str, today: NaiveDate, tz: &Tz) -> bool {
    parse_at(at).is_none_or(|at| at.with_timezone(tz).date_naive() >= today)
}

/// Still current on a project Пульт (#3582): an open item nobody corrected.
pub fn is_open_current(item: &FoldedItem) -> bool {
    item.item.status == Status::Open && !is_superseded(item)
}

/// What a project Пульт shows first and what it folds into «Earlier»
/// (#3582, Oleg 18.12: old messages took two thirds of the screen). Current:
/// open, uncorrected items of any age, and anything written today. Earlier:
/// everything resolved, answered, superseded or withdrawn before today, and
/// every superseded item. Nothing is dropped; «Earlier» is one click away.
pub struct Split<T> {
    pub current: Vec<T>,
    pub earlier: Vec<T>,
}

/// The «Topics» card: topics with an open item or activity today first, last
/// activity first; every other topic under «Earlier».
pub fn split_topics<'a, Tz: chrono::TimeZone>(
    fold: &'a Fold,
    today: NaiveDate,
    tz: &Tz,
) -> Split<&'a TopicFold> {
    let (current, earlier) = recent_topics(fold).into_iter().partition(|topic| {
        topic.items.iter().any(is_open_current) || is_on_day(&topic.last_at, today, tz)
    });
    Split { current, earlier }
}

/// The topic column: open blocking items, then the other open items, then
/// today's settled items, each newest first; older history under «Earlier»,
/// oldest first as before. A correction stays under the item it corrects;
/// in the current part the corrections run newest first, so the live end of
/// a long chain is not pushed down. A topic with nothing current shows its
/// whole history in order.
pub fn split_entries<'a, Tz: chrono::TimeZone>(
    entries: Vec<Entry<'a>>,
    today: NaiveDate,
    tz: &Tz,
) -> Split<Entry<'a>> {
    let current_item = |item: &FoldedItem| {
        is_open_current(item) || (!is_superseded(item) && is_on_day(&item.item.at, today, tz))
    };
    let (mut current, earlier): (Vec<_>, Vec<_>) = entries.into_iter().partition(|entry| {
        // A live correction filed in another topic is current there, not
        // here: a settled topic keeps its history in order.
        current_item(entry.item)
            || entry
                .corrections
                .iter()
                .any(|correction| correction.other_topic.is_none() && current_item(correction.item))
    });
    // Rank by the entry's newest visible state: an open correction counts
    // as open.
    let rank = |entry: &Entry<'_>| {
        let items: Vec<&FoldedItem> = std::iter::once(entry.item)
            .chain(
                entry
                    .corrections
                    .iter()
                    .filter(|correction| correction.other_topic.is_none())
                    .map(|correction| correction.item),
            )
            .collect();
        let open: Vec<_> = items.iter().filter(|item| is_open_current(item)).collect();
        let blocking = open.iter().any(|item| item.item.blocking);
        let newest = items
            .iter()
            .filter_map(|item| parse_at(&item.item.at))
            .max();
        (!blocking, open.is_empty(), std::cmp::Reverse(newest))
    };
    if current.is_empty() {
        // A settled topic opened on purpose keeps its whole history in order.
        return Split {
            current: earlier,
            earlier: Vec::new(),
        };
    }
    current.sort_by_key(|entry| rank(entry));
    // The overseer chains a day of one topic through `supersedes`, so the
    // live item is the newest correction: show it right under the head.
    for entry in &mut current {
        entry.corrections.reverse();
    }
    Split { current, earlier }
}

/// Project rows of the rollup: projects with open items, most urgent first,
/// and the idle (zero-count) projects, by title, shown under them.
pub struct RollupRows<'a> {
    pub active: Vec<(&'a str, &'a RollupProject)>,
    pub idle: Vec<(&'a str, &'a RollupProject)>,
}

pub fn rollup_projects(rollup: &Rollup) -> RollupRows<'_> {
    let mut rows = Vec::new();
    let mut idle = Vec::new();
    for (slug, project) in &rollup.projects {
        if project.open == 0 && project.blocking == 0 {
            idle.push((slug.as_str(), project));
            continue;
        }
        // v1 gives the last activity, so for a blocking project use the oldest
        // known activity among blocking topics, then fall back to the project.
        let activity = project
            .topics
            .values()
            .filter(|topic| topic.blocking > 0)
            .filter_map(|topic| topic.last_at.as_deref().and_then(parse_at))
            .min()
            .or_else(|| project.last_at.as_deref().and_then(parse_at));
        rows.push((
            (
                project.blocking == 0,
                activity.is_none(),
                activity,
                slug.as_str(),
            ),
            project,
        ));
    }
    rows.sort_by_key(|(key, _)| *key);
    idle.sort_by_cached_key(|(slug, project)| project.display_title(slug).to_lowercase());
    RollupRows {
        active: rows
            .into_iter()
            .map(|((_, _, _, slug), project)| (slug, project))
            .collect(),
        idle,
    }
}

/// One block of the topic column: an item, the corrections shown under it
/// (transitively, oldest first), and for a repeated question the earlier
/// answered item with the same `dedupe_key`.
pub struct Entry<'a> {
    pub item: &'a FoldedItem,
    pub corrections: Vec<Correction<'a>>,
    pub earlier_answer: Option<&'a FoldedItem>,
    /// Set when this item corrects an item of another topic.
    pub corrects_elsewhere: Option<&'a FoldedItem>,
}

pub struct Correction<'a> {
    pub item: &'a FoldedItem,
    /// The topic title when the correction lives in another topic.
    pub other_topic: Option<&'a TopicFold>,
}

/// The topic's items in order (oldest first). A correction of an item in the
/// same topic is shown under that item instead of at its own place.
pub fn topic_entries<'a>(fold: &'a Fold, topic_id: &str) -> Vec<Entry<'a>> {
    let Some(topic) = topic(fold, topic_id) else {
        return Vec::new();
    };
    let mut by_id: HashMap<&str, (&TopicFold, &FoldedItem)> = HashMap::new();
    for topic in topics(fold) {
        for item in &topic.items {
            by_id.insert(item.item.id.as_str(), (topic, item));
        }
    }
    let same_topic = |id: &str| by_id.get(id).is_some_and(|(t, _)| t.id == topic.id);
    topic
        .items
        .iter()
        .filter(|item| !item.item.supersedes.as_deref().is_some_and(&same_topic))
        .map(|item| {
            let mut corrections = Vec::new();
            let mut queue: Vec<&str> = item.superseded_by.iter().map(String::as_str).collect();
            let mut seen = BTreeSet::new();
            while let Some(id) = queue.pop() {
                if !seen.insert(id) {
                    continue;
                }
                if let Some((owner, correction)) = by_id.get(id) {
                    corrections.push(Correction {
                        item: correction,
                        other_topic: (owner.id != topic.id).then_some(*owner),
                    });
                    queue.extend(correction.superseded_by.iter().map(String::as_str));
                }
            }
            corrections.sort_by(|a, b| {
                parse_at(&a.item.item.at)
                    .cmp(&parse_at(&b.item.item.at))
                    .then_with(|| a.item.item.id.cmp(&b.item.item.id))
            });
            let corrects_elsewhere = item
                .item
                .supersedes
                .as_deref()
                .and_then(|target| by_id.get(target))
                .map(|(_, target)| *target);
            Entry {
                item,
                corrections,
                earlier_answer: earlier_answer(fold, item),
                corrects_elsewhere,
            }
        })
        .collect()
}

/// The latest answered item with the same `dedupe_key` written before this
/// one (a repeated question).
pub fn earlier_answer<'a>(fold: &'a Fold, item: &FoldedItem) -> Option<&'a FoldedItem> {
    let key = item.item.dedupe_key.as_deref()?;
    let at = parse_at(&item.item.at)?;
    fold.items()
        .filter(|other| {
            other.item.id != item.item.id
                && other.item.dedupe_key.as_deref() == Some(key)
                && other.item.answer.is_some()
                && parse_at(&other.item.at).is_some_and(|other_at| other_at < at)
        })
        .max_by_key(|other| parse_at(&other.item.at))
}

/// Host of `okilum://dashboard`: the vault's Пульт (#3582).
pub const DASHBOARD_LINK_HOST: &str = "dashboard";

/// `okilum://dashboard` (any path, query or trailing slash): open the Пульт.
pub fn is_dashboard_link(link: &str) -> bool {
    url::Url::parse(link).is_ok_and(|url| {
        url.scheme().eq_ignore_ascii_case("okilum")
            && url
                .host_str()
                .is_some_and(|host| host.eq_ignore_ascii_case(DASHBOARD_LINK_HOST))
    })
}

/// The topic id of `okilum://control-plane?v=1&topic=<percent-encoded id>`.
/// `None` for another link; `Some(Err)` for a malformed control-plane link.
pub fn parse_topic_link(link: &str) -> Option<Result<String, &'static str>> {
    let url = url::Url::parse(link).ok()?;
    if !url.scheme().eq_ignore_ascii_case("okilum")
        || !url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case(LINK_HOST))
    {
        return None;
    }
    let mut version = None;
    let mut topic = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "v" => version = Some(value.into_owned()),
            "topic" if topic.is_none() => topic = Some(value.into_owned()),
            "topic" => return Some(Err("The topic link names more than one topic.")),
            _ => {}
        }
    }
    if version.as_deref() != Some("1") {
        return Some(Err("This topic link needs a newer Okilum."));
    }
    match topic.filter(|topic| !topic.trim().is_empty()) {
        Some(topic) => Some(Ok(topic)),
        None => Some(Err("The topic link names no topic.")),
    }
}

/// How many open items «Спросить в теме» quotes into the Manager draft.
pub const ASK_CONTEXT_ITEMS: usize = 5;

/// The Manager draft of «Спросить в теме» (#3580): the routing tag the
/// overseer files the reply by, then the topic's last five open items (newest
/// last) and an empty line for Oleg's question. `None` for an unknown topic.
pub fn ask_draft(fold: &Fold, topic_id: &str, operation_id: &str) -> Option<String> {
    let topic = topic(fold, topic_id)?;
    let mut draft = format!("[topic:{} item:— op:{operation_id}]\n", topic.id);
    let open: Vec<_> = topic
        .items
        .iter()
        .filter(|item| item.item.status == Status::Open && !is_superseded(item))
        .collect();
    let recent = &open[open.len().saturating_sub(ASK_CONTEXT_ITEMS)..];
    if recent.is_empty() {
        draft.push_str("Topic: ");
        draft.push_str(topic_title(topic));
        draft.push_str(" (no open items)\n");
    } else {
        draft.push_str("Open items in ");
        draft.push_str(topic_title(topic));
        draft.push_str(":\n");
        for item in recent {
            let kind = match item.item.kind {
                Kind::Result => "result",
                Kind::Question => "question",
                Kind::Decision => "decision",
                Kind::Incident => "incident",
            };
            draft.push_str(&format!(
                "- {kind}{}: {} (item:{})\n",
                if item.item.blocking { ", blocking" } else { "" },
                item.item.title.trim(),
                item.item.id
            ));
        }
    }
    draft.push_str("\nMy question:\n");
    Some(draft)
}

/// The project key of a topic id (`apertune/issue-2` → `apertune`).
pub fn topic_project(topic: &str) -> &str {
    topic.split('/').next().unwrap_or(topic)
}

/// A «Где посмотреть» link that opens in Okilum instead of the browser:
/// `okilum://…` as is, and the `https://oklb.uk/okl/<route>` redirect the
/// overseer uses for vault notes, rewritten to `okilum://<route>`.
pub fn okilum_link(url: &str) -> Option<String> {
    if url
        .get(..9)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("okilum://"))
    {
        return Some(url.to_owned());
    }
    url.strip_prefix("https://oklb.uk/okl/")
        .filter(|route| route.starts_with("v/") || route.starts_with("file/"))
        .map(|route| format!("okilum://{route}"))
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
