//! «Share note»: publish the current Markdown and a readable page through pomoi.
//!
//! Sharing runs only when the user picks the command. It sends the note's
//! Markdown exactly as shown (the editor buffer while editing, the saved file
//! otherwise) as one multipart file, with the token saved for pasted-file
//! uploads (Settings → Editor, OS credential store). Nothing in the vault is
//! written: the note keeps its text, no file is created, renamed or touched.
//!
//! A shared note is for other people, so unlike pasted files it is uploaded
//! public (no `private` header) and expires after [`SHARE_EXPIRE`]: anyone
//! with the link can read it until then. The confirmation says so.
use crate::note_upload::UploadError;
use std::time::Duration;

/// pomoi's upload endpoint; the same origin the pasted-file upload uses.
pub const POMOI_ENDPOINT: &str = "https://pomoi.co/";
const PAGE_ENDPOINT: &str = "https://html.me.uk/";
/// How long a shared note stays readable (pomoi's `expire` header).
pub const SHARE_EXPIRE: &str = "30d";
/// The wording of [`SHARE_EXPIRE`] in messages.
const SHARE_EXPIRE_TEXT: &str = "30 days";
const SHARE_TIMEOUT: Duration = Duration::from_secs(60);
/// A note this large is almost certainly not what the user meant to share.
pub const MAX_NOTE_BYTES: usize = 16 * 1024 * 1024;
const MAX_PAGE_BYTES: usize = 256 * 1024 * 1024;

/// Where a share goes. Production uses [`Endpoint::pomoi`]; tests point it at
/// a loopback server.
#[derive(Clone, Debug)]
pub struct Endpoint {
    /// The upload URL, ending in `/`.
    pub upload: String,
    /// The HTML origin, ending in `/`.
    pub page: String,
    pub timeout: Duration,
}

impl Endpoint {
    pub fn pomoi() -> Self {
        Self {
            upload: POMOI_ENDPOINT.into(),
            page: PAGE_ENDPOINT.into(),
            timeout: SHARE_TIMEOUT,
        }
    }

