//! Native-client proof against an isolated candidate, or an existing server with --read-only.
use anyhow::{ensure, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use okilum_t3::{
    projection::Projection,
    stream::{
        shell, AttachmentKind, AttachmentMetadata, CancelSubscription, NativeClient,
        NativeEnvironmentProfile, NativeToken, StreamError, ThreadSubscription, ThreadUpdate,
    },
    Environment, ManagerGateway, SessionGateway,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    io::{self, Read},
    sync::mpsc,
    thread,
    time::Duration,
};

#[derive(Deserialize)]
struct Input {
    origin: String,
    credential: String,
    thread_id: String,
    /// Absent for legacy read-only callers; never passes the full mutation gate.
    expected_title: Option<String>,
}

fn bounded<T>(cancel: CancelSubscription, operation: impl FnOnce() -> Result<T>) -> Result<T> {
    let (done, deadline) = mpsc::channel();
    let watchdog = thread::spawn(move || {
        if deadline.recv_timeout(Duration::from_secs(30)).is_err() {
            cancel.cancel();
        }
    });
    let result = operation();
    let _ = done.send(());
    watchdog
        .join()
        .map_err(|_| anyhow::anyhow!("watchdog failed"))?;
    result
}

fn idle_projection(projection: &Value, thread_id: &str, expected_title: Option<&str>) -> bool {
    projection["thread"]["id"] == thread_id
        && expected_title.is_none_or(|title| projection["thread"]["title"] == title)
        && projection["runs"].as_array().is_some_and(Vec::is_empty)
        && projection["messages"].as_array().is_some_and(Vec::is_empty)
        && projection["thread"]
            .get("activeRunId")
            .is_none_or(Value::is_null)
}

fn synchronized(
    subscription: &mut ThreadSubscription,
    snapshot: bool,
    thread_id: &str,
    expected_title: Option<&str>,
) -> Result<u64> {
    bounded(subscription.cancellation()?, || {
        let mut snapshots = 0;
        let mut synced = false;
        for _ in 0..32 {
            subscription.receive(|updates| {
                for update in updates {
                    match update {
                        ThreadUpdate::Snapshot { projection, .. } => {
                            if !idle_projection(projection, thread_id, expected_title) {
                                return Err(StreamError::Protocol(
                                    "not the expected idle scratch fixture",
                                ));
                            }
                            snapshots += 1;
                        }
                        ThreadUpdate::Synchronized => synced = true,
                        // No activity is expected; even an unrelated command race fails.
                        ThreadUpdate::Event { .. } => {
                            return Err(StreamError::Protocol("event in idle fixture"))
                        }
                    }
                }
                Ok(())
            })?;
            if synced {
                break;
            }
        }
        ensure!(
            synced && snapshots == u64::from(snapshot),
            "invalid snapshot/resume proof"
        );
        Ok(snapshots)
    })
}

fn shell_synchronized(
    subscription: &mut shell::Subscription,
    id: &str,
    title: &str,
) -> Result<String> {
    bounded(subscription.cancellation()?, || {
        let mut snapshots = 0;
        let mut project_id = None;
        let mut marker = false;
        for _ in 0..32 {
            subscription.receive(|updates| {
                for update in updates {
                    match update {
                        shell::Update::Snapshot(threads) => {
                            snapshots += 1;
                            project_id = threads
                                .iter()
                                .find(|row| {
                                    row.id == id
                                        && row.title == title
                                        && row.active_run_id.is_none()
                                        && row.archived_at.is_none()
                                        && row.deleted_at.is_none()
                                })
                                .map(|row| row.project_id.clone());
                        }
                        shell::Update::Synchronized => marker = true,
                        // Other users' shell metadata may change; it does not prove
                        // this scratch fixture or replace the required real marker.
                        _ => {}
                    }
                }
                Ok(())
            })?;
            if marker {
                break;
            }
        }
        ensure!(snapshots == 1 && marker, "invalid shell proof");
        project_id.ok_or_else(|| anyhow::anyhow!("scratch thread missing from shell"))
    })
}

/// Capability flags the native client consumes, checked against the raw
/// descriptor. A decode failure or a disagreement between server.getConfig and
/// the descriptor fails the stage. A flag the server stops advertising is not a
/// decode failure (the client degrades the feature), so it is reported in the
/// receipt by name and leaves the proof false instead of being ignored.
fn environment_capabilities(
    profile: &NativeEnvironmentProfile,
    descriptor: &Value,
) -> Result<Value> {
    ensure!(
        descriptor["environmentId"].as_str() == Some(profile.identity.environment_id.as_str()),
        "environment identity mismatch"
    );
    let advertised = &descriptor["capabilities"];
    let capabilities = &profile.capabilities;
    let booleans = [
        (
            "questionAttachments",
            capabilities.question_attachments,
            advertised["questionAttachments"].as_bool(),
        ),
        (
            "attachmentUploads",
            capabilities.attachment_uploads,
            advertised["attachmentUploads"].as_bool(),
        ),
    ];
    let mut flags = serde_json::Map::new();
    let mut unknown = Vec::new();
    for (name, decoded, raw) in booleans {
        ensure!(decoded == raw, "capability flag disagrees with descriptor");
        if decoded.is_none() {
            unknown.push(name);
        }
        flags.insert(name.into(), decoded.map(Value::from).unwrap_or(Value::Null));
    }
    let decoded_limit = capabilities.file_attachment_max_upload_bytes;
    let raw_limit = advertised["fileAttachments"]["maxUploadBytes"]
        .as_u64()
        .filter(|bytes| *bytes > 0);
    // On direct routes (loopback/LAN), server.getConfig raises the upload ceiling
    // above the unauthenticated descriptor's base limit; a lower or mismatched
    // presence still disagrees.
    let limit_agrees = match (decoded_limit, raw_limit) {
        (None, None) => true,
        (Some(decoded), Some(raw)) => decoded >= raw,
        _ => false,
    };
    ensure!(limit_agrees, "capability flag disagrees with descriptor");
    if decoded_limit.is_none() {
        unknown.push("fileAttachments.maxUploadBytes");
    }
    flags.insert(
        "fileAttachments.maxUploadBytes".into(),
        decoded_limit.map(Value::from).unwrap_or(Value::Null),
    );
    Ok(json!({
        "environment_capabilities": unknown.is_empty(),
        "capabilities": flags,
        "capability_unknown": unknown,
        "question_attachments_available": capabilities.question_attachments_available(),
        "effective_file_max_upload_bytes": capabilities.effective_file_max_upload_bytes(),
    }))
}

#[derive(Deserialize)]
struct ReadOnlyInput {
    origin: String,
    access_token: String,
    thread_id: Option<String>,
}

fn bounded_json(response: reqwest::blocking::Response, limit: u64) -> Result<Value> {
    let mut bytes = Vec::new();
    response
        .error_for_status()?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "oversized HTTP response");
    Ok(serde_json::from_slice(&bytes)?)
}

