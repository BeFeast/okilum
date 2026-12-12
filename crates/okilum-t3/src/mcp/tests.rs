use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use super::*;
use crate::testing::{FakeServer, Request, Response};

const SESSION: &str = "session-1";

pub(crate) fn token(access_token: &str) -> StoredToken {
    StoredToken {
        access_token: access_token.into(),
        expires_at: unix_now() + 30 * 24 * 60 * 60,
        scope: "orchestration:read orchestration:operate".into(),
        client_id: "client".into(),
    }
}

pub(crate) fn gateway(server: &FakeServer, token: Option<StoredToken>) -> McpGateway {
    McpGateway::new(Environment::new("test", &server.origin).unwrap(), token).unwrap()
}

/// A T3 `/mcp` endpoint: accepts the bearer `good`, issues one session and
/// answers `tools/call` with `tool(name, arguments)`.
fn fake_t3(tool: impl Fn(&str, &Value) -> Value + Send + Sync + 'static) -> FakeServer {
    fake_t3_with_tools(current_tools(), tool)
}

pub(crate) fn current_tools() -> Value {
    let mut fixture: Value = serde_json::from_str(include_str!(
        "../../tests/fixtures/t3-tools-2026-10-27.json"
    ))
    .unwrap();
    // Catalog/model support is optional; this unchanged, no-argument tool is
    // independently exposed by the live agent tool catalog.
    fixture["tools"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"orchestrator_capabilities", "inputSchema":{"type":"object"}}));
    fixture
}

pub(crate) fn fake_t3_with_tools(
    catalog: Value,
    tool: impl Fn(&str, &Value) -> Value + Send + Sync + 'static,
) -> FakeServer {
    FakeServer::start(move |request| {
        if request.header("authorization") != Some("Bearer good") {
            return Response::empty(401)
                .with_header("www-authenticate", "Bearer resource_metadata=\"x\"");
        }
        let message = request.json();
        match message["method"].as_str().unwrap_or_default() {
            "initialize" => Response::json(
                200,
                json!({ "jsonrpc": "2.0", "id": message["id"], "result": {
                    "protocolVersion": PROTOCOL_VERSION, "capabilities": { "tools": {} },
                    "serverInfo": { "name": "T3 Code", "version": "test" } } }),
            )
            .with_header(SESSION_HEADER, SESSION),
            "notifications/initialized" => Response::empty(202),
            "tools/list" => Response::json(
                200,
                json!({"jsonrpc":"2.0", "id":message["id"], "result": catalog}),
            ),
            "tools/call" => {
                let params = &message["params"];
                let result = tool(params["name"].as_str().unwrap(), &params["arguments"]);
                Response::json(
                    200,
                    json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }),
                )
            }
            other => panic!("unexpected method {other}"),
        }
    })
}

pub(crate) fn structured(value: Value) -> Value {
    json!({ "content": [{ "type": "text", "text": value.to_string() }], "structuredContent": value })
}

fn tool_calls(requests: &[Request]) -> Vec<Value> {
    requests
        .iter()
        .map(Request::json)
        .filter(|message| message["method"] == "tools/call")
        .map(|message| message["params"].clone())
        .collect()
}

fn configuration(model: &str) -> Value {
    json!({
        "threadId": "mcp:manager",
        "modelSelection": { "instanceId": "claudeAgent", "model": model },
        "runtimeMode": "full-access",
        "interactionMode": "default"
    })
}

#[test]
fn initialises_once_and_sends_session_and_protocol_headers() {
    let server = fake_t3(|_, _| structured(json!({ "requestIds": ["r1"] })));
    let gateway = gateway(&server, Some(token("good")));
    assert_eq!(gateway.pending_requests("mcp:manager").unwrap(), vec!["r1"]);
    assert_eq!(gateway.pending_requests("mcp:manager").unwrap(), vec!["r1"]);

    let requests = server.requests();
    let methods: Vec<String> = requests
        .iter()
        .map(|r| r.json()["method"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/call",
            "tools/call"
        ]
    );
    assert_eq!(requests[0].header(SESSION_HEADER), None);
    assert_eq!(requests[0].header(PROTOCOL_HEADER), None);
    for later in &requests[1..] {
        assert_eq!(later.path(), "/mcp");
        assert_eq!(later.header(SESSION_HEADER), Some(SESSION));
        assert_eq!(later.header(PROTOCOL_HEADER), Some(PROTOCOL_VERSION));
        assert_eq!(
            later.header("accept"),
            Some("application/json, text/event-stream")
        );
    }
    assert_eq!(
        tool_calls(&requests)[0]["arguments"],
        json!({ "action": "list", "threadId": "mcp:manager" })
    );
    assert!(matches!(gateway.status(), GatewayStatus::Connected { .. }));
}

#[test]
fn no_token_or_an_expired_one_fails_without_a_request() {
    let server = fake_t3(|_, _| panic!("no tool call expected"));
    let none = gateway(&server, None);
    assert_eq!(none.capabilities().unwrap_err(), GatewayError::NotConnected);
    assert_eq!(none.status(), GatewayStatus::NotConnected);

    let mut old = token("good");
    old.expires_at = unix_now() - 1;
    let expired = gateway(&server, Some(old));
    assert_eq!(expired.capabilities().unwrap_err(), GatewayError::Expired);
    assert_eq!(expired.status(), GatewayStatus::Expired);
    assert!(server.requests().is_empty());
}

#[test]
fn a_refused_token_reads_as_revoked_until_a_new_token_arrives() {
    let server = fake_t3(|_, _| structured(json!({ "requestIds": [] })));
    let gateway = gateway(&server, Some(token("revoked-on-server")));
    assert_eq!(
        gateway.pending_requests("t").unwrap_err(),
        GatewayError::Revoked
    );
    assert_eq!(gateway.status(), GatewayStatus::Revoked);
    // Only the initialize was tried: a 401 is not retried.
    assert_eq!(server.requests().len(), 1);

    gateway.set_token(Some(token("good")));
    assert!(matches!(gateway.status(), GatewayStatus::Connected { .. }));
    assert!(gateway.pending_requests("t").unwrap().is_empty());
}

#[test]
fn a_revocation_after_the_session_started_is_seen_on_the_next_call() {
    let revoked = Arc::new(AtomicUsize::new(0));
    let flag = revoked.clone();
    let inner = fake_t3(|_, _| structured(json!({ "requestIds": [] })));
    let origin = inner.origin.clone();
    // A proxy that starts refusing the token once `revoked` is set.
    let server = FakeServer::start(move |request| {
        if flag.load(Ordering::SeqCst) > 0 {
            return Response::empty(401);
        }
        forward(&origin, request)
    });
    let gateway = gateway(&server, Some(token("good")));
    assert!(gateway.pending_requests("t").is_ok());
    revoked.store(1, Ordering::SeqCst);
    assert_eq!(
        gateway.pending_requests("t").unwrap_err(),
        GatewayError::Revoked
    );
    assert_eq!(gateway.status(), GatewayStatus::Revoked);
}

fn forward(origin: &str, request: &Request) -> Response {
    let client = reqwest::blocking::Client::new();
    let mut outgoing = client
        .post(format!("{origin}{}", request.target))
        .body(request.body.clone());
    for (name, value) in &request.headers {
        if !matches!(name.as_str(), "host" | "content-length") {
            outgoing = outgoing.header(name.as_str(), value.as_str());
        }
    }
    let reply = outgoing.send().unwrap();
    let status = reply.status().as_u16();
    let headers = reply
        .headers()
        .iter()
        .filter(|(name, _)| *name != "content-length" && *name != "connection")
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
        .collect();
    Response {
        status,
        headers,
        body: reply.text().unwrap(),
    }
}

