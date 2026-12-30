//! A report whose answer was lost keeps its ID when the user sends it again
//! (#4135). The Feedback window runs against a loopback intake that behaves
//! like the servers a build can meet.
use super::{
    recovery_mounted_tests::{
        click, click_in_form, draw, forget_closed_view, mount, open, Fixture,
    },
    ui_tests::reveal_form_control,
};
use ::core::prelude::v1::test;
use gpui::*;
use okilum_shell_feedback::model;
use okilum_shell_platform::reader_feedback::{FeedbackView, SendState};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
};

#[derive(Clone, Copy, PartialEq)]
enum Knows {
    /// Answers a repetition with the first issue, changed contents with 409.
    Id,
    /// Files every request and never looks at the ID.
    Nothing,
    /// Turns away a field it does not know, as the intake did before IDs.
    NoSuchField,
}
#[derive(Clone, PartialEq)]
struct Request {
    id: Option<String>,
    /// Every other field, so any change in a retry counts as other contents.
    contents: Vec<(String, String)>,
}
impl Request {
    fn field(&self, name: &str) -> &str {
        let field = self.contents.iter().find(|(field, _)| field == name);
        &field.unwrap_or_else(|| panic!("no {name} field")).1
    }
}
#[derive(Default)]
struct Seen {
    requests: Vec<Request>,
    issues: Vec<Request>,
    lose_answers: usize,
    /// What a proxy answers instead of the intake, as raw HTTP.
    proxy: Vec<String>,
}
#[derive(Clone)]
struct Server {
    endpoint: String,
    seen: Arc<Mutex<Seen>>,
}
impl Server {
    fn start(knows: Knows, lose_answers: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Self {
            endpoint: format!("http://{}/feedback", listener.local_addr().unwrap()),
            seen: Arc::new(Mutex::new(Seen {
                lose_answers,
                ..Default::default()
            })),
        };
        let seen = server.seen.clone();
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let mut socket = socket.unwrap();
                let request = read(&mut socket);
                let mut seen = seen.lock().unwrap();
                if let Some(raw) = seen.proxy.pop() {
                    seen.requests.push(request);
                    socket.write_all(raw.as_bytes()).unwrap();
                    continue;
                }
                if let Some((status, body)) = answer(knows, &mut seen, request) {
                    write!(
                        socket,
                        "HTTP/1.1 {status} Answer\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
            }
        });
        server
    }
    fn requests(&self) -> Vec<Request> {
        self.seen.lock().unwrap().requests.clone()
    }
    fn issues(&self) -> Vec<Request> {
        self.seen.lock().unwrap().issues.clone()
    }
}
/// `None` closes the connection: the report is filed, its answer is lost.
fn answer(knows: Knows, seen: &mut Seen, request: Request) -> Option<(u16, String)> {
    seen.requests.push(request.clone());
    if knows == Knows::NoSuchField && request.id.is_some() {
        return Some((400, r#"{"error":"unknown field"}"#.into()));
    }
    let known = seen
        .issues
        .iter()
        .position(|issue| knows == Knows::Id && issue.id.is_some() && issue.id == request.id);
    let number = match known {
        Some(index) if seen.issues[index] == request => index + 1,
        Some(_) => {
            return Some((
                409,
                r#"{"error":"report id already used with different content"}"#.into(),
            ))
        }
        None => {
            seen.issues.push(request);
            seen.issues.len()
        }
    };
    if seen.lose_answers > 0 {
        seen.lose_answers -= 1;
        return None;
    }
    Some((
        201,
        format!(
            r#"{{"issue_number":{number},"issue_url":"https://git.oklabs.uk/BeFeast/okilum/issues/{number}"}}"#
        ),
    ))
}
fn read(socket: &mut TcpStream) -> Request {
    let mut reader = BufReader::new(socket);
    let (mut length, mut boundary) = (0, String::new());
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if let Some((name, value)) = line.split_once(": ") {
            match name.to_ascii_lowercase().as_str() {
                "content-length" => length = value.parse().unwrap(),
                "content-type" => boundary = value.split_once("boundary=").unwrap().1.into(),
                _ => {}
            }
        }
        if line.is_empty() {
            break;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let body = String::from_utf8_lossy(&body);
    let mut contents: Vec<(String, String)> = body
        .split(&format!("--{boundary}"))
        .filter_map(|part| part.split_once("\r\n\r\n"))
        .map(|(headers, value)| {
            let name = headers.split("name=\"").nth(1).unwrap();
            let name = name.split('"').next().unwrap();
            (name.into(), value.strip_suffix("\r\n").unwrap().into())
        })
        .collect();
    let id = contents.iter().position(|(name, _)| name == "report_id");
    Request {
        id: id.map(|index| contents.remove(index).1),
        contents,
    }
}

type View = Entity<FeedbackView>;

fn connect(view: &View, visual: &mut VisualTestContext, endpoint: &str) {
    let endpoint = endpoint.to_owned();
    view.update(visual, |view, _| {
        view.sender = Arc::new(move |report| model::send_to(&endpoint, &report));
    });
}
fn write_text(view: &View, visual: &mut VisualTestContext, value: &str) {
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.text
                .update(cx, |text, cx| text.set_value(value.to_owned(), window, cx))
        })
    });
    draw(visual);
}
fn log(f: &Fixture, line: &str) {
    let mut log = std::fs::File::options()
        .append(true)
        .open(f.directory.path().join("state/reader-diagnostic.log"))
        .unwrap();
    writeln!(log, "{line}").unwrap();
}
fn failure(view: &View, visual: &VisualTestContext) -> String {
    view.read_with(visual, |view, _| match &view.state {
        SendState::Failed(error) => error.clone(),
        SendState::Sent(receipt) => panic!("sent as {}", receipt.issue_url),
        _ => panic!("the attempt has not ended"),
    })
}
fn issue(view: &View, visual: &VisualTestContext) -> u64 {
    view.read_with(visual, |view, _| match &view.state {
        SendState::Sent(receipt) => receipt.issue_number,
        SendState::Failed(error) => panic!("not sent: {error}"),
        _ => panic!("the attempt has not ended"),
    })
}
/// Closes Feedback and drops its view, as an app exit does. The next `open`
/// finds only what is on disk.
fn restart(reader: &mut VisualTestContext, mut feedback: VisualTestContext, view: View) {
    feedback.simulate_keystrokes("escape");
    draw(reader);
    forget_closed_view(reader, view);
}
fn id(request: &Request) -> &str {
    request.id.as_deref().expect("the request carries an ID")
}

