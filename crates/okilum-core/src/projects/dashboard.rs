//! Read-only dashboard projection for the selected project folder.
use crate::agent_skills::{self, Provider, Snapshot};
use crate::note_templates::{open_folder, read_file};
use crate::now_feed::{LoadOutcome, NowFeed};
use crate::render::{atx_heading, heading_section, strip_inline_markdown, without_frontmatter};
use crate::vault::note_path;
use regex::Regex;
use std::cmp::Reverse;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;
use walkdir::WalkDir;

const RECENT_NOTES: usize = 3;
const QUESTIONS_PATH: &str = "ops/oleg-questions.md";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sources {
    state: PathBuf,
    log: Option<PathBuf>,
}

#[derive(Default)]
pub struct Blocks {
    pub goal: Option<String>,
    pub builds: Vec<String>,
    /// The daily note the builds come from, for the «daily ↗» chip.
    pub daily: Option<NoteRow>,
    pub questions: Option<Questions>,
    /// The question file exists but could not be read (#4233), so no
    /// `questions` does not mean that there are none.
    pub questions_unread: bool,
    pub reviews: Vec<NoteRow>,
    pub notes: Vec<NoteRow>,
    /// The instruction stack an agent of this project loads (#3488): the
    /// vault-root contract and every `AGENTS.md` from the vault root down to
    /// the project folder, with their imports. `None` until loaded.
    pub rules: Option<crate::agent_rules::RuleStack>,
    pub skills: Option<Snapshot>,
    /// The overseer's items for this folder's projects (#3578), folded from
    /// every `ops/items/` log in the vault. `None` until loaded.
    pub control_plane: Option<crate::control_plane::Fold>,
}

impl Blocks {
    /// `self` read after `previous`: when the vault or its item logs could not
    /// be read at all, what was read before stays, next to the new problems
    /// (#4233). A successful read replaces everything, also with nothing.
    pub fn after(mut self, mut previous: Blocks) -> Blocks {
        if self.questions_unread {
            self.questions = previous.questions.take();
        }
        let Some(fold) = self
            .control_plane
            .as_mut()
            .filter(|fold| fold.read_failed())
        else {
            return self;
        };
        // `rules` is set by every load that reached the vault.
        let vault_read = self.rules.is_some();
        if let Some(kept) = previous.control_plane.as_mut() {
            kept.problems = std::mem::take(&mut fold.problems);
            if vault_read {
                self.control_plane = previous.control_plane;
            } else {
                return previous;
            }
        }
        self
    }
}

pub struct Questions {
    pub path: String,
    /// Lines of `## Open` that still wait for an answer.
    pub items: Vec<String>,
    /// Lines of `## Open` already marked answered or closed in place
    /// (`**ANSWERED 16.12 …**`); the Пульт lists them behind «Earlier» (#3582).
    pub earlier: Vec<String>,
}

pub struct NoteRow {
    pub path: String,
    pub title: String,
    /// Last modification, where the row is a recent note.
    pub modified: Option<std::time::SystemTime>,
}