fn read_only(stage: &mut &'static str) -> Result<Value> {
    let input: ReadOnlyInput = serde_json::from_reader(io::stdin().take(64 * 1024))?;
    let environment = Environment::new("read-only-contract", &input.origin)?;
    let origin = environment.origin();
    let http = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?;
    *stage = "descriptor";
    let descriptor = bounded_json(
        http.get(format!("{origin}/.well-known/t3/environment"))
            .send()?,
        64 * 1024,
    )?;
    ensure!(
        descriptor["orchestrationProtocolVersion"] == 2,
        "protocol version"
    );
    let version = descriptor["serverVersion"]
        .as_str()
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 128
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".+_-".contains(&c))
        })
        .ok_or_else(|| anyhow::anyhow!("invalid server version"))?;
    // The caller already holds a bearer. Local metadata only bounds this
    // probe; the server authenticates it and grants the actual permissions.
    let token = NativeToken::from_secret(
        &environment,
        &serde_json::to_vec(&json!({
            "origin": origin, "access_token": input.access_token, "scope": "orchestration:read",
            "expires_at": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs() + 150,
        }))?,
    )?;
    let shell_gateway = SessionGateway::native(environment.clone(), Some(token.clone()))?;
    let client = NativeClient::new(environment, token, Duration::from_secs(10))?;
    *stage = "environment_profile";
    let capabilities = environment_capabilities(&client.environment_profile()?, &descriptor)?;
    ensure!(
        capabilities["environment_capabilities"] == true,
        "capability missing"
    );
    client.model_catalog_snapshot()?;

    *stage = "shell_subscribe_and_completion";
    let mut shell = client.subscribe_shell()?;
    let row = bounded(shell.cancellation()?, || {
        let mut selected = None;
        let mut snapshots = 0;
        for _ in 0..32 {
            let mut synced = false;
            shell.receive(|updates| {
                for update in updates {
                    match update {
                        shell::Update::Snapshot(threads) => {
                            snapshots += 1;
                            selected = threads
                                .iter()
                                .find(|row| {
                                    input.thread_id.as_ref().map_or_else(
                                        || {
                                            row.deleted_at.is_none()
                                                && row.archived_at.is_none()
                                                && row.active_run_id.is_none()
                                        },
                                        |id| row.id == *id,
                                    )
                                })
                                .cloned();
                        }
                        shell::Update::Synchronized => synced = true,
                        _ => {}
                    }
                }
                Ok(())
            })?;
            if synced {
                ensure!(snapshots == 1, "expected one shell snapshot");
                return selected.ok_or_else(|| anyhow::anyhow!("no matching shell thread"));
            }
        }
        anyhow::bail!("shell synchronization marker missing")
    })?;
    shell.cancellation()?.cancel();
    drop(shell);

    *stage = "http_shell";
    ensure!(
        shell_gateway
            .list_threads(&row.project_id)?
            .iter()
            .any(|summary| summary.thread_id == row.id),
        "selected thread missing from HTTP shell"
    );

    *stage = "initial_subscribe";
    let mut subscription = client.subscribe(&row.id, None)?;
    let mut projection = Projection::new(&row.id, &row.project_id);
    bounded(subscription.cancellation()?, || {
        let mut snapshots = 0;
        for _ in 0..32 {
            let mut synced = false;
            subscription.receive(|updates| {
                for update in updates {
                    match update {
                        ThreadUpdate::Snapshot { .. } => snapshots += 1,
                        ThreadUpdate::Synchronized => synced = true,
                        ThreadUpdate::Event { .. } => {}
                    }
                }
                projection.apply(updates)
            })?;
            if synced {
                ensure!(snapshots == 1, "expected one thread snapshot");
                return Ok(());
            }
        }
        anyhow::bail!("thread synchronization marker missing")
    })?;
    subscription.close();
    Ok(
        json!({"status":"PASS","mode":"read-only","serverVersion":version,
        "http_shell":true,"subscribe_shell":true,"subscribe_thread":true,"environment_capabilities":true}),
    )
}