#[gpui::test]
fn lost_answer_then_retry_brings_the_first_issue(cx: &mut TestAppContext) {
    let (f, reader) = mount(cx);
    let server = Server::start(Knows::Id, 1);
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &server.endpoint);
    write_text(&view, &mut feedback, "The answer gets lost Ω");
    click(&mut feedback, "feedback-send");
    let error = failure(&view, &feedback);
    assert!(error.contains("Delivery is uncertain"), "{error}");
    assert!(error.contains("check the tracker before retrying"));
    log(&f, "written after the first attempt");
    click(&mut feedback, "feedback-send");
    assert_eq!(issue(&view, &feedback), 1);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(id(&requests[0]), id(&requests[1]));
    assert_eq!(server.issues().len(), 1, "one report, one issue");
    // The ID is random and not the installation's.
    assert_ne!(id(&requests[0]), requests[0].field("install_id"));
    assert!(!requests[0].field("meta").contains(id(&requests[0])));
}

#[gpui::test]
fn restart_between_the_attempts_keeps_the_report(cx: &mut TestAppContext) {
    let (f, reader) = mount(cx);
    // Text and an empty, diagnostics-only report.
    for (number, text) in [(1, "Sent before the restart"), (2, "")] {
        let server = Server::start(Knows::Id, 1);
        let (view, mut feedback) = open(reader);
        connect(&view, &mut feedback, &server.endpoint);
        write_text(&view, &mut feedback, text);
        click(&mut feedback, "feedback-send");
        failure(&view, &feedback);
        restart(reader, feedback, view);
        log(&f, "written after the restart");
        let (view, mut feedback) = open(reader);
        connect(&view, &mut feedback, &server.endpoint);
        // Another window size is another system detail.
        view.update(&mut feedback, |view, _| view.meta.window_width += 10.);
        click_in_form(&mut feedback, "feedback-reopen-draft-0");
        assert_eq!(server.requests().len(), 1, "recovery never sends");
        click(&mut feedback, "feedback-send");
        assert_eq!(issue(&view, &feedback), 1, "report {number}");
        let requests = server.requests();
        assert_eq!(id(&requests[0]), id(&requests[1]));
        assert_eq!(server.issues().len(), 1);
        restart(reader, feedback, view);
    }
}

