use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;

/// One request as the loopback server saw it.
struct Seen {
    head: String,
    body: Vec<u8>,
}

/// A loopback HTTP server that answers every request with `status` and
/// `body` (`{endpoint}` in it becomes the server's own URL), and reports what
/// it received.
struct Mock {
    endpoint: Endpoint,
    seen: mpsc::Receiver<Seen>,
}

fn mock(status: u16, body: &str) -> Mock {
    mock_with_response(Some(status), "", body)
}

fn mock_with_response(status: Option<u16>, headers: &str, body: &str) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let upload = format!("http://127.0.0.1:{port}/");
    let body = body.replace("{endpoint}", &upload);
    let headers = headers.to_owned();
    let (tx, seen) = mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let mut reader = BufReader::new(stream);
            let mut head = String::new();
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
                head.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut body_in = vec![0; length];
            let _ = reader.read_exact(&mut body_in);
            let request_path = head.split_whitespace().nth(1).unwrap_or("/");
            let body = body.replace("{request_path}", request_path.trim_start_matches('/'));
            let _ = tx.send(Seen {
                head,
                body: body_in,
            });
            let Some(status) = status else { continue };
            let reason = if status == 200 { "OK" } else { "Error" };
            let _ = write!(
                reader.get_mut(),
                "HTTP/1.1 {status} {reason}\r\n{headers}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Mock {
        endpoint: Endpoint {
            page: upload.clone(),
            upload,
            timeout: Duration::from_secs(10),
        },
        seen,
    }
}

/// A loopback endpoint nothing listens on: the connection is refused.
fn closed_endpoint() -> Endpoint {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    Endpoint {
        upload: format!("http://127.0.0.1:{port}/"),
        page: format!("http://127.0.0.1:{port}/"),
        timeout: Duration::from_secs(5),
    }
}

/// A vault with one note; returns the vault and a snapshot of every file.
fn vault() -> (
    tempfile::TempDir,
    Vec<(String, Vec<u8>, std::time::SystemTime)>,
) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("Notes")).unwrap();
    std::fs::write(
        dir.path().join("Notes/Trip plan.md"),
        "# Trip plan\n\nPack the tent.\n",
    )
    .unwrap();
    let snapshot = snapshot(dir.path());
    (dir, snapshot)
}

fn snapshot(root: &std::path::Path) -> Vec<(String, Vec<u8>, std::time::SystemTime)> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                files.push((
                    path.strip_prefix(root).unwrap().display().to_string(),
                    std::fs::read(&path).unwrap(),
                    entry.metadata().unwrap().modified().unwrap(),
                ));
            }
        }
    }
    files.sort();
    files
}

fn share_from_vault(
    root: &std::path::Path,
    endpoint: &Endpoint,
    token: &str,
) -> Result<Shared, UploadError> {
    let text = std::fs::read_to_string(root.join("Notes/Trip plan.md")).unwrap();
    share(endpoint, &upload_name("Notes/Trip plan.md"), &text, token)
}

