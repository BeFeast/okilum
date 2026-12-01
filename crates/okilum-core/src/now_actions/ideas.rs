use super::*;
use crate::ideas_ranked::{self, ActionKind, Idea, LoadOutcome, Proposal};
use std::io::Read;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdeaChoice {
    Yes,
    No,
    Later,
}

impl IdeaChoice {
    pub const ALL: [Self; 3] = [Self::Yes, Self::No, Self::Later];

    pub fn label(self) -> &'static str {
        match self {
            Self::Yes => "Yes",
            Self::No => "No",
            Self::Later => "Later",
        }
    }

    fn value(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::No => "no",
            Self::Later => "later",
        }
    }

    fn text(self, proposal: &Proposal) -> String {
        format!(
            "{} ({}): {}",
            proposal.kind.as_str(),
            proposal.label,
            self.value()
        )
    }
}

#[derive(Clone)]
pub struct IdeaTarget {
    target: Target,
    answers: BTreeMap<Proposal, IdeaChoice>,
}

impl IdeaTarget {
    pub fn path(&self) -> &str {
        self.target.path()
    }

    pub fn answer(&self, proposal: &Proposal) -> Option<IdeaChoice> {
        self.answers.get(proposal).copied()
    }

    pub fn can_answer(&self, proposal: &Proposal, choice: IdeaChoice) -> bool {
        match self.answer(proposal) {
            None => true,
            Some(IdeaChoice::Later) => choice != IdeaChoice::Later,
            Some(_) => false,
        }
    }

    pub fn record(&mut self, receipt: &Receipt, proposal: Proposal, choice: IdeaChoice) {
        if receipt.path() == self.path() {
            self.target = receipt.saved.clone();
            self.answers.insert(proposal, choice);
        }
    }
}

pub fn load_idea_target(root: &Path, idea: &Idea) -> Option<IdeaTarget> {
    if idea.proposed_actions.is_empty() {
        return None;
    }
    let root = root.canonicalize().ok()?;
    load_target(&root, &idea.source_path, &idea.proposed_actions).ok()
}

fn load_target(root: &Path, path: &str, proposals: &[Proposal]) -> Result<IdeaTarget> {
    let file = fs::File::open(bound_path(root, path)?)?;
    let mut source = String::new();
    file.take(now_feed::MAX_BYTES as u64 + 1)
        .read_to_string(&mut source)?;
    ensure!(
        source.len() <= now_feed::MAX_BYTES,
        "Idea note exceeds 2 MiB"
    );
    ensure!(
        !has_lone_cr(&source),
        "The note contains a lone carriage return"
    );
    check_idea_type(&source)?;
    let body = &source[body_start(&source)..];
    let mut answers = BTreeMap::new();
    if let Some(history) = find_section(body, NoteAction::DecideIdea.headings())? {
        let mut choices = BTreeMap::new();
        for proposal in proposals {
            for choice in IdeaChoice::ALL {
                choices.insert(choice.text(proposal), (proposal, choice));
            }
        }
        for offset in history.items {
            if let Some((proposal, choice)) =
                answer_text(line(body, offset)).and_then(|text| choices.get(text))
            {
                answers.entry((*proposal).clone()).or_insert(*choice);
            }
        }
    }
    Ok(IdeaTarget {
        target: Target::capture(path, &source),
        answers,
    })
}

fn answer_text(line: &str) -> Option<&str> {
    let (time, reply) = line.strip_prefix("- ")?.split_once(" — ")?;
    chrono::NaiveDateTime::parse_from_str(&format!("2000 {time}"), "%Y %d.%m %H:%M").ok()?;
    // The owner label may contain a colon. Find the start of the decision text.
    reply.match_indices(": ").find_map(|(offset, separator)| {
        let text = reply[offset + separator.len()..].trim_end_matches(['\r', '\n']);
        ActionKind::ALL
            .iter()
            .any(|kind| {
                text.strip_prefix(kind.as_str())
                    .is_some_and(|tail| tail.starts_with(" ("))
            })
            .then_some(text)
    })
}

fn check_idea_type(source: &str) -> Result<()> {
    let (yaml, _) = crate::render::split_frontmatter(source).context("Missing idea frontmatter")?;
    let fields: serde_yaml::Mapping = serde_yaml::from_str(yaml)?;
    ensure!(
        fields.get("type").and_then(serde_yaml::Value::as_str) == Some("idea"),
        "Choose an idea note"
    );
    Ok(())
}

