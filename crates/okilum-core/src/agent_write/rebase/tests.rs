use super::*;

const NOTE: &str = "n.md";

struct Env {
    _temp: tempfile::TempDir,
    vault: PathBuf,
    state: PathBuf,
}

impl Env {
    fn new(source: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let (vault, state) = (temp.path().join("vault"), temp.path().join("state"));
        fs::create_dir_all(&vault).unwrap();
        fs::write(vault.join(NOTE), source).unwrap();
        Self {
            _temp: temp,
            vault,
            state,
        }
    }

    /// A store of its own per call, like a restarted app.
    fn store(&self) -> AgentWriteStore {
        AgentWriteStore::open(&self.vault, Some(&self.state)).unwrap()
    }

    fn note(&self) -> String {
        fs::read_to_string(self.vault.join(NOTE)).unwrap()
    }

    fn write(&self, text: &str) {
        fs::write(self.vault.join(NOTE), text).unwrap();
    }

    fn propose(&self, edits: &[([usize; 2], &str)]) -> String {
        let edits = edits
            .iter()
            .map(|(byte_range, text)| ByteRangeEdit {
                byte_range: *byte_range,
                replacement: Some((*text).into()),
                replacement_base64: None,
            })
            .collect();
        self.request(None, Some(edits))
    }

    fn request(&self, content: Option<&str>, edits: Option<Vec<ByteRangeEdit>>) -> String {
        self.store()
            .propose_edit(ProposeEditRequest {
                path: NOTE.into(),
                expected_revision: Some(bytes_revision(self.note().as_bytes())),
                content_base64: content.map(|text| STANDARD.encode(text)),
                edits,
                rationale: String::new(),
                sources: vec![],
                operation_id: None,
            })
            .unwrap()
            .proposal_id
    }

    /// Replaces the only occurrence of `word`.
    fn replace(&self, word: &str, text: &str) -> String {
        let note = self.note();
        assert_eq!(note.matches(word).count(), 1, "{word}");
        let start = note.find(word).unwrap();
        self.propose(&[([start, start + word.len()], text)])
    }

    fn accept(&self, id: &str) {
        self.store().accept_proposal(id).unwrap();
        assert_eq!(self.status(id), ProposalStatus::Accepted);
    }

    fn refused(&self, id: &str) {
        let before = self.note();
        let err = self.store().accept_proposal(id).unwrap_err();
        assert_eq!(err.code, AgentWriteErrorCode::Conflict, "{err}");
        assert_eq!(self.status(id), ProposalStatus::Conflict);
        assert_eq!(self.note(), before);
    }

    fn status(&self, id: &str) -> ProposalStatus {
        self.stored(id).status
    }

    fn stored(&self, id: &str) -> AgentProposal {
        serde_json::from_slice(&fs::read(self.file(id)).unwrap()).unwrap()
    }

    fn file(&self, id: &str) -> PathBuf {
        self.store().proposal_path(id)
    }

    fn pending(&self) -> Vec<AgentProposal> {
        self.store().pending_proposals_for_path(NOTE).unwrap()
    }

    /// Accepts `id` and stops, as a killed process would, at `point`.
    fn crash(&self, id: &str, point: CommitPoint) {
        let err = self
            .store()
            .accept_proposal_inner(id, &mut |at| {
                if at == point {
                    return Err(AgentWriteError::new(
                        AgentWriteErrorCode::Indeterminate,
                        "killed",
                    ));
                }
                Ok(())
            })
            .unwrap_err();
        assert!(err.message.contains("killed"), "{err}");
        assert_eq!(self.status(id), ProposalStatus::Pending);
    }
}

fn orders(count: usize) -> Vec<Vec<usize>> {
    if count == 2 {
        return vec![vec![0, 1], vec![1, 0]];
    }
    vec![
        vec![0, 1, 2],
        vec![0, 2, 1],
        vec![1, 0, 2],
        vec![1, 2, 0],
        vec![2, 0, 1],
        vec![2, 1, 0],
    ]
}

