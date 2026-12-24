use super::*;
use crate::GatewayError;
use serde_json::json;

fn pending(ids: &[&str]) -> Fake {
    Fake::new([(
        "mcp:app",
        Ok(ids.iter().map(|id| (*id).to_owned()).collect()),
    )])
}

fn offline() -> Fake {
    Fake::new([(
        "mcp:app",
        Err(GatewayError::Unreachable("offline".into())),
    )])
}

fn observe(ledger: &mut Ledger, fake: &Arc<Fake>, answers: &Answers, at: u64) -> View {
    let projects = [project("/v/Dev/App", Some("home"), thread("mcp:app"))];
    let mut reads = read(
        &sources(&projects),
        &gateways(fake),
        &NetworkAccess::new(true),
    );
    answers.mark(&mut reads);
    ledger.apply(reads, at);
    ledger.view()
}

fn shown(fake: Fake, answers: &Answers) -> (Arc<Fake>, Row) {
    let fake = Arc::new(fake);
    let view = observe(&mut Ledger::default(), &fake, answers, 1);
    (fake, view.rows[0].clone())
}

fn send(answers: &Answers, fake: &Fake, row: &Row) -> Result<(), SendError> {
    answers.send(
        fake,
        &NetworkAccess::new(true),
        row,
        &json!({"choice": "yes"}),
    )
}

#[test]
fn an_answer_goes_once_to_the_exact_thread_and_request() {
    let state = tempfile::tempdir().unwrap();
    let answers = Answers::new(Some(state.path().into()));
    let (fake, row) = shown(pending(&["q1"]), &answers);
    send(&answers, &fake, &row).unwrap();
    assert!(matches!(
        send(&answers, &fake, &row),
        Err(SendError::Unconfirmed(_))
    ));
    assert_eq!(
        *fake.sent.lock().unwrap(),
        [("mcp:app".into(), "q1".into(), json!({"choice": "yes"}))]
    );
}

#[test]
fn a_lost_response_is_never_resent_even_after_a_restart() {
    for lost in [
        GatewayError::Unreachable("timed out".into()),
        GatewayError::Protocol("HTTP 502".into()),
        GatewayError::Tool {
            code: "error".into(),
            message: "dispatch failed".into(),
        },
    ] {
        let state = tempfile::tempdir().unwrap();
        let answers = Answers::new(Some(state.path().into()));
        let mut fake = pending(&["q1", "q2"]);
        fake.respond = Err(lost);
        let (fake, row) = shown(fake, &answers);
        let error = send(&answers, &fake, &row).unwrap_err();
        assert!(matches!(error, SendError::Unconfirmed(_)), "{error}");
        assert!(!error.retryable());

        // Everything but the state directory is new, and T3 works again.
        let answers = Answers::new(Some(state.path().into()));
        let fake = Arc::new(pending(&["q1", "q2"]));
        let view = observe(&mut Ledger::default(), &fake, &answers, 2);
        assert_eq!(view.rows.len(), 2, "the unconfirmed question stays listed");
        assert!(view.rows[0].unconfirmed);
        assert!(view.rows[0].inline_questions().is_none());
        assert!(view.rows[0].hint().contains("not confirmed"));
        assert!(
            view.rows[1].inline_questions().is_some(),
            "control: the other question is still answerable"
        );
        // A row captured before the restart cannot bypass the record.
        assert!(send(&answers, &fake, &row).is_err());
        assert!(fake.sent.lock().unwrap().is_empty());
        send(&answers, &fake, &view.rows[1]).unwrap();
    }
}

#[test]
fn a_refusal_before_dispatch_can_be_answered_again() {
    let state = tempfile::tempdir().unwrap();
    let answers = Answers::new(Some(state.path().into()));
    let mut fake = pending(&["q1"]);
    fake.respond = Err(GatewayError::Expired);
    let (fake, row) = shown(fake, &answers);
    assert!(send(&answers, &fake, &row).unwrap_err().retryable());
    let fake = pending(&["q1"]);
    send(&answers, &fake, &row).unwrap();
    assert_eq!(fake.sent.lock().unwrap().len(), 1);
}

