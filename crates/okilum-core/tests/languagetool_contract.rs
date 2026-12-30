//! #3927: the LanguageTool client against a loopback server that answers
//! with responses recorded from api.languagetool.org (synthetic text only,
//! `tests/fixtures/languagetool/`), plus error statuses, 429 and timeouts.
use okilum_core::spellcheck::languagetool::{
    check, CheckError, Checked, Credentials, Request, MAX_CHUNK_BYTES, TIMEOUT,
};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SPELING: &str = include_str!("fixtures/languagetool/text-speling.json");
const MARKUP: &str = include_str!("fixtures/languagetool/data-markup.json");
const UTF16: &str = include_str!("fixtures/languagetool/data-utf16.json");
const UNKNOWN_LANGUAGE: &str = include_str!("fixtures/languagetool/400-unknown-language.txt");
const PREMIUM_AUTH: &str = include_str!("fixtures/languagetool/403-premium-auth.txt");

/// One request as the server saw it: path and decoded form fields.
#[derive(Clone, Debug)]
struct Seen {
    path: String,
    content_type: String,
    form: BTreeMap<String, String>,
}

impl Seen {
    fn annotation(&self) -> Vec<serde_json::Value> {
        let data: serde_json::Value = serde_json::from_str(&self.form["data"]).unwrap();
        data["annotation"].as_array().unwrap().clone()
    }

    /// Every part's text in order, as LanguageTool counts offsets.
    fn full_text(&self) -> String {
        self.annotation()
            .iter()
            .map(|part| part["text"].as_str().or(part["markup"].as_str()).unwrap())
            .collect()
    }
}

struct Answer {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
    delay: Duration,
}

impl Answer {
    fn json(body: &str) -> Self {
        Self::status(200, body)
    }
    fn status(status: u16, body: &str) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.to_string(),
            delay: Duration::ZERO,
        }
    }
}

type Responder = dyn Fn(&Seen) -> Answer + Send + Sync;

struct Mock {
    endpoint: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

fn serve(responder: impl Fn(&Seen) -> Answer + Send + Sync + 'static) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}/v2/check", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let responder: Arc<Responder> = Arc::new(responder);
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (log, responder) = (log.clone(), responder.clone());
            std::thread::spawn(move || answer(stream, &log, &*responder));
        }
    });
    Mock { endpoint, seen }
}

fn answer(stream: TcpStream, log: &Mutex<Vec<Seen>>, responder: &Responder) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("")
        .to_string();
    let (mut length, mut content_type) = (0, String::new());
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':').unwrap();
        match name.to_ascii_lowercase().as_str() {
            "content-length" => length = value.trim().parse().unwrap(),
            "content-type" => content_type = value.trim().to_string(),
            _ => {}
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let form = url::form_urlencoded::parse(&body).into_owned().collect();
    let seen = Seen {
        path,
        content_type,
        form,
    };
    log.lock().unwrap().push(seen.clone());
    let answer = responder(&seen);
    std::thread::sleep(answer.delay);
    let mut out = stream;
    let mut head = format!(
        "HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n",
        answer.status,
        answer.body.len()
    );
    for (name, value) in &answer.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let _ = out.write_all(format!("{head}\r\n{}", answer.body).as_bytes());
}

fn request<'a>(endpoint: &'a str, credentials: Option<&'a Credentials>) -> Request<'a> {
    Request {
        endpoint,
        language: "auto",
        credentials,
        timeout: TIMEOUT,
    }
}

fn run(mock: &Mock, source: &str) -> Result<Checked, CheckError> {
    check(&request(&mock.endpoint, None), source, &|| false).map(Option::unwrap)
}

fn seen(mock: &Mock) -> Vec<Seen> {
    mock.seen.lock().unwrap().clone()
}

