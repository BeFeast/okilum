use super::*;

#[test]
fn single_and_split_write_posts_and_chunked_bodies_reach_search() {
    let server = FakeKibana::start("127.0.0.1:0", 3, Scenario::default()).unwrap();
    let body = serde_json::to_vec(&json!({"params":{
        "index":"remote-*:events", "size":2,
        "sort":[{"@timestamp":"asc"},{"_doc":"asc"}],
        "query":{"match_all":{}}
    }}))
    .unwrap();
    for chunked in [false, true] {
        for split in [false, true] {
            let mut stream =
                TcpStream::connect(server.endpoint.strip_prefix("http://").unwrap()).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let framing = if chunked {
                "Transfer-Encoding: chunked".into()
            } else {
                format!("Content-Length: {}", body.len())
            };
            let headers = format!("POST /internal/search/es HTTP/1.1\r\nHost: localhost\r\nAuthorization: ApiKey test-secret\r\nkbn-xsrf: true\r\nelastic-api-version: 1\r\nx-elastic-internal-origin: Kibana\r\nContent-Type: application/json\r\n{framing}\r\nConnection: close\r\n\r\n");
            let payload = if chunked {
                let mut bytes = Vec::new();
                for chunk in body.chunks(31) {
                    write!(bytes, "{:X};synthetic=yes\r\n", chunk.len()).unwrap();
                    bytes.extend(chunk);
                    bytes.extend(b"\r\n");
                }
                bytes.extend(b"0\r\nX-Synthetic: trailer\r\n\r\n");
                bytes
            } else {
                body.clone()
            };
            if split {
                stream.write_all(headers.as_bytes()).unwrap();
                thread::sleep(Duration::from_millis(80));
                // Split inside chunk-size lines, data and CRLF as well.
                for piece in payload.chunks(17) {
                    stream.write_all(piece).unwrap();
                    thread::sleep(Duration::from_millis(2));
                }
            } else {
                stream
                    .write_all(&[headers.as_bytes(), &payload].concat())
                    .unwrap();
            }
            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            assert!(
                response.starts_with("HTTP/1.1 200"),
                "chunked={chunked}, split={split}: {response}"
            );
            let parsed: Value =
                serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert_eq!(
                parsed["rawResponse"]["hits"]["hits"]
                    .as_array()
                    .unwrap()
                    .len(),
                2,
                "positive control: valid JSON reached search and returned actual rows"
            );
        }
    }
    let state = server.state.lock().unwrap();
    assert_eq!(state.searches, 4);
    assert!(state
        .calls
        .iter()
        .all(|call| call.body["params"]["size"] == 2));
}

#[test]
fn body_reader_rejects_truncated_oversized_and_ambiguous_framing() {
    for (framing, bytes) in [
        ("content-length", "4"),
        ("content-length", "1048577"),
        ("content-length", "invalid"),
        ("transfer-encoding", "gzip"),
        ("transfer-encoding", "chunked"),
    ] {
        let headers = BTreeMap::from([(framing.into(), bytes.into())]);
        assert!(read_body(&mut &b"ab"[..], &headers).is_err());
    }
    let headers = BTreeMap::from([("transfer-encoding".into(), "chunked".into())]);
    for bytes in [b"100001\r\n".as_slice(), b"1\r\naXX0\r\n\r\n", b"0\r\n"] {
        assert!(read_body(&mut &bytes[..], &headers).is_err());
    }
    let headers = BTreeMap::from([
        ("transfer-encoding".into(), "chunked".into()),
        ("content-length".into(), "2".into()),
    ]);
    assert!(read_body(&mut &b"0\r\n\r\n"[..], &headers).is_err());
}

#[test]
fn split_post_on_inherited_nonblocking_socket_waits_for_body() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let (accepted, _) = listener.accept().unwrap();
    // Model macOS accept inheritance explicitly so Linux also detects the bug.
    accepted.set_nonblocking(true).unwrap();
    client.write_all(b"POST /internal/search/es HTTP/1.1\r\nAuthorization: ApiKey test-secret\r\nkbn-xsrf: true\r\nelastic-api-version: 1\r\nx-elastic-internal-origin: Kibana\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n").unwrap();
    let state = Arc::new(Mutex::new(State::default()));
    let task = thread::spawn(move || respond(accepted, state, None));
    thread::sleep(Duration::from_millis(80));
    client.write_all(b"{}").unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).unwrap();
    task.join().unwrap().unwrap();
    assert!(
        response.starts_with("HTTP/1.1 400"),
        "complete body reaches route validation instead of EOF: {response}"
    );
}