#[gpui::test]
fn server_without_ids_still_gets_the_report(cx: &mut TestAppContext) {
    let (_f, reader) = mount(cx);
    // It ignores the ID: a second issue, which the text did not rule out.
    let server = Server::start(Knows::Nothing, 1);
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &server.endpoint);
    write_text(&view, &mut feedback, "Filed twice");
    click(&mut feedback, "feedback-send");
    let error = failure(&view, &feedback);
    assert!(error.contains("check the tracker before retrying"));
    click(&mut feedback, "feedback-send");
    assert_eq!(issue(&view, &feedback), 2);
    let requests = server.requests();
    assert_eq!(id(&requests[0]), id(&requests[1]));
    restart(reader, feedback, view);
    // It refuses the ID: the same Send delivers the report without it.
    let server = Server::start(Knows::NoSuchField, 0);
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &server.endpoint);
    write_text(&view, &mut feedback, "Older server");
    click(&mut feedback, "feedback-send");
    assert_eq!(issue(&view, &feedback), 1);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    id(&requests[0]);
    assert!(requests[1].id.is_none());
    assert_eq!(requests[0].contents, requests[1].contents);
}

#[gpui::test]
fn edited_draft_is_the_same_report_until_the_server_has_the_earlier_text(cx: &mut TestAppContext) {
    let (f, reader) = mount(cx);
    let server = Server::start(Knows::Id, 1);
    // Nothing reached a server: the edited report keeps its ID and carries the
    // log lines written since, as before.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let nowhere = format!("http://{}/feedback", closed.local_addr().unwrap());
    drop(closed);
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &nowhere);
    write_text(&view, &mut feedback, "First text");
    let drafted = saved_id(&view, &mut feedback);
    click(&mut feedback, "feedback-send");
    failure(&view, &feedback);
    log(&f, "written while offline");
    connect(&view, &mut feedback, &server.endpoint);
    write_text(&view, &mut feedback, "Second text");
    click(&mut feedback, "feedback-send");
    failure(&view, &feedback);
    let first = server.requests().remove(0);
    assert_eq!(id(&first), drafted);
    assert!(first.field("log").contains("written while offline"));
    // The server has the second text. The third is neither lost nor reported
    // as sent, and the user decides about a separate report.
    write_text(&view, &mut feedback, "Third text");
    click(&mut feedback, "feedback-send");
    let error = failure(&view, &feedback);
    assert!(error.contains("already has an earlier version"), "{error}");
    assert!(error.contains("this version was not sent"));
    assert!(error.contains("as a separate report"));
    assert_eq!(id(&server.requests()[1]), drafted);
    assert_eq!(server.issues().len(), 1);
    // The new ID also survives a restart.
    restart(reader, feedback, view);
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &server.endpoint);
    click_in_form(&mut feedback, "feedback-reopen-draft-0");
    click(&mut feedback, "feedback-send");
    assert_eq!(issue(&view, &feedback), 2);
    let issues = server.issues();
    assert_eq!(issues[1].field("text"), "Third text");
    assert_ne!(id(&issues[0]), id(&issues[1]));
}

/// The ID in the committed draft file, before anything is sent.
fn saved_id(view: &View, visual: &mut VisualTestContext) -> String {
    let directory = view.update(visual, |view, cx| {
        assert!(view.checkpoint(cx));
        view.draft_store.as_ref().unwrap().directory.clone()
    });
    let newest = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .max_by_key(|path| {
            let revision = path.file_stem().unwrap().to_str().unwrap();
            revision.parse::<u64>().unwrap()
        })
        .unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(newest).unwrap()).unwrap();
    let id = saved["submission"]["id"].as_str();
    id.expect("the draft is saved with its ID").into()
}