#[test]
fn a_replaced_reworded_or_unreadable_question_receives_nothing() {
    let state = tempfile::tempdir().unwrap();
    let answers = Answers::new(Some(state.path().into()));
    let (_, row) = shown(pending(&["q1"]), &answers);
    let mut reworded = pending(&["q1"]);
    reworded.reworded = true;
    for (fake, retryable) in [
        // A replacement worker asks under its own request id.
        (pending(&["q2"]), false),
        (pending(&[]), false),
        (reworded, false),
        (offline(), true),
    ] {
        let error = send(&answers, &fake, &row).unwrap_err();
        assert_eq!(error.retryable(), retryable, "{error}");
        assert!(fake.sent.lock().unwrap().is_empty());
    }
    let fake = pending(&["q1"]);
    send(&answers, &fake, &row).expect("control: rejected checks left no record");
}

#[test]
fn nothing_is_sent_without_a_permit_a_record_or_complete_answers() {
    let state = tempfile::tempdir().unwrap();
    let answers = Answers::new(Some(state.path().into()));
    let (fake, row) = shown(pending(&["q1"]), &answers);
    let permit = NetworkAccess::new(true);
    for incomplete in [json!({}), json!({"other": "yes"}), json!("yes")] {
        assert!(answers.send(&*fake, &permit, &row, &incomplete).is_err());
    }
    permit.revoke();
    assert_eq!(
        answers.send(&*fake, &permit, &row, &json!({"choice": "yes"})),
        Err(SendError::NotCurrent)
    );
    assert!(send(&Answers::new(None), &fake, &row).is_err());
    let blocked = state.path().join("file");
    std::fs::write(&blocked, "").unwrap();
    assert!(send(&Answers::new(Some(blocked)), &fake, &row).is_err());
    assert!(fake.sent.lock().unwrap().is_empty());
}

#[test]
fn the_same_id_asking_something_new_is_answerable_again() {
    let state = tempfile::tempdir().unwrap();
    let answers = Answers::new(Some(state.path().into()));
    let app = source("/v/Dev/App", "mcp:app");
    let mut ledger = Ledger::default();
    let fake = Arc::new(pending(&["q1"]));
    let row = observe(&mut ledger, &fake, &answers, 1).rows[0].clone();
    send(&answers, &fake, &row).unwrap();
    assert!(observe(&mut ledger, &fake, &answers, 2).rows[0].unconfirmed);
    assert!(ledger.answer_holds(&app, "q1"));

    let mut reworded = pending(&["q1"]);
    reworded.reworded = true;
    let reworded = Arc::new(reworded);
    let view = observe(&mut ledger, &reworded, &answers, 3);
    assert!(!ledger.answer_holds(&app, "q1"));
    send(&answers, &reworded, &view.rows[0]).unwrap();

    observe(&mut ledger, &Arc::new(pending(&[])), &answers, 4);
    assert!(!ledger.answer_holds(&app, "q1"));
}

#[test]
fn a_partial_read_keeps_an_unconfirmed_answer_on_record() {
    let state = tempfile::tempdir().unwrap();
    let answers = Answers::new(Some(state.path().into()));
    let app = source("/v/Dev/App", "mcp:app");
    let mut ledger = Ledger::default();
    let fake = Arc::new(pending(&["q1"]));
    let row = observe(&mut ledger, &fake, &answers, 1).rows[0].clone();
    send(&answers, &fake, &row).unwrap();
    observe(&mut ledger, &fake, &answers, 2);

    // The whole source fails, then only the question text does.
    let view = observe(&mut ledger, &Arc::new(offline()), &answers, 3);
    assert!(view.partial() && view.rows[0].stale && view.rows[0].unconfirmed);
    assert!(ledger.answer_holds(&app, "q1"));
    let mut reads = BTreeMap::from([(
        app.folder.clone(),
        Read {
            source: Some(app.clone()),
            ids: Ok(vec!["q1".into()]),
            texts: BTreeMap::new(),
            questions: BTreeMap::new(),
            unconfirmed: BTreeSet::new(),
        },
    )]);
    answers.mark(&mut reads);
    ledger.apply(reads, 4);
    assert!(ledger.view().rows[0].unconfirmed);
    assert!(ledger.answer_holds(&app, "q1"));
}