#[test]
fn recorded_markup_answer_maps_to_the_note() {
    // The recording's request annotated exactly this note.
    let mock = serve(|_| Answer::json(MARKUP));
    let source = "# Run `cargo biuld` and see teh result.\n";
    let checked = run(&mock, source).unwrap();
    assert_eq!(checked.matches.len(), 1);
    let found = &checked.matches[0];
    assert_eq!(&source[found.range.clone()], "teh");
    assert_eq!(found.replacements.first().map(String::as_str), Some("the"));
    assert!(found.replacements.len() <= 5);
    assert_eq!(found.rule_id, "MORFOLOGIK_RULE_EN_US");
    assert_eq!(found.issue_type, "misspelling");
    assert_eq!(found.category, "Possible Typo");
    assert_eq!(found.text(), "Possible spelling mistake found.");
    assert_eq!(checked.language.as_deref(), Some("en-US"));
    assert!(!checked.incomplete);

    let seen = seen(&mock);
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/v2/check");
    assert!(seen[0]
        .content_type
        .starts_with("application/x-www-form-urlencoded"));
    assert_eq!(seen[0].form["language"], "auto");
    assert!(!seen[0].form.contains_key("text"));
    assert!(!seen[0].form.contains_key("username"));
    assert!(!seen[0].form.contains_key("apiKey"));
    assert_eq!(seen[0].full_text(), source);
    assert!(seen[0].annotation().contains(&serde_json::json!({
        "markup": "`cargo biuld`", "interpretAs": "Dummy"
    })));
}

#[test]
fn recorded_offsets_count_utf16_units() {
    let mock = serve(|_| Answer::json(UTF16));
    let source = "Zürich 😀 has a speling mistake.";
    let checked = run(&mock, source).unwrap();
    assert_eq!(checked.matches.len(), 1);
    assert_eq!(&source[checked.matches[0].range.clone()], "speling");
    assert_eq!(checked.matches[0].replacements[0], "spelling");
}

#[test]
fn premium_credentials_are_form_fields() {
    let mock = serve(|_| Answer::json(SPELING));
    let credentials = Credentials::new("me@example.org", "s3cret").unwrap();
    let source = "This note has a speling mistake.";
    let checked = check(
        &request(&mock.endpoint, Some(&credentials)),
        source,
        &|| false,
    )
    .unwrap()
    .unwrap();
    assert_eq!(&source[checked.matches[0].range.clone()], "speling");
    let seen = seen(&mock);
    assert_eq!(seen[0].form["username"], "me@example.org");
    assert_eq!(seen[0].form["apiKey"], "s3cret");
}

#[test]
fn refused_credentials_and_requests_are_quiet_errors() {
    let mock = serve(|_| Answer::status(403, PREMIUM_AUTH));
    let error = run(&mock, "Hi there.").unwrap_err();
    assert!(matches!(&error, CheckError::Unauthorized(reason) if reason.contains("api key")));
    assert!(error.status_text().contains("Settings → Spelling"));

    let mock = serve(|_| Answer::status(400, UNKNOWN_LANGUAGE));
    let error = run(&mock, "Hi there.").unwrap_err();
    let CheckError::BadRequest(reason) = &error else {
        panic!("{error:?}")
    };
    assert!(
        reason.starts_with("'xx-YY' is not a language code"),
        "{reason}"
    );
    assert!(!reason.contains('\n'));
}

#[test]
fn server_errors_report_their_status() {
    for status in [500, 502, 503] {
        let mock = serve(move |_| Answer::status(status, "Internal error"));
        assert_eq!(run(&mock, "Hi there."), Err(CheckError::Server(status)));
    }
    let mock = serve(|_| Answer::status(200, "<html>maintenance</html>"));
    assert_eq!(run(&mock, "Hi there."), Err(CheckError::Response));
}

/// A note that needs exactly two requests.
fn two_chunk_note() -> String {
    let paragraph = format!("{} speling\n\n", "Word ".repeat(200));
    paragraph.repeat(MAX_CHUNK_BYTES / paragraph.len() + 2)
}