fn post_search(endpoint: &str, query: Value) -> (u16, Value) {
    let body = serde_json::to_vec(&json!({"params":{
        "index":"remote-*:events",
        "size":50,
        "sort":[{"@timestamp":"asc"},{"_doc":"asc"}],
        "query":query
    }}))
    .unwrap();
    let mut stream = TcpStream::connect(endpoint.strip_prefix("http://").unwrap()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let headers = format!(
        "POST /internal/search/es HTTP/1.1\r\nHost: localhost\r\nAuthorization: ApiKey test-secret\r\nkbn-xsrf: true\r\nelastic-api-version: 1\r\nx-elastic-internal-origin: Kibana\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(&[headers.as_bytes(), &body].concat())
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, payload) = response.split_once("\r\n\r\n").unwrap();
    let status: u16 = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(payload).unwrap())
}

fn hit_ids(response: &Value) -> Vec<String> {
    response["rawResponse"]["hits"]["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["_id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn kql_subset_filters_terms_phrases_booleans_and_parentheses() {
    let server = FakeKibana::start("127.0.0.1:0", 6, Scenario::default()).unwrap();
    let query = |q: &str| json!({"bool":{"filter":[{"kql":{"query":q}}]}});

    // Positive control: empty/whitespace KQL matches all records.
    let (status, body) = post_search(&server.endpoint, query("   "));
    assert_eq!(status, 200);
    assert_eq!(hit_ids(&body), vec!["0", "1", "2", "3", "4", "5"]);

    // field:value positive and negative controls.
    let (status, body) = post_search(&server.endpoint, query("service:Checkout"));
    assert_eq!(status, 200);
    assert_eq!(hit_ids(&body), vec!["0", "2", "4"]);

    let (status, body) = post_search(&server.endpoint, query("service:Worker"));
    assert_eq!(status, 200);
    assert_eq!(hit_ids(&body), vec!["1", "3", "5"]);

    let (status, body) = post_search(&server.endpoint, query("service:api"));
    assert_eq!(status, 200);
    assert!(hit_ids(&body).is_empty());

    // and + not: both sides affect the result.
    let (status, body) = post_search(&server.endpoint, query("level:INFO and not service:Worker"));
    assert_eq!(status, 200);
    assert_eq!(hit_ids(&body), vec!["0", "2", "4"]);

    let (status, body) = post_search(
        &server.endpoint,
        query("service:Checkout and not request_id:request-2"),
    );
    assert_eq!(status, 200);
    assert_eq!(hit_ids(&body), vec!["0", "4"]);

    // field:"phrase" positive and negative controls (including word boundaries).
    let (status, body) = post_search(&server.endpoint, query("details:\"read operation\""));
    assert_eq!(status, 200);
    assert_eq!(hit_ids(&body).len(), 6);

    let (status, body) = post_search(&server.endpoint, query("details:\"write operation\""));
    assert_eq!(status, 200);
    assert!(hit_ids(&body).is_empty());

    let (status, body) = post_search(&server.endpoint, query("details:\"read oper\""));
    assert_eq!(status, 200);
    assert!(hit_ids(&body).is_empty());

    // or, parentheses, and operator precedence (and binds tighter than or).
    let (status, body) = post_search(
        &server.endpoint,
        query("service:Worker or service:Checkout and request_id:request-0"),
    );
    assert_eq!(status, 200);
    assert_eq!(hit_ids(&body), vec!["0", "1", "3", "5"]);

    let (status, body) = post_search(
        &server.endpoint,
        query(
            "(service:Checkout or service:Worker) and not (category:Batch or request_id:request-0)",
        ),
    );
    assert_eq!(status, 200);
    assert_eq!(hit_ids(&body), vec!["2", "4"]);

    // Case-insensitive keywords and nested/dotted/array/bool/number fields.
    let (status, body) = post_search(
        &server.endpoint,
        query("active:true AND labels:demo AND context.operation:read AND pod.info.name:synthetic-pod AND duration:4"),
    );
    assert_eq!(status, 200);
    assert_eq!(hit_ids(&body), vec!["4"]);
}

#[test]
fn kql_rejects_syntax_errors_and_unsupported_forms_with_kibana_400_body() {
    let server = FakeKibana::start("127.0.0.1:0", 4, Scenario::default()).unwrap();
    for bad in [
        "service:(",
        "service:",
        "service:Checkout*",
        "duration > 2",
        "service:Checkout level:INFO",
        "(service:Checkout",
        "service:Checkout)",
        "not",
        "()",
        "service:\"unterminated",
        "bareword",
        "and service:Checkout",
        "service: and level:INFO",
    ] {
        let (status, body) = post_search(
            &server.endpoint,
            json!({"bool":{"filter":[{"kql":{"query":bad}}]}}),
        );
        assert_eq!(status, 400, "expected 400 for `{bad}`, got {body}");
        assert_eq!(body["statusCode"], 400, "for `{bad}`: {body}");
        assert_eq!(body["error"], "Bad Request", "for `{bad}`: {body}");
        assert!(
            body["message"].as_str().is_some_and(|msg| !msg.is_empty()),
            "for `{bad}`: {body}"
        );
    }
}