/// Every order of accepting one proposal per edit set gives `expected`, and
/// each remaining diff keeps what was accepted before it.
fn any_order(source: &str, edits: &[&[([usize; 2], &str)]], expected: &str) {
    for order in orders(edits.len()) {
        let env = Env::new(source);
        let ids: Vec<String> = edits.iter().map(|edits| env.propose(edits)).collect();
        for index in &order {
            env.accept(&ids[*index]);
            for proposal in env.pending() {
                assert_eq!(
                    proposal.expected_revision,
                    Some(bytes_revision(env.note().as_bytes())),
                    "{order:?}"
                );
            }
        }
        assert_eq!(env.note(), expected, "{order:?}");
    }
}

#[test]
fn two_proposals_of_one_revision_are_accepted_in_any_order() {
    any_order(
        "red and blue\n",
        &[&[([0, 3], "crimson")], &[([8, 12], "sky")]],
        "crimson and sky\n",
    );
}

#[test]
fn three_proposals_of_one_revision_are_accepted_in_any_order() {
    any_order(
        "one two three\n",
        &[
            &[([0, 3], "first")],
            &[([4, 7], "")],
            &[([8, 13], "the third")],
        ],
        "first  the third\n",
    );
}

#[test]
fn insertions_and_deletions_on_both_sides_move_the_middle_edit() {
    // The middle proposal replaces "mid"; the others insert and delete
    // before and after it, one of them on both sides at once.
    any_order(
        "aa bb mid cc dd\n",
        &[
            &[([0, 3], ""), ([10, 10], "NEW ")],
            &[([6, 9], "centre")],
            &[([3, 3], "in "), ([12, 15], "")],
        ],
        "in bb centre NEW cc\n",
    );
}

#[test]
fn multibyte_text_and_crlf_keep_their_exact_bytes() {
    let source = "é один\r\nдва 😀\r\nтри\r\n";
    let at = |word: &str| {
        let start = source.find(word).unwrap();
        [start, start + word.len()]
    };
    any_order(
        source,
        &[
            &[(at("один"), "1")],
            &[(at("😀"), "семь ê")],
            &[(at("три\r\n"), "три\r\nконец\r\n")],
        ],
        "é 1\r\nдва семь ê\r\nтри\r\nконец\r\n",
    );
}

#[test]
fn touching_ranges_do_not_overlap() {
    any_order(
        "abcdef",
        &[&[([0, 2], "12345")], &[([2, 4], "")], &[([4, 6], "Z")]],
        "12345Z",
    );
    // An insertion at the edge of a replaced range stays outside of it.
    any_order(
        "abcdef",
        &[&[([2, 4], "XYZ")], &[([2, 2], "<")], &[([4, 4], ">")]],
        "ab<XYZ>ef",
    );
}

#[test]
fn overlapping_edits_keep_the_conflict() {
    for (first, second) in [
        ([0, 5], [3, 8]),
        ([3, 8], [0, 5]),
        ([2, 4], [0, 8]),
        ([0, 8], [2, 4]),
        ([2, 6], [2, 6]),
        ([2, 6], [4, 4]),
        ([4, 4], [2, 6]),
        // Two insertions at one point: their order would be a guess.
        ([4, 4], [4, 4]),
    ] {
        let env = Env::new("abcdefgh");
        let a = env.propose(&[(first, "X")]);
        let b = env.propose(&[(second, "Y")]);
        let before = env.stored(&b);
        env.accept(&a);
        assert_eq!(env.stored(&b), before, "{first:?} {second:?}");
        env.refused(&b);
    }
}

#[test]
fn one_overlapping_edit_holds_back_its_whole_proposal() {
    let env = Env::new("abcdefgh");
    let a = env.propose(&[([2, 4], "X")]);
    let b = env.propose(&[([0, 1], "Y"), ([3, 5], "Y")]);
    let c = env.propose(&[([6, 7], "Z")]);
    env.accept(&a);
    env.accept(&c);
    assert_eq!(env.note(), "abXefZh");
    env.refused(&b);
}

#[test]
fn an_outside_change_between_two_accepts_is_a_conflict() {
    let env = Env::new("red and blue\n");
    let a = env.replace("red", "crimson");
    let b = env.replace("blue", "sky");
    env.accept(&a);
    env.write("crimson and blue\nmine\n");
    env.refused(&b);
    assert_eq!(env.note(), "crimson and blue\nmine\n");
}

