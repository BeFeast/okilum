use crate::{DeliveryState, RetryAfter};
use anyhow::{ensure, Context, Result};
use futures_util::TryStreamExt;
use oklabs_feedback_wire::{Field, Kind, Receipt, ReportId, Target, MAX_VIDEO};
use reqwest::{
    multipart::{Form, Part},
    Client, StatusCode,
};
use serde_json::Value;
use std::{
    fs::File,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

/// A file positioned at the start. The app supplies a frozen, approved recording.
pub struct Video<'a> {
    pub file: File,
    pub name: &'a str,
    pub mime: &'a str,
}

pub struct Report<'a> {
    pub report_id: Option<ReportId>,
    pub target: Target<'a>,
    pub text: &'a str,
    pub title: Option<&'a str>,
    pub kind: Kind,
    pub meta: Value,
    pub screenshot: Option<&'a [u8]>,
    pub log: Option<&'a str>,
    pub video: Option<Video<'a>>,
    pub install_id: Option<Uuid>,
    pub reporter_name: Option<&'a str>,
}

impl Report<'_> {
    pub fn timeout(&self) -> Duration {
        if self.video.is_some() {
            Duration::from_secs(15 * 60)
        } else {
            Duration::from_secs(45)
        }
    }

    /// Encode using the intake's field order and attachment headers. reqwest
    /// supplies the boundary. The video part requires a Tokio runtime.
    pub fn multipart(self) -> Result<Form> {
        Ok(self.encode(Arc::default())?.0)
    }

    /// The form and the private ID in it, which must not enter error texts.
    fn encode(
        self,
        attachment_error: Arc<Mutex<Option<String>>>,
    ) -> Result<(Form, Option<String>)> {
        let fields = oklabs_feedback_wire::Report {
            report_id: self.report_id,
            target: self.target,
            text: self.text,
            title: self.title,
            kind: self.kind,
            meta: self.meta,
            screenshot: self.screenshot,
            log: self.log,
            install_id: self.install_id,
            reporter_name: self.reporter_name,
        }
        .fields()?;
        let private_id = fields.iter().find_map(|field| match field {
            Field::Text("report_id", id) => Some(id.clone()),
            _ => None,
        });
        let mut form = Form::new();
        for field in fields {
            form = match field {
                Field::Text(name, text) => form.text(name, text),
                Field::Screenshot(bytes) => form.part(
                    "screenshot",
                    Part::bytes(bytes.to_vec())
                        .file_name("screenshot.png")
                        .mime_str("image/png")?,
                ),
                Field::Log(log) => form.text("log", log.to_owned()),
            };
        }
        if let Some(video) = self.video {
            let metadata = video.file.metadata()?;
            let length = metadata.len();
            ensure!(
                metadata.is_file() && (1..=MAX_VIDEO).contains(&length),
                "Video must be a nonempty regular file of at most {MAX_VIDEO} bytes."
            );
            let stream = tokio_util::io::ReaderStream::new(
                tokio::fs::File::from_std(video.file).take(length),
            )
            .inspect_err(move |error| {
                *attachment_error.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(error.to_string());
            });
            form = form.part(
                "video",
                Part::stream_with_length(reqwest::Body::wrap_stream(stream), length)
                    .file_name(video.name.to_owned())
                    .mime_str(video.mime)?,
            );
        }
        Ok((form, private_id))
    }

    /// Send once to pomoi. Provide a client with redirects disabled, no
    /// credentials/cookies and a timeout suitable for the report.
    pub async fn send(self, client: &Client) -> Result<Receipt> {
        let endpoint = self.target.endpoint()?;
        self.send_to(client, &endpoint).await
    }

    /// Send once to an app-owned alternate endpoint using the same receipt target.
    pub async fn send_to(self, client: &Client, endpoint: &str) -> Result<Receipt> {
        let target = self.target;
        let attachment_error = Arc::new(Mutex::new(None));
        let (form, private_id) = self.encode(attachment_error.clone())?;
        let response = client
            .post(endpoint)
            .multipart(form)
            .send()
            .await
            .map_err(|error| {
                let local = attachment_error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                if let Some(local) = local {
                    anyhow::Error::new(error)
                        .context(format!("Read the attached video: {local}"))
                        .context(AttemptFailure::Attachment)
                } else {
                    let state = if error.is_connect() {
                        DeliveryState::Draft
                    } else {
                        DeliveryState::Uncertain
                    };
                    anyhow::Error::new(error).context(AttemptFailure::Network(state))
                }
            })?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|header| header.to_str().ok())
            .and_then(RetryAfter::parse);
        let body = bounded_response(response).await;
        if status != StatusCode::CREATED {
            let server_message = body
                .as_ref()
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
                .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned));
            // Only a complete answer in the intake's own words says something
            // about the ID; a proxy can send any of these status codes.
            let failure = private_id
                .as_ref()
                .and(server_message.as_deref())
                .and_then(|message| AttemptFailure::about_report_id(status, retry_after, message))
                .unwrap_or(AttemptFailure::Http {
                    status,
                    retry_after,
                });
            body.with_context(|| {
                format!("Feedback returned HTTP {status} with an unreadable body")
            })
            .map_err(|error| error.context(failure))?;
            let message = server_message.map(|message| {
                without_id(&message, private_id.as_deref())
                    .chars()
                    .take(512)
                    .collect()
            });
            let message: String = message.unwrap_or_else(|| match status.as_u16() {
                413 => "Attachments exceed the server's size limit. Your draft is kept.".into(),
                415 => "The server doesn't accept this attachment type. Your draft is kept.".into(),
                _ => "Feedback couldn't be sent. Your draft is kept.".into(),
            });
            return Err(anyhow::anyhow!("{message} (HTTP {})", status.as_u16()).context(failure));
        }
        let mut receipt = body
            .context("The server accepted your feedback, but its issue link could not be confirmed. Your draft is kept.")
            .and_then(|body| Receipt::parse(&body, target))
            .map_err(|error| {
                // A parse error can quote the unexpected value.
                let text = format!("{error:#}");
                let clean = without_id(&text, private_id.as_deref());
                let error = if clean == text { error } else { anyhow::anyhow!(clean) };
                error.context(AttemptFailure::Receipt)
            })?;
        receipt.delivery_endpoint = Some(endpoint.to_owned());
        Ok(receipt)
    }
}

