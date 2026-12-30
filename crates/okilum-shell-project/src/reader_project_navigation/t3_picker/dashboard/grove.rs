//! The vault-root dashboard joins the active T3 snapshots with the item fold.
//! Projects counts and priority come exclusively from the overseer's rollup.
use super::*;
use okilum_core::control_plane::{Fold, Item, Kind, Reply, Rollup, RollupOutcome, RollupProject};
use okilum_core::project_template::QueueStateItem;

const CARD_NEEDS_ME: &str = "Нужно от меня";
const EMPTY_NEEDS_ME: &str = "От тебя ничего не нужно";
const CARD_IN_PROGRESS: &str = "В работе";
const EMPTY_IN_PROGRESS: &str = "Нет задач в работе.";
const EMPTY_FRESH_NEEDS_ME: &str = "За 2 дня нового нет";
const EMPTY_FRESH_IN_PROGRESS: &str = "За 2 дня движения нет";
/// `expanded_details` keys of the two «старше 2 дней» sections (#3582).
const OLD_WAITING_KEY: &str = "grove-old-waiting";
const OLD_RUNNING_KEY: &str = "grove-old-running";

const LOADING: &str = "Загрузка…";
const FAILED_ITEMS: &str = "Не удалось прочитать журналы Пульта.";
const FAILED_THREADS: &str = "Не удалось прочитать сессии T3.";
const EMPTY_DONE: &str = "Пока нет результатов.";

/// How far the sources of a card are read (#4233). Only `Done` lets a card
/// without rows say that there is nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reading {
    Loading,
    Failed(Source),
    Done,
}

/// What a card reads its rows from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    Items,
    Threads,
    /// `ops/oleg-questions.md`, only on a project's own Пульт.
    Questions,
    /// The project's folder, only on a project's own Пульт.
    Folder,
}

impl Reading {
    /// Both sources of one card: still loading while either is, then failed
    /// if either failed.
    pub(super) fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Loading, _) | (_, Self::Loading) => Self::Loading,
            (Self::Failed(source), _) | (_, Self::Failed(source)) => Self::Failed(source),
            (Self::Done, Self::Done) => Self::Done,
        }
    }

    pub(super) fn items(fold: Option<&Fold>) -> Self {
        match fold {
            None => Self::Loading,
            Some(fold) if fold.has_unread_logs() => Self::Failed(Source::Items),
            Some(_) => Self::Done,
        }
    }

    /// From [`Directory::threads_complete`] or its answer for one project.
    pub(super) fn threads(complete: Option<bool>) -> Self {
        match complete {
            None => Self::Loading,
            Some(false) => Self::Failed(Source::Threads),
            Some(true) => Self::Done,
        }
    }
}

type At = chrono::DateTime<chrono::FixedOffset>;

/// One project's rows in each card. The first screen shows only fresh rows
/// (#3582); older ones go to the `*_old` lists behind one counted line.
#[derive(Default)]
struct Group {
    waiting: Vec<AnyElement>,
    waiting_old: Vec<AnyElement>,
    running: Vec<AnyElement>,
    running_old: Vec<AnyElement>,
    done: Vec<AnyElement>,
    /// A fresh blocking row: the project goes to the top.
    fresh_blocking: bool,
    /// The newest fresh activity: projects with new work come first.
    fresh_at: Option<At>,
    /// An old blocker: the project leads the «старше 2 дней» list.
    old_blocking: bool,
}

impl Group {
    fn touch(&mut self, at: Option<At>) {
        self.fresh_at = self.fresh_at.max(at);
    }
}

/// What the counted «старше 2 дней» line of a card says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct OldSummary {
    rows: usize,
    blocking: usize,
    oldest: Option<At>,
}

impl OldSummary {
    fn add(&mut self, blocking: bool, at: Option<At>) {
        self.rows += 1;
        self.blocking += usize::from(blocking);
        self.oldest = match (self.oldest, at) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
    }

    /// «Старше 2 дней: 10 срочно · 6 других · с 05.12».
    fn waiting_label(&self) -> String {
        let mut parts = Vec::new();
        if self.blocking > 0 {
            parts.push(format!("{} срочно", self.blocking));
        }
        let rest = self.rows - self.blocking;
        if rest > 0 {
            parts.push(format!("{rest} {}", others_word(rest)));
        }
        self.with_oldest(format!("Старше 2 дней: {}", parts.join(" · ")))
    }

    /// «Без движения дольше 2 дней: 25 · с 05.12».
    fn running_label(&self) -> String {
        self.with_oldest(format!("Без движения дольше 2 дней: {}", self.rows))
    }

    fn with_oldest(&self, mut text: String) -> String {
        if let Some(oldest) = self.oldest {
            text.push_str(&format!(
                " · с {}",
                oldest.with_timezone(&chrono::Local).format("%d.%m")
            ));
        }
        text
    }
}

fn others_word(n: usize) -> &'static str {
    match (n % 10, n % 100) {
        (1, rem) if rem != 11 => "другой",
        _ => "других",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WorkLineSpec {
    status: &'static str,
    tone: Tone,
    task: String,
    summary: String,
}

fn primary_pr_number(thread: &Thread) -> Option<u64> {
    thread
        .pull_requests
        .iter()
        .flatten()
        .chain(thread.linked_pull_request.iter())
        .find(|pr| {
            pr.source.as_deref() != Some("stack-dismissed") && okilum_t3::is_http_link(&pr.url)
        })
        .map(|pr| pr.number)
}

fn work_line_for_thread(thread: &Thread, session_ended: bool) -> WorkLineSpec {
    let pr = primary_pr_number(thread);
    let task = human_title(&thread.title).unwrap_or_else(|| thread.title.clone());
    if session_ended {
        let next = pr
            .map(|n| format!("проверить PR #{n} и закрыть"))
            .unwrap_or_else(|| "проверить и закрыть".to_owned());
        return WorkLineSpec {
            status: "открыта",
            tone: Tone::Warning,
            task,
            summary: format!("сессия завершена · {next}"),
        };
    }
    let eff = thread.effective_status();
    let (status, tone, next_step) = match eff {
        "waiting" => ("ждёт", Tone::Warning, "ждёт агентов"),
        "queued" | "preparing" | "starting" => ("в очереди", Tone::Neutral, "ждёт запуска"),
        _ => ("в работе", Tone::Success, "агент работает"),
    };
    let summary = match pr {
        Some(n) => format!("{next_step} · PR #{n}"),
        None => next_step.to_owned(),
    };
    WorkLineSpec {
        status,
        tone,
        task,
        summary,
    }
}

const OVERDUE_PROOF_PREFIX: &str = "PROOF не выполнен к сроку:";
const SEPARATORS: [&str; 6] = ["·", "|", "-", "—", ":", "→"];

/// Overseer proof syntax (`pr-merged repo#7`, `thread-done okilum#38-review`,
/// `PROOF:`) is for machines: the «В работе» line drops it, the topic view
/// keeps the raw item.
fn is_proof_token(token: &str) -> bool {
    let token = token.trim_matches(|c: char| {
        matches!(
            c,
            ',' | ';' | '(' | ')' | '[' | ']' | '`' | '"' | '\'' | '.'
        )
    });
    let lower = token.to_lowercase();
    if lower.starts_with("pr-merge")
        || lower.starts_with("thread-done")
        || lower.starts_with("proof:")
        || lower == "proof"
    {
        return true;
    }
    token.split_once('#').is_some_and(|(repo, rest)| {
        !repo.is_empty()
            && repo
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | '.'))
            && rest.starts_with(|c: char| c.is_ascii_digit())
    })
}

/// The visible text of a title without proof tokens and the separators they
/// leave dangling; `None` when nothing human is left.
fn human_title(text: &str) -> Option<String> {
    let mut out: Vec<&str> = Vec::new();
    for token in view::clean_display_title(text)
        .split_whitespace()
        .filter(|token| !is_proof_token(token))
    {
        let separator = SEPARATORS.contains(&token);
        if separator && out.last().is_none_or(|last| SEPARATORS.contains(last)) {
            continue;
        }
        out.push(token);
    }
    while out.last().is_some_and(|last| SEPARATORS.contains(last)) {
        out.pop();
    }
    let text = out.join(" ");
    let text = text.trim_end_matches([':', ',', ';']).trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// What an overdue proof waits for, in words.
fn proof_next_step(deliverable: &str) -> &'static str {
    let lower = deliverable.to_lowercase();
    if lower.contains("pr-merge") {
        "PR не слит · проверить результат"
    } else if lower.contains("thread-done") {
        "ждёт подтверждения результата"
    } else {
        "проверить результат"
    }
}