impl Sources {
    pub fn new(root: &Path, folder: &Path) -> Option<Self> {
        let state = folder.strip_prefix(root).ok()?;
        if state
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            return None;
        }
        let log = if state.as_os_str().is_empty() {
            Some(PathBuf::from("log"))
        } else {
            state.strip_prefix("state").ok().and_then(|context| {
                matches!(context.components().count(), 1 | 2)
                    .then(|| Path::new("log").join(context))
            })
        };
        Some(Self {
            state: state.to_owned(),
            log,
        })
    }

    fn folders(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.state.as_path()).chain(self.log.as_deref())
    }

    fn contains_note(&self, path: &Path) -> bool {
        self.folders().any(|folder| {
            if folder.as_os_str().is_empty() {
                path.components().count() == 1
            } else {
                path.starts_with(folder)
            }
        })
    }

    pub fn is_vault_root(&self) -> bool {
        self.state.as_os_str().is_empty()
    }

    pub fn changed(&self, changes: &crate::Changes) -> bool {
        let questions = self.state.join(QUESTIONS_PATH);
        crate::now_feed::snapshot_changed(changes)
            || changes
                .changed
                .iter()
                .chain(&changes.removed)
                .chain(&changes.directories)
                .any(|path| is_item_log(path))
            || changes.changed.iter().chain(&changes.removed).any(|path| {
                // Agent documents include ancestor rules and SKILL.md files,
                // which can live outside the project folder.
                crate::agent_imports::is_agent_document(path) || {
                    let path = Path::new(path);
                    self.contains_note(path) || path == questions
                }
            })
            || changes.directories.iter().any(|path| {
                let path = Path::new(path);
                self.folders().any(|folder| {
                    folder.starts_with(path)
                        || (!folder.as_os_str().is_empty() && path.starts_with(folder))
                }) || questions.starts_with(path)
                    || self.state.ancestors().any(|scope| {
                        Provider::ALL.into_iter().any(|provider| {
                            let skills = scope.join(provider.folder()).join("skills");
                            skills.starts_with(path) || path.starts_with(&skills)
                        })
                    })
            })
    }

    pub fn load(&self, root: &Path) -> Blocks {
        let root = match root.canonicalize() {
            Ok(root) => root,
            // Not «no items»: the fold carries the failure (#4233).
            Err(_) => {
                return Blocks {
                    control_plane: Some(crate::control_plane::load_fold(root)),
                    ..Blocks::default()
                }
            }
        };
        let goal = read_note(&root, &self.state.join("@index.md"))
            .or_else(|| read_note(&root, &self.state.join("@Index.md")))
            .as_deref()
            .and_then(stage_goal);
        let question_file = self.state.join(QUESTIONS_PATH);
        let question_source = try_read_note(&root, &question_file);
        let questions_unread = question_source.is_err();
        let questions = question_source.ok().flatten().and_then(|source| {
            let (items, earlier) = open_questions(&source);
            (!items.is_empty() || !earlier.is_empty()).then(|| Questions {
                path: note_path(&question_file),
                items,
                earlier,
            })
        });
        let daily_path = self
            .log
            .as_ref()
            .and_then(|log| newest_daily(&root, &log.join("daily")));
        let builds = daily_path
            .as_ref()
            .and_then(|daily| read_note(&root, daily))
            .map_or_else(Vec::new, |daily| beta_builds(&daily));
        let daily = daily_path
            .filter(|_| !builds.is_empty())
            .map(|path| NoteRow {
                title: path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().chars().take(10).collect())
                    .unwrap_or_default(),
                path: note_path(&path),
                modified: None,
            });
        let reviews = match NowFeed::load(&root) {
            LoadOutcome::Ready(feed) => feed
                .ready_to_review()
                .filter(|item| self.contains_note(Path::new(&item.source_path)))
                .map(|item| NoteRow {
                    path: item.source_path.clone(),
                    title: item.title.clone(),
                    modified: None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let project = root.join(&self.state);
        Blocks {
            goal,
            builds,
            daily,
            questions,
            questions_unread,
            reviews,
            notes: self.recent_notes(&root),
            rules: Some(crate::agent_rules::discover(&root, &project)),
            skills: Some(agent_skills::discover(&root, &project, &[])),
            control_plane: Some(self.control_plane(&root)),
        }
    }

    /// Items of this folder's projects; the vault root keeps every project.
    fn control_plane(&self, root: &Path) -> crate::control_plane::Fold {
        let mut fold = crate::control_plane::load_fold(root);
        crate::control_plane::view::retain_folder(&mut fold, &self.state);
        fold
    }

    fn recent_notes(&self, root: &Path) -> Vec<NoteRow> {
        let mut notes: Vec<_> = self
            .folders()
            .filter_map(|folder| {
                let mut walk = WalkDir::new(local_dir(root, folder)?).follow_root_links(false);
                // At the vault root, include its own notes and walk log separately.
                if folder.as_os_str().is_empty() {
                    walk = walk.max_depth(1);
                }
                Some(walk)
            })
            .flat_map(|walk| {
                walk.into_iter().filter_entry(|entry| {
                    entry.depth() == 0 || !entry.file_name().to_string_lossy().starts_with('.')
                })
            })
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let path = entry.path();
                if !entry.file_type().is_file() || !is_markdown(path) {
                    return None;
                }
                let modified = entry.metadata().ok()?.modified().ok()?;
                let path = path.strip_prefix(root).ok()?;
                let row = NoteRow {
                    path: note_path(path),
                    title: path.file_stem()?.to_string_lossy().into_owned(),
                    modified: Some(modified),
                };
                Some((modified, row))
            })
            .collect();
        notes.sort_unstable_by(|(left_time, left), (right_time, right)| {
            right_time
                .cmp(left_time)
                .then_with(|| left.path.cmp(&right.path))
        });
        notes
            .into_iter()
            .take(RECENT_NOTES)
            .map(|(_, row)| row)
            .collect()
    }
}

