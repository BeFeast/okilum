use super::*;
use crate::mcp::tests::{current_tools, fake_t3_with_tools, gateway, structured, token};
use crate::testing::FakeServer;
use okilum_core::agent_edit_queue::DocumentQueue;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const NOTE: &str = "Notes/plan.md";
const SOURCE: &str = "# Plan\n\nALPHA and BETA\n";

fn packet() -> BatchPacket {
    let mut queue = DocumentQueue::default();
    for (quote, instruction) in [("ALPHA", "Name the fruit"), ("BETA", "Say when")] {
        let start = SOURCE.find(quote).unwrap();
        queue
            .push_anchor(
                NOTE,
                start..start + quote.len(),
                quote.into(),
                instruction.into(),
            )
            .unwrap();
    }
    queue.checked_batch(NOTE, Some(SOURCE.as_bytes())).unwrap()
}

/// The same queue sent again: a new batch id over the same anchors.
fn again(packet: &BatchPacket) -> BatchPacket {
    BatchPacket {
        batch_id: uuid::Uuid::new_v4().to_string(),
        ..packet.clone()
    }
}

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// A T3 that opens `mcp:batch` and accepts messages, after refusing the
/// first `refused` of them.
fn t3(refused: usize) -> (FakeServer, Calls) {
    let calls = Calls::default();
    let seen = calls.clone();
    let server = fake_t3_with_tools(current_tools(), move |tool, args| {
        let mut calls = seen.lock().unwrap();
        calls.push((tool.to_owned(), args.clone()));
        let sends = calls.iter().filter(|(t, _)| t == "t3_thread_send").count();
        match tool {
            "t3_thread_launch" => structured(json!({
                "threadId": "mcp:batch", "projectId": "brain", "runId": null, "status": null
            })),
            "t3_thread_read" => structured(json!({
                "thread": { "threadId": "mcp:batch", "projectId": "brain" }
            })),
            "t3_thread_send" if sends <= refused => structured(json!({
                "threadId": "mcp:batch"
            })),
            "t3_thread_send" => structured(json!({
                "threadId": "mcp:batch", "messageId": "message:1", "runId": "run:1",
                "status": "running", "delivery": "started"
            })),
            other => panic!("unexpected tool {other}"),
        }
    });
    (server, calls)
}

fn named(calls: &Calls, tool: &str) -> Vec<Value> {
    calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(name, _)| name == tool)
        .map(|(_, args)| args.clone())
        .collect()
}

#[test]
fn a_batch_opens_one_session_in_the_project_and_returns_its_receipt() {
    let state = tempfile::tempdir().unwrap();
    let (server, calls) = t3(0);
    let gateway = gateway(&server, Some(token("good")));
    let packet = packet();
    let sent = dispatch(
        state.path(),
        &server.origin,
        "brain",
        &packet,
        &[],
        &gateway,
    )
    .unwrap();
    assert_eq!(sent.thread_id.as_deref(), Some("mcp:batch"));
    assert_eq!(sent.receipt.as_ref().unwrap().message_id, "message:1");

    let launches = named(&calls, "t3_thread_launch");
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0]["projectId"], "brain");
    assert_eq!(launches[0]["title"], "Edits: plan");
    assert_eq!(
        launches[0]["clientRequestId"],
        format!("okilum-batch-{}", packet.batch_id)
    );
    let messages = named(&calls, "t3_thread_send");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["threadId"], "mcp:batch");

    // The session gets the whole batch, readable back from the message.
    let text = messages[0]["message"].as_str().unwrap();
    assert!(text.starts_with(PREFIX), "{text}");
    assert!(text.contains("propose_edit"), "{text}");
    let body = text
        .split_once("```json\n")
        .and_then(|(_, rest)| rest.strip_suffix("\n```"))
        .unwrap();
    assert_eq!(serde_json::from_str::<BatchPacket>(body).unwrap(), packet);

    // A stale window repeating delivered edits sends nothing.
    let count = calls.lock().unwrap().len();
    let repeated = dispatch(
        state.path(),
        &server.origin,
        "brain",
        &again(&packet),
        &[],
        &gateway,
    )
    .unwrap();
    assert_eq!(repeated, sent);
    assert_eq!(calls.lock().unwrap().len(), count);
}

