use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    time::{Duration, SystemTime},
};

const TARGET: Target<'static> = Target {
    app: "ok-player",
    repository: "BeFeast/ok-player",
};
const CREATED: &str =
    r#"{"issue_number":42,"issue_url":"https://git.oklabs.uk/BeFeast/ok-player/issues/42"}"#;

fn report() -> Report<'static> {
    Report {
        report_id: None,
        target: TARGET,
        text: "a report",
        title: None,
        kind: Kind::Feature,
        meta: serde_json::json!({"version":"1"}),
        screenshot: None,
        log: None,
        video: None,
        install_id: None,
        reporter_name: None,
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}
fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

fn mock(
    response: Option<String>,
    before_response: impl FnOnce() + Send + 'static,
) -> (String, std::thread::JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!(
        "http://{}/api/feedback/ok-player",
        listener.local_addr().unwrap()
    );
    let worker = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut length = None;
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                length = Some(value.trim().parse().unwrap());
            }
            if line == "\r\n" {
                break;
            }
        }
        let mut body = vec![0; length.unwrap()];
        reader.read_exact(&mut body).unwrap();
        before_response();
        if let Some(response) = response {
            socket.write_all(response.as_bytes()).unwrap();
        }
        body
    });
    (endpoint, worker)
}

#[test]
fn multipart_preserves_field_order_and_attachment_bytes() {
    let png = b"\x89PNG\r\n\x1a\nimage";
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"video data").unwrap();
    use std::io::Seek;
    file.rewind().unwrap();
    let (endpoint, worker) = mock(
        Some(format!(
            "HTTP/1.1 201 Created\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{CREATED}",
            CREATED.len()
        )),
        || {},
    );
    let report = Report {
        report_id: Some(ReportId::parse("87a84a24-6a4a-48c8-b5ba-34352eea1ea8").unwrap()),
        title: Some("feature title"),
        screenshot: Some(png),
        log: Some("log text"),
        video: Some(Video {
            file,
            name: "clip.webm",
            mime: "video/webm",
        }),
        install_id: Some("71973b67-77e5-4fde-9097-9e7301c4bc04".parse().unwrap()),
        reporter_name: Some("tester"),
        ..report()
    };
    runtime().block_on(async {
        assert_eq!(
            report
                .send_to(&client(), &endpoint)
                .await
                .unwrap()
                .issue_number,
            42
        );
    });
    let wire = worker.join().unwrap();
    let boundary = wire.split(|b| *b == b'\r').next().unwrap();
    let mut expected = Vec::new();
    for (headers, body) in [
        ("name=\"text\"", b"a report".as_slice()),
        ("name=\"kind\"", b"fr"),
        (
            "name=\"report_id\"",
            b"87a84a24-6a4a-48c8-b5ba-34352eea1ea8",
        ),
        (
            "name=\"install_id\"",
            b"71973b67-77e5-4fde-9097-9e7301c4bc04",
        ),
        ("name=\"meta\"", br#"{"version":"1"}"#),
        ("name=\"reporter_name\"", b"tester"),
        ("name=\"title\"", b"feature title"),
        (
            "name=\"screenshot\"; filename=\"screenshot.png\"\r\nContent-Type: image/png",
            png,
        ),
        ("name=\"log\"", b"log text"),
        (
            "name=\"video\"; filename=\"clip.webm\"\r\nContent-Type: video/webm",
            b"video data",
        ),
    ] {
        expected.extend_from_slice(boundary);
        write!(
            expected,
            "\r\nContent-Disposition: form-data; {headers}\r\n\r\n"
        )
        .unwrap();
        expected.extend_from_slice(body);
        expected.extend_from_slice(b"\r\n");
    }
    expected.extend_from_slice(boundary);
    expected.extend_from_slice(b"--\r\n");
    assert_eq!(
        String::from_utf8_lossy(&wire),
        String::from_utf8_lossy(&expected)
    );
    assert_eq!(wire, expected);
}