/// A control-plane item log or a folder on its way (`…/ops/items/…`).
fn is_item_log(path: &str) -> bool {
    let path = Path::new(path);
    let parts: Vec<_> = path.components().collect();
    parts.windows(2).any(|pair| {
        matches!(pair, [Component::Normal(ops), Component::Normal(items)] if *ops == "ops" && *items == "items")
    }) || path.ends_with("ops")
}

fn read_note(root: &Path, path: &Path) -> Option<String> {
    try_read_note(root, path).ok()?
}

/// `Ok(None)` when there is no such note, an error when it cannot be read.
fn try_read_note(root: &Path, path: &Path) -> anyhow::Result<Option<String>> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return Ok(None);
    };
    match open_folder(root, folder)? {
        Some(folder) => read_file(&folder, name),
        None => Ok(None),
    }
}

fn local_dir(root: &Path, relative: &Path) -> Option<PathBuf> {
    let folder = root.join(relative);
    (folder.canonicalize().ok()? == folder && folder.is_dir()).then_some(folder)
}

fn is_markdown(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

fn newest_daily(root: &Path, folder: &Path) -> Option<PathBuf> {
    let dir = local_dir(root, folder)?;
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            if !entry.file_type().ok()?.is_file() || !is_markdown(&path) {
                return None;
            }
            let name = path.file_stem()?.to_str()?;
            let date = name.get(..10)?;
            // The same directory can hold dated owner reports and delivery notes.
            if !matches!(&name[10..], "" | "-daily") {
                return None;
            }
            let date = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
            Some((date, Reverse(name.len()), path))
        })
        .max()
        .and_then(|(_, _, path)| path.strip_prefix(root).ok().map(Path::to_owned))
}

fn prose_lines(body: &str) -> impl Iterator<Item = &str> {
    let spans = crate::prose::prose_spans(body);
    let mut offset = 0;
    body.split_inclusive('\n').filter_map(move |line| {
        let at = offset;
        offset += line.len();
        let span = spans.get(spans.partition_point(|span| span.end <= at))?;
        span.contains(&at).then_some(line.trim_end())
    })
}

fn stage_goal(source: &str) -> Option<String> {
    static GOAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[.!?]\s+)(?:stage goal|goal|цель(?: этапа)?)\s*[:—–-]\s*(.+)")
            .unwrap()
    });
    let body = without_frontmatter(source);
    for title in ["Stage goal", "Goal", "Цель этапа", "Цель"] {
        if let Some(section) = heading_section(body, title) {
            if let Some(line) = prose_lines(&section).skip(1).find_map(prose_text) {
                return Some(first_sentence(&line).to_owned());
            }
        }
    }
    let mut intro = None;
    let mut in_intro = true;
    for line in prose_lines(body) {
        if atx_heading(line).is_some_and(|(level, _)| level == 2) {
            in_intro = false;
        }
        if let Some(text) = prose_text(line) {
            if let Some(goal) = GOAL.captures(&text) {
                return Some(first_sentence(goal[1].trim()).to_owned());
            }
            if in_intro && intro.is_none() {
                intro = Some(first_sentence(&text).to_owned());
            }
        }
    }
    intro
}

fn prose_text(line: &str) -> Option<String> {
    let line = line.trim();
    if line.starts_with(['#', '>', '<', '|']) {
        return None;
    }
    let text = strip_inline_markdown(line);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    text.chars().any(char::is_alphanumeric).then_some(text)
}

fn first_sentence(line: &str) -> &str {
    line.match_indices(['.', '!', '?'])
        .find_map(|(end, _)| (line.as_bytes().get(end + 1) == Some(&b' ')).then(|| &line[..=end]))
        .unwrap_or(line)
}