#[test]
fn an_outside_change_before_the_first_accept_moves_nothing() {
    let env = Env::new("red and blue\n");
    let a = env.replace("red", "crimson");
    let b = env.replace("blue", "sky");
    env.write("red and blue\nmine\n");
    env.refused(&a);
    env.refused(&b);
    assert_eq!(env.note(), "red and blue\nmine\n");
}

#[test]
fn a_reject_between_two_accepts_changes_nothing_for_the_others() {
    let env = Env::new("one two three\n");
    let ids = [
        env.replace("one", "1"),
        env.replace("two", "2"),
        env.replace("three", "3"),
    ];
    env.accept(&ids[0]);
    env.store().reject_proposal(&ids[1]).unwrap();
    env.accept(&ids[2]);
    assert_eq!(env.note(), "1 two 3\n");
    assert_eq!(env.status(&ids[1]), ProposalStatus::Rejected);
}

#[test]
fn the_remaining_diff_does_not_undo_the_accepted_edit() {
    let env = Env::new("red\nblue\n");
    let a = env.replace("red", "crimson");
    env.replace("blue", "sky");
    env.accept(&a);
    let pending = env.pending();
    let proposed = pending[0].proposed_text().unwrap();
    assert_eq!(
        compute_line_diff(&env.note(), &proposed),
        vec![
            DiffLine::Context("crimson".into()),
            DiffLine::Removed("blue".into()),
            DiffLine::Added("sky".into()),
        ]
    );
}

#[test]
fn a_crash_at_any_step_of_an_accept_is_finished_after_the_restart() {
    for point in [
        CommitPoint::AfterReplaceBeforeAck,
        CommitPoint::AckedBeforeRebase,
        CommitPoint::OneRebased,
    ] {
        // The next thing after the restart is an Accept of another proposal.
        let env = Env::new("one two three\n");
        let a = env.replace("one", "first");
        let b = env.replace("two", "2");
        let c = env.replace("three", "3");
        env.crash(&a, point);
        assert_eq!(env.note(), "first two three\n");
        env.accept(&c);
        assert_eq!(env.status(&a), ProposalStatus::Accepted, "{point:?}");
        env.accept(&b);
        assert_eq!(env.note(), "first 2 3\n", "{point:?}");

        // Or the list the app shows, and then the same Accept again.
        let env = Env::new("one two three\n");
        let a = env.replace("one", "first");
        let b = env.replace("two", "2");
        env.crash(&a, CommitPoint::AfterReplaceBeforeAck);
        let pending = env.pending();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].proposal_id, b);
        assert_eq!(pending[0].proposed_text().unwrap(), "first 2 three\n");
        env.accept(&a);
        assert_eq!(env.note(), "first two three\n");
        let err = env.store().reject_proposal(&a).unwrap_err();
        assert_eq!(err.code, AgentWriteErrorCode::InvalidRequest);
    }
}

#[test]
fn an_outside_change_after_a_crash_is_never_overwritten() {
    for point in [
        CommitPoint::AfterReplaceBeforeAck,
        CommitPoint::AckedBeforeRebase,
        CommitPoint::OneRebased,
    ] {
        let env = Env::new("one two\n");
        let a = env.replace("one", "first");
        let b = env.replace("two", "2");
        env.crash(&a, point);
        env.write("first two\nmine\n");
        env.refused(&b);
        assert_eq!(env.note(), "first two\nmine\n", "{point:?}");
    }
}