#[test]
fn multipart_checks_exact_character_and_byte_limits() {
    let text = "Ω".repeat(10_000);
    let title = "Ω".repeat(256);
    let log = "Ω".repeat(MAX_LOG / 2);
    let mut screenshot = vec![0; MAX_IMAGE + 1];
    screenshot[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    let meta = |size: usize| serde_json::json!({"a":"x".repeat(size - 8)});
    assert!(Report {
        text: &text,
        title: Some(&title),
        meta: meta(16 * 1024),
        screenshot: Some(&screenshot[..MAX_IMAGE]),
        log: Some(&log),
        ..report()
    }
    .multipart()
    .is_ok());
    for report in [
        Report {
            text: &format!("{text}Ω"),
            ..report()
        },
        Report {
            title: Some(&format!("{title}Ω")),
            ..report()
        },
        Report {
            meta: meta(16 * 1024 + 1),
            ..report()
        },
        Report {
            meta: serde_json::json!([]),
            ..report()
        },
        Report {
            screenshot: Some(&screenshot),
            ..report()
        },
        Report {
            log: Some(&format!("{log}x")),
            ..report()
        },
    ] {
        assert!(report.multipart().is_err());
    }
}

#[test]
fn receipt_requires_the_apps_exact_repo_and_issue_number() {
    assert_eq!(
        TARGET.endpoint().unwrap(),
        "https://pomoi.co/api/feedback/ok-player"
    );
    assert_eq!(
        Receipt::parse(CREATED.as_bytes(), TARGET)
            .unwrap()
            .issue_number,
        42
    );
    for url in [
        "https://git.oklabs.uk/BeFeast/okilum/issues/42",
        "https://git.oklabs.uk/BeFeast/ok-player/issues/43",
        "https://git.oklabs.uk/BeFeast/ok-player/issues/42?next=elsewhere",
        "https://example.com/BeFeast/ok-player/issues/42",
    ] {
        let body = serde_json::json!({"issue_number":42,"issue_url":url});
        assert!(Receipt::parse(&serde_json::to_vec(&body).unwrap(), TARGET).is_err());
    }
}

fn draft() -> Draft<serde_json::Value> {
    Draft {
        version: 1,
        contents: serde_json::json!({"text":"a report"}),
        screenshot: None,
        status: "Draft saved".into(),
        sent: false,
        delivery: DeliveryState::Draft,
    }
}

#[test]
fn outbox_persists_before_request_and_retains_retry_after_on_429() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("draft");
    let mut outbox = Outbox::new(path.clone());
    let (endpoint, worker) = mock(
        Some("HTTP/1.1 429 Too Many Requests\r\nRetry-After: 90\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()),
        {
            let path = path.clone();
            move || {
                let (_, saved) = Outbox::load::<serde_json::Value>(path).unwrap();
                assert_eq!(saved.contents["text"], "a report");
                assert_eq!(saved.delivery, DeliveryState::Uncertain);
            }
        },
    );
    let before = SystemTime::now();
    outbox.begin_send(draft(), None).unwrap();
    let error =
        runtime().block_on(async { report().send_to(&client(), &endpoint).await.unwrap_err() });
    worker.join().unwrap();
    let delivery = error
        .downcast_ref::<AttemptFailure>()
        .unwrap()
        .delivery_state();
    let DeliveryState::RateLimited(Some(retry)) = delivery else {
        panic!("{error:#}")
    };
    assert!(SystemTime::from(retry.0) >= before + Duration::from_secs(90));
    assert!(SystemTime::from(retry.0) <= SystemTime::now() + Duration::from_secs(90));
    let (_, mut saved) = Outbox::load::<serde_json::Value>(path.clone()).unwrap();
    saved.delivery = delivery;
    outbox.save(saved, None).unwrap();
    let (_, saved) = Outbox::load::<serde_json::Value>(path).unwrap();
    assert_eq!(saved.delivery, delivery);
    assert_eq!(
        RetryAfter::parse("Wed, 21 Oct 2015 07:28:00 GMT"),
        Some(RetryAfter(
            chrono::DateTime::from_timestamp(1_445_412_480, 0).unwrap()
        ))
    );
}

#[test]
fn outbox_keeps_lost_response_uncertain_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("draft");
    let (endpoint, worker) = mock(None, || {});
    Outbox::new(path.clone()).begin_send(draft(), None).unwrap();
    let error =
        runtime().block_on(async { report().send_to(&client(), &endpoint).await.unwrap_err() });
    assert!(!worker.join().unwrap().is_empty());
    assert_eq!(
        error
            .downcast_ref::<AttemptFailure>()
            .unwrap()
            .delivery_state(),
        DeliveryState::Uncertain
    );
    let (_, saved) = Outbox::load::<serde_json::Value>(path).unwrap();
    assert_eq!(saved.delivery, DeliveryState::Uncertain);
    assert!(!saved.sent);
}