#[gpui::test]
fn two_drafts_and_the_report_after_a_confirmed_one_have_their_own_ids(cx: &mut TestAppContext) {
    let (_f, reader) = mount(cx);
    let server = Server::start(Knows::Id, 2);
    // The same text twice: only the drafts differ.
    for _ in 0..2 {
        let (view, mut feedback) = open(reader);
        connect(&view, &mut feedback, &server.endpoint);
        write_text(&view, &mut feedback, "Same words");
        click(&mut feedback, "feedback-send");
        failure(&view, &feedback);
        restart(reader, feedback, view);
    }
    let requests = server.requests();
    assert_ne!(id(&requests[0]), id(&requests[1]));
    let mut confirmed = Vec::new();
    for _ in 0..2 {
        let (view, mut feedback) = open(reader);
        connect(&view, &mut feedback, &server.endpoint);
        click_in_form(&mut feedback, "feedback-reopen-draft-0");
        click(&mut feedback, "feedback-send");
        confirmed.push(issue(&view, &feedback));
        restart(reader, feedback, view);
    }
    confirmed.sort();
    assert_eq!(confirmed, [1, 2], "each draft gets its own receipt");
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &server.endpoint);
    write_text(&view, &mut feedback, "Same words");
    click(&mut feedback, "feedback-send");
    assert_eq!(issue(&view, &feedback), 3, "a new report is a new issue");
}

#[gpui::test]
fn draft_of_an_older_build_gets_one_id_for_all_later_attempts(cx: &mut TestAppContext) {
    let (f, reader) = mount(cx);
    let name = "87a84a24-6a4a-48c8-b5ba-34352eea1ea8";
    std::fs::create_dir_all(f.drafts.join(name)).unwrap();
    std::fs::write(
        f.drafts.join(name).join("1.json"),
        r#"{"version":1,"text":"Queued by an older build","feature":false,"include_log":true,"video":null,"screenshot":null,"status":"Sending was interrupted. Delivery is uncertain; check whether an issue was created before retrying.","sent":false,"delivery":"Uncertain"}"#,
    )
    .unwrap();
    let server = Server::start(Knows::Id, 1);
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &server.endpoint);
    click_in_form(&mut feedback, "feedback-reopen-draft-0");
    let reopened = failure(&view, &feedback);
    assert!(reopened.contains("check whether an issue was created"));
    click(&mut feedback, "feedback-send");
    failure(&view, &feedback);
    restart(reader, feedback, view);
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &server.endpoint);
    click_in_form(&mut feedback, "feedback-reopen-draft-0");
    click(&mut feedback, "feedback-send");
    assert_eq!(issue(&view, &feedback), 1);
    let requests = server.requests();
    assert_eq!(id(&requests[0]), name);
    assert_eq!(id(&requests[1]), name);
    assert_eq!(requests[0].field("text"), "Queued by an older build");
}

const SENTINEL: &str = "opened private-name.md before the first attempt";

/// The log text of Copy report, after checking that the log panel shows the
/// same lines.
fn shown_log(view: &View, visual: &mut VisualTestContext) -> String {
    let panel = view.read_with(visual, |view, cx| {
        view.live_logs.read(cx).snapshot().attachment_text.clone()
    });
    let copied = visual.update(|_, cx| {
        view.update(cx, |view, cx| view.copy(cx));
        cx.read_from_clipboard().unwrap().text().unwrap()
    });
    let (_, copied) = copied.split_once("Diagnostic log:\n").unwrap();
    assert_eq!(copied, panel, "the panel and Copy report agree");
    panel
}
fn shown_details(view: &View, visual: &mut VisualTestContext) -> String {
    visual.update(|_, cx| {
        view.update(cx, |view, cx| view.copy(cx));
        cx.read_from_clipboard().unwrap().text().unwrap()
    })
}
/// Sends a report with the sentinel, loses the answer, moves the sentinel out
/// of the current tail and reopens the draft with another window size.
fn sentinel_left_the_tail(
    f: &Fixture,
    server: &Server,
    reader: &mut VisualTestContext,
) -> (View, VisualTestContext) {
    log(f, SENTINEL);
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &server.endpoint);
    write_text(&view, &mut feedback, "Sentinel");
    view.update(&mut feedback, |view, _| view.meta.window_width = 1111.);
    click(&mut feedback, "feedback-send");
    failure(&view, &feedback);
    restart(reader, feedback, view);
    for line in 0..260 {
        log(f, &format!("later line {line}"));
    }
    let (view, mut feedback) = open(reader);
    feedback.simulate_resize(size(px(600.), px(1600.)));
    connect(&view, &mut feedback, &server.endpoint);
    view.update(&mut feedback, |view, _| view.meta.window_width = 2222.);
    click_in_form(&mut feedback, "feedback-reopen-draft-0");
    (view, feedback)
}