#[test]
fn an_unconfirmed_message_is_an_error_and_resumes_the_same_session() {
    let state = tempfile::tempdir().unwrap();
    let (server, calls) = t3(1);
    let gateway = gateway(&server, Some(token("good")));
    let packet = packet();
    let error = dispatch(
        state.path(),
        &server.origin,
        "brain",
        &packet,
        &[],
        &gateway,
    )
    .unwrap_err();
    assert_eq!(unconfirmed(&error), ["mcp:batch"]);
    let text = error.to_string();
    assert!(!text.contains("not sent"), "{text}");
    assert!(
        text.contains("\u{201c}Edits: plan\u{201d} (mcp:batch)"),
        "{text}"
    );
    let kept = records(&state.path().join("t3-edit-batches")).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].receipt, None);

    let sent = dispatch(
        state.path(),
        &server.origin,
        "brain",
        &again(&packet),
        &[],
        &gateway,
    )
    .unwrap();
    assert!(sent.receipt.is_some());
    assert_eq!(named(&calls, "t3_thread_launch").len(), 1);
    let messages = named(&calls, "t3_thread_send");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0], messages[1], "same text and client request id");
}

#[test]
fn a_new_sign_in_never_repeats_a_message_that_may_have_arrived() {
    let state = tempfile::tempdir().unwrap();
    let (server, calls) = t3(1);
    let first = gateway(&server, Some(token("good")));
    let packet = packet();
    dispatch(state.path(), &server.origin, "brain", &packet, &[], &first).unwrap_err();
    let directory = state.path().join("t3-edit-batches");
    let mut record = records(&directory).unwrap().remove(0);
    record.scope = "an earlier sign-in".into();
    save(&directory, &record).unwrap();

    let error = dispatch(state.path(), &server.origin, "brain", &packet, &[], &first).unwrap_err();
    assert_eq!(needs_choice(&error), ["mcp:batch"]);
    assert_eq!(named(&calls, "t3_thread_send").len(), 1);

    // No session was confirmed: nothing can be repeated, so it starts over.
    record.thread_id = None;
    save(&directory, &record).unwrap();
    dispatch(
        state.path(),
        &server.origin,
        "brain",
        &again(&packet),
        &[],
        &first,
    )
    .unwrap();
    let launches = named(&calls, "t3_thread_launch");
    assert_eq!(launches.len(), 2);
    assert_ne!(
        launches[0]["clientRequestId"],
        launches[1]["clientRequestId"]
    );
}

#[test]
fn a_missing_or_unreachable_t3_is_an_error_that_says_what_to_do() {
    let state = tempfile::tempdir().unwrap();
    let (server, calls) = t3(0);
    let origin = server.origin.clone();
    let signed_out = gateway(&server, None);
    let error = dispatch(state.path(), &origin, "brain", &packet(), &[], &signed_out).unwrap_err();
    assert!(error.to_string().contains("Sign in in Settings"), "{error}");
    assert!(calls.lock().unwrap().is_empty());

    let offline = gateway(&server, Some(token("good")));
    drop(server);
    let error = dispatch(state.path(), &origin, "brain", &packet(), &[], &offline).unwrap_err();
    let text = error.to_string();
    assert!(text.starts_with("Agent batch was not sent"), "{text}");
    assert!(text.contains("unreachable"), "{text}");
    assert!(text.contains("send again"), "{text}");
    let kept = records(&state.path().join("t3-edit-batches")).unwrap();
    assert!(kept.iter().all(|record| record.receipt.is_none()));
}

fn unconfirmed(error: &SendError) -> Vec<&str> {
    match error {
        SendError::Unconfirmed { sessions, .. } => ids(sessions),
        other => panic!("{other:?}"),
    }
}

fn needs_choice(error: &SendError) -> Vec<&str> {
    match error {
        SendError::NeedsChoice { sessions } => ids(sessions),
        other => panic!("{other:?}"),
    }
}

fn ids(sessions: &[Session]) -> Vec<&str> {
    sessions.iter().map(|s| s.thread_id.as_str()).collect()
}

/// The queue of `packet` after the note was changed and saved elsewhere.
fn after_note_change(packet: &BatchPacket) -> BatchPacket {
    let mut changed = again(packet);
    changed.expected_revision = format!("sha256:{}", "a".repeat(64));
    for item in &mut changed.items {
        item.byte_range = item.byte_range.map(|at| at + 4);
    }
    changed
}

/// The queue of `packet` with one more edit.
fn with_added_item(packet: &BatchPacket) -> BatchPacket {
    let mut changed = again(packet);
    let mut added = changed.items[0].clone();
    added.anchor_id = uuid::Uuid::new_v4().to_string();
    changed.items.push(added);
    changed
}