fn work_line_for_item(topic_title: &str, item: &Item) -> WorkLineSpec {
    let raw = item.title.trim();
    if let Some(deliverable) = raw.strip_prefix(OVERDUE_PROOF_PREFIX) {
        let deliverable = deliverable.trim();
        // A topic without a title falls back to its slug id.
        let task = human_title(topic_title)
            .filter(|_| !topic_title.contains('/'))
            .or_else(|| human_title(deliverable))
            .unwrap_or_else(|| "Задача без названия".to_owned());
        return WorkLineSpec {
            status: "просрочено",
            tone: Tone::Danger,
            task,
            summary: proof_next_step(deliverable).to_owned(),
        };
    }
    let task = human_title(raw)
        .or_else(|| human_title(topic_title))
        .unwrap_or_else(|| "Задача без названия".to_owned());
    if raw.starts_with("Thread стоит") {
        return WorkLineSpec {
            status: "стоит",
            tone: Tone::Warning,
            task,
            summary: "проверить и закрыть".to_owned(),
        };
    }
    WorkLineSpec {
        status: "в работе",
        tone: Tone::Neutral,
        task,
        summary: "агент работает".to_owned(),
    }
}

/// A Launch queue item that finished without a result: it keeps its row
/// after the session ends, with its next step.
fn queue_no_result(item: &QueueStateItem) -> bool {
    item.status == "completed_no_result" || (item.status == "completed" && !item.result_present)
}

fn queue_thread_id(item: &QueueStateItem) -> Option<&str> {
    item.thread_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
}

/// The «В работе» line of a Launch queue item, if it is still in work.
fn work_line_for_queue(item: &QueueStateItem, thread_title: Option<&str>) -> Option<WorkLineSpec> {
    let human = |text: Option<&str>| text.and_then(human_title);
    let (status, tone, summary) = match item.status.as_str() {
        "queued" | "waiting_resources" => (
            "в очереди",
            Tone::Neutral,
            human(item.wait_reason.as_deref()).unwrap_or_else(|| "ждёт запуска".to_owned()),
        ),
        "starting" => (
            "запускается",
            Tone::Neutral,
            "сессия запускается".to_owned(),
        ),
        "running" => ("в работе", Tone::Success, "агент работает".to_owned()),
        _ if queue_no_result(item) => (
            "нет результата",
            Tone::Warning,
            human(item.next_step.as_deref())
                .map(|step| format!("дальше: {step}"))
                .unwrap_or_else(|| "решить, что дальше".to_owned()),
        ),
        _ => return None,
    };
    let task = human(item.title.as_deref())
        .or_else(|| human(thread_title))
        .unwrap_or_else(|| "Задача из очереди".to_owned());
    Some(WorkLineSpec {
        status,
        tone,
        task,
        summary,
    })
}

/// Threads whose row a finished-without-result queue item replaces.
fn queue_claimed_threads(items: &[QueueStateItem]) -> BTreeSet<&str> {
    items
        .iter()
        .filter(|item| queue_no_result(item))
        .filter_map(queue_thread_id)
        .collect()
}

/// The queue items «В работе» shows: an active one whose live thread already
/// has a row is left out, so nothing appears twice.
fn queue_work_lines<'a>(
    items: &'a [QueueStateItem],
    shown_threads: &BTreeSet<&str>,
    thread_titles: &BTreeMap<&str, String>,
) -> Vec<(&'a QueueStateItem, WorkLineSpec)> {
    items
        .iter()
        .filter(|item| {
            queue_no_result(item)
                || !queue_thread_id(item).is_some_and(|id| shown_threads.contains(id))
        })
        .filter_map(|item| {
            let title = queue_thread_id(item)
                .and_then(|id| thread_titles.get(id))
                .map(String::as_str);
            work_line_for_queue(item, title).map(|spec| (item, spec))
        })
        .collect()
}

/// The primary action of a «Нужно от меня» topic: what clicking it does, and
/// an optional muted hint.
fn topic_action(item: &Item, can_answer: bool) -> (&'static str, Option<String>) {
    match item.options.len() {
        0 => {}
        1 => return ("Подтвердить", None),
        n => return ("Выбрать вариант", Some(format!("{n} {}", variants_word(n)))),
    }
    let label = match item.kind {
        Kind::Decision => "Принять решение",
        Kind::Incident => "Открыть разбор",
        Kind::Question if can_answer => "Открыть и ответить",
        Kind::Result => "Открыть итог",
        Kind::Question => "Открыть вопрос",
    };
    (label, None)
}

fn variants_word(n: usize) -> &'static str {
    match (n % 10, n % 100) {
        (1, rem) if rem != 11 => "вариант",
        (2..=4, rem) if !(12..=14).contains(&rem) => "варианта",
        _ => "вариантов",
    }
}

fn thread_action_label(failed: bool) -> &'static str {
    if failed {
        "Открыть разбор"
    } else {
        "Открыть и ответить"
    }
}

fn item_thread_id(item: &Item) -> Option<&str> {
    item.source
        .thread_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .or_else(|| match item.reply.as_ref()? {
            Reply::T3Thread { thread_id, .. } | Reply::T3PendingRequest { thread_id, .. }
                if !thread_id.trim().is_empty() =>
            {
                Some(thread_id.as_str())
            }
            _ => None,
        })
}

fn truncate_excerpt(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let excerpt: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{excerpt}…")
    } else {
        excerpt
    }
}

fn folder_slug(entry: &T3Entry, root: &Path) -> Option<String> {
    let folder = entry.vault_folder.as_deref()?.strip_prefix(root).ok()?;
    Some(folder.file_name()?.to_str()?.to_owned())
}

fn title_slug(title: &str) -> String {
    title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase()
}

/// The computer a T3 entry runs on: a linked peer by its label, this
/// computer by its OS (and its T3 label when it has one).
fn machine_label(entry: &T3Entry, local: Option<&okilum_t3::ServerIdentity>) -> String {
    if let Some(peer) = &entry.peer {
        return peer.label.clone();
    }
    let os = match std::env::consts::OS {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        other => other,
    };
    match local.map(|identity| identity.label.trim()) {
        Some(label) if !label.is_empty() => format!("{os} · {label}"),
        _ => format!("{os} · этот компьютер"),
    }
}

/// Display names: a project that T3 has on more than one computer (OK
/// Player on the Mac and on a linked server) names its computer, so the two
/// are never shown as one.
fn display_names<'a>(
    entries: &[&'a T3Entry],
    local: Option<&okilum_t3::ServerIdentity>,
) -> BTreeMap<&'a str, String> {
    let machine = |entry: &T3Entry| entry.peer.as_ref().map(|peer| peer.environment_id.clone());
    let mut machines: BTreeMap<String, BTreeSet<Option<String>>> = BTreeMap::new();
    for entry in entries {
        machines
            .entry(title_slug(&entry.project.name))
            .or_default()
            .insert(machine(entry));
    }
    entries
        .iter()
        .map(|entry| {
            let shared = machines
                .get(&title_slug(&entry.project.name))
                .is_some_and(|set| set.len() > 1);
            let name = if shared {
                format!("{} ({})", entry.project.name, machine_label(entry, local))
            } else {
                entry.project.name.clone()
            };
            (entry.id.as_str(), name)
        })
        .collect()
}

/// Which entry a rollup key names when several do: one bound to a vault
/// folder, then one whose manager runs, then the local one.
fn entry_rank(directory: &Directory, entry: &T3Entry, root: &Path) -> (bool, bool, bool) {
    (
        folder_slug(entry, root).is_none(),
        directory.manager_for(entry).thread_id().is_none(),
        entry.peer.is_some(),
    )
}

/// The T3 entry of a rollup project: the one bound to its vault folder,
/// otherwise the one named by its key or folder name.
fn rollup_entry<'a>(
    directory: &Directory,
    root: &Path,
    key: &str,
    project: &RollupProject,
    entries: &[&'a T3Entry],
    by_slug: &BTreeMap<String, &'a T3Entry>,
) -> Option<&'a T3Entry> {
    let folder = project
        .folder
        .as_deref()
        .filter(|folder| !folder.trim().is_empty())
        .map(|folder| root.join(folder));
    folder
        .and_then(|folder| {
            entries
                .iter()
                .copied()
                .filter(|entry| entry.vault_folder.as_deref() == Some(folder.as_path()))
                .min_by_key(|entry| entry_rank(directory, entry, root))
        })
        .or_else(|| by_slug.get(key).copied())
        .or_else(|| {
            project
                .slug
                .as_deref()
                .and_then(|slug| by_slug.get(slug).copied())
        })
}