#[test]
fn an_unreachable_server_is_reported_as_such() {
    let origin = {
        let server = fake_t3(|_, _| Value::Null);
        server.origin.clone()
    };
    let gateway = McpGateway::new(
        Environment::new("gone", &origin).unwrap(),
        Some(token("good")),
    )
    .unwrap();
    assert!(matches!(
        gateway.capabilities(),
        Err(GatewayError::Unreachable(_))
    ));
    assert!(matches!(
        gateway.status(),
        GatewayStatus::Unreachable { .. }
    ));
}

#[test]
fn a_tool_failure_carries_t3s_code() {
    let server = fake_t3(|_, _| {
        let failure = json!({ "_tag": "OrchestratorMcpFailure", "code": "thread_not_found",
                              "message": "Thread mcp:x does not exist." });
        json!({ "isError": true, "content": [{ "type": "text", "text": failure.to_string() }] })
    });
    let gateway = gateway(&server, Some(token("good")));
    assert_eq!(
        gateway.thread_configuration("mcp:x").unwrap_err(),
        GatewayError::Tool {
            code: "thread_not_found".into(),
            message: "Thread mcp:x does not exist.".into()
        }
    );
    // The server took the token: a refusal of the operation is not a connection problem.
    assert!(matches!(gateway.status(), GatewayStatus::Connected { .. }));
}

#[test]
fn a_retried_send_carries_the_same_request_id() {
    let server = fake_t3(|_, arguments| {
        structured(
            json!({ "threadId": arguments["threadId"], "messageId": "m1", "runId": "r1",
                           "status": "queued", "delivery": "queued" }),
        )
    });
    let gateway = gateway(&server, Some(token("good")));
    let message = OutgoingMessage::queue("mcp:manager", "What is next?");
    let first = gateway.send_message(&message).unwrap();
    let second = gateway.send_message(&message).unwrap();
    assert_eq!(first, second);
    assert_eq!(first.delivery, "queued");

    let calls = tool_calls(&server.requests());
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1]);
    assert_eq!(calls[0]["name"], "t3_thread_send");
    assert_eq!(
        calls[0]["arguments"]["clientRequestId"],
        message.client_request_id.as_str()
    );
    assert_eq!(calls[0]["arguments"]["mode"], "queue");
}

#[test]
fn thread_listing_follows_the_cursor() {
    let server = fake_t3(|name, arguments| {
        assert_eq!(name, "t3_thread_list");
        assert_eq!(arguments["includeSubagents"], true);
        let cursor = arguments["cursor"].as_u64().unwrap();
        let thread = |id: &str| {
            json!({ "threadId": id, "title": id, "createdBy": "user", "creationSource": "mcp",
                    "status": "idle", "latestRunId": null, "providerInstanceId": "codex",
                    "model": "gpt-6-astra", "runtimeMode": "full-access",
                    "interactionMode": "default",
                    "linkedPullRequest": { "url": "https://git.oklabs.uk/BeFeast/okilum/pulls/1" },
                    "settled": false, "settledAt": null, "snoozed": false, "snoozedUntil": null,
                    "parentThreadId": null, "relationshipToParent": null, "itemCount": 12,
                    "createdAt": "2026-10-18T17:00:00.000Z", "updatedAt": "2026-10-18T17:05:00.000Z" })
        };
        let page = match cursor {
            0 => json!({ "projectId": "p", "currentThreadId": null, "threads": [thread("a")],
                         "nextCursor": 1, "total": 2 }),
            1 => json!({ "projectId": "p", "currentThreadId": null, "threads": [thread("b")],
                         "nextCursor": null, "total": 2 }),
            other => panic!("cursor {other}"),
        };
        structured(page)
    });
    let threads = gateway(&server, Some(token("good")))
        .list_threads("p")
        .unwrap();
    let ids: Vec<&str> = threads.iter().map(|t| t.thread_id.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
    assert_eq!(threads[0].item_count, 12);
    assert_eq!(
        threads[0].pull_request_url(),
        Some("https://git.oklabs.uk/BeFeast/okilum/pulls/1")
    );
}

#[test]
fn mcp_only_picker_reads_pending_requests_for_waiting_threads() {
    let server = fake_t3(|name, args| {
        assert!(args.get("environmentId").is_none());
        match name {
            "t3_thread_list" => {
                assert_eq!(args["projectId"], "p");
                let row = |id, status| {
                    json!({
                        "threadId": id, "title": id, "status": status,
                        "providerInstanceId": "codex", "model": "fixture",
                        "runtimeMode": "full-access", "updatedAt": "2026-12-02T00:00:00Z"
                    })
                };
                structured(json!({
                    "threads": [row("question", "waiting"), row("worker", "running")],
                    "nextCursor": null
                }))
            }
            "t3_thread_read" => {
                assert_eq!(args["threadId"], "question");
                assert_eq!(args["afterPosition"], (1u64 << 53) - 1);
                structured(json!({
                    "thread": {
                        "threadId": "question", "projectId": "p",
                        "status": "waiting", "pendingRequestCount": 1
                    }
                }))
            }
            other => panic!("unexpected tool {other}"),
        }
    });
    let rows = gateway(&server, Some(token("good")))
        .picker_threads("p")
        .unwrap();
    assert_eq!(rows[0].pending_request_count, Some(1));
    assert_eq!(rows[1].pending_request_count, None);
}

#[test]
fn a_reply_as_an_event_stream_is_read() {
    let server = FakeServer::start(|request| {
        let message = request.json();
        match message["method"].as_str().unwrap_or_default() {
            "initialize" => Response::json(
                200,
                json!({ "jsonrpc": "2.0", "id": message["id"], "result": {} }),
            ),
            "notifications/initialized" => Response::empty(202),
            "tools/list" => Response::json(
                200,
                json!({"jsonrpc":"2.0", "id":message["id"], "result": current_tools()}),
            ),
            _ => {
                let reply = json!({ "jsonrpc": "2.0", "id": message["id"],
                                    "result": structured(json!({ "requestIds": ["q"] })) });
                Response {
                    status: 200,
                    headers: vec![("content-type".into(), "text/event-stream".into())],
                    body: format!(
                        "event: message\ndata: {}\n\nevent: message\ndata: {}\n\n",
                        json!({ "jsonrpc": "2.0", "method": "notifications/progress" }),
                        reply
                    ),
                }
            }
        }
    });
    let gateway = gateway(&server, Some(token("good")));
    assert_eq!(gateway.pending_requests("t").unwrap(), vec!["q"]);
}

#[test]
fn a_dropped_session_is_restarted_once() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let inner = fake_t3(|_, _| structured(json!({ "requestIds": [] })));
    let origin = inner.origin.clone();
    // The first tool call meets a server that forgot the session.
    let server = FakeServer::start(move |request| {
        if request.json()["method"] == "tools/call" && counter.fetch_add(1, Ordering::SeqCst) == 0 {
            return Response::empty(404);
        }
        forward(&origin, request)
    });
    let gateway = gateway(&server, Some(token("good")));
    assert!(gateway.pending_requests("t").unwrap().is_empty());
    let methods: Vec<String> = server
        .requests()
        .iter()
        .map(|r| r.json()["method"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/call",
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/call"
        ]
    );
}