#[gpui::test]
fn a_retry_sends_the_first_selection_only_as_it_is_shown(cx: &mut TestAppContext) {
    let (f, reader) = mount(cx);
    let server = Server::start(Knows::Id, 1);
    let (view, mut feedback) = sentinel_left_the_tail(&f, &server, reader);
    let shown = shown_log(&view, &mut feedback);
    assert!(shown.contains(SENTINEL));
    assert!(!shown.contains("later line"));
    assert!(shown_details(&view, &mut feedback).contains("1111×"));
    click(&mut feedback, "feedback-send");
    assert_eq!(issue(&view, &feedback), 1);
    let sent = &server.requests()[1];
    assert_eq!(sent.field("log"), shown);
    assert!(sent.field("meta").contains("1111"));
}

#[gpui::test]
fn a_dropped_first_selection_is_not_sent(cx: &mut TestAppContext) {
    let (f, reader) = mount(cx);
    for clicks in [
        &["feedback-log", "feedback-log"][..],
        &["feedback-use-current"],
    ] {
        let server = Server::start(Knows::Id, 1);
        let (view, mut feedback) = sentinel_left_the_tail(&f, &server, reader);
        for selector in clicks {
            click_in_form(&mut feedback, selector);
        }
        let shown = shown_log(&view, &mut feedback);
        assert!(!shown.contains(SENTINEL) && shown.contains("later line 259"));
        assert!(shown_details(&view, &mut feedback).contains("2222×"));
        click(&mut feedback, "feedback-send");
        // The report changed, so the server names the earlier version.
        assert!(failure(&view, &feedback).contains("already has an earlier version"));
        let requests = server.requests();
        assert_eq!(id(&requests[0]), id(&requests[1]));
        assert_eq!(requests[1].field("log"), shown);
        assert!(requests[1].field("meta").contains("2222"));
        assert_eq!(server.issues().len(), 1);
        click(&mut feedback, "feedback-send");
        assert_eq!(issue(&view, &feedback), 2);
        restart(reader, feedback, view);
    }
}

#[gpui::test]
fn a_first_selection_that_left_the_log_is_not_replaced_unseen(cx: &mut TestAppContext) {
    let (f, reader) = mount(cx);
    let server = Server::start(Knows::Id, 1);
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &server.endpoint);
    write_text(&view, &mut feedback, "Truncated log");
    click(&mut feedback, "feedback-send");
    failure(&view, &feedback);
    replace_log(&f);
    click(&mut feedback, "feedback-send");
    assert!(feedback.debug_bounds("feedback-log-review").is_some());
    // The warning about the first attempt stays.
    assert!(failure(&view, &feedback).contains("Delivery is uncertain"));
    assert_eq!(server.requests().len(), 1);
    let shown = shown_log(&view, &mut feedback);
    assert!(shown.contains(REPLACED));
    click(&mut feedback, "feedback-send");
    failure(&view, &feedback);
    assert_eq!(server.requests()[1].field("log"), shown);
}

#[gpui::test]
fn a_conflict_from_a_proxy_keeps_the_id(cx: &mut TestAppContext) {
    let (_f, reader) = mount(cx);
    let server = Server::start(Knows::Id, 1);
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &server.endpoint);
    write_text(&view, &mut feedback, "Behind a proxy");
    click(&mut feedback, "feedback-send");
    failure(&view, &feedback);
    let conflict = r#"{"error":"report id already used with different content"}"#;
    for (length, body) in [
        (21, "<html>conflict</html>"),
        (29, r#"{"error":"upstream conflict"}"#),
        // The intake's words, cut off by the connection.
        (conflict.len() + 1, conflict),
        (0, ""),
    ] {
        server.seen.lock().unwrap().proxy.push(format!(
            "HTTP/1.1 409 Conflict\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
        ));
        click(&mut feedback, "feedback-send");
        let error = failure(&view, &feedback);
        assert!(!error.contains("earlier version"), "{error}");
    }
    click(&mut feedback, "feedback-send");
    assert_eq!(issue(&view, &feedback), 1);
    let requests = server.requests();
    assert_eq!(requests.len(), 6);
    assert!(requests.iter().all(|request| request.id == requests[0].id));
    assert_eq!(server.issues().len(), 1);
}