#[test]
fn a_share_uploads_the_note_publicly_for_30_days_and_returns_the_page_link() {
    let server = mock(
        200,
        r#"{"url":"{endpoint}f/0b6c/Trip%20plan.md","short":"https://short.example/abc","private":false,"expires_at":"2027-01-16T00:00:00Z"}"#,
    );
    let pages = mock(
        200,
        r#"{"url":"{endpoint}{request_path}","short":"https://short.example/page","private":false,"expires_at":"2027-01-16T00:00:00Z"}"#,
    );
    let endpoint = Endpoint {
        upload: server.endpoint.upload.clone(),
        page: pages.endpoint.page.clone(),
        timeout: server.endpoint.timeout,
    };
    let (vault, before) = vault();
    let shared = share_from_vault(vault.path(), &endpoint, "secret-token").unwrap();
    assert!(!shared.page_unavailable);

    let seen = server.seen.recv_timeout(Duration::from_secs(5)).unwrap();
    let head = seen.head.to_ascii_lowercase();
    assert!(head.starts_with("post / http/1.1"), "{head}");
    assert!(
        head.contains("authorization: bearer secret-token"),
        "{head}"
    );
    assert!(head.contains("expire: 30d"), "{head}");
    assert!(!head.contains("\r\nprivate:"), "a share is public: {head}");
    assert!(head.contains("multipart/form-data"), "{head}");
    let body = String::from_utf8_lossy(&seen.body);
    assert!(body.contains("name=\"file\""), "{body}");
    assert!(body.contains("filename=\"Trip plan.md\""), "{body}");
    assert!(body.contains("text/markdown"), "{body}");
    assert!(body.contains("# Trip plan\n\nPack the tent.\n"), "{body}");
    let page = pages
        .seen
        .recv_timeout(Duration::from_secs(2))
        .expect("sharing should attempt to publish a readable page");
    let mut request_line = page.head.lines().next().unwrap().split_whitespace();
    assert_eq!(request_line.next(), Some("PUT"));
    let url_path = request_line.next().unwrap();
    let topic = url_path
        .strip_prefix("/t/")
        .and_then(|path| path.strip_suffix("/note.html"))
        .unwrap();
    assert_eq!(topic.len(), 32);
    assert!(topic.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(shared.link, format!("{}{}", endpoint.page, &url_path[1..]));
    let page_head = page.head.to_ascii_lowercase();
    assert!(page_head.contains("authorization: bearer secret-token"));
    assert!(page_head.contains("expire: 30d"));
    assert!(page_head.contains("chat: off"));
    assert!(page_head.contains("content-type: text/html; charset=utf-8"));
    assert!(!page_head.contains("\r\nprivate:"));
    let html = String::from_utf8(page.body).unwrap();
    assert!(html.contains("<title>Trip plan</title>"));
    assert!(html.contains("Pack the tent."));
    assert!(html.contains(&format!(
        "href=\"{}f/0b6c/Trip%20plan.md\">Original Markdown",
        endpoint.upload
    )));
    assert_eq!(
        snapshot(vault.path()),
        before,
        "sharing never writes the vault"
    );
    let again = share_from_vault(vault.path(), &endpoint, "secret-token").unwrap();
    assert_ne!(again.link, shared.link);
}

#[test]
fn without_a_short_link_the_file_url_is_shared() {
    let endpoint = Endpoint::pomoi();
    let body = serde_json::json!({"url": "https://pomoi.co/f/1/Note.md"});
    assert_eq!(
        parse(&endpoint, &body),
        Ok((
            "https://pomoi.co/f/1/Note.md",
            "https://pomoi.co/f/1/Note.md"
        ))
    );
    let plain_short =
        serde_json::json!({"url": "https://pomoi.co/f/1/Note.md", "short": "http://x.example/a"});
    assert_eq!(
        parse(&endpoint, &plain_short).unwrap().1,
        "https://pomoi.co/f/1/Note.md"
    );
    for refused in [
        serde_json::json!({}),
        serde_json::json!({"short": "https://x.example/a"}),
        serde_json::json!({"url": "https://elsewhere.example/f/1/Note.md"}),
        serde_json::json!({"url": "https://pomoi.co/f/"}),
        serde_json::json!({"url": "https://pomoi.co/f/1/a b.md"}),
    ] {
        assert_eq!(parse(&endpoint, &refused), Err(UploadError::Response));
    }
}

#[test]
fn a_page_http_or_response_error_falls_back_to_the_original_markdown_link() {
    let redirect = mock(200, "{}");
    let location = format!("Location: {}redirect\r\n", redirect.endpoint.page);
    for (status, headers, answer, expected) in [
        (Some(401), "", "{}", "publish"),
        (Some(500), "", "{}", "publish"),
        (Some(200), "", "{}", "confirm"),
        (
            Some(200),
            "",
            r#"{"url":"{endpoint}{request_path}","private":true}"#,
            "confirm",
        ),
        (Some(307), &location, "{}", "confirm"),
        (None, "", "", "confirm"),
        (
            Some(200),
            "",
            r#"{"url":"https://elsewhere.example/note.html","private":false}"#,
            "confirm",
        ),
    ] {
        let files = mock(
            200,
            r#"{"url":"{endpoint}f/0b6c/Trip%20plan.md","short":"https://short.example/markdown"}"#,
        );
        let pages = mock_with_response(status, headers, answer);
        let (vault, before) = vault();
        let endpoint = Endpoint {
            page: pages.endpoint.page.clone(),
            ..files.endpoint.clone()
        };
        let shared = share_from_vault(vault.path(), &endpoint, "secret-token").unwrap();
        let page = pages.seen.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(page.head.starts_with("PUT /t/"));
        assert!(String::from_utf8(page.body)
            .unwrap()
            .contains("Original Markdown"));
        let Outcome::Copied { link, notice } = outcome(Ok(shared)) else {
            panic!("the original Markdown was published");
        };
        assert_eq!(link, "https://short.example/markdown");
        assert!(
            notice.contains(&format!(
                "Couldn’t {expected} the readable page. Markdown link copied"
            )),
            "{status:?}: {notice}"
        );
        assert!(notice.contains("anyone with the link can read it for 30 days"));
        assert_eq!(snapshot(vault.path()), before);
    }
    assert!(redirect.seen.try_recv().is_err());
}

#[test]
fn an_http_error_is_reported_and_the_vault_is_unchanged() {
    for (status, expected) in [
        (500, UploadError::Status(500)),
        (401, UploadError::Unauthorized),
        (413, UploadError::TooLarge),
    ] {
        let server = mock(status, r#"{"error":"nope"}"#);
        let (vault, before) = vault();
        let error = share_from_vault(vault.path(), &server.endpoint, "secret-token").unwrap_err();
        assert_eq!(error, expected);
        assert!(server.seen.recv_timeout(Duration::from_secs(5)).is_ok());
        assert_eq!(snapshot(vault.path()), before);
        let Outcome::Failed { message } = outcome(Err(error)) else {
            panic!("an error is not a share");
        };
        assert!(message.starts_with("Couldn’t share the note."), "{message}");
        assert!(message.contains("Nothing was changed."), "{message}");
        assert!(!message.contains("secret-token"), "{message}");
    }
}

#[test]
fn an_unreadable_answer_is_an_error() {
    let server = mock(200, "<html>not json</html>");
    let (vault, before) = vault();
    let error = share_from_vault(vault.path(), &server.endpoint, "t").unwrap_err();
    assert_eq!(error, UploadError::Response);
    assert_eq!(snapshot(vault.path()), before);
}

#[test]
fn a_network_failure_is_reported_and_the_vault_is_unchanged() {
    let (vault, before) = vault();
    let error = share_from_vault(vault.path(), &closed_endpoint(), "secret-token").unwrap_err();
    assert!(matches!(error, UploadError::Network(_)), "{error:?}");
    assert_eq!(snapshot(vault.path()), before);
    let Outcome::Failed { message } = outcome(Err(error)) else {
        panic!("an error is not a share");
    };
    assert!(message.contains("couldn’t be reached"), "{message}");
}

#[test]
fn a_timeout_is_a_network_failure() {
    // Accepts and never answers.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hold = std::thread::spawn(move || {
        let held = listener.accept();
        std::thread::sleep(Duration::from_secs(3));
        drop(held);
    });
    let endpoint = Endpoint {
        upload: format!("http://127.0.0.1:{port}/"),
        page: format!("http://127.0.0.1:{port}/"),
        timeout: Duration::from_millis(500),
    };
    let error = share(&endpoint, "a.md", "x", "t").unwrap_err();
    assert!(matches!(error, UploadError::Network(_)), "{error:?}");
    hold.join().unwrap();
}