#[test]
fn configure_model_returns_the_configuration_read_back() {
    let server = fake_t3(|name, arguments| match name {
        "t3_thread_configure" if arguments.get("modelSelection").is_some() => {
            assert_eq!(arguments["modelSelection"]["model"], "claude-fable-5-1");
            structured(json!({ "sequence": 7 }))
        }
        // The server kept the old model: the UI must show what is true.
        "t3_thread_configure" => structured(configuration("claude-opus-5-5")),
        other => panic!("unexpected tool {other}"),
    });
    let selection = ModelSelection {
        instance_id: "claudeAgent".into(),
        model: "claude-fable-5-1".into(),
        options: vec![],
    };
    let confirmed = gateway(&server, Some(token("good")))
        .configure_model("mcp:manager", &selection)
        .unwrap();
    assert_eq!(confirmed.model_selection.model, "claude-opus-5-5");
}

fn model_page(project: &str) -> Value {
    json!({"thread":{"threadId":"mcp:manager","projectId":project,"title":"Manager",
        "status":"idle","providerInstanceId":"claudeAgent","model":"old",
        "runtimeMode":"full-access","updatedAt":"now"},"items":[]})
}

fn model_catalog() -> Value {
    json!({"runtimeMode":"full-access","providers":[{"providerInstanceId":"claudeAgent",
        "driverKind":"claude","models":[{"id":"old"},{"id":"new"}]}]})
}

#[test]
fn project_model_control_uses_live_catalog_and_confirms_actual_configuration() {
    let selected = Arc::new(std::sync::Mutex::new(
        json!({"instanceId":"claudeAgent","model":"old",
        "options":[{"id":"effort","value":"high"}]}),
    ));
    let retained = selected.clone();
    let server = fake_t3(move |name, args| {
        structured(match name {
            "t3_thread_read" => model_page("managers"),
            "orchestrator_capabilities" => model_catalog(),
            "t3_thread_configure" if args.get("modelSelection").is_none() => {
                json!({"threadId":"mcp:manager","modelSelection":*retained.lock().unwrap(),
            "runtimeMode":"full-access","interactionMode":"default"})
            }
            "t3_thread_configure" => {
                *retained.lock().unwrap() = args["modelSelection"].clone();
                json!({})
            }
            other => panic!("unexpected {other}"),
        })
    });
    let gateway = gateway(&server, Some(token("good")));
    let target = crate::models::Target {
        thread_id: "mcp:manager".into(),
        project_id: "managers".into(),
    };
    let snapshot = target.load(&gateway).unwrap();
    assert_eq!(snapshot.selection("claudeAgent", "old").options.len(), 1);
    let selection = snapshot.selection("claudeAgent", "new");
    assert!(
        selection.options.is_empty(),
        "old model options must not leak to a new model"
    );
    let confirmed = target.configure(&gateway, &selection).unwrap();
    assert_eq!(confirmed.configuration.model_selection, selection);
    let calls = tool_calls(&server.requests());
    assert_eq!(calls[calls.len() - 2]["name"], "t3_thread_configure");
    assert_eq!(calls[calls.len() - 1]["name"], "t3_thread_configure");
    assert_eq!(
        calls
            .iter()
            .filter(|c| c["name"] == "t3_thread_configure"
                && c["arguments"].get("modelSelection").is_some())
            .count(),
        1
    );
}

#[test]
fn project_model_control_never_claims_a_configure_ack_or_permission_error_as_confirmation() {
    for deny in [false, true] {
        let server = fake_t3(move |name, args| {
            if name == "t3_thread_configure" && args.get("modelSelection").is_some() && deny {
                return json!({"isError":true,"structuredContent":{"code":"capability_denied","message":"Credential cannot configure this full-access thread"}});
            }
            structured(match name {
                "t3_thread_read" => model_page("managers"),
                "orchestrator_capabilities" => model_catalog(),
                // Even a successful configure ACK does not establish the new model.
                "t3_thread_configure" if args.get("modelSelection").is_none() => {
                    configuration("old")
                }
                "t3_thread_configure" => json!({"success":true}),
                other => panic!("unexpected {other}"),
            })
        });
        let gateway = gateway(&server, Some(token("good")));
        let target = crate::models::Target {
            thread_id: "mcp:manager".into(),
            project_id: "managers".into(),
        };
        let selection = ModelSelection {
            instance_id: "claudeAgent".into(),
            model: "new".into(),
            options: vec![],
        };
        let error = target
            .configure(&gateway, &selection)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(if deny {
                "capability_denied"
            } else {
                "unconfirmed"
            }),
            "{error}"
        );
        assert_eq!(
            tool_calls(&server.requests())
                .iter()
                .filter(|c| c["name"] == "t3_thread_configure"
                    && c["arguments"].get("modelSelection").is_some())
                .count(),
            1,
            "an unconfirmed write must not trigger another write"
        );
    }
}

#[test]
fn project_model_control_refuses_moved_targets_and_models_removed_from_live_catalog() {
    for moved in [false, true] {
        let server = fake_t3(move |name, args| {
            structured(match name {
                "t3_thread_read" => model_page(if moved { "elsewhere" } else { "managers" }),
                "orchestrator_capabilities" => model_catalog(),
                "t3_thread_configure" if args.get("modelSelection").is_none() => {
                    configuration("old")
                }
                other => panic!("no write is permitted here: {other}"),
            })
        });
        let gateway = gateway(&server, Some(token("good")));
        let target = crate::models::Target {
            thread_id: "mcp:manager".into(),
            project_id: "managers".into(),
        };
        let selection = ModelSelection {
            instance_id: "claudeAgent".into(),
            model: "removed".into(),
            options: vec![],
        };
        assert!(target.configure(&gateway, &selection).is_err());
        assert!(tool_calls(&server.requests())
            .iter()
            .all(|c| c["name"] != "t3_thread_configure"
                || c["arguments"].get("modelSelection").is_none()));
    }
}

#[test]
fn reads_a_thread_page_and_a_growing_item() {
    let server = fake_t3(|name, arguments| {
        assert_eq!(name, "t3_thread_read");
        let truncated = arguments.get("itemId").is_none();
        structured(json!({
            "thread": { "threadId": "mcp:manager", "projectId": "p", "title": "Manager",
                        "createdBy": "user", "creationSource": "mcp", "status": "running",
                        "latestRunId": "run1", "activeRunId": "run1",
                        "providerInstanceId": "claudeAgent", "model": "claude-opus-5-5",
                        "runtimeMode": "full-access", "interactionMode": "default",
                        "linkedPullRequest": null, "titleRegeneration": null, "branch": null,
                        "worktreePath": null, "parentThreadId": null,
                        "relationshipToParent": null, "runCount": 3, "itemCount": 40,
                        "pendingRequestCount": 1, "archived": false, "settled": false,
                        "settledAt": null, "snoozed": false, "snoozedUntil": null,
                        "createdAt": "2026-10-18T17:00:00.000Z",
                        "updatedAt": "2026-10-18T17:05:00.000Z" },
            "recentRuns": [],
            "items": [{ "position": 39, "visibility": "local", "sourceThreadId": "mcp:manager",
                        "itemId": "item-39", "runId": "run1", "messageId": "m", "createdBy": null,
                        "creationSource": null, "type": "assistant_message", "status": "running",
                        "title": null, "text": if truncated { "Hel" } else { "Hello" },
                        "textTruncated": truncated, "nextTextOffset": if truncated { json!(3) } else { Value::Null },
                        "updatedAt": "2026-10-18T17:05:00.000Z" }],
            "nextPosition": 40,
            "hasMore": false
        }))
    });
    let gateway = gateway(&server, Some(token("good")));
    let page = gateway
        .read_thread(&ThreadQuery::messages("mcp:manager").after(38))
        .unwrap();
    assert_eq!(page.thread.pending_request_count, 1);
    assert_eq!(page.next_position, Some(40));
    let item = &page.items[0];
    assert_eq!(
        (item.kind.as_str(), item.next_text_offset),
        ("assistant_message", Some(3))
    );

    let rest = gateway
        .read_thread(&ThreadQuery::messages("mcp:manager").item("item-39", item.next_text_offset))
        .unwrap();
    assert_eq!(rest.items[0].text.as_deref(), Some("Hello"));
    let calls = tool_calls(&server.requests());
    assert_eq!(calls[1]["arguments"]["textOffset"], 3);
}