#[test]
fn old_draft_revisions_remain_readable_and_sent_drafts_are_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("draft");
    std::fs::create_dir(&path).unwrap();
    std::fs::write(
        path.join("1.json"),
        br#"{"version":1,"text":"old report","feature":true,"include_log":false,"video":null,"screenshot":null,"status":"Review before sending","sent":false}"#,
    )
    .unwrap();
    let (mut outbox, mut saved) = Outbox::load::<serde_json::Value>(path).unwrap();
    assert_eq!(saved.contents["text"], "old report");
    assert_eq!(saved.contents["feature"], true);
    assert_eq!(saved.delivery, DeliveryState::Draft);
    let (pending, errors) = discover::<serde_json::Value>(dir.path(), |_| Ok(())).unwrap();
    assert_eq!(pending.len(), 1);
    assert!(errors.is_empty());

    saved.sent = true;
    outbox.save(saved, None).unwrap();
    let (pending, errors) = discover::<serde_json::Value>(dir.path(), |_| Ok(())).unwrap();
    assert!(pending.is_empty() && errors.is_empty());
}

#[test]
fn multipart_checks_identity_fields_and_content_rules() {
    let v4: uuid::Uuid = "71973b67-77e5-4fde-9097-9e7301c4bc04".parse().unwrap();
    let name = "Ω".repeat(128);
    let png = b"\x89PNG\r\n\x1a\nimage";
    assert!(Report {
        install_id: Some(v4),
        reporter_name: Some(&name),
        screenshot: Some(png),
        ..report()
    }
    .multipart()
    .is_ok());
    // An empty reporter name is dropped rather than requiring an install id.
    assert!(Report {
        reporter_name: Some(""),
        ..report()
    }
    .multipart()
    .is_ok());
    let too_long = format!("{name}Ω");
    for (case, report) in [
        (
            "nil uuid",
            Report {
                install_id: Some(uuid::Uuid::nil()),
                ..report()
            },
        ),
        (
            "uuid v7",
            Report {
                install_id: Some("017f22e2-79b0-7cc3-98c4-dc0c0c07398f".parse().unwrap()),
                ..report()
            },
        ),
        (
            "v4 with a non-RFC 4122 variant",
            Report {
                install_id: Some("71973b67-77e5-4fde-c097-9e7301c4bc04".parse().unwrap()),
                ..report()
            },
        ),
        (
            "reporter name over 128",
            Report {
                install_id: Some(v4),
                reporter_name: Some(&too_long),
                ..report()
            },
        ),
        (
            "reporter name with a line break",
            Report {
                install_id: Some(v4),
                reporter_name: Some("a\nb"),
                ..report()
            },
        ),
        (
            "reporter name without install id",
            Report {
                reporter_name: Some("tester"),
                ..report()
            },
        ),
        (
            "identity inside meta",
            Report {
                meta: serde_json::json!({"Install_ID": v4.to_string()}),
                ..report()
            },
        ),
        (
            "reporter name inside meta",
            Report {
                meta: serde_json::json!({"reporter_name": "tester"}),
                ..report()
            },
        ),
        (
            "NUL in text",
            Report {
                text: "a\0b",
                ..report()
            },
        ),
        (
            "non-PNG screenshot",
            Report {
                screenshot: Some(b"GIF89a"),
                ..report()
            },
        ),
    ] {
        assert!(report.multipart().is_err(), "{case} must be rejected");
    }
}

#[test]
fn receipt_rejects_malformed_bodies() {
    for body in [
        "",
        "not json",
        r#"{"issue_url":"https://git.oklabs.uk/BeFeast/ok-player/issues/42"}"#,
        r#"{"issue_number":42}"#,
        r#"{"issue_number":0,"issue_url":"https://git.oklabs.uk/BeFeast/ok-player/issues/0"}"#,
        r#"{"issue_number":"42","issue_url":"https://git.oklabs.uk/BeFeast/ok-player/issues/42"}"#,
        r#"{"issue_number":42,"issue_url":"http://git.oklabs.uk/BeFeast/ok-player/issues/42"}"#,
    ] {
        assert!(
            Receipt::parse(body.as_bytes(), TARGET).is_err(),
            "{body:?} must be rejected"
        );
    }
}