#[test]
fn rate_limit_stops_the_check_with_retry_after() {
    let mock = serve(|_| {
        let mut answer = Answer::status(429, "Too many requests");
        answer.headers.push(("Retry-After", "30".into()));
        answer
    });
    let note = two_chunk_note();
    assert_eq!(
        run(&mock, &note),
        Err(CheckError::RateLimited(Some(Duration::from_secs(30))))
    );
    // The second chunk is never sent after a 429.
    assert_eq!(seen(&mock).len(), 1);
}

#[test]
fn rate_limit_bounds_the_spelling_deadline() {
    for (header, expected) in [
        ("18446744073709551615", Some(86_400)),
        ("999999999999", Some(86_400)),
        ("0", Some(1)),
        ("invalid", None),
    ] {
        let mock = serve(move |_| {
            let mut answer = Answer::status(429, "Too many requests");
            answer.headers.push(("Retry-After", header.into()));
            answer
        });
        let Err(CheckError::RateLimited(wait)) = run(&mock, "speling") else {
            panic!("expected a rate limit for {header}");
        };
        assert_eq!(wait, expected.map(Duration::from_secs), "{header}");
        if let Some(wait) = wait {
            assert!(std::time::Instant::now().checked_add(wait).is_some());
        }
    }
}

#[test]
fn chunks_are_capped_and_offsets_shifted() {
    // Answer like LanguageTool: flag each "speling" in the request's text.
    let mock = serve(|seen| {
        let text = seen.full_text();
        let matches: Vec<_> = text
            .match_indices("speling")
            .map(|(at, word)| {
                serde_json::json!({
                    "message": "Possible spelling mistake found.",
                    "offset": text[..at].encode_utf16().count(),
                    "length": word.len(),
                    "replacements": [{"value": "spelling"}],
                    "rule": {"id": "MORFOLOGIK_RULE_EN_US", "issueType": "misspelling"},
                })
            })
            .collect();
        Answer::json(&serde_json::json!({ "matches": matches }).to_string())
    });
    let note = two_chunk_note();
    let checked = run(&mock, &note).unwrap();
    let seen = seen(&mock);
    assert_eq!(seen.len(), 2);
    let mut joined = String::new();
    for request in &seen {
        assert!(request.full_text().len() <= MAX_CHUNK_BYTES);
        joined.push_str(&request.full_text());
    }
    assert_eq!(joined, note);
    assert_eq!(checked.matches.len(), note.matches("speling").count());
    for found in &checked.matches {
        assert_eq!(&note[found.range.clone()], "speling");
    }
}

#[test]
fn a_cancelled_check_sends_no_further_chunk() {
    let mock = serve(|_| Answer::json(r#"{"matches":[]}"#));
    let note = two_chunk_note();
    let seen_now = mock.seen.clone();
    let result = check(&request(&mock.endpoint, None), &note, &|| {
        !seen_now.lock().unwrap().is_empty()
    });
    assert_eq!(result, Ok(None));
    assert_eq!(seen(&mock).len(), 1);
}

#[test]
fn a_slow_server_times_out() {
    let mock = serve(|_| {
        let mut answer = Answer::json(SPELING);
        answer.delay = Duration::from_secs(3);
        answer
    });
    let request = Request {
        timeout: Duration::from_millis(300),
        ..request(&mock.endpoint, None)
    };
    let started = std::time::Instant::now();
    assert_eq!(
        check(&request, "This note has a speling mistake.", &|| false),
        Err(CheckError::Timeout)
    );
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn no_server_is_a_network_error() {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let endpoint = format!("http://127.0.0.1:{port}/v2/check");
    let error = check(&request(&endpoint, None), "Hi there.", &|| false).unwrap_err();
    assert!(matches!(error, CheckError::Network(_)), "{error:?}");
    assert!(error
        .status_text()
        .starts_with("LanguageTool couldn’t be reached"));
}

#[test]
fn nothing_to_check_sends_nothing() {
    let mock = serve(|_| Answer::json(SPELING));
    let checked = run(&mock, "---\ntitle: x\n---\n```\nspeling\n```\n\n").unwrap();
    assert!(checked.matches.is_empty());
    assert!(seen(&mock).is_empty());
}
