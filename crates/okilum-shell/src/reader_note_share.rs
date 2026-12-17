//! «Share note»: publish the current note through pomoi and copy its link
//! (#3997). The upload, its answer and its messages live in
//! `okilum_shell_platform::note_share`; this is the command.
use super::*;
use okilum_core::agent_source;
use okilum_shell_platform::note_share::{self, Outcome};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

gpui::actions!(reader_note_share, [ShareNote]);

pub(super) const SHARE_LABEL: &str = "Share note";

/// One share at a time: a second request while one runs is ignored.
static SHARING: AtomicBool = AtomicBool::new(false);

/// Clears [`SHARING`] however the share ends, also if its window closes.
struct SharingGuard;
impl Drop for SharingGuard {
    fn drop(&mut self) {
        SHARING.store(false, Ordering::SeqCst);
    }
}

impl Reader {
    /// The Markdown the user sees: the editor buffer while editing (unsaved
    /// text included), the saved note otherwise. Read only; never written.
    fn note_text_to_share(&self, path: &str, cx: &App) -> Result<String, String> {
        if let Some(editing) = self.pane.editing.as_ref() {
            if !editing.is_markdown() {
                return Err("Only Markdown notes can be shared.".into());
            }
            return Ok(editing.input().read(cx).value().to_string());
        }
        if self.pane.file_preview.is_some() {
            return Err("Only Markdown notes can be shared.".into());
        }
        let read = agent_source::read_source(&self.vault, path)
            .map_err(|error| format!("Couldn’t read the note to share it: {error}"))?;
        read.text
            .ok_or_else(|| "Only UTF-8 Markdown notes can be shared.".into())
    }

    pub(super) fn share_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.selected_file().to_owned();
        if path.is_empty() {
            return;
        }
        if self.pane.outside_link || self.single_file {
            reader_toast::error("Share note is only available for vault notes.", window, cx);
            return;
        }
        let markdown = match self.note_text_to_share(&path, cx) {
            Ok(markdown) => markdown,
            Err(message) => {
                reader_toast::error(message, window, cx);
                return;
            }
        };
        if SHARING.swap(true, Ordering::SeqCst) {
            reader_toast::transient("The note is already being shared…", window, cx);
            return;
        }
        let guard = SharingGuard;
        let name = note_share::upload_name(&path);
        cx.spawn_in(window, async move |this, cx| {
            let guard = guard;
            // No token (none saved, or the credential store unreadable): stop
            // before any connection.
            let token = note_upload::token(cx).await;
            let result = match token {
                None => Err(note_upload::UploadError::NoToken),
                Some(token) => {
                    let _ = this.update_in(cx, |_, window, cx| {
                        reader_toast::transient("Sharing the note…", window, cx);
                    });
                    cx.background_executor()
                        .spawn(async move {
                            note_share::share(
                                &note_share::Endpoint::pomoi(),
                                &name,
                                &markdown,
                                &token,
                            )
                        })
                        .await
                }
            };
            // Counts only: never the link, the path or the token.
            match &result {
                Ok(_) => diagnostic_println!("Share: note shared"),
                Err(error) => diagnostic_error!("Share: failed ({})", error_kind(error)),
            }
            drop(guard);
            let _ = this.update_in(cx, |_, window, cx| match note_share::finish(result, cx) {
                Outcome::Copied { notice, .. } => {
                    let _ = reader_toast::push(
                        gpui_component::notification::Notification::new().message(notice),
                        Some(Duration::from_secs(10)),
                        window,
                        cx,
                    );
                }
                Outcome::Failed { message } => reader_toast::error(message, window, cx),
            });
        })
        .detach();
    }
}

fn error_kind(error: &note_upload::UploadError) -> &'static str {
    use note_upload::UploadError::*;
    match error {
        NoToken => "no token",
        Unauthorized => "unauthorized",
        TooLarge => "too large",
        Read(_) => "read",
        Status(_) => "status",
        Network(_) => "network",
        Response => "response",
    }
}