pub(super) fn cards<H: Host>(host: &H, root_entry: &T3Entry, cx: &mut Context<H>) -> GroveCards {
    let directory = &host.navigation().t3;
    let root = host.vault_root();
    let blocks = &directory.dashboard.vault_blocks;
    let now = chrono::Local::now();
    let fold = topic::fold(host);
    let items_read = Reading::items(blocks.control_plane.as_ref());
    let threads_read = Reading::threads(directory.threads_complete());
    let activity_read = items_read.and(threads_read);
    // The first card names what failed; the others only say that it did.
    let failures = if matches!(threads_read, Reading::Failed(_)) {
        directory.thread_failures()
    } else {
        Vec::new()
    };
    let rollup = match directory.dashboard.rollup.as_ref() {
        Some(RollupOutcome::Ready { rollup }) => Some(rollup),
        _ => None,
    };
    let mut entries: Vec<_> = directory.all_entries().collect();
    entries.sort_by_cached_key(|entry| entry_rank(directory, entry, root));
    let names = display_names(&entries, directory.identity.as_ref());
    let name_of = |entry: &T3Entry| {
        names
            .get(entry.id.as_str())
            .cloned()
            .unwrap_or_else(|| entry.project.name.clone())
    };
    let mut by_slug = BTreeMap::new();
    let mut by_id = BTreeMap::new();
    for &entry in &entries {
        let slug = folder_slug(entry, root).unwrap_or_else(|| title_slug(&entry.project.name));
        for alias in [
            slug.clone(),
            title_slug(&entry.project.name),
            linked::raw_project_id(entry).to_owned(),
        ] {
            by_slug.entry(alias).or_insert(entry);
        }
        by_id.insert(entry.id.as_str(), entry);
    }
    if let Some(fold) = fold {
        // The overseer sometimes uses a different key from the folder name.
        for item in fold.items() {
            if let Some(alias) = Path::new(&item.path)
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
            {
                if let Some(&entry) = by_slug.get(alias) {
                    by_slug.entry(item.item.project.clone()).or_insert(entry);
                }
            }
        }
    }
    let by_rollup: BTreeMap<&str, (String, Option<&T3Entry>)> = rollup
        .map(|rollup| {
            rollup
                .projects
                .iter()
                .map(|(key, project)| {
                    let entry = rollup_entry(directory, root, key, project, &entries, &by_slug);
                    // The rollup's title, unless the entry names its computer.
                    let name = entry
                        .map(name_of)
                        .filter(|name| entry.is_some_and(|entry| *name != entry.project.name))
                        .unwrap_or_else(|| project.display_title(key).to_owned());
                    (key.as_str(), (name, entry))
                })
                .collect()
        })
        .unwrap_or_default();
    let group_key = |slug: &str| {
        if let Some((name, entry)) = by_rollup.get(slug) {
            return (
                name.clone(),
                entry.map_or_else(String::new, |entry| entry.id.clone()),
            );
        }
        by_slug.get(slug).map_or_else(
            || (slug.to_owned(), String::new()),
            |entry| (name_of(entry), entry.id.clone()),
        )
    };
    let expanded_details = &directory.dashboard.expanded_details;
    let now_at = now.fixed_offset();
    let fresh = |at: Option<&str>| at.is_none_or(|at| view::is_fresh(at, now_at));
    let mut groups: BTreeMap<_, Group> = BTreeMap::new();
    let mut urgent = 0;
    let mut to_answer = 0;
    let mut old_waiting = OldSummary::default();
    let mut old_running = OldSummary::default();
    if let Some(fold) = fold {
        for (row, copies) in first_screen_order(view::actionable_waiting_topics(fold), now_at) {
            let group = groups
                .entry(group_key(&row.latest.item.project))
                .or_default();
            to_answer += 1;
            let blocking = row.blocking > 0;
            urgent += usize::from(blocking);
            let at = view::parse_at(&row.latest.item.at);
            let element = actionable_topic_row::<H>(&row, copies, now_at, expanded_details, cx)
                .into_any_element();
            if view::is_fresh(&row.latest.item.at, now_at) {
                group.fresh_blocking |= blocking;
                group.touch(at);
                group.waiting.push(element);
            } else {
                old_waiting.add(blocking, at);
                group.old_blocking |= blocking;
                group.waiting_old.push(element);
            }
        }
        for row in view::done_today(fold, now.date_naive(), &chrono::Local) {
            // #4147: a question the overseer closed without an answer is
            // flagged here instead of vanishing from the first screen.
            let (tag, title) = match row.unanswered.last() {
                Some(item) => (
                    pill("без ответа", Tone::Warning, cx),
                    item.item.title.clone(),
                ),
                None => (
                    pill("итог", Tone::Success, cx),
                    row.latest.item.title.clone(),
                ),
            };
            groups
                .entry(group_key(&row.latest.item.project))
                .or_default()
                .done
                .push(
                    topic::topic_row::<H>(
                        format!("grove-done-{}", row.topic.id),
                        tag,
                        view::topic_title(row.topic).to_owned(),
                        title,
                        &row.topic.id,
                        cx,
                    )
                    .into_any_element(),
                );
        }
    }

    let queue_items: &[QueueStateItem] = directory
        .dashboard
        .launch_queue
        .as_deref()
        .unwrap_or_default();
    let queue_error = directory.dashboard.launch_queue_error.as_ref();
    let queue_read = if directory.dashboard.launch_queue.is_none() && queue_error.is_none() {
        Reading::Loading
    } else {
        // A failed read has its own line above the rows.
        Reading::Done
    };
    let claimed = queue_claimed_threads(queue_items);
    let mut thread_titles: BTreeMap<&str, String> = BTreeMap::new();
    let mut seen_work_threads: BTreeSet<&str> = BTreeSet::new();
    for (id, threads) in directory.dashboard_threads() {
        let Some(&entry) = by_id.get(id) else {
            continue;
        };
        let is_root = entry.id == root_entry.id;
        let manager = directory.manager_for(entry).thread_id();
        let buckets = buckets(
            &threads,
            manager,
            is_root && replies::can_reply(host, entry),
        );
        let group = groups
            .entry((name_of(entry), entry.id.clone()))
            .or_default();
        let other = (!is_root).then(|| entry.id.clone());
        // A pending request is a live question: always on the first screen.
        for thread in buckets.waiting {
            to_answer += 1;
            group.touch(thread_at(thread));
            group.waiting.push(if is_root {
                replies::waiting_row(host, entry, thread, now, cx).into_any_element()
            } else {
                actionable_thread_row::<H>(thread, false, other.clone(), now_at, cx)
                    .into_any_element()
            });
        }
        for thread in buckets.failed {
            to_answer += 1;
            let element = actionable_thread_row::<H>(thread, true, other.clone(), now_at, cx)
                .into_any_element();
            if fresh(thread.updated_at.as_deref()) {
                group.touch(thread_at(thread));
                group.waiting.push(element);
            } else {
                old_waiting.add(false, thread_at(thread));
                group.waiting_old.push(element);
            }
        }
        for (thread, _) in buckets.running {
            if claimed.contains(thread.id.as_str()) {
                thread_titles.insert(thread.id.as_str(), thread.title.clone());
                continue;
            }
            seen_work_threads.insert(thread.id.as_str());
            let spec = work_line_for_thread(thread, false);
            group.touch(thread_at(thread));
            group.running.push(
                work_thread_row::<H>(thread.id.clone(), spec, other.clone(), None, cx)
                    .into_any_element(),
            );
        }
        for thread in buckets
            .open
            .into_iter()
            .filter(|thread| Some(thread.id.as_str()) != manager)
        {
            if claimed.contains(thread.id.as_str()) {
                thread_titles.insert(thread.id.as_str(), thread.title.clone());
                continue;
            }
            seen_work_threads.insert(thread.id.as_str());
            let spec = work_line_for_thread(thread, true);
            let age = thread
                .updated_at
                .as_deref()
                .and_then(|at| view::short_age(at, now_at));
            let element = work_thread_row::<H>(thread.id.clone(), spec, other.clone(), age, cx)
                .into_any_element();
            if fresh(thread.updated_at.as_deref()) {
                group.touch(thread_at(thread));
                group.running.push(element);
            } else {
                old_running.add(false, thread_at(thread));
                group.running_old.push(element);
            }
        }
        group.done.extend(
            threads
                .iter()
                .copied()
                .filter(|thread| {
                    thread.is_settled()
                        && thread
                            .settled_at
                            .as_deref()
                            .and_then(parse_date)
                            .is_some_and(|at| {
                                at.with_timezone(&chrono::Local).date_naive() == now.date_naive()
                            })
                })
                .map(|thread| {
                    thread_row::<H>(thread, RowKind::Done, now, other.clone(), cx)
                        .into_any_element()
                }),
        );
    }

    // Launch's queue (read only): queued, starting, running and finished
    // without a result, which stays until someone decides its next step.
    for (item, spec) in queue_work_lines(queue_items, &seen_work_threads, &thread_titles) {
        let entry = by_rollup
            .get(item.project.as_str())
            .and_then(|(_, entry)| *entry)
            .or_else(|| by_slug.get(item.project.as_str()).copied());
        let target = match (queue_thread_id(item), entry) {
            (Some(thread), Some(entry)) => Some(WorkTarget::Thread {
                project: (entry.id != root_entry.id).then(|| entry.id.clone()),
                thread: thread.to_owned(),
            }),
            (_, Some(entry)) => Some(WorkTarget::Project(ProjectTarget::T3(entry.id.clone()))),
            (_, None) => rollup
                .and_then(|rollup| rollup.projects.get(&item.project))
                .and_then(|project| project_target(&item.project, project, None, fold))
                .map(WorkTarget::Project),
        };
        let group = groups.entry(group_key(&item.project)).or_default();
        let element = work_queue_row::<H>(&item.operation_id, spec, target, cx).into_any_element();
        // Queued and running work is current; a no-result item ages out.
        let at = item.updated_at.as_deref();
        if !queue_no_result(item) || fresh(at) {
            group.touch(at.and_then(view::parse_at));
            group.running.push(element);
        } else {
            old_running.add(false, at.and_then(view::parse_at));
            group.running_old.push(element);
        }
    }
    seen_work_threads.extend(queue_items.iter().filter_map(queue_thread_id));

    if let Some(fold) = fold {
        for row in view::in_progress_topics(fold) {
            if item_thread_id(&row.latest.item).is_some_and(|id| seen_work_threads.contains(id)) {
                continue;
            }
            let spec = work_line_for_item(view::topic_title(row.topic), &row.latest.item);
            let item_at = &row.latest.item.at;
            let at = view::parse_at(item_at);
            let group = groups
                .entry(group_key(&row.latest.item.project))
                .or_default();
            let element =
                work_topic_row::<H>(&row.topic.id, spec, view::short_age(item_at, now_at), cx)
                    .into_any_element();
            if view::is_fresh(item_at, now_at) {
                group.touch(at);
                group.running.push(element);
            } else {
                old_running.add(false, at);
                group.running_old.push(element);
            }
        }
    }

    // The previous root dashboard still owns its manually filed questions and reviews.
    if blocks
        .questions
        .as_ref()
        .is_some_and(|q| !q.items.is_empty())
        || !blocks.reviews.is_empty()
    {
        let group = groups
            .entry((root_entry.project.name.clone(), root_entry.id.clone()))
            .or_default();
        let filed = blocks.questions.as_ref().map_or(0, |q| q.items.len()) + blocks.reviews.len();
        to_answer += filed;
        if let Some(questions) = &blocks.questions {
            group
                .waiting
                .extend(questions.items.iter().enumerate().map(|(index, title)| {
                    replies::question_row::<H>(index, title, &questions.path, cx).into_any_element()
                }));
        }
        group
            .waiting
            .extend(blocks.reviews.iter().enumerate().map(|(index, note)| {
                review_row(host, index, &note.title, &note.path, cx).into_any_element()
            }));
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    // New work first: a project with a fresh blocker, then the newest activity.
    groups.sort_by_key(|(_, group)| (!group.fresh_blocking, std::cmp::Reverse(group.fresh_at)));
    let mut waiting = Vec::new();
    let mut waiting_old = Vec::new();
    let mut running = Vec::new();
    let mut running_old = Vec::new();
    let mut done = Vec::new();
    for ((name, _), group) in groups {
        if !group.waiting.is_empty() {
            waiting.push(project_group::<H>(&name, group.waiting, cx));
        }
        if !group.waiting_old.is_empty() {
            let rows = project_group::<H>(&name, group.waiting_old, cx);
            waiting_old.push((!group.old_blocking, rows));
        }
        if !group.running.is_empty() {
            running.push(project_group::<H>(&name, group.running, cx));
        }
        if !group.running_old.is_empty() {
            running_old.push(project_group::<H>(&name, group.running_old, cx));
        }
        if !group.done.is_empty() {
            done.push(project_group::<H>(&name, group.done, cx));
        }
    }
    let projects = match directory.dashboard.rollup.as_ref() {
        Some(RollupOutcome::Ready { rollup }) => projects_card::<H>(rollup, &by_rollup, fold, cx),
        Some(RollupOutcome::Invalid { error }) => {
            card("Проекты", "", cx).child(format!("Не удалось прочитать сводку: {error}"))
        }
        Some(RollupOutcome::Absent) if items_read == Reading::Loading => {
            card("Проекты", "", cx).child("Загрузка сводки…")
        }
        Some(RollupOutcome::Absent) if fold.is_none() => {
            recent_notes_card(host, root_entry, now, cx)
        }
        Some(RollupOutcome::Absent) => card("Проекты", "", cx).child("Сводка ещё не появилась."),
        None => card("Проекты", "", cx).child("Загрузка сводки…"),
    };
    let waiting_counts = if to_answer == 0 {
        String::new()
    } else if urgent > 0 {
        format!("{urgent} срочно · {to_answer} к ответу")
    } else {
        format!("{to_answer} к ответу")
    };
    // Old blockers before old questions; otherwise the first-screen order.
    waiting_old.sort_by_key(|(not_blocking, _)| *not_blocking);
    let waiting_old: Vec<_> = waiting_old.into_iter().map(|(_, rows)| rows).collect();
    // #4146: unreadable log lines are named above the rows they cannot hide.
    // Also when nothing at all was read and there is no project (#4233).
    if let Some(row) = blocks
        .control_plane
        .as_ref()
        .and_then(|fold| topic::unreadable_row::<H>(fold, cx))
    {
        waiting.insert(0, row);
    }
    if let Some(error) = queue_error {
        let color = okilum_shell_kit::brand::palette(cx).warning;
        running.insert(
            0,
            div()
                .w_full()
                .min_w_0()
                .py(px(2.))
                .text_size(px(12.))
                .text_color(color)
                .debug_selector(|| "grove-queue-error".into())
                .child(format!("Не удалось прочитать очередь запуска: {error}")),
        );
    }
    let needs_me = activity_card::<H>(
        CARD_NEEDS_ME,
        waiting_counts,
        waiting,
        if old_waiting.rows > 0 {
            EMPTY_FRESH_NEEDS_ME
        } else {
            EMPTY_NEEDS_ME
        },
        activity_read,
        failures,
        old_section(
            OLD_WAITING_KEY,
            old_waiting.waiting_label(),
            &old_waiting,
            waiting_old,
            expanded_details,
        ),
        cx,
    );
    let in_progress = activity_card::<H>(
        CARD_IN_PROGRESS,
        String::new(),
        running,
        if old_running.rows > 0 {
            EMPTY_FRESH_IN_PROGRESS
        } else {
            EMPTY_IN_PROGRESS
        },
        activity_read.and(queue_read),
        Vec::new(),
        old_section(
            OLD_RUNNING_KEY,
            old_running.running_label(),
            &old_running,
            running_old,
            expanded_details,
        ),
        cx,
    );
    let rest = vec![
        activity_card::<H>(
            "Сделано сегодня",
            String::new(),
            done,
            EMPTY_DONE,
            activity_read,
            Vec::new(),
            None,
            cx,
        ),
        projects,
    ]
    .into_iter()
    .chain(super::ideas::render(directory.dashboard.ideas.as_ref(), cx))
    .collect();
    GroveCards {
        first: vec![needs_me, in_progress],
        rest,
    }
}

/// The Grove Пульт in two parts: the cards of the first screen («Нужно от
/// меня», «В работе»), placed right under the header, and the rest.
pub(super) struct GroveCards {
    pub first: Vec<gpui::Div>,
    pub rest: Vec<gpui::Div>,
}

/// The counted «старше 2 дней» part of a card, if it has rows.
struct OldSection {
    key: &'static str,
    label: String,
    danger: bool,
    expanded: bool,
    groups: Vec<gpui::Div>,
}

fn old_section(
    key: &'static str,
    label: String,
    summary: &OldSummary,
    groups: Vec<gpui::Div>,
    expanded: &BTreeSet<String>,
) -> Option<OldSection> {
    (summary.rows > 0).then(|| OldSection {
        key,
        label,
        danger: summary.blocking > 0,
        expanded: expanded.contains(key),
        groups,
    })
}

fn thread_at(thread: &Thread) -> Option<At> {
    thread.updated_at.as_deref().and_then(view::parse_at)
}

/// «Нужно от меня» rows for the first screen: one row per overseer duplicate
/// (with how many copies it stands for), then a fresh blocker first and the
/// newest first, so this morning's decision is above a blocker from last week.
fn first_screen_order(
    rows: Vec<view::WaitingTopic<'_>>,
    now: At,
) -> Vec<(view::WaitingTopic<'_>, usize)> {
    let mut by_key: BTreeMap<(String, String), (view::WaitingTopic<'_>, usize)> = BTreeMap::new();
    for row in rows {
        let key = view::duplicate_key(&row.latest.item);
        match by_key.get_mut(&key) {
            Some((kept, copies)) => {
                *copies += 1;
                let newer =
                    view::parse_at(&row.latest.item.at) > view::parse_at(&kept.latest.item.at);
                if newer || (row.blocking > 0 && kept.blocking == 0) {
                    let blocking = kept.blocking.max(row.blocking);
                    *kept = row;
                    kept.blocking = blocking;
                }
            }
            None => {
                by_key.insert(key, (row, 1));
            }
        }
    }
    let mut rows: Vec<_> = by_key.into_values().collect();
    rows.sort_by(|(a, _), (b, _)| {
        let fresh = |row: &view::WaitingTopic<'_>| view::is_fresh(&row.latest.item.at, now);
        fresh(b)
            .cmp(&fresh(a))
            .then_with(|| (b.blocking > 0).cmp(&(a.blocking > 0)))
            .then_with(|| view::parse_at(&b.latest.item.at).cmp(&view::parse_at(&a.latest.item.at)))
            .then_with(|| a.topic.id.cmp(&b.topic.id))
    });
    rows
}

fn actionable_topic_row<H: Host>(
    row: &view::WaitingTopic<'_>,
    copies: usize,
    now: At,
    expanded_details: &BTreeSet<String>,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    let item = &row.latest.item;
    let topic_id = row.topic.id.clone();
    let detail_key = format!("grove-waiting-{}", row.topic.id);
    let details_open = expanded_details.contains(&detail_key);
    let tag = if row.blocking > 0 {
        pill("срочно", Tone::Danger, cx)
    } else {
        pill("нужно", Tone::Warning, cx)
    };
    let title = view::clean_display_title(&item.title).to_owned();
    let context = row
        .topic
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty() && *t != title)
        .map(str::to_owned);
    let (primary_label, action_hint) = topic_action(item, replies::topic::can_answer(row.latest));
    let open_topic = topic_id.clone();
    let toggle_key = detail_key.clone();
    let body_excerpt =
        (!item.body_md.trim().is_empty()).then(|| truncate_excerpt(&item.body_md, 280));
    // One line: tag, title, how many, age, the action (#3582: a row is a line,
    // not a card; the topic title and body sit behind «Подробности»).
    let mut meta = Vec::new();
    if row.waiting > 1 {
        meta.push(format!("{} в теме", row.waiting));
    }
    if copies > 1 {
        meta.push(format!("×{copies}"));
    }
    meta.extend(view::short_age(&item.at, now));
    meta.extend(action_hint);
    v_flex()
        .w_full()
        .min_w_0()
        .py(px(2.))
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(tag)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .child(title),
                )
                .when(!meta.is_empty(), |line| {
                    line.child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(meta.join(" · ")),
                    )
                })
                .child(
                    Button::new(SharedString::from(format!("grove-action-{}", row.topic.id)))
                        .outline()
                        .xsmall()
                        .label(primary_label)
                        .on_click(cx.listener(move |this: &mut H, _, _, cx| {
                            this.navigation_mut().t3.dashboard.topic = Some(open_topic.clone());
                            cx.notify();
                        })),
                )
                .child(
                    Button::new(SharedString::from(format!(
                        "grove-details-{}",
                        row.topic.id
                    )))
                    .ghost()
                    .xsmall()
                    .label(if details_open {
                        "Скрыть"
                    } else {
                        "Подробности"
                    })
                    .on_click(cx.listener(move |this: &mut H, _, _, cx| {
                        this.navigation_mut()
                            .t3
                            .dashboard
                            .toggle_details(&toggle_key);
                        cx.notify();
                    })),
                ),
        )
        .when(details_open, |container| {
            container.child(
                v_flex()
                    .ml_4()
                    .pl_3()
                    .pb_1()
                    .gap_1()
                    .border_l_2()
                    .border_color(palette.border_subtle)
                    .when_some(context, |details, context| {
                        details.child(div().text_size(px(12.)).child(context))
                    })
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_muted)
                            .child(format!(
                                "Тема: {} · {} · ID: {}",
                                topic_id,
                                topic::when(&item.at),
                                item.id
                            )),
                    )
                    .when_some(body_excerpt, |details, excerpt| {
                        details.child(
                            div()
                                .text_size(px(12.))
                                .text_color(palette.text_muted)
                                .child(excerpt),
                        )
                    })
                    .children(item.links.iter().enumerate().map(|(index, link)| {
                        let url = link.url.clone();
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "grove-detail-link-{}-{index}",
                                        item.id
                                    )))
                                    .flex_none()
                                    .text_size(px(12.))
                                    .text_color(palette.link)
                                    .cursor_pointer()
                                    .child(link.label.clone())
                                    .on_click(cx.listener(move |this: &mut H, _, window, cx| {
                                        topic::open_item_link(this, &url, window, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_ellipsis()
                                    .text_size(px(12.))
                                    .text_color(palette.text_muted)
                                    .child(link.url.clone()),
                            )
                    })),
            )
        })
}