fn attachment_transfer(client: &NativeClient) -> Result<()> {
    let bytes = b"Okilum contract scratch attachment".to_vec();
    let metadata = AttachmentMetadata {
        kind: AttachmentKind::File,
        name: "okilum-contract.txt".into(),
        mime_type: "text/plain".into(),
        size_bytes: bytes.len() as u64,
    };
    let attachment = client.upload_attachment(&metadata, bytes.clone())?;
    let downloaded = client.download_attachment(&attachment);
    client.delete_attachment(&attachment.id)?;
    ensure!(downloaded? == bytes, "attachment round trip");
    Ok(())
}

fn contract(stage: &mut &'static str) -> Result<Value> {
    // Secret arrives via stdin, never argv, environment or persisted token file.
    let input: Input = serde_json::from_reader(io::stdin().take(64 * 1024))?;
    let environment = Environment::new("isolated-contract-candidate", &input.origin)?;
    *stage = "descriptor";
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .get(format!(
            "{}/.well-known/t3/environment",
            environment.origin()
        ))
        .send()?;
    ensure!(response.status().is_success(), "descriptor unavailable");
    let mut descriptor = Vec::new();
    response.take(65537).read_to_end(&mut descriptor)?;
    ensure!(descriptor.len() <= 65536, "oversized descriptor");
    let descriptor: Value = serde_json::from_slice(&descriptor)?;
    ensure!(
        descriptor["orchestrationProtocolVersion"].as_u64() == Some(2),
        "protocol v2 required"
    );
    *stage = "native_pair";
    let token = NativeToken::pair(&environment, &input.credential, Duration::from_secs(10))?;
    let shell_gateway = SessionGateway::native(environment.clone(), Some(token.clone()))?;
    let client = NativeClient::new(environment, token, Duration::from_secs(5))?;
    *stage = "environment_profile";
    let capabilities = environment_capabilities(&client.environment_profile()?, &descriptor)?;
    if input.expected_title.is_some() {
        client.model_catalog_snapshot()?;
    }
    *stage = "scratch_identity";
    if let Some(title) = input.expected_title.as_deref() {
        let identifier = title
            .strip_prefix("Okilum contract scratch ")
            .ok_or_else(|| anyhow::anyhow!("not a contract scratch title"))?;
        ensure!(
            uuid::Uuid::parse_str(identifier).is_ok(),
            "invalid scratch identifier"
        );
    }
    *stage = "initial_subscribe";
    let mut first = client.subscribe(&input.thread_id, None)?;
    *stage = "initial_snapshot_decode_and_completion";
    synchronized(
        &mut first,
        true,
        &input.thread_id,
        input.expected_title.as_deref(),
    )?;
    let cursor = first
        .cursor()
        .ok_or_else(|| anyhow::anyhow!("snapshot cursor missing"))?;
    let sequence = cursor.sequence();
    first.close();
    *stage = "resume_subscribe";
    let mut resumed = client.subscribe(&input.thread_id, Some(cursor))?;
    *stage = "resume_decode_and_completion";
    synchronized(
        &mut resumed,
        false,
        &input.thread_id,
        input.expected_title.as_deref(),
    )?;
    ensure!(
        resumed.cursor().map(|c| c.sequence()) == Some(sequence),
        "idle cursor changed"
    );
    resumed.close();
    let mut receipt = json!({"pair":true,"subscribe_thread":true,"resume_thread":true,
        "subscribe_shell":false,"http_shell":false,"history":false,"dispatch_command":false,
        "paired":true,"snapshot":true,"resume":true,"resume_without_snapshot":true,
        "cursor":sequence,"client":"okilum_t3::stream::NativeClient"});
    if let (Some(receipt), Value::Object(capabilities)) = (receipt.as_object_mut(), capabilities) {
        receipt.extend(capabilities);
    }
    if let Some(title) = input.expected_title.as_deref() {
        *stage = "shell_subscribe_and_completion";
        let mut shell = client.subscribe_shell()?;
        let project_id = shell_synchronized(&mut shell, &input.thread_id, title)?;
        shell.cancellation()?.cancel();
        drop(shell);
        receipt["subscribe_shell"] = true.into();
        *stage = "http_shell";
        ensure!(
            shell_gateway.list_threads(&project_id)?.iter().any(|row| {
                row.thread_id == input.thread_id
                    && row.title == title
                    && row.active_run_id.is_none()
            }),
            "scratch thread missing from HTTP shell"
        );
        receipt["http_shell"] = true.into();

        *stage = "history";
        // The idle scratch thread has no server-issued history cursor. Only
        // this fixture encodes one: position zero asks for an empty older page.
        // The Manager still treats server-issued cursors as opaque strings.
        let cursor = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({
            "v": 1, "seq": sequence, "st": input.thread_id, "si": "contract-scratch", "p": 0,
        }))?);
        let page = client.history(&input.thread_id, &cursor)?;
        ensure!(
            page.items.is_empty() && page.next_cursor.is_none() && !page.has_more_history,
            "expected the empty scratch history page"
        );
        receipt["history"] = true.into();

        *stage = "scratch_dispatch";
        let renamed = format!("{title} verified");
        let acknowledged = client.rename_thread(
            &input.thread_id,
            &uuid::Uuid::new_v4().to_string(),
            &renamed,
        )?;
        *stage = "dispatch_snapshot_verification";
        let mut final_snapshot = client.subscribe(&input.thread_id, None)?;
        synchronized(&mut final_snapshot, true, &input.thread_id, Some(&renamed))?;
        ensure!(
            final_snapshot
                .cursor()
                .is_some_and(|c| c.sequence() >= acknowledged),
            "dispatch not observed"
        );
        final_snapshot.close();
        receipt["dispatch_command"] = true.into();
        *stage = "scratch_attachment_transfer";
        attachment_transfer(&client)?;
        receipt["attachment_transfer"] = true.into();
    }
    Ok(receipt)
}