#[test]
fn a_changed_batch_after_a_lost_reply_starts_a_session_only_by_choice() {
    for change in [after_note_change, with_added_item] {
        let state = tempfile::tempdir().unwrap();
        let (server, calls) = t3(1);
        let gateway = gateway(&server, Some(token("good")));
        let packet = packet();
        let send = |packet: &BatchPacket, beside: &[String]| {
            dispatch(
                state.path(),
                &server.origin,
                "brain",
                packet,
                beside,
                &gateway,
            )
        };
        assert_eq!(unconfirmed(&send(&packet, &[]).unwrap_err()), ["mcp:batch"]);
        let changed = change(&packet);
        let count = calls.lock().unwrap().len();
        for beside in [vec![], vec!["mcp:another".to_owned()]] {
            let error = send(&changed, &beside).unwrap_err();
            assert_eq!(needs_choice(&error), ["mcp:batch"]);
            assert!(error.to_string().contains("mcp:batch"), "{error}");
        }
        assert_eq!(calls.lock().unwrap().len(), count, "nothing reached T3");

        // The unchanged batch still resumes its own session.
        let chosen = send(&changed, &["mcp:batch".to_owned()]).unwrap();
        assert!(chosen.receipt.is_some());
        assert_eq!(named(&calls, "t3_thread_launch").len(), 2);
        send(&packet, &[]).unwrap();
        assert_eq!(named(&calls, "t3_thread_launch").len(), 2);
    }
}

#[test]
fn alternating_between_two_tried_versions_resumes_the_session_of_each() {
    let state = tempfile::tempdir().unwrap();
    let calls = Calls::default();
    let seen = calls.clone();
    // Every launch is another session, and no reply to a message arrives.
    let server = fake_t3_with_tools(current_tools(), move |tool, args| {
        let mut calls = seen.lock().unwrap();
        calls.push((tool.to_owned(), args.clone()));
        let launches = calls.iter().filter(|(t, _)| t == "t3_thread_launch");
        match tool {
            "t3_thread_launch" => structured(json!({
                "threadId": format!("mcp:{}", launches.count()),
                "projectId": "brain", "runId": null, "status": null
            })),
            "t3_thread_read" => structured(json!({
                "thread": { "threadId": args["threadId"], "projectId": "brain" }
            })),
            _ => structured(json!({ "threadId": args["threadId"] })),
        }
    });
    let gateway = gateway(&server, Some(token("good")));
    let first = packet();
    let second = after_note_change(&first);
    let send = |packet: &BatchPacket, beside: &[String]| {
        dispatch(
            state.path(),
            &server.origin,
            "brain",
            &again(packet),
            beside,
            &gateway,
        )
        .unwrap_err()
    };
    assert_eq!(unconfirmed(&send(&first, &[])), ["mcp:1"]);
    assert_eq!(needs_choice(&send(&second, &[])), ["mcp:1"]);
    let chosen = send(&second, &["mcp:1".to_owned()]);
    assert!(unconfirmed(&chosen).contains(&"mcp:2"), "{chosen:?}");
    for _ in 0..2 {
        assert!(unconfirmed(&send(&first, &[])).contains(&"mcp:1"));
        assert!(unconfirmed(&send(&second, &[])).contains(&"mcp:2"));
    }
    assert_eq!(named(&calls, "t3_thread_launch").len(), 2);
    let messages = named(&calls, "t3_thread_send");
    assert_eq!(messages.len(), 6);
    for (index, message) in messages.iter().enumerate() {
        assert_eq!(message, &messages[index % 2], "same session, text and id");
    }
    // A third version names both sessions, and one of them is not enough.
    let third = with_added_item(&second);
    let error = send(&third, &["mcp:2".to_owned()]);
    let mut both = needs_choice(&error);
    both.sort_unstable();
    assert_eq!(both, ["mcp:1", "mcp:2"]);
}

#[test]
fn an_unconfirmed_batch_stays_unconfirmed_while_t3_is_away() {
    let state = tempfile::tempdir().unwrap();
    let (server, _calls) = t3(1);
    let origin = server.origin.clone();
    let signed_in = gateway(&server, Some(token("good")));
    let packet = packet();
    dispatch(state.path(), &origin, "brain", &packet, &[], &signed_in).unwrap_err();
    let signed_out = gateway(&server, None);
    let error = dispatch(state.path(), &origin, "brain", &packet, &[], &signed_out).unwrap_err();
    assert_eq!(unconfirmed(&error), ["mcp:batch"]);
    // So does a failure before the batch gets as far as `dispatch`.
    let early = anyhow!("T3 has no project for the vault");
    for packet in [&packet, &after_note_change(&packet)] {
        let error = SendError::before_sending(state.path(), packet, &early);
        assert_eq!(unconfirmed(&error), ["mcp:batch"]);
    }
    // Edits of another queue were never sent.
    let other = self::packet();
    let error = SendError::before_sending(state.path(), &other, &early);
    assert!(matches!(error, SendError::NotSent(_)), "{error:?}");
}