fn reply(status: &str, body: &str) -> AttemptFailure {
    reply_to(report(), status, body)
}

fn reply_to(report: Report<'static>, status: &str, body: &str) -> AttemptFailure {
    let (endpoint, worker) = mock(
        Some(format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )),
        || {},
    );
    let error =
        runtime().block_on(async { report.send_to(&client(), &endpoint).await.unwrap_err() });
    worker.join().unwrap();
    *error.downcast_ref::<AttemptFailure>().unwrap()
}

#[test]
fn delivery_state_follows_the_response() {
    // 201 without a valid receipt: the server may have created the issue.
    let failure = reply("201 Created", r#"{"issue_number":42}"#);
    assert!(matches!(failure, AttemptFailure::Receipt));
    assert_eq!(failure.delivery_state(), DeliveryState::Uncertain);
    // A server rejection keeps the draft for an ordinary retry.
    let failure = reply("503 Service Unavailable", r#"{"error":"down"}"#);
    assert!(matches!(failure, AttemptFailure::Http { .. }));
    assert_eq!(failure.delivery_state(), DeliveryState::Draft);
    // 429 without Retry-After is still rate limited, without a deadline.
    assert_eq!(
        reply("429 Too Many Requests", "").delivery_state(),
        DeliveryState::RateLimited(None)
    );
    // A refused connection never reached the server.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let error = runtime().block_on(async {
        report()
            .send_to(
                &client(),
                &format!("http://127.0.0.1:{port}/api/feedback/ok-player"),
            )
            .await
            .unwrap_err()
    });
    assert_eq!(
        error
            .downcast_ref::<AttemptFailure>()
            .unwrap()
            .delivery_state(),
        DeliveryState::Draft
    );
}

#[test]
fn outbox_refuses_early_retry_without_replacing_the_saved_revision() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("draft");
    let mut saved = draft();
    saved.delivery = DeliveryState::RateLimited(RetryAfter::parse("3600"));
    Outbox::new(path.clone()).save(saved.clone(), None).unwrap();
    let (mut outbox, recovered) = Outbox::load::<serde_json::Value>(path.clone()).unwrap();
    let error = outbox.begin_send(recovered, None).unwrap_err();
    assert!(error.to_string().contains("Retry after"));
    assert!(!path.join("2.json").exists());
    assert_eq!(
        Outbox::load::<serde_json::Value>(path).unwrap().1.delivery,
        saved.delivery
    );
    for deadline in [RetryAfter::parse("Wed, 21 Oct 2015 07:28:00 GMT"), None] {
        saved.delivery = DeliveryState::RateLimited(deadline);
        outbox.begin_send(saved.clone(), None).unwrap();
    }
}

#[test]
fn retry_deadlines_are_bounded_even_after_recovery() {
    for value in [
        "99999999999",
        "9999999999999999999999999999",
        "Fri, 31 Dec 9999 23:59:59 GMT",
    ] {
        let before = SystemTime::now();
        let deadline = RetryAfter::parse(value).unwrap();
        let hour = Duration::from_secs(3600);
        assert!(SystemTime::from(deadline.0) >= before + hour);
        assert!(SystemTime::from(deadline.0) <= SystemTime::now() + hour);
        assert!(DeliveryState::RateLimited(Some(deadline))
            .check_retry()
            .is_err());
    }
    for value in ["Wed, 21 Oct 2015 07:28:00 GMT", "garbage", "0"] {
        DeliveryState::RateLimited(RetryAfter::parse(value))
            .check_retry()
            .unwrap();
    }
    let legacy = RetryAfter(chrono::DateTime::from(
        SystemTime::now() + Duration::from_secs(86400),
    ));
    DeliveryState::RateLimited(Some(legacy))
        .check_retry()
        .unwrap();
}

