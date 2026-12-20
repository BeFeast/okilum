use crate::{DeliveryState, RetryAfter};
use anyhow::{ensure, Context, Result};
use futures_util::TryStreamExt;
use reqwest::{
    multipart::{Form, Part},
    Client, StatusCode,
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs::File,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

pub const MAX_IMAGE: usize = 8 * 1024 * 1024;
pub const MAX_LOG: usize = 256 * 1024;
pub const MAX_VIDEO: u64 = 90_000_000;
const MAX_META: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Bug,
    Feature,
}
impl Kind {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Bug => "bug",
            Self::Feature => "fr",
        }
    }
}

/// An application-owned mapping from the pomoi slug to its Forgejo repository.
#[derive(Clone, Copy)]
pub struct Target<'a> {
    pub app: &'a str,
    /// Case-sensitive `owner/repository` on git.oklabs.uk.
    pub repository: &'a str,
}
impl Target<'_> {
    pub fn endpoint(self) -> Result<String> {
        ensure!(
            !self.app.is_empty()
                && self
                    .app
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "Invalid feedback app slug."
        );
        let (owner, repo) = self
            .repository
            .split_once('/')
            .context("Missing feedback repository owner.")?;
        ensure!(
            [owner, repo].into_iter().all(|part| !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))),
            "Invalid feedback repository."
        );
        Ok(format!("https://pomoi.co/api/feedback/{}", self.app))
    }
}

/// A file positioned at the start. The app supplies a frozen, approved recording.
pub struct Video<'a> {
    pub file: File,
    pub name: &'a str,
    pub mime: &'a str,
}

/// A private, per-draft retry key. Never include this in metadata or logs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ReportId(Uuid);

impl ReportId {
    pub fn parse(raw: &str) -> Result<Self> {
        let id = Uuid::parse_str(raw).ok();
        ensure!(
            id.is_some_and(|v| v.get_version_num() == 4
                && v.get_variant() == uuid::Variant::RFC4122
                && v.to_string() == raw),
            "Invalid Feedback draft ID."
        );
        Ok(Self(id.unwrap()))
    }
}
impl std::fmt::Debug for ReportId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReportId([private])")
    }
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
        self.encode(Arc::default())
    }

    fn encode(self, attachment_error: Arc<Mutex<Option<String>>>) -> Result<Form> {
        self.target.endpoint()?;
        ensure!(
            self.text.chars().count() <= 10_000 && !self.text.contains('\0'),
            "Feedback must contain at most 10,000 characters and no NUL characters."
        );
        ensure!(
            self.title.is_none_or(|s| s.chars().count() <= 256),
            "Feedback title must be at most 256 characters."
        );
        ensure!(
            self.meta.is_object(),
            "Feedback metadata must be a JSON object."
        );
        ensure!(
            !self.meta.as_object().is_some_and(|meta| meta
                .keys()
                .any(|key| key.eq_ignore_ascii_case("install_id")
                    || key.eq_ignore_ascii_case("report_id")
                    || key.eq_ignore_ascii_case("reporter_name"))),
            "Feedback identity belongs in private multipart fields."
        );
        let meta = serde_json::to_string(&self.meta)?;
        ensure!(
            meta.len() <= MAX_META,
            "Feedback metadata must be at most 16 KiB."
        );
        ensure!(
            self.screenshot.is_none_or(|b| b.len() <= MAX_IMAGE),
            "Screenshot must be at most 8 MB."
        );
        ensure!(
            self.log.is_none_or(|s| s.len() <= MAX_LOG),
            "Log must be at most 256 KB."
        );
        ensure!(
            self.install_id.is_none_or(
                |id| id.get_version_num() == 4 && id.get_variant() == uuid::Variant::RFC4122
            ),
            "Feedback installation ID must be a UUID v4."
        );
        ensure!(
            self.reporter_name
                .is_none_or(|s| s.chars().count() <= 128 && !s.chars().any(char::is_control)),
            "Name or GitHub must contain at most 128 characters without line breaks."
        );
        let mut form = Form::new()
            .text("text", self.text.to_owned())
            .text("kind", self.kind.wire());
        if let Some(id) = self.report_id {
            ensure!(
                Some(id.0) != self.install_id,
                "Feedback requires a distinct draft ID."
            );
            form = form.text("report_id", id.0.to_string());
        }
        if let Some(id) = self.install_id {
            form = form.text("install_id", id.to_string());
        }
        form = form.text("meta", meta);
        if let Some(name) = self.reporter_name.filter(|name| !name.is_empty()) {
            ensure!(
                self.install_id.is_some(),
                "A reporter name requires a feedback installation ID."
            );
            form = form.text("reporter_name", name.to_owned());
        }
        if let Some(title) = self.title {
            form = form.text("title", title.to_owned());
        }
        if let Some(bytes) = self.screenshot {
            ensure!(
                bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "Screenshot must be PNG."
            );
            form = form.part(
                "screenshot",
                Part::bytes(bytes.to_vec())
                    .file_name("screenshot.png")
                    .mime_str("image/png")?,
            );
        }
        if let Some(log) = self.log {
            form = form.text("log", log.to_owned());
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
        Ok(form)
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
        let form = self.encode(attachment_error.clone())?;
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
            let failure = AttemptFailure::Http {
                status,
                retry_after,
            };
            let bytes = body
                .with_context(|| format!("Feedback returned HTTP {status} with an unreadable body"))
                .map_err(|error| error.context(failure))?;
            let message = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| {
                    v.get("error")
                        .and_then(Value::as_str)
                        .map(|s| s.chars().take(512).collect::<String>())
                })
                .unwrap_or_else(|| match status.as_u16() {
                    413 => "Attachments exceed the server's size limit. Your draft is kept.".into(),
                    415 => {
                        "The server doesn't accept this attachment type. Your draft is kept.".into()
                    }
                    _ => "Feedback couldn't be sent. Your draft is kept.".into(),
                });
            return Err(anyhow::anyhow!("{message} (HTTP {})", status.as_u16()).context(failure));
        }
        let mut receipt = body
            .context("The server accepted your feedback, but its issue link could not be confirmed. Your draft is kept.")
            .and_then(|body| Receipt::parse(&body, target))
            .map_err(|error| error.context(AttemptFailure::Receipt))?;
        receipt.delivery_endpoint = Some(endpoint.to_owned());
        Ok(receipt)
    }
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
}
impl AttemptFailure {
    pub fn delivery_state(self) -> DeliveryState {
        match self {
            Self::Network(state) => state,
            Self::Receipt | Self::Cancelled => DeliveryState::Uncertain,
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
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct Receipt {
    pub issue_number: u64,
    pub issue_url: String,
    /// Set locally, never taken from the response.
    #[serde(skip)]
    pub delivery_endpoint: Option<String>,
}
impl Receipt {
    /// Validate the response body from HTTP 201 against the app's tracker.
    pub fn parse(body: &[u8], target: Target<'_>) -> Result<Self> {
        target.endpoint()?;
        let receipt: Self = serde_json::from_slice(body)
            .context("Couldn't confirm the created issue. Your draft is kept.")?;
        ensure!(
            receipt.issue_number > 0
                && receipt.issue_url
                    == format!(
                        "https://git.oklabs.uk/{}/issues/{}",
                        target.repository, receipt.issue_number
                    ),
            "Unexpected feedback issue link. Your draft is kept."
        );
        Ok(receipt)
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