    /// File URLs this endpoint hands out (`<origin>/f/<id>/<name>`).
    fn files_prefix(&self) -> String {
        format!("{}f/", self.upload)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shared {
    /// The confirmed page URL or the original Markdown share link.
    pub link: String,
    page_failure: Option<PageFailure>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageFailure {
    NotPublished,
    Unconfirmed,
}

/// The file name pomoi stores and shows: the note's own name, with `.md`.
pub fn upload_name(note_path: &str) -> String {
    let name = note_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim();
    let name = if name.is_empty() { "Note.md" } else { name };
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".md") || lower.ends_with(".markdown") {
        name.to_owned()
    } else {
        format!("{name}.md")
    }
}

/// Publish `markdown` as `name`. Blocking; call it off the UI thread. An
/// empty token fails before any connection is made.
pub fn share(
    endpoint: &Endpoint,
    name: &str,
    markdown: &str,
    token: &str,
) -> Result<Shared, UploadError> {
    if token.is_empty() {
        return Err(UploadError::NoToken);
    }
    if markdown.len() > MAX_NOTE_BYTES {
        return Err(UploadError::TooLarge);
    }
    let part = reqwest::blocking::multipart::Part::bytes(markdown.as_bytes().to_vec())
        .file_name(name.to_owned())
        .mime_str("text/markdown; charset=utf-8")
        .map_err(|_| UploadError::Response)?;
    let form = reqwest::blocking::multipart::Form::new().part("file", part);
    let client = okilum_http::client(
        &endpoint.upload,
        crate::hooks::release_version(),
        endpoint.timeout,
    )
    .map_err(|error| UploadError::Network(okilum_http::reason(&error)))?;
    let response = client
        .post(&endpoint.upload)
        .bearer_auth(token)
        // Public on purpose (a share is for other people), and never the
        // permanent `never`: the link stops working after SHARE_EXPIRE.
        .header("expire", SHARE_EXPIRE)
        .multipart(form)
        .send()
        .map_err(|error| UploadError::Network(okilum_http::reason(&anyhow::Error::from(error))))?;
    let status = response.status().as_u16();
    if !response.status().is_success() {
        return Err(match status {
            401 | 403 => UploadError::Unauthorized,
            413 => UploadError::TooLarge,
            status => UploadError::Status(status),
        });
    }
    let body = response.bytes().map_err(|_| UploadError::Response)?;
    let body: serde_json::Value =
        serde_json::from_slice(&body).map_err(|_| UploadError::Response)?;
    let (file_url, file_link) = parse(endpoint, &body)?;
    let (link, page_failure) = match publish_page(endpoint, name, markdown, file_url, token) {
        Ok(page) => (page, None),
        Err(failure) => (file_link.to_owned(), Some(failure)),
    };
    Ok(Shared { page_failure, link })
}

/// The upload answer: `{"url": "<origin>/f/<id>/<name>", "short": "https://…",
/// …}`. The file URL must be one of this endpoint's files; the short link is
/// used when it is a plain `https://` URL.
fn parse<'a>(
    endpoint: &Endpoint,
    body: &'a serde_json::Value,
) -> Result<(&'a str, &'a str), UploadError> {
    let prefix = endpoint.files_prefix();
    let clean = |url: &&str| !url.is_empty() && !url.contains(char::is_whitespace);
    let url = body
        .get("url")
        .and_then(serde_json::Value::as_str)
        .filter(clean)
        .filter(|url| url.starts_with(&prefix) && url.len() > prefix.len())
        .ok_or(UploadError::Response)?;
    let short = body
        .get("short")
        .and_then(serde_json::Value::as_str)
        .filter(clean)
        .filter(|short| short.starts_with("https://") && short.len() > "https://".len());
    Ok((url, short.unwrap_or(url)))
}

fn publish_page(
    endpoint: &Endpoint,
    name: &str,
    markdown: &str,
    file_url: &str,
    token: &str,
) -> Result<String, PageFailure> {
    use PageFailure::{NotPublished, Unconfirmed};
    let title = name.rsplit_once('.').map_or(name, |(title, _)| title);
    let page = okilum_core::html_profile::render_shared_note(markdown, title, file_url)
        .map_err(|_| NotPublished)?;
    if page.len() > MAX_PAGE_BYTES {
        return Err(NotPublished);
    }

    // The server replaces an existing page at the same path. Use 128 random
    // bits in a fresh topic and a fixed filename with no note or vault name.
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| NotPublished)?;
    let topic = format!("{:032x}", u128::from_be_bytes(random));
    let url = format!("{}t/{topic}/note.html", endpoint.page);
    let client = okilum_http::client(&url, crate::hooks::release_version(), endpoint.timeout)
        .map_err(|_| NotPublished)?;
    let response = client
        .put(&url)
        .bearer_auth(token)
        .header("expire", SHARE_EXPIRE)
        .header("chat", "off")
        .header("content-type", "text/html; charset=utf-8")
        .body(page)
        .send()
        .map_err(|error| {
            if error.is_connect() || error.is_builder() {
                NotPublished
            } else {
                Unconfirmed
            }
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(match status.as_u16() {
            // A gateway can give up after the server accepted the page.
            408 | 502 | 504 | 520..=524 => Unconfirmed,
            400..=599 => NotPublished,
            _ => Unconfirmed,
        });
    }
    let body = response.bytes().map_err(|_| Unconfirmed)?;
    let reply: serde_json::Value = serde_json::from_slice(&body).map_err(|_| Unconfirmed)?;
    // Keep the random topic in the copied URL and verify that it is the page
    // the server accepted at this origin.
    if reply["url"].as_str() == Some(url.as_str()) && reply["private"].as_bool() == Some(false) {
        Ok(url)
    } else {
        Err(Unconfirmed)
    }
}

/// What the UI does with a finished share: copy and confirm, or report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Copied { link: String, notice: String },
    Failed { message: String },
}

pub fn outcome(result: Result<Shared, UploadError>) -> Outcome {
    match result {
        Ok(Shared { link, page_failure }) => Outcome::Copied {
            notice: format!(
                "{}{link} (anyone with the link can read it for {SHARE_EXPIRE_TEXT})",
                match page_failure {
                    Some(PageFailure::NotPublished) =>
                        "Couldn’t publish the readable page. Markdown link copied: ",
                    Some(PageFailure::Unconfirmed) =>
                        "Couldn’t confirm the readable page. Markdown link copied: ",
                    None => "Share link copied: ",
                }
            ),
            link,
        },
        Err(error) => Outcome::Failed {
            message: error_text(&error),
        },
    }
}

/// The error text for a share; never the token, the note path or its text.
pub fn error_text(error: &UploadError) -> String {
    let provider = "pomoi.co";
    let detail = match error {
        UploadError::NoToken => {
            return format!(
                "Sharing needs a {provider} token. Add one in Settings → Files and images → {provider} token."
            )
        }
        UploadError::TooLarge => "The note is larger than can be shared.".to_owned(),
        other => other.user_text(provider),
    };
    format!("Couldn’t share the note. {detail} Nothing was changed.")
}

/// Finish a share in the app: on success put the link on the clipboard. The
/// returned outcome carries the message the caller shows.
pub fn finish(result: Result<Shared, UploadError>, cx: &mut gpui::App) -> Outcome {
    let outcome = outcome(result);
    if let Outcome::Copied { link, .. } = &outcome {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.clone()));
    }
    outcome
}

#[cfg(test)]
#[path = "note_share_tests.rs"]
mod tests;