#[test]
fn an_accept_interrupted_before_the_write_can_still_follow_another_one() {
    let env = Env::new("one two\n");
    let a = env.replace("one", "first");
    let b = env.replace("two", "2");
    // Killed between the intent and the replacement of the note.
    let store = env.store();
    let proposal = env.stored(&a);
    let request = store.accept_request(&proposal).unwrap();
    store
        .save_operation(&OperationRecord {
            schema: OPERATION_SCHEMA.to_owned(),
            preimage_base64: Some(STANDARD.encode("one two\n")),
            previous_revision: proposal.expected_revision.clone(),
            proposed_base64: Some(proposal.proposed_base64.clone()),
            wanted_revision: Some(proposal.proposed_revision.clone()),
            receipt: None,
            conflict: None,
            divergent_observations_base64: Vec::new(),
            request,
        })
        .unwrap();
    assert_eq!(env.pending().len(), 2);
    assert_eq!(env.note(), "one two\n");
    env.accept(&b);
    env.accept(&a);
    assert_eq!(env.note(), "first 2\n");
}

/// The proposal as builds before #4261 declared it.
#[derive(Serialize, Deserialize)]
struct EarlierProposal {
    schema: String,
    proposal_id: String,
    operation_id: String,
    path: String,
    expected_revision: Option<String>,
    proposed_base64: String,
    proposed_revision: String,
    rationale: String,
    #[serde(default)]
    sources: Vec<String>,
    status: ProposalStatus,
    created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_digest: Option<String>,
}

#[test]
fn proposals_without_ranges_are_read_and_keep_the_conflict() {
    // `whole` is stored as whole content, `earlier` by an earlier build.
    let env = Env::new("one two three\n");
    let a = env.replace("one", "first");
    let whole = env.request(Some("one two 3\n"), None);
    let earlier = env.replace("two", "2");
    let old: EarlierProposal =
        serde_json::from_slice(&fs::read(env.file(&earlier)).unwrap()).unwrap();
    fs::write(env.file(&earlier), serde_json::to_vec(&old).unwrap()).unwrap();
    assert_eq!(env.pending().len(), 3);
    env.accept(&a);
    env.refused(&whole);
    env.refused(&earlier);

    // Accepting one of them moves no other proposal either.
    let env = Env::new("one two three\n");
    let whole = env.request(Some("one two 3\n"), None);
    let b = env.replace("one", "first");
    env.accept(&whole);
    env.refused(&b);
    assert_eq!(env.note(), "one two 3\n");
}

#[test]
fn an_earlier_build_reads_a_moved_proposal_as_the_complete_note() {
    let env = Env::new("one two\n");
    let a = env.replace("one", "first");
    let b = env.replace("two", "2");
    env.accept(&a);
    let seen: EarlierProposal = serde_json::from_slice(&fs::read(env.file(&b)).unwrap()).unwrap();
    // All an earlier build uses: the revision to require and the whole note.
    assert_eq!(
        seen.expected_revision,
        Some(bytes_revision(env.note().as_bytes()))
    );
    let proposed = STANDARD.decode(&seen.proposed_base64).unwrap();
    assert_eq!(proposed, b"first 2\n");
    assert_eq!(seen.proposed_revision, bytes_revision(&proposed));
}

#[test]
fn ranges_that_do_not_describe_the_stored_content_are_not_used() {
    let env = Env::new("one two\n");
    let a = env.replace("one", "first");
    let b = env.replace("two", "2");
    let mut proposal = env.stored(&b);
    proposal.edits.as_mut().unwrap()[0].replacement = Some("other".into());
    fs::write(env.file(&b), serde_json::to_vec(&proposal).unwrap()).unwrap();
    env.accept(&a);
    env.refused(&b);
}

#[test]
fn a_retried_propose_returns_the_moved_proposal() {
    let env = Env::new("one two\n");
    let request = ProposeEditRequest {
        path: NOTE.into(),
        expected_revision: Some(bytes_revision(b"one two\n")),
        content_base64: None,
        edits: Some(vec![ByteRangeEdit {
            byte_range: [4, 7],
            replacement: None,
            replacement_base64: Some(STANDARD.encode("2")),
        }]),
        rationale: String::new(),
        sources: vec![],
        operation_id: Some("anchor-2".into()),
    };
    let first = env.store().propose_edit(request.clone()).unwrap();
    let a = env.replace("one", "first");
    env.accept(&a);
    let again = env.store().propose_edit(request).unwrap();
    assert_eq!(again.proposal_id, first.proposal_id);
    env.accept(&first.proposal_id);
    assert_eq!(env.note(), "first 2\n");
}