/// A build without IDs saves a new draft again and drops the fields it does
/// not know.
#[gpui::test]
fn a_draft_rewritten_by_an_older_build_keeps_its_id(cx: &mut TestAppContext) {
    let (f, reader) = mount(cx);
    let server = Server::start(Knows::Id, 1);
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &server.endpoint);
    write_text(&view, &mut feedback, "Downgraded");
    click(&mut feedback, "feedback-send");
    failure(&view, &feedback);
    restart(reader, feedback, view);
    older_build_rewrites(&f);
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &server.endpoint);
    click_in_form(&mut feedback, "feedback-reopen-draft-0");
    log(&f, "written since");
    click(&mut feedback, "feedback-send");
    // The older build also dropped the first selection: recognized by its ID,
    // refused for its other contents, and no silent second issue.
    assert!(failure(&view, &feedback).contains("already has an earlier version"));
    let requests = server.requests();
    assert_eq!(id(&requests[0]), id(&requests[1]));
    assert_eq!(server.issues().len(), 1);
}

fn older_build_rewrites(f: &Fixture) {
    let draft = std::fs::read_dir(&f.drafts)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.is_dir())
        .unwrap();
    let last = (1..)
        .take_while(|n| *n < 100)
        .filter(|n| draft.join(format!("{n}.json")).exists())
        .last()
        .unwrap();
    let saved = std::fs::read(draft.join(format!("{last}.json"))).unwrap();
    let mut saved: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    saved.as_object_mut().unwrap().remove("submission").unwrap();
    std::fs::write(draft.join(format!("{}.json", last + 1)), saved.to_string()).unwrap();
}

#[gpui::test]
fn an_older_build_does_not_bring_a_retired_id_back(cx: &mut TestAppContext) {
    let (f, reader) = mount(cx);
    let server = Server::start(Knows::Id, 1);
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &server.endpoint);
    write_text(&view, &mut feedback, "First text");
    click(&mut feedback, "feedback-send");
    failure(&view, &feedback);
    write_text(&view, &mut feedback, "Second text");
    click(&mut feedback, "feedback-send");
    assert!(failure(&view, &feedback).contains("already has an earlier version"));
    let retired = id(&server.requests()[0]).to_owned();
    restart(reader, feedback, view);
    older_build_rewrites(&f);
    let (view, mut feedback) = open(reader);
    connect(&view, &mut feedback, &server.endpoint);
    click_in_form(&mut feedback, "feedback-reopen-draft-0");
    click(&mut feedback, "feedback-send");
    assert_eq!(issue(&view, &feedback), 2, "no second conflict");
    assert_ne!(id(&server.requests()[2]), retired);
}

const REPLACED: &str = "opened other-private-name.md after the log was replaced";

fn replace_log(f: &Fixture) {
    let path = f.directory.path().join("state/reader-diagnostic.log");
    std::fs::write(path, format!("{REPLACED}\n")).unwrap();
}
fn panel(view: &View, visual: &VisualTestContext) -> (&'static str, String) {
    view.read_with(visual, |view, cx| {
        let panel = view.live_logs.read(cx);
        (panel.title(), panel.snapshot().attachment_text.clone())
    })
}
/// A retry is due, and the log is replaced before the panel polls again.
fn log_replaced_after_the_first_attempt(
    f: &Fixture,
    reader: &mut VisualTestContext,
) -> (View, VisualTestContext) {
    let server = Server::start(Knows::Id, 1);
    let (view, mut feedback) = open(reader);
    feedback.simulate_resize(size(px(600.), px(1600.)));
    connect(&view, &mut feedback, &server.endpoint);
    write_text(&view, &mut feedback, "Replaced log");
    click(&mut feedback, "feedback-send");
    failure(&view, &feedback);
    replace_log(f);
    let (title, shown) = panel(&view, &feedback);
    assert_eq!(title, "Logs of the first attempt");
    assert!(!shown.contains(REPLACED), "not shown yet");
    (view, feedback)
}
fn asks_for_a_review(view: &View, visual: &mut VisualTestContext) {
    assert!(visual.debug_bounds("feedback-log-review").is_some());
    let (title, shown) = panel(view, visual);
    assert_eq!(title, "Live Logs");
    assert!(shown.contains(REPLACED));
}