/// The list items of `## Open`: still open, and already answered in place.
fn open_questions(source: &str) -> (Vec<String>, Vec<String>) {
    let Some(section) = heading_section(without_frontmatter(source), "Open") else {
        return (Vec::new(), Vec::new());
    };
    let mut open = Vec::new();
    let mut earlier = Vec::new();
    for line in prose_lines(&section) {
        let Some(text) = line.strip_prefix("- ").map(str::trim) else {
            continue;
        };
        if ["~~", "[x]", "[X]"]
            .into_iter()
            .any(|prefix| text.starts_with(prefix))
        {
            continue;
        }
        let text = text.strip_prefix("[ ] ").unwrap_or(text);
        let settled = is_settled_question(text);
        let text = match text.strip_prefix('[').and_then(|tag| tag.split_once(']')) {
            Some((tag, rest)) if !tag.starts_with('[') && !rest.starts_with(['(', '[']) => {
                rest.trim_start()
            }
            _ => text,
        };
        if let Some(text) = prose_text(text) {
            if settled { &mut earlier } else { &mut open }.push(text);
        }
    }
    (open, earlier)
}

/// A question the manager already settled in place: a bold marker such as
/// `**ANSWERED 16.12 …**`, `**CLOSED WITHOUT NEW OLEG ASK …**` or
/// `**Answered 04.12 …**`. Plain words («the 14 closed issues») do not count.
fn is_settled_question(raw: &str) -> bool {
    static MARKER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\*\*\s*(?:answered|closed|resolved|withdrawn|отвечено|закрыто|решено)\b")
            .unwrap()
    });
    MARKER.is_match(raw)
}