#[test]
fn an_sse_reply_returns_before_the_server_closes_the_stream() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let env = Environment::new(
        "test",
        &format!("http://{}", listener.local_addr().unwrap()),
    )
    .unwrap();
    let (returned, wait) = mpsc::channel();
    let server = std::thread::spawn(move || {
        for step in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut length = 0;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                }
            }
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            if step == 1 {
                stream
                    .write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                continue;
            }
            let result = if step == 0 {
                json!({})
            } else if step == 2 {
                current_tools()
            } else {
                structured(json!({"requestIds": ["q"]}))
            };
            let reply = json!({"jsonrpc":"2.0", "id":body["id"], "result":result});
            if step == 0 {
                let text = reply.to_string();
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len()).unwrap();
            } else {
                let event = format!("data: {reply}\r\n\r\n");
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{event}\r\n", event.len()).unwrap();
                stream.flush().unwrap();
                // The stream deliberately never reaches EOF while the client reads.
                // A whole-body decoder hits an incomplete chunked response instead.
                let _ = wait.recv_timeout(Duration::from_secs(3));
            }
        }
    });
    let gateway = McpGateway::new(env, Some(token("good"))).unwrap();
    let result = gateway.pending_requests("t");
    let _ = returned.send(());
    server.join().unwrap();
    assert_eq!(result.unwrap(), vec!["q"]);
}

#[test]
fn an_incomplete_listing_is_an_error_instead_of_a_partial_success() {
    for stuck in [false, true] {
        let server = fake_t3(move |_, args| {
            let cursor = args["cursor"].as_u64().unwrap();
            structured(json!({"projects": [], "nextCursor": if stuck {cursor} else {cursor + 1}}))
        });
        let error = gateway(&server, Some(token("good")))
            .list_projects()
            .unwrap_err();
        assert!(matches!(error, GatewayError::Protocol(_)));
        assert_eq!(
            tool_calls(&server.requests()).len(),
            if stuck { 1 } else { MAX_PAGES }
        );
    }
}

#[test]
fn expiry_takes_precedence_over_an_observed_connection_failure() {
    let server = fake_t3(|_, _| unreachable!());
    let gateway = gateway(&server, Some(token("good")));
    *gateway.observed.lock().unwrap() = Some((
        "good".into(),
        GatewayStatus::Unreachable {
            detail: "offline".into(),
        },
    ));
    gateway.token.lock().unwrap().as_mut().unwrap().expires_at = unix_now() - 1;
    assert_eq!(gateway.status(), GatewayStatus::Expired);
    assert_eq!(gateway.capabilities().unwrap_err(), GatewayError::Expired);
    assert!(server.requests().is_empty());
}

#[test]
fn launch_context_resolves_only_the_bound_manager_and_executor_project_over_mcp() {
    for invalid in ["", "manager", "project"] {
        let server = fake_t3(move |name, _| {
            structured(match name {
                "t3_thread_read" => model_page(if invalid == "manager" {
                    "moved"
                } else {
                    "managers"
                }),
                "t3_project_list" => {
                    json!({"projects": if invalid == "project" { json!([]) } else { json!([
                {"id":"executors","title":"Repo","workspaceRoot":"/server/repo","defaultModelSelection":{"instanceId":"claudeAgent","model":"new"}}]) }})
                }
                "orchestrator_capabilities" => model_catalog(),
                other => panic!("request preparation must not launch or mutate anything: {other}"),
            })
        });
        let gateway = gateway(&server, Some(token("good")));
        let source = include_str!("../../tests/fixtures/area/ops/project.yaml")
            .replace("poc-managers", "managers")
            .replace("mcp:poc-manager", "mcp:manager")
            .replace("poc-executors", "executors");
        let binding = crate::manifest::AreaBinding::parse(&source)
            .unwrap()
            .unwrap();
        let result = crate::launch::LaunchContext::load(&gateway, &binding);
        if invalid.is_empty() {
            let context = result.unwrap();
            assert_eq!(context.project.id, "executors");
            assert_eq!(
                context.project.default_model_selection.unwrap().model,
                "new"
            );
        } else {
            assert!(result.is_err());
        }
        assert!(tool_calls(&server.requests()).iter().all(|c| matches!(
            c["name"].as_str(),
            Some("t3_thread_read" | "t3_project_list" | "orchestrator_capabilities")
        )));
    }
}

#[test]
fn explicit_manager_launch_uses_the_configured_project_root_and_keeps_the_receipt() {
    let server = fake_t3(|name, arguments| {
        assert_eq!(name, "t3_thread_launch");
        assert_eq!(arguments["projectId"], "brain");
        assert_eq!(arguments["workspaceStrategy"], json!({"type": "root"}));
        assert_eq!(arguments["message"], "knowledge context");
        structured(json!({"threadId": "mcp:new", "projectId": "brain"}))
    });
    let gateway = gateway(&server, Some(token("good")));
    assert_eq!(
        gateway
            .start_manager("brain", "Studio manager", "knowledge context")
            .unwrap(),
        "mcp:new"
    );
    assert_eq!(tool_calls(&server.requests()).len(), 1);
}

#[test]
fn manager_launch_with_an_unconfirmed_project_is_not_reported_as_successful() {
    let server = fake_t3(|_, _| structured(json!({"threadId": "mcp:new", "projectId": "wrong"})));
    let gateway = gateway(&server, Some(token("good")));
    assert!(gateway
        .start_manager("brain", "Manager", "context")
        .is_err());
    assert_eq!(
        tool_calls(&server.requests()).len(),
        1,
        "no automatic launch retry"
    );
}