fn actionable_thread_row<H: Host>(
    thread: &Thread,
    failed: bool,
    project: Option<String>,
    now: At,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    let age = thread
        .updated_at
        .as_deref()
        .and_then(|at| view::short_age(at, now));
    let id = thread.id.clone();
    let tag = if failed {
        pill("сбой", Tone::Danger, cx)
    } else {
        pill("нужно", Tone::Warning, cx)
    };
    let button_label = thread_action_label(failed);
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap_2()
        .py(px(2.))
        .child(tag)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(thread.title.clone()),
        )
        .when_some(age, |row, age| {
            row.child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .child(age),
            )
        })
        .child(
            Button::new(SharedString::from(format!("grove-thread-action-{id}")))
                .outline()
                .xsmall()
                .label(button_label)
                .on_click(cx.listener(move |this: &mut H, _, window, cx| {
                    if let Some(project) = project.as_deref() {
                        super::super::enter_t3_project_thread(this, project, &id, window, cx);
                    } else {
                        open_dashboard_thread(this, &id, cx);
                    }
                })),
        )
}

fn work_line_inner<H: Host>(
    spec: WorkLineSpec,
    age: Option<String>,
    cx: &mut Context<H>,
) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap_2()
        .py(px(2.))
        .child(pill(spec.status, spec.tone, cx))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(format!("{} · {}", spec.task, spec.summary))
                .text_color(palette.text),
        )
        .when_some(age, |line, age| {
            line.child(
                div()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(palette.text_muted)
                    .child(age),
            )
        })
}