fn beta_builds(source: &str) -> Vec<String> {
    static HEADING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(#{1,6})\s+(?:[A-Z0-9]+[.)]\s+)?(?:latest\s+)?(?:beta|бета)\b").unwrap()
    });
    static MARKER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(?:latest\s+)?(?:beta|бета)\b").unwrap());
    static PLATFORM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(Linux|macOS|Mac|Windows)\s*[:=]?\s*(\d+(?:\.\d+)*)\b").unwrap()
    });
    let mut beta_section = None;
    let mut beta_indent = None;
    let mut builds = [None, None, None];
    for line in prose_lines(without_frontmatter(source)) {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            let level = trimmed.bytes().take_while(|byte| *byte == b'#').count();
            if beta_section.is_some_and(|active| level <= active) {
                beta_section = None;
            }
            if HEADING.is_match(trimmed) {
                beta_section = Some(level);
            }
            beta_indent = None;
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        let indent = line.len() - trimmed.len();
        let text = strip_inline_markdown(trimmed).replace('`', "");
        if beta_indent.is_some_and(|active| indent <= active) {
            beta_indent = None;
        }
        let marker = MARKER.is_match(&text);
        if marker {
            beta_indent = Some(indent);
        }
        let captures = PLATFORM.captures_iter(&text);
        for row in captures.filter(|row| {
            marker
                || ((beta_section.is_some() || beta_indent.is_some())
                    && row.get(0).is_some_and(|whole| whole.start() == 0))
        }) {
            let (slot, platform) = match row[1].to_ascii_lowercase().as_str() {
                "linux" => (0, "Linux"),
                "mac" | "macos" => (1, "Mac"),
                _ => (2, "Windows"),
            };
            builds[slot].get_or_insert_with(|| format!("{platform} {}", &row[2]));
        }
    }
    builds.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// #4233: an unmounted vault keeps what was read before it went away.
    #[test]
    fn a_failed_read_keeps_the_previous_blocks() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("@index.md"),
            "# Demo\n\n## Goal\n\nShip it.\n",
        )
        .unwrap();
        let sources = Sources::new(root.path(), root.path()).unwrap();
        let read = || sources.load(root.path());
        let failed = || sources.load(&root.path().join("unmounted"));
        assert_eq!(read().goal.as_deref(), Some("Ship it."));

        let first = failed().after(Blocks::default());
        assert!(first.control_plane.unwrap().read_failed());
        let kept = failed().after(read());
        assert_eq!(kept.goal.as_deref(), Some("Ship it."));
        assert!(kept.control_plane.unwrap().has_unread_logs());
        let back = read().after(failed());
        assert!(!back.control_plane.unwrap().has_unread_logs());
    }

    /// #4233: an unreadable question file is not «no questions».
    #[test]
    fn an_unreadable_question_file_keeps_the_previous_questions() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("state/dev/demo");
        let file = folder.join(QUESTIONS_PATH);
        let sources = Sources::new(root.path(), &folder).unwrap();
        let read = || sources.load(root.path());
        assert!(
            !read().questions_unread,
            "no folder and no file is no failure"
        );

        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "## Open\n- Choose a colour.\n").unwrap();
        let first = read();
        fs::write(&file, [0xff, 0xfe]).unwrap();
        let failed = read();
        assert!(failed.questions_unread && failed.questions.is_none());
        let kept = failed.after(first);
        assert_eq!(kept.questions.as_ref().unwrap().items, ["Choose a colour."]);
        assert!(kept.questions_unread);

        fs::remove_file(&file).unwrap();
        let gone = read().after(kept);
        assert!(gone.questions.is_none() && !gone.questions_unread);
    }

    #[test]
    fn pult_3582_answered_questions_leave_the_open_list() {
        let source = "# Q\n## Open\n\n\
- [manager, #1] Merge PR? — Yes / No — **ANSWERED 16.12 07:43 (Oleg): yes.**\n\
- [manager, #2] Review the 14 closed issues? — Yes / No\n\
- [manager, #3] Ship? — **CLOSED WITHOUT NEW OLEG ASK (16.12):** class approval.\n\
- [pump, #4] Approve layout? — **Answered 04.12: да.**\n\
## Resolved\n- Archive only.\n";
        let (open, earlier) = open_questions(source);
        assert_eq!(open, ["Review the 14 closed issues? — Yes / No"]);
        assert_eq!(earlier.len(), 3, "{earlier:?}");
        assert!(earlier[0].starts_with("Merge PR?"));
        assert!(earlier.iter().all(|line| !line.contains("Archive only")));
    }

    #[test]
    fn rules_3488_load_the_project_stack_and_reload_on_any_agent_file() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("state/demo")).unwrap();
        fs::write(root.join("@AgentContract.md"), "# Contract\n").unwrap();
        fs::write(root.join("AGENTS.md"), "@./@AgentContract.md\n").unwrap();
        fs::write(root.join("state/demo/AGENTS.md"), "# Demo rules\n").unwrap();
        let sources = Sources::new(root, &root.join("state/demo")).unwrap();

        let rules = sources.load(root).rules.unwrap();
        let paths: Vec<_> = rules
            .layers
            .iter()
            .filter(|layer| layer.source.is_some())
            .map(|layer| note_path(&layer.path))
            .collect();
        assert_eq!(
            paths,
            ["@AgentContract.md", "AGENTS.md", "state/demo/AGENTS.md"]
        );
        assert!(rules.approximate_tokens() > 0);

        // An ancestor outside the project folder still reloads the card; an
        // ordinary note there does not.
        let changed = |path: &str| crate::Changes {
            changed: [path.to_owned()].into(),
            ..Default::default()
        };
        assert!(sources.changed(&changed("state/AGENTS.md")));
        assert!(sources.changed(&changed("@AgentContract.md")));
        assert!(!sources.changed(&changed("state/other/plan.md")));
    }

    #[test]
    fn ancestor_skills_load_and_invalidate_the_project_dashboard() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let scope = "state/.claude/skills";
        let source = format!("{scope}/release/SKILL.md");
        fs::create_dir_all(root.join("state/demo")).unwrap();
        fs::create_dir_all(root.join(scope).join("release")).unwrap();
        fs::write(root.join(&source), "Prepare a release.").unwrap();
        let sources = Sources::new(root, &root.join("state/demo")).unwrap();

        let skills = sources.load(root).skills.unwrap();
        assert_eq!(skills.skills.len(), 1);
        assert_eq!(skills.skills[0].source, Path::new(&source));
        assert!(sources.changed(&crate::Changes {
            changed: [source.clone()].into(),
            ..Default::default()
        }));
        assert!(sources.changed(&crate::Changes {
            removed: [source].into(),
            ..Default::default()
        }));
        assert!(sources.changed(&crate::Changes {
            directories: [scope.to_owned()].into(),
            ..Default::default()
        }));
        assert!(!sources.changed(&crate::Changes {
            directories: ["state/other/.claude/skills".to_owned()].into(),
            ..Default::default()
        }));
    }
}