#[test]
fn a_refused_message_stays_freely_retryable() {
    let state = tempfile::tempdir().unwrap();
    let calls = Calls::default();
    let seen = calls.clone();
    let server = fake_t3_with_tools(current_tools(), move |tool, args| {
        let mut calls = seen.lock().unwrap();
        calls.push((tool.to_owned(), args.clone()));
        match tool {
            "t3_thread_launch" => structured(json!({
                "threadId": "mcp:batch", "projectId": "brain", "runId": null, "status": null
            })),
            "t3_thread_read" => structured(json!({
                "thread": { "threadId": "mcp:batch", "projectId": "brain" }
            })),
            _ => json!({ "isError": true, "structuredContent": {
                "code": "capability_denied", "message": "read only"
            }}),
        }
    });
    let gateway = gateway(&server, Some(token("good")));
    let packet = packet();
    for packet in [&packet, &after_note_change(&packet)] {
        let error =
            dispatch(state.path(), &server.origin, "brain", packet, &[], &gateway).unwrap_err();
        assert!(matches!(error, SendError::NotSent(_)), "{error:?}");
    }
    assert_eq!(named(&calls, "t3_thread_send").len(), 2);
}

#[test]
fn a_record_of_an_earlier_build_with_a_session_is_unconfirmed() {
    let state = tempfile::tempdir().unwrap();
    let (server, calls) = t3(1);
    let gateway = gateway(&server, Some(token("good")));
    let packet = packet();
    dispatch(
        state.path(),
        &server.origin,
        "brain",
        &packet,
        &[],
        &gateway,
    )
    .unwrap_err();
    let directory = state.path().join("t3-edit-batches");
    let file = directory.join(format!("{}.json", packet.batch_id));
    let mut record: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    record.as_object_mut().unwrap().remove("refused").unwrap();
    std::fs::write(&file, record.to_string()).unwrap();
    let error = dispatch(
        state.path(),
        &server.origin,
        "brain",
        &after_note_change(&packet),
        &[],
        &gateway,
    )
    .unwrap_err();
    assert_eq!(needs_choice(&error), ["mcp:batch"]);
    assert_eq!(named(&calls, "t3_thread_launch").len(), 1);
}

fn project(id: &str, root: &Path) -> Project {
    Project {
        id: id.into(),
        title: id.to_uppercase(),
        workspace_root: root.display().to_string(),
        ..Default::default()
    }
}

#[test]
fn the_vault_project_is_found_by_folder_and_never_guessed() {
    let temp = tempfile::tempdir().unwrap();
    let vault = temp.path().join("brain-3961");
    std::fs::create_dir_all(vault.join("Dev")).unwrap();
    let code = project("code", temp.path());
    let area = project("area", &vault.join("Dev"));
    let brain = project("brain", &vault);
    // The same vault as another machine reports it.
    let remote = project("remote", Path::new("/srv/other/vaults/brain-3961"));

    let listed = [code.clone(), area.clone(), brain.clone()];
    assert_eq!(vault_project(&listed, &vault, None).unwrap().id, "brain");
    assert_eq!(
        vault_project(&listed, &vault, Some("code")).unwrap().id,
        "brain"
    );
    let listed = [code.clone(), remote.clone()];
    assert_eq!(vault_project(&listed, &vault, None).unwrap().id, "remote");

    let listed = [code, area];
    assert!(vault_project(&listed, &vault, None).is_err());
    assert!(vault_project(&listed, &vault, Some("gone")).is_err());
    // The note's Manager lives in another workspace: visible, but not the vault.
    for bound in ["code", "area"] {
        let error = vault_project(&listed, &vault, Some(bound)).unwrap_err();
        assert!(format!("{error}").contains("no project"), "{error}");
    }

    let listed = [brain, remote];
    let error = vault_project(&listed, &vault, None).unwrap_err();
    assert!(format!("{error}").contains("BRAIN, REMOTE"), "{error}");
    assert_eq!(
        vault_project(&listed, &vault, Some("remote")).unwrap().id,
        "remote"
    );
}

#[test]
fn the_nearest_project_with_an_environment_names_the_connection() {
    let vault = tempfile::tempdir().unwrap();
    let area = vault.path().join("Dev/Areas/app");
    std::fs::create_dir_all(area.join("ops")).unwrap();
    std::fs::create_dir_all(area.join("notes")).unwrap();
    std::fs::write(
        area.join("ops/project.yaml"),
        "name: App\nt3:\n  environment: maestro\n  manager: {project_id: brain, thread_id: null}\n",
    )
    .unwrap();
    let found = note_project(vault.path(), "Dev/Areas/app/notes/a.md")
        .unwrap()
        .unwrap();
    assert_eq!(found.environment.as_deref(), Some("maestro"));
    assert_eq!(found.manager_project.as_deref(), Some("brain"));
    assert!(note_project(vault.path(), "Loose.md").unwrap().is_none());
}