#[test]
fn project_statuses_share_a_live_listing_and_distinguish_missing_settled_and_idle() {
    use crate::projects::{Kind, Manager, Project as VaultProject, Status};
    use std::collections::BTreeMap;
    let server = fake_t3(|name, args| {
        assert_eq!(name, "t3_thread_list");
        assert_eq!(args["projectId"], "brain");
        let row = |id, status, settled| {
            json!({
                "threadId": id, "title": id, "status": status, "settled": settled,
                "latestRunId": null, "providerInstanceId": "codex", "model": "test",
                "runtimeMode": "full-access", "linkedPullRequest": null, "pullRequests": null,
                "parentThreadId": null, "updatedAt": "2026-10-22T00:00:00Z"
            })
        };
        structured(
            json!({"threads": [row("mcp:active", "running", false), row("mcp:idle", "completed", false), row("mcp:settled", "completed", true)], "nextCursor": null}),
        )
    });
    let gateway: Arc<dyn ManagerGateway> = Arc::new(gateway(&server, Some(token("good"))));
    let projects: Vec<_> = ["active", "idle", "settled", "missing"]
        .into_iter()
        .map(|name| VaultProject {
            folder: name.into(),
            name: name.into(),
            kind: Kind::Knowledge,
            environment: Some("test".into()),
            manager_project: Some("brain".into()),
            manager: Manager::Thread(format!("mcp:{name}")),
            appearance: Default::default(),
        })
        .collect();
    let statuses =
        crate::projects::statuses(&projects, &BTreeMap::from([("test".into(), gateway)]));
    assert_eq!(
        statuses[std::path::Path::new("active")],
        Status::Running("running".into())
    );
    assert_eq!(
        statuses[std::path::Path::new("idle")],
        Status::NotRunning("completed".into())
    );
    assert_eq!(statuses[std::path::Path::new("settled")], Status::Settled);
    assert_eq!(statuses[std::path::Path::new("missing")], Status::Missing);
    assert_eq!(tool_calls(&server.requests()).len(), 1);
    let disconnected = crate::projects::statuses(&projects, &BTreeMap::new());
    assert!(disconnected
        .values()
        .all(|state| matches!(state, Status::Unreachable(_))));
}

fn t3_project(icon: Value) -> Value {
    json!({
        "id": "okilum", "title": "Okilum", "workspaceRoot": "/srv/t3-host/okilum",
        "repositoryIdentity": null,
        "faviconPath": "crates/okilum-shell/assets/brand/app-icon-light.svg",
        "projectIcon": icon, "defaultModelSelection": null, "defaultThreadEnvMode": null,
        "autoPull": false, "scripts": [], "createdAt": "2026-10-03T10:08:44.917Z",
        "updatedAt": "2026-10-18T17:46:52.181Z", "deletedAt": null
    })
}

#[test]
fn project_icon_is_written_through_t3s_project_update_and_read_back() {
    use crate::projects::icon::{IconColor, ProjectIcon};
    let stored = Arc::new(std::sync::Mutex::new(Value::Null));
    let server = {
        let stored = stored.clone();
        fake_t3(move |name, arguments| match name {
            "t3_project_update" => {
                assert_eq!(arguments["projectId"], "okilum");
                *stored.lock().unwrap() = arguments["projectIcon"].clone();
                structured(json!({ "sequence": 3 }))
            }
            "t3_project_read" => {
                assert_eq!(arguments["projectId"], "okilum");
                structured(t3_project(stored.lock().unwrap().clone()))
            }
            other => panic!("unexpected tool {other}"),
        })
    };
    let gateway = gateway(&server, Some(token("good")));
    let project = gateway.read_project("okilum").unwrap();
    assert_eq!(project.project_icon, None);
    assert_eq!(
        project.favicon_path.as_deref(),
        Some("crates/okilum-shell/assets/brand/app-icon-light.svg")
    );
    let icon = ProjectIcon::Lucide {
        name: "rocket".into(),
        color: IconColor::Violet,
    };
    let saved = gateway.set_project_icon("okilum", Some(&icon)).unwrap();
    assert_eq!(saved.project_icon, Some(icon));
    let cleared = gateway.set_project_icon("okilum", None).unwrap();
    assert_eq!(cleared.project_icon, None);
    let updates: Vec<_> = tool_calls(&server.requests())
        .into_iter()
        .filter(|call| call["name"] == "t3_project_update")
        .map(|call| call["arguments"].clone())
        .collect();
    assert_eq!(
        updates,
        [
            json!({"projectId": "okilum", "projectIcon": {"kind": "lucide", "name": "rocket", "color": "violet"}}),
            // Reset sends an explicit null: omitted fields are preserved by T3.
            json!({"projectId": "okilum", "projectIcon": null}),
        ]
    );
}

#[test]
fn an_icon_t3_did_not_keep_is_not_reported_as_saved() {
    use crate::projects::icon::ProjectIcon;
    let server = fake_t3(|name, _| match name {
        "t3_project_update" => structured(json!({ "sequence": 3 })),
        "t3_project_read" => structured(t3_project(Value::Null)),
        other => panic!("unexpected tool {other}"),
    });
    let icon = ProjectIcon::Emoji {
        emoji: "🚀".into()
    };
    let error = gateway(&server, Some(token("good")))
        .set_project_icon("okilum", Some(&icon))
        .unwrap_err();
    assert!(matches!(error, GatewayError::Protocol(_)), "{error:?}");
}

#[test]
fn the_project_list_carries_icons_and_favicons() {
    let server = fake_t3(|name, _| match name {
        "t3_project_list" => structured(json!({
            "projects": [t3_project(json!({"kind": "emoji", "emoji": "🧠"})), t3_project(json!({"kind": "future"}))],
            "nextCursor": null
        })),
        other => panic!("unexpected tool {other}"),
    });
    let projects = gateway(&server, Some(token("good")))
        .list_projects()
        .unwrap();
    assert_eq!(projects.len(), 2, "an unknown icon kind keeps the project");
    assert!(matches!(
        &projects[0].project_icon,
        Some(crate::projects::icon::ProjectIcon::Emoji { emoji }) if emoji == "🧠"
    ));
    assert_eq!(projects[1].project_icon, None);
}

#[test]
fn a_chosen_icon_goes_to_t3_for_a_t3_project_and_to_project_yaml_otherwise() {
    use crate::projects::icon::{self, IconColor, ProjectIcon, Saved};
    use crate::projects::Project as VaultProject;
    let stored = Arc::new(std::sync::Mutex::new(Value::Null));
    let server = {
        let stored = stored.clone();
        fake_t3(move |name, arguments| match name {
            "t3_project_list" => structured(json!({
                "projects": [t3_project(stored.lock().unwrap().clone())], "nextCursor": null
            })),
            "t3_project_update" => {
                *stored.lock().unwrap() = arguments["projectIcon"].clone();
                structured(json!({ "sequence": 1 }))
            }
            "t3_project_read" => structured(t3_project(stored.lock().unwrap().clone())),
            other => panic!("unexpected tool {other}"),
        })
    };
    let gateway: Arc<dyn ManagerGateway> = Arc::new(gateway(&server, Some(token("good"))));
    let vault = std::env::temp_dir().join(format!("okilum-icon-save-{}", uuid::Uuid::new_v4()));
    let write = |folder: &str, source: &str| {
        let ops = vault.join(folder).join("ops");
        std::fs::create_dir_all(&ops).unwrap();
        std::fs::write(ops.join("project.yaml"), source).unwrap();
        VaultProject::read(&vault.join(folder)).unwrap()
    };
    let okilum = write(
        "Dev/Areas/okilum",
        "name: Okilum\nt3:\n  environment: test\n  executor: {project_id: okilum}\n",
    );
    let notes = write("Life/Notes", "name: Notes\nt3:\n  environment: test\n");
    let icon = ProjectIcon::Monogram {
        text: "Ok".into(),
        color: IconColor::Teal,
    };

    let saved = icon::save_icon(&vault, &okilum, Some(gateway.as_ref()), Some(&icon)).unwrap();
    let Saved::T3(counterpart) = saved else {
        panic!("a T3 project keeps its icon in T3: {saved:?}")
    };
    assert_eq!(counterpart.project_id, "okilum");
    assert_eq!(counterpart.icon.as_ref(), Some(&icon));
    // The repository lives on the server: T3's favicon is not a file here.
    assert_eq!(counterpart.logo, None);
    assert!(
        !std::fs::read_to_string(vault.join("Dev/Areas/okilum/ops/project.yaml"))
            .unwrap()
            .contains("icon:"),
        "project.yaml is untouched"
    );
    let links = icon::counterparts(
        &vault,
        &[okilum.clone(), notes.clone()],
        &std::collections::BTreeMap::from([("test".into(), gateway.clone())]),
    );
    assert_eq!(links.len(), 1, "Notes has no T3 project");
    assert_eq!(links[&okilum.folder].icon.as_ref(), Some(&icon));

    let saved = icon::save_icon(&vault, &notes, Some(gateway.as_ref()), Some(&icon)).unwrap();
    let Saved::Manifest(read_back) = saved else {
        panic!("no T3 counterpart: project.yaml")
    };
    assert_eq!(read_back.appearance.icon.as_ref(), Some(&icon));

    // Without a connection a T3 project's icon is not forked into the vault.
    let error = icon::save_icon(&vault, &okilum, None, None).unwrap_err();
    assert!(error.to_string().contains("Connect to T3"), "{error}");
    let reset = icon::save_icon(&vault, &okilum, Some(gateway.as_ref()), None).unwrap();
    assert!(matches!(reset, Saved::T3(c) if c.icon.is_none()));
    std::fs::remove_dir_all(vault).unwrap();
}