#[cfg(unix)]
#[test]
fn private_outbox_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("feedback-drafts");
    let path = root.join("draft");
    Outbox::new(path.clone())
        .save(draft(), Some(b"private"))
        .unwrap();
    let mode = |path: &std::path::Path| path.metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&root), 0o700);
    assert_eq!(mode(&path), 0o700);
    for entry in std::fs::read_dir(path).unwrap() {
        assert_eq!(mode(&entry.unwrap().path()), 0o600);
    }
}

#[test]
fn sent_retention_preserves_unsent_and_corrupt_drafts() {
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let unsent = root.join("unsent");
    Outbox::new(unsent.clone())
        .save(draft(), Some(b"unsent"))
        .unwrap();
    let corrupt = root.join("broken");
    fs::create_dir(&corrupt).unwrap();
    fs::write(corrupt.join("1.json"), b"broken").unwrap();
    for i in 0..12 {
        let mut saved = draft();
        saved.sent = true;
        let path = root.join(format!("sent-{i:02}"));
        Outbox::new(path.clone())
            .save(saved, Some(b"sent"))
            .unwrap();
        fs::File::options()
            .write(true)
            .open(path.join("1.json"))
            .unwrap()
            .set_times(
                fs::FileTimes::new()
                    .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(i + 1)),
            )
            .unwrap();
    }
    let (found, errors) = discover::<serde_json::Value>(root, |_| Ok(())).unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0.directory, unsent);
    assert_eq!(
        found[0].0.screenshot(&found[0].1).unwrap().unwrap(),
        b"unsent"
    );
    assert_eq!(fs::read(corrupt.join("1.json")).unwrap(), b"broken");
    assert!(!root.join("sent-01").exists());
    assert!(root.join("sent-02/1.json").exists());
}

#[test]
fn corrupt_sent_screenshot_prevents_retirement() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..11 {
        let path = dir.path().join(format!("sent-{i:02}"));
        let mut saved = draft();
        saved.sent = true;
        Outbox::new(path.clone())
            .save(saved, Some(b"original"))
            .unwrap();
        if i == 0 {
            let (_, saved) = Outbox::load::<serde_json::Value>(path.clone()).unwrap();
            std::fs::write(path.join(saved.screenshot.unwrap()), b"changed").unwrap();
        }
    }
    let (_, errors) = discover::<serde_json::Value>(dir.path(), |_| Ok(())).unwrap();
    assert_eq!(errors.len(), 1);
    assert!(dir.path().join("sent-00/1.json").exists());
}

#[test]
fn report_id_is_canonical_private_and_never_metadata() {
    let name = "87a84a24-6a4a-48c8-b5ba-34352eea1ea8";
    let key = ReportId::parse(name).unwrap();
    assert!(!format!("{key:?}").contains(name));
    for invalid in [
        "bad",
        "87a84a24-6a4a-18c8-b5ba-34352eea1ea8",
        &name.to_uppercase(),
    ] {
        assert!(ReportId::parse(invalid).is_err());
    }
    assert!(Report {
        report_id: Some(key),
        install_id: Some(name.parse().unwrap()),
        ..report()
    }
    .multipart()
    .is_err());
    assert!(Report {
        meta: serde_json::json!({"REPORT_ID": name}),
        ..report()
    }
    .multipart()
    .is_err());
}