fn work_thread_row<H: Host>(
    thread_id: String,
    spec: WorkLineSpec,
    project: Option<String>,
    age: Option<String>,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    div()
        .id(SharedString::from(format!("grove-work-thread-{thread_id}")))
        .w_full()
        .cursor_pointer()
        .hover(move |row| row.text_color(palette.link))
        .child(work_line_inner::<H>(spec, age, cx))
        .on_click(cx.listener(move |this: &mut H, _, window, cx| {
            if let Some(project) = project.as_deref() {
                super::super::enter_t3_project_thread(this, project, &thread_id, window, cx);
            } else {
                open_dashboard_thread(this, &thread_id, cx);
            }
        }))
}

/// What a Launch queue row opens: its T3 thread, else its project.
enum WorkTarget {
    Thread {
        /// The T3 project to enter; `None` for the root dashboard's own.
        project: Option<String>,
        thread: String,
    },
    Project(ProjectTarget),
}

fn work_queue_row<H: Host>(
    operation_id: &str,
    spec: WorkLineSpec,
    target: Option<WorkTarget>,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    div()
        .id(SharedString::from(format!(
            "grove-work-queue-{operation_id}"
        )))
        .w_full()
        .child(work_line_inner::<H>(spec, None, cx))
        .when_some(target, |row, target| {
            row.cursor_pointer()
                .hover(move |row| row.text_color(palette.link))
                .on_click(
                    cx.listener(move |this: &mut H, _, window, cx| match &target {
                        WorkTarget::Thread {
                            project: Some(project),
                            thread,
                        } => {
                            super::super::enter_t3_project_thread(this, project, thread, window, cx)
                        }
                        WorkTarget::Thread {
                            project: None,
                            thread,
                        } => open_dashboard_thread(this, thread, cx),
                        WorkTarget::Project(target) => {
                            open_project_target(this, target, window, cx)
                        }
                    }),
                )
        })
}