/// #1627: every failure of Save is an error the app shows; nothing is
/// written in place of what T3 refused.
#[test]
fn a_refused_or_unmatched_icon_save_is_an_error_and_writes_nothing() {
    use crate::projects::icon::{self, IconColor, ProjectIcon};
    use crate::projects::Project as VaultProject;
    let server = fake_t3(|name, arguments| match name {
        "t3_project_list" => structured(json!({
            "projects": [t3_project(Value::Null)], "nextCursor": null
        })),
        "t3_project_update" => {
            assert_eq!(
                arguments["projectIcon"],
                json!({"kind": "lucide", "name": "calculator", "color": "green"})
            );
            json!({"isError": true, "structuredContent": {
                "code": "capability_denied",
                "message": "Changing projects or environment settings needs a full-access client."
            }})
        }
        other => panic!("unexpected tool {other}"),
    });
    let gateway: Arc<dyn ManagerGateway> = Arc::new(gateway(&server, Some(token("good"))));
    let vault = std::env::temp_dir().join(format!("okilum-icon-refused-{}", uuid::Uuid::new_v4()));
    let write = |folder: &str, source: &str| {
        let ops = vault.join(folder).join("ops");
        std::fs::create_dir_all(&ops).unwrap();
        std::fs::write(ops.join("project.yaml"), source).unwrap();
        VaultProject::read(&vault.join(folder)).unwrap()
    };
    let okilum = write(
        "Dev/Areas/okilum",
        "name: Okilum\nt3:\n  environment: test\n  executor: {project_id: okilum}\n",
    );
    let stale = write(
        "Dev/Areas/stale",
        "name: Stale\nt3:\n  environment: test\n  executor: {project_id: gone}\n",
    );
    let icon = ProjectIcon::Lucide {
        name: "calculator".into(),
        color: IconColor::Green,
    };
    let error = icon::save_icon(&vault, &okilum, Some(gateway.as_ref()), Some(&icon)).unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("capability_denied"), "{message}");
    assert!(
        message.contains("only a full-access client change project icons"),
        "#1765: the refusal says what Okilum lacks: {message}"
    );
    assert!(message.contains("the icon was not changed"), "{message}");
    let error = icon::save_icon(&vault, &stale, Some(gateway.as_ref()), Some(&icon)).unwrap_err();
    assert!(
        error.to_string().contains("T3 has no project gone"),
        "{error}"
    );
    for folder in ["Dev/Areas/okilum", "Dev/Areas/stale"] {
        let source = std::fs::read_to_string(vault.join(folder).join("ops/project.yaml")).unwrap();
        assert!(
            !source.contains("icon:"),
            "{folder}: project.yaml untouched"
        );
    }
    std::fs::remove_dir_all(vault).unwrap();
}

#[path = "compatibility_tests.rs"]
mod compatibility_tests;

#[test]
fn invalid_credential_code_is_scoped_to_a_bearer_challenge() {
    for valid in [
        "Bearer error=\"invalid_mcp_credential\"",
        "bEaReR realm=\"T3\", error = \"invalid_mcp_credential\"",
        "Basic realm=\"legacy\", Bearer realm=\"T3\", error=invalid_mcp_credential",
    ] {
        assert!(invalid_credential_challenge(valid), "{valid}");
    }
    for unrelated in [
        "Basic realm=\"legacy\", error=\"invalid_mcp_credential\"",
        "Bearer realm=\"T3\", Basic realm=\"legacy\", error=\"invalid_mcp_credential\"",
        "error=\"invalid_mcp_credential\"",
        "Bearer realm=\"T3, error=invalid_mcp_credential\"",
        "Bearer realm=\"T3, \\\"quoted\\\", error=invalid_mcp_credential\"",
        "Bearer error=\"invalid_token\"",
        "Bearer realm=\"unterminated, error=invalid_mcp_credential",
    ] {
        assert!(
            !invalid_credential_challenge(unrelated),
            "AUTH_SCHEME1773: {unrelated}"
        );
    }
}

#[test]
fn revoked_module_access_blocks_even_initialized_clients_without_more_http() {
    let server = fake_t3(|_, _| structured(json!({"projects": [], "nextCursor": null})));
    let access = crate::NetworkAccess::new(true);
    let client = gateway(&server, Some(token("good"))).with_access(access.clone());
    client.connect().unwrap();
    assert!(
        !server.requests().is_empty(),
        "positive control: real initialize reached the server"
    );
    let before = server.requests().len();
    access.revoke();
    assert!(matches!(
        client.list_projects(),
        Err(GatewayError::NotConnected)
    ));
    assert!(matches!(client.connect(), Err(GatewayError::NotConnected)));
    assert_eq!(
        server.requests().len(),
        before,
        "a retained initialized client must not send when disabled"
    );
}