#[test]
fn answers_about_the_report_id_are_told_from_ordinary_failures() {
    use AttemptFailure::*;
    let identified = || Report {
        report_id: Some(ReportId::parse("87a84a24-6a4a-48c8-b5ba-34352eea1ea8").unwrap()),
        ..report()
    };
    type Expected = fn(&AttemptFailure) -> bool;
    // (status line and headers, body, expected with an ID, retires the ID, uncertain)
    let cases: [(&str, &str, Expected, bool, bool); 12] = [
        (
            "400 Bad Request",
            r#"{"error":"unknown field"}"#,
            |f| matches!(f, ReportIdUnsupported),
            false,
            false,
        ),
        (
            "503 Service Unavailable",
            r#"{"error":"reliable feedback is unavailable"}"#,
            |f| matches!(f, ReportIdUnsupported),
            false,
            false,
        ),
        (
            "409 Conflict",
            r#"{"error":"report id already used with different content"}"#,
            |f| matches!(f, ReportIdConflict),
            true,
            false,
        ),
        (
            "503 Service Unavailable\r\nRetry-After: 10",
            r#"{"error":"feedback receipt pending"}"#,
            |f| matches!(f, ReportIdPending(Some(_))) && f.to_string().contains("after 20"),
            false,
            true,
        ),
        (
            "500 Internal Server Error",
            r#"{"error":"feedback was not recorded"}"#,
            |f| matches!(f, ReportIdSpent),
            true,
            true,
        ),
        // Other answers with the same status codes say nothing about the ID.
        (
            "409 Conflict",
            "<html>conflict</html>",
            |f| matches!(f, Http { .. }),
            false,
            false,
        ),
        (
            "409 Conflict",
            r#"{"error":"upstream conflict"}"#,
            |f| matches!(f, Http { .. }),
            false,
            false,
        ),
        (
            "503 Service Unavailable\r\nRetry-After: 10",
            r#"{"error":"maintenance"}"#,
            |f| matches!(f, Http { .. }),
            false,
            false,
        ),
        (
            "400 Bad Request",
            r#"{"error":"invalid feedback"}"#,
            |f| matches!(f, Http { .. }),
            false,
            false,
        ),
        (
            "503 Service Unavailable",
            r#"{"error":"feedback is unavailable"}"#,
            |f| matches!(f, Http { .. }),
            false,
            false,
        ),
        (
            "503 Service Unavailable\r\nRetry-After: 10",
            "<html>maintenance</html>",
            |f| matches!(f, Http { .. }),
            false,
            false,
        ),
        (
            "500 Internal Server Error",
            "",
            |f| matches!(f, Http { .. }),
            false,
            false,
        ),
    ];
    for (status, body, expected, retires, uncertain) in cases {
        let failure = reply_to(identified(), status, body);
        assert!(expected(&failure), "{status} {body}: {failure:?}");
        assert_eq!(failure.retires_report_id(), retires, "{failure:?}");
        assert_eq!(
            failure.delivery_state() == DeliveryState::Uncertain,
            uncertain,
            "{failure:?}"
        );
        // Without an ID in the request the same answers are ordinary failures.
        assert!(matches!(reply(status, body), Http { .. }), "{status}");
    }
}

#[test]
fn an_echoed_report_id_does_not_reach_the_error_text() {
    let id = "87a84a24-6a4a-48c8-b5ba-34352eea1ea8";
    let bare = id.replace('-', "");
    for (status, body) in [
        (
            "400 Bad Request",
            format!(
                r#"{{"error":"bad {id}, {} and {bare}"}}"#,
                id.to_uppercase()
            ),
        ),
        // The ID starts before the length limit and ends after it.
        (
            "400 Bad Request",
            format!(r#"{{"error":"{}{id}"}}"#, "x".repeat(490)),
        ),
        ("201 Created", format!(r#"{{"issue_number":"{id}"}}"#)),
    ] {
        let (endpoint, worker) = mock(
            Some(format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )),
            || {},
        );
        let report = Report {
            report_id: Some(ReportId::parse(id).unwrap()),
            ..report()
        };
        let error =
            runtime().block_on(async { report.send_to(&client(), &endpoint).await.unwrap_err() });
        worker.join().unwrap();
        let text = format!("{error:#} {error:?}").to_lowercase();
        assert!(text.contains("[report id]"), "{text}");
        assert!(
            !text.contains("87a84a24") && !text.contains(&bare),
            "{text}"
        );
    }
}

#[test]
fn a_renamed_draft_keeps_its_files_and_refuses_the_old_folder() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Outbox::new(root.path().join("old"));
    store.save(draft(), Some(b"screenshot")).unwrap();
    let mut stale = store.clone();
    store.rename("new").unwrap();
    assert!(stale.save(draft(), None).is_err());
    store.save(draft(), Some(b"screenshot")).unwrap();
    let (loaded, saved) = Outbox::load::<serde_json::Value>(root.path().join("new")).unwrap();
    assert_eq!(loaded.screenshot(&saved).unwrap().unwrap(), b"screenshot");
    assert!(Outbox::load::<serde_json::Value>(root.path().join("old")).is_err());
    assert!(store.rename("new").is_err());
}