#[gpui::test]
fn copy_does_not_release_a_replaced_log_unseen(cx: &mut TestAppContext) {
    let (f, reader) = mount(cx);
    let (view, mut feedback) = log_replaced_after_the_first_attempt(&f, reader);
    let copied = |visual: &mut VisualTestContext| {
        click(visual, "feedback-copy");
        visual.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap())
    };
    feedback.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("before".into())));
    assert_eq!(copied(&mut feedback), "before");
    asks_for_a_review(&view, &mut feedback);
    assert!(
        copied(&mut feedback).contains(REPLACED),
        "shown, then copied"
    );
    assert!(feedback.debug_bounds("feedback-log-review").is_none());
}

#[gpui::test]
fn copy_diagnostics_does_not_release_a_replaced_log_unseen(cx: &mut TestAppContext) {
    let (f, reader) = mount(cx);
    let (view, mut feedback) = log_replaced_after_the_first_attempt(&f, reader);
    let copied = |visual: &mut VisualTestContext| {
        view.update(visual, |view, cx| {
            view.live_logs
                .update(cx, |logs, cx| logs.copy_diagnostics(cx))
        });
        visual.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap())
    };
    feedback.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("before".into())));
    assert_eq!(copied(&mut feedback), "before");
    assert_eq!(panel(&view, &feedback).0, "Live Logs");
    assert!(
        copied(&mut feedback).contains(REPLACED),
        "shown, then copied"
    );
}

#[gpui::test]
fn export_does_not_release_a_replaced_log_unseen(cx: &mut TestAppContext) {
    let (f, reader) = mount(cx);
    let (view, mut feedback) = log_replaced_after_the_first_attempt(&f, reader);
    let exported = || -> Vec<String> {
        let root = okilum_shell_feedback::feedback_root(f.drafts.parent().unwrap());
        let Ok(reports) = std::fs::read_dir(root) else {
            return Vec::new();
        };
        reports
            .filter_map(|report| {
                std::fs::read_to_string(report.unwrap().path().join("diagnostics.json")).ok()
            })
            .collect()
    };
    click(&mut feedback, "feedback-export-report");
    assert_eq!(exported(), Vec::<String>::new());
    asks_for_a_review(&view, &mut feedback);
    click(&mut feedback, "feedback-export-report");
    let exported = exported();
    assert_eq!(exported.len(), 1);
    assert!(exported[0].contains(REPLACED), "shown, then exported");
}

#[gpui::test]
fn the_log_panel_names_what_it_shows(cx: &mut TestAppContext) {
    let (f, reader) = mount(cx);
    let (view, mut feedback) = log_replaced_after_the_first_attempt(&f, reader);
    feedback
        .executor()
        .advance_clock(std::time::Duration::from_millis(1100));
    draw(&mut feedback);
    let (title, shown) = panel(&view, &feedback);
    assert!(shown.contains(REPLACED), "the panel has polled");
    assert_eq!(title, "Live Logs");
}

/// The hint says what a retry sends, so no part of it may be cut off, and the
/// status below it stays within reach of scrolling the form.
#[gpui::test]
fn the_retry_hint_wraps_inside_the_form(cx: &mut TestAppContext) {
    let (f, reader) = mount(cx);
    let (view, mut feedback) = log_replaced_after_the_first_attempt(&f, reader);
    let mut cut_off = Vec::new();
    for title in ["Logs of the first attempt", "Live Logs"] {
        if title == "Live Logs" {
            feedback
                .executor()
                .advance_clock(std::time::Duration::from_millis(1100));
        }
        for width in [980., 600., 400.] {
            feedback.simulate_resize(size(px(width), px(700.)));
            draw(&mut feedback);
            assert_eq!(panel(&view, &feedback).0, title);
            let form = feedback.debug_bounds("feedback-form").unwrap();
            let hint = feedback.debug_bounds("feedback-first-attempt").unwrap();
            if hint.left() < form.left() || hint.right() > form.right() {
                cut_off.push(format!("{title} at {width}: {hint:?} in {form:?}"));
            }
            let status = reveal_form_control(&mut feedback, "feedback-error");
            let hint = feedback.debug_bounds("feedback-first-attempt").unwrap();
            assert!(
                status.top() >= hint.bottom(),
                "the status is below the hint"
            );
        }
    }
    assert!(cut_off.is_empty(), "cut off: {cut_off:#?}");
}