fn work_topic_row<H: Host>(
    topic_id: &str,
    spec: WorkLineSpec,
    age: Option<String>,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    let open_topic = topic_id.to_owned();
    div()
        .id(SharedString::from(format!("grove-work-topic-{topic_id}")))
        .w_full()
        .cursor_pointer()
        .hover(move |row| row.text_color(palette.link))
        .child(work_line_inner::<H>(spec, age, cx))
        .on_click(cx.listener(move |this: &mut H, _, _, cx| {
            this.navigation_mut().t3.dashboard.topic = Some(open_topic.clone());
            cx.notify();
        }))
}

fn project_group<H: Host>(name: &str, rows: Vec<AnyElement>, cx: &Context<H>) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    v_flex()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .text_size(px(12.))
                .font_semibold()
                .text_color(palette.text_muted)
                .child(name.to_owned()),
        )
        .children(rows)
}

const LOADING_HEIGHT: Pixels = px(48.);

#[allow(clippy::too_many_arguments)]
fn activity_card<H: Host>(
    title: &'static str,
    counts: String,
    groups: Vec<gpui::Div>,
    empty_label: &'static str,
    reading: Reading,
    failures: Vec<String>,
    old: Option<OldSection>,
    cx: &mut Context<H>,
) -> gpui::Div {
    let palette = okilum_shell_kit::brand::palette(cx);
    let empty = groups.is_empty();
    card(title, counts, cx)
        .when(!empty, |card| {
            // Let the list grow with its content inside the outer dashboard
            // scroll container (#4147): a fixed `max_h` + nested
            // `overflow_y_scroll` clips long lists and leaves blank card space
            // when the adjacent grid card is taller.
            card.child(
                v_flex()
                    .id(SharedString::from(title))
                    .debug_selector(move || format!("{title}: rows"))
                    .children(groups),
            )
        })
        .when(!empty && reading == Reading::Loading, |card| {
            card.child(
                feed::status(LOADING, &palette)
                    .debug_selector(move || format!("{title}: loading more")),
            )
        })
        .when(
            !empty && reading == Reading::Failed(Source::Threads),
            |card| {
                card.child(
                    feed::status(FAILED_THREADS, &palette)
                        .debug_selector(move || format!("{title}: failed more")),
                )
            },
        )
        .when(empty, |card| {
            let (text, state) = match reading {
                Reading::Loading => (LOADING, "loading"),
                Reading::Failed(Source::Threads) => (FAILED_THREADS, "failed"),
                Reading::Failed(_) => (FAILED_ITEMS, "failed"),
                Reading::Done => (empty_label, "empty"),
            };
            card.child(
                div()
                    .text_sm()
                    // The room of one project with one row, so the first rows
                    // replace the loading text without moving the page.
                    .when(reading == Reading::Loading, |body| {
                        body.min_h(LOADING_HEIGHT)
                    })
                    .text_color(if old.is_some() || reading != Reading::Done {
                        palette.text_muted
                    } else {
                        palette.text
                    })
                    .debug_selector(move || format!("{title}: {state}"))
                    .child(text),
            )
        })
        .children(failures.into_iter().map(|failure| {
            feed::status(failure.clone(), &palette)
                .debug_selector(move || format!("t3 failure: {failure}"))
        }))
        .when_some(old, |card, old| {
            let key = old.key;
            let color = if old.danger {
                palette.danger
            } else {
                palette.text_muted
            };
            card.child(
                div()
                    .id(SharedString::from(key))
                    .mt_1()
                    .pt_1()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .text_size(px(12.))
                    .text_color(color)
                    .cursor_pointer()
                    .hover(|row| row.text_color(palette.link))
                    .child(format!(
                        "{} {}",
                        old.label,
                        if old.expanded { "▾" } else { "▸" }
                    ))
                    .on_click(cx.listener(move |this: &mut H, _, _, cx| {
                        this.navigation_mut().t3.dashboard.toggle_details(key);
                        cx.notify();
                    })),
            )
            .when(old.expanded, |card| {
                card.child(
                    v_flex()
                        .id(SharedString::from(format!("{key}-list")))
                        .children(old.groups),
                )
            })
        })
}

/// What a project row opens: its T3 project, else its latest topic in this
/// Пульт, else its index note or folder in the vault.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ProjectTarget {
    T3(String),
    Topic(String),
    Folder(String),
}

fn project_target(
    key: &str,
    project: &RollupProject,
    entry: Option<&T3Entry>,
    fold: Option<&Fold>,
) -> Option<ProjectTarget> {
    if let Some(entry) = entry {
        return Some(ProjectTarget::T3(entry.id.clone()));
    }
    let topic = fold.and_then(|fold| {
        fold.projects
            .iter()
            .filter(|folded| folded.project == key)
            .flat_map(|folded| folded.topics.iter())
            .max_by_key(|topic| view::parse_at(&topic.last_at))
            .map(|topic| topic.id.clone())
    });
    topic.map(ProjectTarget::Topic).or_else(|| {
        project
            .folder
            .as_deref()
            .map(|folder| folder.trim().trim_matches('/'))
            .filter(|folder| {
                !folder.is_empty()
                    && Path::new(folder)
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_)))
            })
            .map(|folder| ProjectTarget::Folder(folder.to_owned()))
    })
}

fn open_project_target<H: Host>(
    host: &mut H,
    target: &ProjectTarget,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    match target {
        ProjectTarget::T3(id) => super::super::enter_t3_project(host, id, window, cx),
        ProjectTarget::Topic(topic) => {
            host.navigation_mut().t3.dashboard.topic = Some(topic.clone());
            cx.notify();
        }
        ProjectTarget::Folder(folder) => {
            let index = format!("{folder}/@index.md");
            let has_index = host
                .vault()
                .markdown_entries()
                .any(|entry| entry.path == index);
            if has_index {
                host.open_dashboard_note(&index, window, cx);
            } else {
                host.open_project_files(Some(folder), window, cx);
            }
        }
    }
}

fn project_row<H: Host>(
    key: &str,
    name: String,
    meta: String,
    target: Option<ProjectTarget>,
    cx: &mut Context<H>,
) -> impl IntoElement {
    let palette = okilum_shell_kit::brand::palette(cx);
    let row = item_row::<H>(None, name, Some(meta), cx);
    div()
        .id(SharedString::from(format!("grove-project-{key}")))
        .child(row)
        .when_some(target, |row, target| {
            row.cursor_pointer()
                .hover(|row| row.text_color(palette.link))
                .on_click(cx.listener(move |host: &mut H, _, window, cx| {
                    open_project_target(host, &target, window, cx);
                }))
        })
}