#[test]
fn without_a_token_nothing_is_sent() {
    let server = mock(200, "{}");
    let (vault, before) = vault();
    let error = share_from_vault(vault.path(), &server.endpoint, "").unwrap_err();
    assert_eq!(error, UploadError::NoToken);
    assert!(
        server
            .seen
            .recv_timeout(Duration::from_millis(300))
            .is_err(),
        "no request without a token"
    );
    assert_eq!(snapshot(vault.path()), before);
    let Outcome::Failed { message } = outcome(Err(error)) else {
        panic!("an error is not a share");
    };
    assert!(message.contains("Settings → Files and images"), "{message}");
}

#[test]
fn an_oversized_note_is_refused_before_sending() {
    let server = mock(200, "{}");
    let big = "x".repeat(MAX_NOTE_BYTES + 1);
    assert_eq!(
        share(&server.endpoint, "big.md", &big, "t"),
        Err(UploadError::TooLarge)
    );
    assert!(server
        .seen
        .recv_timeout(Duration::from_millis(300))
        .is_err());
}

#[test]
fn the_upload_name_is_the_notes_own_name() {
    assert_eq!(upload_name("Notes/Trip plan.md"), "Trip plan.md");
    assert_eq!(upload_name("a\\b\\Report.markdown"), "Report.markdown");
    assert_eq!(upload_name("README"), "README.md");
    assert_eq!(upload_name(""), "Note.md");
}

#[gpui::test]
fn a_finished_share_copies_the_link_and_confirms(cx: &mut gpui::TestAppContext) {
    let outcome = cx.update(|cx| {
        finish(
            Ok(Shared {
                link: "https://short.example/abc".into(),
                page_unavailable: false,
            }),
            cx,
        )
    });
    let Outcome::Copied { link, notice } = outcome else {
        panic!("a share is copied");
    };
    assert_eq!(link, "https://short.example/abc");
    assert!(notice.contains("https://short.example/abc"), "{notice}");
    assert!(notice.contains("30 days"), "{notice}");
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("https://short.example/abc".into())
    );
}

#[gpui::test]
fn a_failed_share_leaves_the_clipboard_alone(cx: &mut gpui::TestAppContext) {
    cx.write_to_clipboard(gpui::ClipboardItem::new_string("before".into()));
    let outcome = cx.update(|cx| finish(Err(UploadError::Status(502)), cx));
    assert!(matches!(outcome, Outcome::Failed { .. }));
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("before".into())
    );
}