#[test]
fn issue1420_launch_progress_reads_recorded_t3_status_over_the_real_client() {
    use crate::launch::progress::{Stage, Tracker};
    const REQUEST_ID: &str = "okilum-launch-wire";
    let fixture: Value = serde_json::from_str(
        &include_str!("../../tests/fixtures/t3-launch-progress-2026-11-17.json")
            .replace("{{REQUEST_ID}}", REQUEST_ID),
    )
    .unwrap();
    let served = fixture.clone();
    let server = fake_t3(move |name, args| {
        // Frame 3: the executor already replied twice before the first poll.
        let frame = &served["frames"][3];
        match name {
            "t3_thread_list" => {
                assert_eq!(args["projectId"], "fixture-executors");
                structured(json!({"threads": frame["executors"], "nextCursor": null}))
            }
            "t3_thread_read" => {
                assert_eq!(args["limit"], 1);
                let id = args["threadId"].as_str().unwrap();
                let thread = if id == "mcp:fixture-manager" {
                    frame["manager"].clone()
                } else {
                    let row = frame["executors"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|row| row["threadId"] == id)
                        .unwrap()
                        .clone();
                    json!({"threadId": id, "projectId": "fixture-executors", "title": row["title"],
                        "status": row["status"], "activeRunId": row["activeRunId"],
                        "providerInstanceId": "codex", "model": "gpt-6.1-sol",
                        "runtimeMode": "full-access", "linkedPullRequest": null,
                        "updatedAt": row["updatedAt"]})
                };
                // T3 0.1.10-nightly.20261116: `afterPosition` (>= -1) pages
                // oldest first; without it a thread-scoped read is newest first.
                let mut items = served["timelines"]
                    .get(id)
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                match args["afterPosition"].as_i64() {
                    Some(after) => items.retain(|item| item["position"].as_i64().unwrap() > after),
                    None => items.reverse(),
                }
                items.truncate(args["limit"].as_u64().unwrap_or(100) as usize);
                let next = items.last().map(|item| item["position"].clone());
                structured(
                    json!({"thread": thread, "items": items, "nextPosition": next, "hasMore": false}),
                )
            }
            other => panic!("launch progress must not call {other}"),
        }
    });
    let gateway = gateway(&server, Some(token("good")));
    let request = crate::launch::Request {
        request_id: REQUEST_ID.into(),
        role: "UI".into(),
        brief_path: "brief.md".into(),
        brief_source: "brief".into(),
        executor_project_id: "fixture-executors".into(),
        executor_project_root: "/server/repo".into(),
        worktree_path: "/server/worktrees/ui".into(),
        branch: "feature/ui".into(),
        model_selection: ModelSelection {
            instance_id: "codex".into(),
            model: "gpt-6.1-sol".into(),
            options: vec![],
        },
        manager_instructions: String::new(),
    };
    let baseline: Vec<ThreadSummary> =
        serde_json::from_value(fixture["frames"][0]["executors"].clone()).unwrap();
    let mut tracker = Tracker::new(
        &request,
        "okilum-client".into(),
        "mcp:fixture-manager".into(),
        Some(&baseline),
    );
    let receipt: SendReceipt = serde_json::from_value(fixture["receipt"].clone()).unwrap();
    let observation = tracker.observe(&gateway, Some(&receipt)).unwrap().unwrap();
    assert!(tracker.apply(observation));
    assert_eq!(tracker.progress.reached, Stage::Running);
    assert_eq!(
        tracker.progress.executor.as_ref().unwrap().thread_id,
        "mcp:fixture-executor-new"
    );
    let calls = tool_calls(&server.requests());
    for call in calls
        .iter()
        .filter(|call| call["arguments"]["threadId"] != "mcp:fixture-manager")
        .filter(|call| call["name"] == "t3_thread_read")
    {
        assert_eq!(
            call["arguments"]["afterPosition"], -1,
            "executor threads are read from their first item"
        );
    }
    let names = calls
        .iter()
        .map(|call| call["name"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "t3_thread_read",
            "t3_thread_list",
            "t3_thread_read",
            "t3_thread_read"
        ],
        "manager status, listing, then each new thread's first item only"
    );
}

#[test]
fn pending_question_read_preserves_options_and_accepts_legacy_payloads() {
    let server = fake_t3(|name, args| {
        assert_eq!(name, "t3_pending_request");
        assert_eq!(
            args,
            &json!({
                "action": "read", "threadId": "manager-one", "requestId": "request-one"
            })
        );
        structured(json!({
            "requestId": "request-one",
            "questions": [
                {"id": "schedule", "question": "When?", "options": [
                    {"label": "Morning", "value": "am", "description": "Before noon"},
                    {"label": "Later"},
                    {"value": "missing-label"}
                ]},
                {"header": "Legacy question"},
                {"options": null, "multiSelect": null, "allowCustomAnswer": null}
            ]
        }))
    });
    let questions = gateway(&server, Some(token("good")))
        .pending_request_questions("manager-one", "request-one")
        .unwrap();
    assert_eq!(questions[0].id.as_deref(), Some("schedule"));
    assert_eq!(questions[0].options.len(), 2);
    assert_eq!(questions[0].options[0].label, "Morning");
    assert_eq!(questions[0].options[0].value.as_deref(), Some("am"));
    assert_eq!(
        questions[0].options[0].description.as_deref(),
        Some("Before noon")
    );
    assert_eq!(questions[0].options[1].label, "Later");
    assert_eq!(questions[0].options[1].value, None);
    assert_eq!(questions[1].header, "Legacy question");
    assert_eq!(questions[1].id, None);
    assert!(questions[1].options.is_empty());
    assert_eq!(questions[2], crate::PendingQuestion::default());
}

#[test]
fn respond_pending_request_sends_only_keyed_user_input_answers() {
    let server = fake_t3(|name, args| {
        assert_eq!(name, "t3_pending_request");
        assert_eq!(
            args,
            &json!({
                "action": "respond", "threadId": "manager-one", "requestId": "request-one",
                "answers": {"schedule": "am", "extras": ["notes"]}
            })
        );
        structured(json!({"sequence": 8}))
    });
    let gateway = gateway(&server, Some(token("good")));
    for (thread, request, answers) in [
        ("", "request-one", json!({"schedule": "am"})),
        ("manager-one", " ", json!({"schedule": "am"})),
        ("manager-one", "request-one", json!([1, 2])),
        ("manager-one", "request-one", json!({})),
        ("manager-one", "request-one", json!({" ": "am"})),
    ] {
        assert!(gateway
            .respond_pending_request(thread, request, &answers)
            .is_err());
    }
    {
        let _permit = crate::NetworkAccess::new(false).enter();
        assert_eq!(
            gateway.respond_pending_request(
                "manager-one",
                "request-one",
                &json!({"schedule": "am"})
            ),
            Err(GatewayError::NotConnected)
        );
    }
    assert!(server.requests().is_empty());
    gateway
        .respond_pending_request(
            "manager-one",
            "request-one",
            &json!({
                "schedule": "am", "extras": ["notes"]
            }),
        )
        .unwrap();
    assert_eq!(tool_calls(&server.requests()).len(), 1);
}

#[test]
fn respond_pending_request_requires_confirmation_and_surfaces_server_refusal() {
    let server = fake_t3(|name, args| {
        assert_eq!(name, "t3_pending_request");
        match args["requestId"].as_str().unwrap() {
            "approval" => json!({
                "isError": true,
                "structuredContent": {"code": "invalid_request", "message": "Not a user question"}
            }),
            _ => structured(json!({"requestIds": []})),
        }
    });
    let gateway = gateway(&server, Some(token("good")));
    let answers = json!({"schedule": "am"});
    assert!(
        matches!(gateway.respond_pending_request("manager-one", "approval", &answers),
        Err(GatewayError::Tool { code, .. }) if code == "invalid_request")
    );
    assert!(matches!(
        gateway.respond_pending_request("manager-one", "request-one", &answers),
        Err(GatewayError::Protocol(_))
    ));
    assert_eq!(tool_calls(&server.requests()).len(), 2);
}