fn projects_card<H: Host>(
    rollup: &Rollup,
    resolved: &BTreeMap<&str, (String, Option<&T3Entry>)>,
    fold: Option<&Fold>,
    cx: &mut Context<H>,
) -> gpui::Div {
    let rows = view::rollup_projects(rollup);
    let palette = okilum_shell_kit::brand::palette(cx);
    let resolve = |key: &str, project: &RollupProject| {
        resolved
            .get(key)
            .cloned()
            .unwrap_or_else(|| (project.display_title(key).to_owned(), None))
    };
    let mut active = Vec::new();
    for (key, project) in rows.active {
        let (name, entry) = resolve(key, project);
        active.push(project_row::<H>(
            key,
            name,
            format!("{} срочно · {} открыто", project.blocking, project.open),
            project_target(key, project, entry, fold),
            cx,
        ));
    }
    let mut idle = Vec::new();
    for (key, project) in rows.idle {
        let (name, entry) = resolve(key, project);
        idle.push(project_row::<H>(
            key,
            name,
            "простой · нет открытых".to_owned(),
            project_target(key, project, entry, fold),
            cx,
        ));
    }
    let idle_count = idle.len();
    card(
        "Проекты",
        format!("{} срочно · {} открыто", rollup.blocking, rollup.open),
        cx,
    )
    .children(active)
    .when(idle_count > 0, |card| {
        card.child(
            div()
                .pt_2()
                .text_size(px(12.))
                .font_semibold()
                .text_color(palette.text_muted)
                .child(format!("Простой · {idle_count}")),
        )
        .children(idle)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use okilum_t3::ServerIdentity;

    fn entry(id: &str, name: &str, peer: Option<&str>, folder: Option<&Path>) -> T3Entry {
        T3Entry {
            id: id.into(),
            peer: peer.map(|label| ServerIdentity {
                environment_id: format!("env-{label}"),
                label: label.into(),
            }),
            group: catalog::Group::Brain,
            vault_folder: folder.map(Path::to_path_buf),
            vault_root: None,
            vault_name: None,
            linked_vault_issue: None,
            workspace_root: None,
            local_workspace: None,
            sort_name: None,
            cadence: None,
            archived: false,
            repository: None,
            activity: Default::default(),
            threads: Vec::new(),
            project: Project {
                folder: PathBuf::new(),
                name: name.into(),
                kind: okilum_t3::projects::Kind::Knowledge,
                environment: None,
                manager_project: None,
                manager: okilum_t3::projects::Manager::NotStarted,
                appearance: Default::default(),
            },
        }
    }

    fn project(value: serde_json::Value) -> RollupProject {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn grove3582_same_project_on_two_computers_names_each_computer() {
        let mac = entry("local-ok", "OK Player", None, None);
        let server = entry("linked-ok", "OK Player", Some("server"), None);
        let other = entry("local-k", "Karaoke", None, None);
        let local = ServerIdentity {
            environment_id: "env-local".into(),
            label: "local-manager".into(),
        };
        let names = display_names(&[&mac, &server, &other], Some(&local));
        let os = machine_label(&mac, Some(&local));
        assert!(os.ends_with("· local-manager"), "{os}");
        assert_eq!(names["local-ok"], format!("OK Player ({os})"));
        assert_eq!(names["linked-ok"], "OK Player (server)");
        // A project on one computer keeps its plain name.
        assert_eq!(names["local-k"], "Karaoke");
        assert_ne!(names["local-ok"], names["linked-ok"]);
        assert!(machine_label(&mac, None).ends_with("· этот компьютер"));
    }

    #[test]
    fn grove3582_every_rollup_project_row_has_a_target() {
        let karaoke = project(serde_json::json!({
            "open": 1, "blocking": 0, "title": "Sonereli (Karaoke)", "folder": "state/dev/karaoke"
        }));
        let bound = entry("t3-k", "Karaoke", None, None);
        assert_eq!(
            project_target("karaoke", &karaoke, Some(&bound), None),
            Some(ProjectTarget::T3("t3-k".into()))
        );
        // No T3 entry (no .okilum/project.toml): the vault folder still opens.
        assert_eq!(
            project_target("karaoke", &karaoke, None, None),
            Some(ProjectTarget::Folder("state/dev/karaoke".into()))
        );
        let escaping = project(serde_json::json!({
            "open": 0, "blocking": 0, "folder": "../outside"
        }));
        assert_eq!(project_target("x", &escaping, None, None), None);
    }

    #[test]
    fn grove3991_empty_state_and_details_toggle_defaults_collapsed() {
        assert_eq!(CARD_NEEDS_ME, "Нужно от меня");
        assert_eq!(EMPTY_NEEDS_ME, "От тебя ничего не нужно");
        assert_eq!(CARD_IN_PROGRESS, "В работе");

        let mut dashboard = Dashboard::default();
        assert!(!dashboard
            .expanded_details
            .contains("grove-waiting-homelab/t-1"));
        dashboard.toggle_details("grove-waiting-homelab/t-1");
        assert!(dashboard
            .expanded_details
            .contains("grove-waiting-homelab/t-1"));
        dashboard.toggle_details("grove-waiting-homelab/t-1");
        assert!(!dashboard
            .expanded_details
            .contains("grove-waiting-homelab/t-1"));
    }

    #[test]
    fn grove3991_in_progress_lines_persist_past_session_end() {
        let running = Thread {
            id: "t-live".into(),
            project_id: "p1".into(),
            title: "Build dashboard".into(),
            status: "running".into(),
            ..Default::default()
        };
        let live_spec = work_line_for_thread(&running, false);
        assert_eq!(live_spec.status, "в работе");
        assert_eq!(live_spec.task, "Build dashboard");
        assert_eq!(live_spec.summary, "агент работает");

        let ended = Thread {
            id: "t-ended".into(),
            project_id: "p1".into(),
            title: "Unclosed task".into(),
            status: "completed".into(),
            settled: false,
            ..Default::default()
        };
        let ended_spec = work_line_for_thread(&ended, true);
        assert_eq!(ended_spec.status, "открыта");
        assert_eq!(ended_spec.task, "Unclosed task");
        assert!(ended_spec.summary.contains("сессия завершена"));

        let overdue_item: Item = serde_json::from_value(serde_json::json!({
            "schema": "control-plane-items/v1",
            "id": "01M90DWJ0000000000000000P1",
            "rev": 1,
            "at": "2026-12-17T10:00:00Z",
            "project": "ok-player",
            "topic": {"id": "ok-player/t-proof", "title": "Release check"},
            "kind": "incident",
            "status": "open",
            "blocking": false,
            "title": "PROOF не выполнен к сроку: pr-merged demo/repo#42",
            "reply": {"kind": "t3_thread", "env": "local", "thread_id": "t-gone"}
        }))
        .unwrap();
        let item_spec = work_line_for_item("Release check", &overdue_item);
        assert_eq!(item_spec.status, "просрочено");
        assert_eq!(item_spec.task, "Release check");
        assert_eq!(item_spec.summary, "PR не слит · проверить результат");
        assert_eq!(item_thread_id(&overdue_item), Some("t-gone"));
    }

    fn item(value: serde_json::Value) -> Item {
        let mut base = serde_json::json!({
            "schema": "control-plane-items/v1",
            "id": "01M90DWJ0000000000000000P2",
            "rev": 1,
            "at": "2026-12-17T10:00:00Z",
            "project": "okilum",
            "topic": {"id": "okilum/t-x"},
            "kind": "question",
            "status": "open",
            "blocking": false,
            "title": "x"
        });
        base.as_object_mut()
            .unwrap()
            .extend(value.as_object().unwrap().clone());
        serde_json::from_value(base).unwrap()
    }

    fn visible(spec: &WorkLineSpec) -> String {
        format!("{} | {} · {}", spec.status, spec.task, spec.summary)
    }

    #[test]
    fn grove3991_in_progress_lines_hide_overseer_proof_syntax() {
        // The two lines seen on idunn 0.1.8585.
        let ok_player = item(serde_json::json!({
            "title": "PROOF не выполнен к сроку: pr-merged ok-player/app#41",
        }));
        let spec = work_line_for_item("OK Player: macOS version", &ok_player);
        assert_eq!(spec.status, "просрочено");
        assert_eq!(spec.task, "OK Player: macOS version");
        assert_eq!(spec.summary, "PR не слит · проверить результат");

        let manager = item(serde_json::json!({
            "title": "PROOF не выполнен к сроку: thread-done okilum#3843-review",
        }));
        let spec = work_line_for_item("Okilum manager (с 09.12)", &manager);
        assert_eq!(spec.task, "Okilum manager (с 09.12)");
        assert_eq!(spec.summary, "ждёт подтверждения результата");

        // A slug-only topic and a bare proof leave a readable task.
        let spec = work_line_for_item("okilum/t-x", &manager);
        assert_eq!(spec.task, "Задача без названия");

        // Proof tokens inside ordinary titles and thread titles go too.
        let running = item(serde_json::json!({
            "title": "Release notes · PROOF: pr-merged okilum#12 · thread-done okilum#3843-review",
        }));
        assert_eq!(work_line_for_item("", &running).task, "Release notes");
        let thread = Thread {
            id: "t".into(),
            title: "Ship build thread-done okilum#3843-review".into(),
            status: "running".into(),
            ..Default::default()
        };
        assert_eq!(work_line_for_thread(&thread, false).task, "Ship build");

        for spec in [
            work_line_for_item("OK Player: macOS version", &ok_player),
            work_line_for_item("Okilum manager (с 09.12)", &manager),
            work_line_for_item("", &running),
            work_line_for_thread(&thread, true),
        ] {
            let line = visible(&spec);
            for raw in [
                "pr-merge",
                "thread-done",
                "PROOF",
                "#3843",
                "#41",
                "агент · ",
            ] {
                assert!(!line.contains(raw), "{raw:?} in {line:?}");
            }
        }
        // `PR #12` stays: it is not a repo-qualified proof token.
        assert_eq!(
            human_title("Review PR #12").as_deref(),
            Some("Review PR #12")
        );
    }

    fn queue_item(value: serde_json::Value) -> QueueStateItem {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn grove3991_launch_queue_lines_dedupe_against_live_threads() {
        let items = vec![
            queue_item(serde_json::json!({
                "operation_id": "op-live", "project": "ceramics", "status": "running",
                "thread_id": "t-live", "title": "Duplicate of a live thread"
            })),
            queue_item(serde_json::json!({
                "operation_id": "op-run", "project": "ceramics", "status": "running",
                "thread_id": "t-elsewhere", "title": "Glaze test"
            })),
            queue_item(serde_json::json!({
                "operation_id": "op-none", "project": "ceramics",
                "status": "completed_no_result", "thread_id": "t-ended",
                "next_step": "Выбрать кодек", "result_present": false
            })),
            queue_item(serde_json::json!({
                "operation_id": "op-q", "project": "ceramics", "status": "queued", "title": "Kiln log"
            })),
            queue_item(serde_json::json!({
                "operation_id": "op-s", "project": "ceramics", "status": "starting", "title": "Boot"
            })),
            queue_item(serde_json::json!({
                "operation_id": "op-done", "project": "ceramics", "status": "completed",
                "result_present": true, "result_summary": "PR #3 merged", "title": "Done"
            })),
            queue_item(serde_json::json!({
                "operation_id": "op-stop", "project": "ceramics", "status": "stopped", "title": "Stopped"
            })),
        ];
        let claimed = queue_claimed_threads(&items);
        assert_eq!(claimed, BTreeSet::from(["t-ended"]));
        let shown = BTreeSet::from(["t-live"]);
        let titles = BTreeMap::from([("t-ended", "Codec decision".to_owned())]);
        let lines: Vec<_> = queue_work_lines(&items, &shown, &titles)
            .into_iter()
            .map(|(item, spec)| (item.operation_id.as_str(), visible(&spec)))
            .collect();
        assert_eq!(
            lines,
            vec![
                (
                    "op-run",
                    "в работе | Glaze test · агент работает".to_owned()
                ),
                (
                    "op-none",
                    "нет результата | Codec decision · дальше: Выбрать кодек".to_owned()
                ),
                ("op-q", "в очереди | Kiln log · ждёт запуска".to_owned()),
                ("op-s", "запускается | Boot · сессия запускается".to_owned()),
            ]
        );
    }

    /// Oleg's 18.12 shape: blockers from 5 and 7 December, an overseer copy of
    /// one of them, and this morning's decision.
    #[test]
    fn grove3582_first_screen_puts_new_decisions_above_week_old_blockers() {
        let line = |id: &str, at: &str, topic: &str, title: &str, blocking: bool| {
            serde_json::json!({
                "schema": "control-plane-items/v1", "id": id, "rev": 1, "at": at,
                "project": "finance", "topic": {"id": topic}, "kind": "question",
                "status": "open", "blocking": blocking, "title": title,
                "reply": {"kind": "t3_thread", "env": "local", "thread_id": "t"}
            })
            .to_string()
        };
        let log = [
            line(
                "01M90DWJ0000000000000000A1",
                "2026-12-05T05:54:00Z",
                "finance/t-cal",
                "Сверить списание в CAL?",
                true,
            ),
            line(
                "01M90DWJ0000000000000000A2",
                "2026-12-07T10:11:00Z",
                "finance/t-cursor",
                "Разрешить списание за Cursor?",
                true,
            ),
            line(
                "01M90DWJ0000000000000000A3",
                "2026-12-10T10:00:00Z",
                "finance/t-cal-2",
                "OVERSEER: Сверить списание в CAL?",
                true,
            ),
            line(
                "01M90DWJ0000000000000000A4",
                "2026-12-18T09:00:00Z",
                "finance/t-new",
                "Выбрать план?",
                false,
            ),
            line(
                "01M90DWJ0000000000000000A5",
                "2026-12-18T07:00:00Z",
                "finance/t-new-b",
                "Решить сегодня?",
                true,
            ),
        ]
        .join("\n");
        let fold = okilum_core::control_plane::fold_logs([(
            "state/dev/finance/ops/items/2026-12.jsonl",
            log.as_bytes(),
        )]);
        let now = view::parse_at("2026-12-18T13:41:00Z").unwrap();
        let rows = first_screen_order(view::actionable_waiting_topics(&fold), now);
        let order: Vec<_> = rows
            .iter()
            .map(|(row, copies)| (row.topic.id.as_str(), *copies))
            .collect();
        assert_eq!(
            order,
            vec![
                // Fresh first: today's blocker, then today's question.
                ("finance/t-new-b", 1),
                ("finance/t-new", 1),
                // Old: the CAL blocker once, its newest copy, counted twice.
                ("finance/t-cal-2", 2),
                ("finance/t-cursor", 1),
            ]
        );
        let mut old = OldSummary::default();
        for (row, _) in rows
            .iter()
            .filter(|(row, _)| !view::is_fresh(&row.latest.item.at, now))
        {
            old.add(row.blocking > 0, view::parse_at(&row.latest.item.at));
        }
        old.add(false, view::parse_at("2026-12-09T10:00:00Z"));
        let label = old.waiting_label();
        assert!(
            label.starts_with("Старше 2 дней: 2 срочно · 1 другой · с "),
            "{label}"
        );
        assert!(OldSummary {
            rows: 25,
            blocking: 0,
            oldest: None
        }
        .running_label()
        .ends_with(": 25"));
    }

    #[test]
    fn grove3991_needs_me_buttons_name_their_outcome() {
        let two = item(serde_json::json!({
            "kind": "decision",
            "options": [{"key": "a", "label": "A"}, {"key": "b", "label": "B"}]
        }));
        assert_eq!(
            topic_action(&two, true),
            ("Выбрать вариант", Some("2 варианта".to_owned()))
        );
        let five = item(serde_json::json!({
            "options": (0..5).map(|i| serde_json::json!({"key": i.to_string(), "label": "x"})).collect::<Vec<_>>()
        }));
        assert_eq!(topic_action(&five, true).1.as_deref(), Some("5 вариантов"));
        let one = item(serde_json::json!({"options": [{"key": "ok", "label": "OK"}]}));
        assert_eq!(topic_action(&one, true).0, "Подтвердить");
        let decision = item(serde_json::json!({"kind": "decision"}));
        assert_eq!(topic_action(&decision, true).0, "Принять решение");
        let question = item(serde_json::json!({"kind": "question"}));
        assert_eq!(topic_action(&question, true).0, "Открыть и ответить");
        let incident = item(serde_json::json!({"kind": "incident"}));
        assert_eq!(topic_action(&incident, false).0, "Открыть разбор");
        assert_eq!(thread_action_label(false), "Открыть и ответить");
        assert_eq!(thread_action_label(true), "Открыть разбор");
        for item in [&two, &five, &one, &decision, &question, &incident] {
            for can_answer in [true, false] {
                assert_ne!(topic_action(item, can_answer).0, "Ответить");
            }
        }
    }
}
