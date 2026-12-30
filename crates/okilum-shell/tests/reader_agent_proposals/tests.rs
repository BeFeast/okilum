use gpui::TestAppContext;
use okilum_core::agent_source::bytes_revision;
use okilum_core::agent_write::{AgentWriteStore, ByteRangeEdit, DiffLine, ProposeEditRequest};
use okilum_shell::reader_agent_proposals_fixture::ProposalReader;

#[gpui::test]
fn the_next_diff_is_ready_after_an_accept_and_an_outdated_one_is_not_written(
    cx: &mut TestAppContext,
) {
    const NOTE: &str = "one two three four\n";
    let temp = tempfile::tempdir().unwrap();
    let (vault, state) = (temp.path().join("vault"), temp.path().join("state"));
    std::fs::create_dir_all(&vault).unwrap();
    let note = vault.join("n.md");
    std::fs::write(&note, NOTE).unwrap();
    let store = AgentWriteStore::open(&vault, Some(&state)).unwrap();
    for (start, end, text) in [(0, 3, "1"), (4, 7, "2"), (8, 13, "3"), (14, 18, "4")] {
        let edit = ByteRangeEdit {
            byte_range: [start, end],
            replacement: Some(text.into()),
            replacement_base64: None,
        };
        store
            .propose_edit(ProposeEditRequest {
                path: "n.md".into(),
                expected_revision: Some(bytes_revision(NOTE.as_bytes())),
                content_base64: None,
                edits: Some(vec![edit]),
                rationale: String::new(),
                sources: vec![],
                operation_id: None,
            })
            .unwrap();
    }
    let (reader, visual) = ProposalReader::open(vault, note.clone(), temp.path(), cx);
    let text = || std::fs::read_to_string(&note).unwrap();
    let now = || DiffLine::Removed(text().trim_end().into());

    visual.update(|window, cx| {
        let mut shown = reader.state(cx, |state| {
            assert_eq!(state.pending.len(), 4);
            let (shown, diff) = state.acceptable().unwrap();
            assert!(diff.contains(&now()));
            shown.clone()
        });
        // Two Accepts in a row, with no refresh asked for in between.
        for expected in ["1 two three four\n", "1 2 three four\n"] {
            shown = reader.accept(shown, window, cx, |state| {
                assert_eq!(state.notice, None);
                assert_eq!(text(), expected);
                let (next, diff) = state.acceptable().unwrap();
                assert!(diff.contains(&now()), "{diff:?}");
                next.clone()
            });
        }

        // Another window accepts the last one while this diff is open.
        let other = reader.state(cx, |state| state.pending[1].clone());
        let other = other.shown_on(Some(text().as_bytes())).unwrap();
        store.accept_proposal(&other).unwrap();
        let fresh = reader.accept(shown.clone(), window, cx, |state| {
            assert_eq!(text(), "1 2 three 4\n");
            let notice = state.notice.as_deref().unwrap();
            assert!(notice.contains("diff was updated"), "{notice}");
            assert_eq!(state.pending.len(), 1);
            let (fresh, diff) = state.acceptable().unwrap();
            assert!(diff.contains(&now()));
            fresh.clone()
        });
        assert_ne!(fresh, shown);
        reader.accept(fresh, window, cx, |state| assert_eq!(state.notice, None));
        assert_eq!(text(), "1 2 3 4\n");
    });
}