pub(super) fn with_history(source: &str) -> Result<String> {
    check_idea_type(source)?;
    if find_section(
        &source[body_start(source)..],
        NoteAction::DecideIdea.headings(),
    )?
    .is_some()
    {
        return Ok(source.to_owned());
    }
    let eol = if source
        .lines()
        .next()
        .is_some_and(|line| source[line.len()..].starts_with("\r\n"))
    {
        "\r\n"
    } else {
        "\n"
    };
    let separator = if source.ends_with(eol) { "" } else { eol };
    Ok(format!("{source}{separator}{eol}## History{eol}"))
}

pub fn apply_idea(
    root: &Path,
    drafts: &Path,
    target: &IdeaTarget,
    id: &str,
    proposal: &Proposal,
    choice: IdeaChoice,
    now: DateTime<Utc>,
) -> Result<Receipt> {
    let LoadOutcome::Ready(items) = ideas_ranked::load(root) else {
        bail!("The Ideas snapshot is unavailable");
    };
    ensure!(
        items.iter().any(|idea| idea.id == id
            && idea.source_path == target.path()
            && idea.proposed_actions.contains(proposal)),
        "This proposed action is no longer current"
    );
    ensure!(
        target.can_answer(proposal, choice),
        "This proposed action already has that decision"
    );
    apply_note(
        root,
        drafts,
        &target.target,
        NoteAction::DecideIdea,
        &choice.text(proposal),
        now,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn ideas_ranked_answers_use_revision_checked_history_and_undo() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("vault");
        let drafts = scratch.path().join("drafts");
        let snapshot = root.join(ideas_ranked::SNAPSHOT_PATH);
        fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
        let json =
            include_bytes!("../../../../tests/fixtures/ideas-ranked/@views/out/ideas-ranked.json");
        fs::write(&snapshot, json).unwrap();
        fs::create_dir(root.join("@Schema")).unwrap();
        fs::write(
            root.join("@Schema/people.yaml"),
            "roles:\n  owner:\n    display_name: 'Coordinator: Lab'\n",
        )
        .unwrap();
        let LoadOutcome::Ready(items) = ideas_ranked::load(&root) else {
            panic!("fixture must load");
        };
        let idea = &items[0];
        let path = root.join(&idea.source_path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let before =
            "---\r\ntype: idea\r\nstatus: proposed\r\n---\r\n# Studio\r\n\r\nKeep these bytes";
        fs::write(&path, before).unwrap();
        let load = || load_idea_target(&root, idea).unwrap();
        let target = load();
        let proposal = &idea.proposed_actions[0];
        let sibling = &idea.proposed_actions[1];
        let now = Utc.with_ymd_and_hms(2026, 11, 29, 18, 5, 0).unwrap();
        let apply = |target, proposal, choice| {
            apply_idea(&root, &drafts, target, &idea.id, proposal, choice, now)
        };

        let receipt = apply(&target, proposal, IdeaChoice::Later).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert_eq!(saved, format!(
            "{before}\r\n\r\n## History\r\n\r\n- 29.11 20:05 — Coordinator: Lab: deep-research (Research demand): later\r\n"
        ));
        let refreshed = load();
        assert_eq!(refreshed.answer(proposal), Some(IdeaChoice::Later));
        assert_eq!(refreshed.answer(sibling), None);
        assert!(apply(&refreshed, proposal, IdeaChoice::Later).is_err());
        assert!(apply(&target, sibling, IdeaChoice::Yes).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), saved);

        fs::write(
            &snapshot,
            b"{\"version\":1,\"generated_at\":\"2026-11-29T18:05:00Z\",\"items\":[]}",
        )
        .unwrap();
        assert!(apply(&refreshed, proposal, IdeaChoice::Yes).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), saved);
        fs::write(&snapshot, json).unwrap();
        let approved = apply(&refreshed, proposal, IdeaChoice::Yes).unwrap();
        assert_eq!(load().answer(proposal), Some(IdeaChoice::Yes));
        assert!(apply(&load(), proposal, IdeaChoice::No).is_err());
        assert!(receipt.undo(&root, &drafts).is_err());
        approved.undo(&root, &drafts).unwrap();
        receipt.undo(&root, &drafts).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }
}