fn main() {
    let mut stage = "preflight";
    let result = match std::env::args().nth(1).as_deref() {
        None => contract(&mut stage),
        Some("--read-only") => read_only(&mut stage),
        Some(_) => Err(anyhow::anyhow!("unknown argument")),
    };
    match result {
        Ok(receipt) => println!("{receipt}"),
        Err(_) => {
            // Only a fixed label crosses the subprocess boundary. No peer payload,
            // credential, exception source or panic output enters a public receipt.
            println!("{}", json!({"status":"FAIL","stage":stage}));
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okilum_t3::{stream::NativeEnvironmentCapabilities, ServerIdentity};

    fn profile(limit: Option<u64>) -> NativeEnvironmentProfile {
        NativeEnvironmentProfile {
            identity: ServerIdentity {
                environment_id: "env-1".into(),
                label: "test".into(),
            },
            capabilities: NativeEnvironmentCapabilities {
                question_attachments: Some(true),
                attachment_uploads: Some(true),
                file_attachment_max_upload_bytes: limit,
            },
        }
    }

    fn descriptor(limit: Option<u64>) -> Value {
        let mut caps = json!({
            "questionAttachments": true,
            "attachmentUploads": true,
        });
        if let Some(bytes) = limit {
            caps["fileAttachments"] = json!({ "maxUploadBytes": bytes });
        }
        json!({
            "environmentId": "env-1",
            "capabilities": caps,
        })
    }

    #[test]
    fn direct_route_higher_upload_limit_passes_while_lower_or_mismatched_fails() {
        let base = 50 * 1024 * 1024;
        let direct = 2 * 1024 * 1024 * 1024;

        let equal =
            environment_capabilities(&profile(Some(base)), &descriptor(Some(base))).unwrap();
        assert_eq!(equal["environment_capabilities"], true);
        assert_eq!(
            equal["capabilities"]["fileAttachments.maxUploadBytes"],
            base
        );

        let raised =
            environment_capabilities(&profile(Some(direct)), &descriptor(Some(base))).unwrap();
        assert_eq!(raised["environment_capabilities"], true);
        assert_eq!(
            raised["capabilities"]["fileAttachments.maxUploadBytes"],
            direct
        );

        assert!(
            environment_capabilities(&profile(Some(base - 1)), &descriptor(Some(base))).is_err()
        );
        assert!(environment_capabilities(&profile(None), &descriptor(Some(base))).is_err());
        assert!(environment_capabilities(&profile(Some(base)), &descriptor(None)).is_err());

        let both_absent = environment_capabilities(&profile(None), &descriptor(None)).unwrap();
        assert_eq!(both_absent["environment_capabilities"], false);
        assert_eq!(
            both_absent["capability_unknown"],
            json!(["fileAttachments.maxUploadBytes"])
        );
    }
}