#[test]
fn linked_journal_retains_id_before_rpc_and_serializes_retry_and_clear() {
    use crate::chat::MessageJournal;
    use std::sync::atomic::AtomicBool;
    use std::sync::Mutex;

    let state = tempfile::tempdir().unwrap();
    let state_path = state.path().to_path_buf();
    let reachable = Arc::new(AtomicBool::new(false));
    let expiry = Arc::new(AtomicUsize::new(1));
    let attempts = Arc::new(Mutex::new(Vec::<String>::new()));
    let (online, link, seen) = (reachable.clone(), expiry.clone(), attempts.clone());
    let mut tools = current_tools();
    tools["tools"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name": "t3_environment_links"}));
    let server = fake_t3_with_tools(tools, move |tool, args| match tool {
        "t3_environment_links" => structured(json!({"links":[{
            "environmentId":"peer", "status":"reachable", "expiresAt":format!("link-{}", link.load(Ordering::SeqCst))
        }]})),
        "t3_thread_read" if !online.load(Ordering::SeqCst) => json!({
            "isError":true, "structuredContent":{"code":"environment_unreachable","message":"offline"}
        }),
        "t3_thread_read" => {
            assert_eq!(args["environmentId"], "peer");
            structured(json!({"thread":{"threadId":"manager","projectId":"project"},"items":[]}))
        }
        "t3_thread_send" => {
            assert_eq!(args["environmentId"], "peer");
            assert_eq!(args["threadId"], "manager");
            let key = args["clientRequestId"].as_str().unwrap();
            let directory = std::fs::read_dir(state_path.join("t3-linked-messages"))
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            let lock = std::fs::File::options()
                .read(true)
                .write(true)
                .open(directory.join(".lock"))
                .unwrap();
            assert!(
                lock.try_lock().is_err(),
                "send must hold the same lock as discard"
            );
            let record: crate::chat::MessageRecord = serde_json::from_slice(
                &std::fs::read(directory.join(format!("{key}.json"))).unwrap(),
            )
            .unwrap();
            assert_eq!(record.message.client_request_id, key);
            assert_eq!(record.after_position, Some(-1));
            let mut seen = seen.lock().unwrap();
            seen.push(key.to_owned());
            if seen.len() == 1 || args["message"] == "discard this" {
                return Value::Null;
            }
            structured(
                json!({"threadId":"manager","messageId":"message", "runId":"run",
                "delivery":"started","status":"running"}),
            )
        }
        _ => panic!("unexpected tool {tool}"),
    });
    let gateway = gateway(&server, Some(token("good")));
    let journal =
        MessageJournal::linked(state.path(), &server.origin, "peer", "project", "manager");
    let send = |text, retry| journal.send_linked(&gateway, "peer", "project", text, retry);

    assert!(send("hello", None).is_err());
    assert!(
        journal.records().unwrap().is_empty(),
        "a failed read cannot publish a send"
    );
    reachable.store(true, Ordering::SeqCst);
    assert!(send("hello", None).is_err());
    let record = journal.records().unwrap().pop().unwrap();
    assert!(record.receipt.is_none());
    assert!(
        send("other", None).is_err(),
        "a pending record blocks a fresh ID"
    );
    assert!(send("hello", Some(&record)).unwrap().receipt.is_some());
    assert_eq!(
        attempts.lock().unwrap().as_slice(),
        [
            record.message.client_request_id.clone(),
            record.message.client_request_id.clone()
        ]
    );

    assert!(send("discard this", None).is_err());
    let record = journal
        .records()
        .unwrap()
        .into_iter()
        .find(|item| item.receipt.is_none())
        .unwrap();
    expiry.store(2, Ordering::SeqCst);
    assert!(send("discard this", Some(&record)).is_err());
    assert_eq!(attempts.lock().unwrap().len(), 3);
    journal.clear_linked(&record).unwrap();
    assert!(
        send("discard this", Some(&record)).is_err(),
        "stale retries cannot resurrect a cleared record"
    );
    send("new draft", None).unwrap();
    assert_eq!(attempts.lock().unwrap().len(), 4);
}

#[test]
fn linked_receipt_rejects_mismatched_thread_and_incomplete_results() {
    let correct = json!({"threadId":"manager","messageId":"message","runId":"run",
        "delivery":"queued","status":"running"});
    assert_eq!(
        linked_message_receipt("manager", correct.clone())
            .unwrap()
            .message_id,
        "message"
    );
    for (field, wrong) in [
        ("threadId", json!("other")),
        ("messageId", json!(" ")),
        ("runId", Value::Null),
        ("delivery", json!("steered")),
    ] {
        let mut bad = correct.clone();
        bad[field] = wrong;
        assert!(linked_message_receipt("manager", bad).is_err(), "{field}");
    }
}

#[test]
fn linked_delivery_candidate_requires_a_new_complete_mcp_user_message() {
    let record = crate::chat::MessageRecord {
        created_at_millis: 0,
        message: OutgoingMessage::queue("manager", "duplicate text"),
        receipt: None,
        linked_scope: Some("test".into()),
        after_position: Some(3),
    };
    let matching = json!({"items":[{"type":"user_message","creationSource":"mcp",
        "text":"duplicate text","textTruncated":false,"position":4,"messageId":"m","sourceThreadId":"manager"}]});
    assert!(linked_message_candidate(&matching, &record));
    for (field, wrong) in [
        ("position", json!(3)),
        ("type", json!("assistant_message")),
        ("creationSource", json!("web")),
        ("textTruncated", json!(true)),
        ("messageId", Value::Null),
    ] {
        let mut history = matching.clone();
        history["items"][0][field] = wrong;
        assert!(!linked_message_candidate(&history, &record), "{field}");
    }
}

#[test]
fn linked_delivery_candidate_is_conservative_without_timeline_position_under_clock_skew() {
    // 2026-12-12T10:00:00.000Z
    let local_millis: u64 = 1_797_069_600_000;
    let legacy = crate::chat::MessageRecord {
        created_at_millis: local_millis,
        message: OutgoingMessage::queue("manager", "duplicate text"),
        receipt: None,
        linked_scope: Some("test".into()),
        after_position: None,
    };
    let item_at = |position: i64, updated_at: &str| {
        json!({"items":[{
            "type": "user_message",
            "creationSource": "mcp",
            "text": "duplicate text",
            "textTruncated": false,
            "position": position,
            "messageId": "m",
            "sourceThreadId": "manager",
            "updatedAt": updated_at
        }]})
    };

    // Without a server timeline position, remote timestamps cannot be compared
    // safely against local created_at_millis: remote-ahead skew could match an
    // older duplicate message, and remote-behind skew misses a real delivery.
    // The check must stay conservative (false) in every timestamp direction.
    for (label, updated_at) in [
        ("remote clock ahead of local", "2026-12-12T10:02:00.000Z"),
        ("remote clock equal to local", "2026-12-12T10:00:00.000Z"),
        ("remote clock behind local", "2026-12-12T09:58:00.000Z"),
    ] {
        assert!(
            !linked_message_candidate(&item_at(4, updated_at), &legacy),
            "legacy record without after_position must stay conservative: {label}"
        );
    }

    // With a server timeline position, position ordering is authoritative and
    // unaffected by clock skew in either direction.
    let positioned = crate::chat::MessageRecord {
        after_position: Some(3),
        ..legacy
    };
    assert!(
        linked_message_candidate(&item_at(4, "2026-12-12T09:00:00.000Z"), &positioned),
        "new timeline position matches even when remote clock is behind local"
    );
    assert!(
        !linked_message_candidate(&item_at(3, "2026-12-12T11:00:00.000Z"), &positioned),
        "older timeline position never matches even when remote clock is ahead of local"
    );
}