/// Error texts reach the diagnostic log, which later reports attach.
fn without_id(text: &str, private_id: Option<&str>) -> String {
    let mut text = text.to_owned();
    let Some(id) = private_id else { return text };
    for id in [
        id.to_ascii_lowercase(),
        id.replace('-', "").to_ascii_lowercase(),
    ] {
        while let Some(start) = text.to_ascii_lowercase().find(&id) {
            text.replace_range(start..start + id.len(), "[report ID]");
        }
    }
    text
}

/// Machine-readable context attached to an unsuccessful request.
#[derive(Clone, Copy, Debug)]
pub enum AttemptFailure {
    Network(DeliveryState),
    Attachment,
    Cancelled,
    Http {
        status: StatusCode,
        retry_after: Option<RetryAfter>,
    },
    Receipt,
    /// The server refuses the `report_id` field and stored nothing. The same
    /// report without the ID can be sent at once.
    ReportIdUnsupported,
    /// The server holds this ID with other contents; these were not stored.
    ReportIdConflict,
    /// The server holds this report, but its issue is not confirmed yet. The
    /// time is shown, not enforced: an early retry only gets this answer again.
    ReportIdPending(Option<RetryAfter>),
    /// The server gave up on this ID without a confirmed issue.
    ReportIdSpent,
}
impl AttemptFailure {
    /// Answers about the ID, as pomoi's feedback intake gives them
    /// (docs/feedback-identity.md). Anything else is an ordinary HTTP failure.
    fn about_report_id(
        status: StatusCode,
        retry_after: Option<RetryAfter>,
        message: &str,
    ) -> Option<Self> {
        match (status.as_u16(), message) {
            (400, "unknown field") | (503, "reliable feedback is unavailable") => {
                Some(Self::ReportIdUnsupported)
            }
            (409, "report id already used with different content") => Some(Self::ReportIdConflict),
            (503, "feedback receipt pending") => Some(Self::ReportIdPending(retry_after)),
            (500, "feedback was not recorded") => Some(Self::ReportIdSpent),
            _ => None,
        }
    }
    /// The ID can never bring this draft a receipt; the next send needs a new one.
    pub fn retires_report_id(self) -> bool {
        matches!(self, Self::ReportIdConflict | Self::ReportIdSpent)
    }
    pub fn delivery_state(self) -> DeliveryState {
        match self {
            Self::Network(state) => state,
            Self::Receipt | Self::Cancelled | Self::ReportIdPending(_) | Self::ReportIdSpent => {
                DeliveryState::Uncertain
            }
            Self::Http {
                status: StatusCode::TOO_MANY_REQUESTS,
                retry_after,
            } => DeliveryState::RateLimited(retry_after),
            _ => DeliveryState::Draft,
        }
    }
}
impl std::fmt::Display for AttemptFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network(DeliveryState::Uncertain) => f.write_str("Feedback delivery is uncertain. Check the tracker before retrying."),
            Self::Network(_) => f.write_str("Feedback could not connect. Your draft is kept."),
            Self::Cancelled => f.write_str("Sending cancelled. Your draft and attachments are kept. The server may already have received the report; check before retrying."),
            Self::Attachment => f.write_str("Couldn't read the attached video. Your feedback is kept."),
            Self::Http { status, retry_after } => {
                write!(f, "Feedback returned HTTP {}", status.as_u16())?;
                if status == &StatusCode::TOO_MANY_REQUESTS {
                    if let Some(retry_after) = retry_after {
                        write!(f, ". Retry after {retry_after}")?;
                    }
                }
                Ok(())
            }
            Self::Receipt => f.write_str("The server accepted your feedback, but its issue link could not be confirmed. Check the tracker before retrying. Your draft is kept."),
            Self::ReportIdUnsupported => f.write_str("The Feedback server doesn't accept report IDs. Your draft is kept."),
            Self::ReportIdConflict => f.write_str("The server already has an earlier version of this report, so this version was not sent. Your draft is kept. Check the tracker first: Retry sends this version as a separate report."),
            Self::ReportIdPending(retry_after) => {
                f.write_str("The server received this report but can't confirm its issue yet. Your draft is kept. Retry without changing it ")?;
                match retry_after {
                    Some(time) => write!(f, "after {time}."),
                    None => f.write_str("in a few minutes."),
                }
            }
            Self::ReportIdSpent => f.write_str("The server couldn't confirm an issue for this report. Your draft is kept. Check the tracker first: Retry sends it as a new report."),
        }
    }
}

async fn bounded_response(mut response: reqwest::Response) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len().saturating_add(chunk.len()) <= 16 * 1024,
            "Attachment or response exceeds its size limit."
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
