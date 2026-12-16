//! LanguageTool checks from the app (#3919, slice #3927).
//!
//! The optional Premium username and API key live in the OS credential store
//! (one entry: username as the account, key as the secret), read only when
//! first needed, never at launch and never in the UI state file. When the
//! store refuses (no Secret Service, a locked keychain) the user can keep the
//! key in memory for this session only.
//!
//! A note is sent only while Settings → Spelling has the service on and a
//! highlight or correct switch on for the note's mode; each check waits for
//! [`spellcheck::DEBOUNCE`], replaces the one before it, and after a 429
//! nothing is sent until the server's wait is over.
use gpui::{App, AsyncApp, Global, Task};
use okilum_core::spellcheck::{
    self,
    languagetool::{self, CheckError, Checked, Credentials, Ignored},
    Mode, Scheduler, Settings, Ticket,
};
use std::ops::Range;
use std::time::{Duration, Instant};

/// Distinct from anything a browser saves for languagetool.org.
pub const CREDENTIAL_KEY: &str = "https://languagetool.org/okilum-premium-key";
/// Wait after a 429 that names no `Retry-After`.
const RATE_LIMIT_PAUSE: Duration = Duration::from_secs(60);
/// The text of Settings → Spelling → Test server: one misspelling, plus
/// inline code and a URL that must arrive as markup.
pub const SAMPLE: &str =
    "Okilum checks this sentense; `cargo biuld` and https://example.org/teh stay out.";

/// The Premium credentials as Okilum knows them this session.
#[derive(Clone, Default)]
pub enum KeyState {
    #[default]
    Unread,
    Reading,
    Known(Option<Credentials>),
}

#[derive(Default)]
struct Premium {
    state: KeyState,
    /// The known credentials are held in memory only (the store refused).
    session_only: bool,
    generation: u64,
    /// No request before this instant (after a 429).
    paused_until: Option<Instant>,
}
impl Global for Premium {}

pub fn key_state(cx: &App) -> KeyState {
    cx.try_global::<Premium>()
        .map(|premium| premium.state.clone())
        .unwrap_or_default()
}

/// Whether the known key is kept for this session only.
pub fn session_only(cx: &App) -> bool {
    cx.try_global::<Premium>().is_some_and(|premium| {
        premium.session_only && matches!(premium.state, KeyState::Known(Some(_)))
    })
}

fn set_key(credentials: Option<Credentials>, session_only: bool, cx: &mut App) {
    let premium = cx.default_global::<Premium>();
    premium.state = KeyState::Known(credentials);
    premium.session_only = session_only;
    premium.generation += 1;
    cx.refresh_windows();
}

/// Start reading the saved key if nobody has yet.
pub fn ensure_key(cx: &mut App) {
    if !matches!(key_state(cx), KeyState::Unread) {
        return;
    }
    let premium = cx.default_global::<Premium>();
    premium.state = KeyState::Reading;
    let started = premium.generation;
    let read = cx.read_credentials(CREDENTIAL_KEY);
    cx.spawn(async move |cx| {
        let credentials = match read.await {
            Ok(saved) => saved.and_then(|(username, key)| Credentials::from_saved(&username, key)),
            Err(error) => {
                diagnostic_error!("Spelling: credential store not readable ({error:#})");
                None
            }
        };
        cx.update(|cx| {
            // A key saved or removed while this read ran is newer.
            if cx.default_global::<Premium>().generation == started {
                set_key(credentials, false, cx);
            }
        });
    })
    .detach();
}

/// Save the key in the credential store; on success it is used at once.
pub fn save_key(credentials: Credentials, cx: &mut App) -> Task<anyhow::Result<()>> {
    let write = cx.write_credentials(
        CREDENTIAL_KEY,
        &credentials.username,
        credentials.api_key.as_bytes(),
    );
    cx.spawn(async move |cx| {
        write.await?;
        cx.update(|cx| set_key(Some(credentials), false, cx));
        Ok(())
    })
}

/// Use the key in memory until Okilum quits, without saving it.
pub fn use_for_session(credentials: Credentials, cx: &mut App) {
    set_key(Some(credentials), true, cx);
}

/// Forget the key: in memory at once, and from the credential store unless
/// it was never saved there.
pub fn remove_key(cx: &mut App) -> Task<anyhow::Result<()>> {
    let saved = !session_only(cx);
    set_key(None, false, cx);
    if saved {
        cx.delete_credentials(CREDENTIAL_KEY)
    } else {
        Task::ready(Ok(()))
    }
}

/// The credentials for a request, read from the store if needed.
async fn credentials(cx: &AsyncApp) -> Option<Credentials> {
    cx.update(ensure_key);
    loop {
        match cx.update(|cx| key_state(cx)) {
            KeyState::Known(credentials) => return credentials,
            KeyState::Unread => return None,
            KeyState::Reading => {
                cx.background_executor()
                    .timer(Duration::from_millis(20))
                    .await
            }
        }
    }
}

/// The checks of one note view. A new request replaces the pending one;
/// dropping the returned task also cancels it.
#[derive(Default)]
pub struct NoteChecks {
    scheduler: Scheduler,
}

pub type CheckTask = Task<Result<Option<Checked>, CheckError>>;

impl NoteChecks {
    /// Check `text` of a note in `mode` after the debounce. `None`, with any
    /// pending check cancelled, when the settings send nothing for `mode`.
    /// The task yields `Ok(None)` when a newer request replaced it.
    pub fn request(&self, mode: Mode, text: String, cx: &mut App) -> Option<CheckTask> {
        let settings = crate::reader_ui_state::spellcheck(cx);
        self.request_with(settings, mode, text, cx)
    }

    fn request_with(
        &self,
        settings: Settings,
        mode: Mode,
        text: String,
        cx: &mut App,
    ) -> Option<CheckTask> {
        if !spellcheck::wants_check(&settings, mode) {
            self.scheduler.cancel();
            return None;
        }
        Some(run(
            settings,
            text,
            None,
            self.scheduler.begin(),
            spellcheck::DEBOUNCE,
            true,
            cx,
        ))
    }

    /// Check the paragraphs of `text` in `range` now: the caller has already
    /// waited for typing to pause (Edit mode, #3929). Replaces the pending
    /// check like [`Self::request`]; `None` when the settings send nothing.
    pub fn check_range(
        &self,
        mode: Mode,
        text: String,
        range: Range<usize>,
        cx: &mut App,
    ) -> Option<CheckTask> {
        let settings = crate::reader_ui_state::spellcheck(cx);
        if !spellcheck::wants_check(&settings, mode) {
            self.scheduler.cancel();
            return None;
        }
        Some(run(
            settings,
            text,
            Some(range),
            self.scheduler.begin(),
            Duration::ZERO,
            true,
            cx,
        ))
    }

    pub fn cancel(&self) {
        self.scheduler.cancel();
    }
}

/// Settings → Spelling → Test server: check [`SAMPLE`] now. `None` while the
/// service is off.
pub fn check_sample(cx: &mut App) -> Option<CheckTask> {
    let settings = crate::reader_ui_state::spellcheck(cx);
    if !settings.enabled {
        return None;
    }
    let ticket = Scheduler::default().begin();
    Some(run(
        settings,
        SAMPLE.into(),
        None,
        ticket,
        Duration::ZERO,
        // The sample shows what the server finds, whatever was ignored.
        false,
        cx,
    ))
}

/// What the user ignored this session (#3947). Kept in memory only: it is
/// never written to disk and never sent to LanguageTool.
#[derive(Default)]
struct SessionIgnored(Ignored);
impl Global for SessionIgnored {}

/// The matches ignored so far this session.
pub fn ignored(cx: &App) -> Ignored {
    cx.try_global::<SessionIgnored>()
        .map(|ignored| ignored.0.clone())
        .unwrap_or_default()
}

/// Ignore `rule_id` on `word` until Okilum quits, in every note and mode.
/// Checks that finish from now on leave it out; the caller drops the marks
/// already shown.
pub fn ignore(rule_id: &str, word: &str, cx: &mut App) {
    cx.default_global::<SessionIgnored>()
        .0
        .insert(rule_id, word);
}

/// Bumped whenever Settings → Spelling changes, so open notes can follow a
/// switch without polling the settings.
#[derive(Default)]
pub struct SettingsRevision(pub u64);
impl Global for SettingsRevision {}

pub(crate) fn settings_changed(cx: &mut App) {
    cx.default_global::<SettingsRevision>().0 += 1;
}

fn run(
    settings: Settings,
    text: String,
    range: Option<Range<usize>>,
    ticket: Ticket,
    debounce: Duration,
    skip_ignored: bool,
    cx: &mut App,
) -> CheckTask {
    cx.spawn(async move |cx| {
        let executor = cx.background_executor().clone();
        if !debounce.is_zero() {
            executor.timer(debounce).await;
        }
        loop {
            if ticket.cancelled() {
                return Ok(None);
            }
            let paused = cx.update(|cx| cx.default_global::<Premium>().paused_until);
            match paused.map(|until| until.saturating_duration_since(Instant::now())) {
                Some(wait) if !wait.is_zero() => {
                    executor.timer(wait.min(Duration::from_millis(500))).await
                }
                _ => break,
            }
        }
        let credentials = credentials(cx).await;
        let checking = ticket.clone();
        let result = executor
            .spawn(async move {
                let request = languagetool::Request {
                    endpoint: &settings.endpoint,
                    language: &settings.language,
                    credentials: credentials.as_ref(),
                    timeout: languagetool::TIMEOUT,
                };
                let range = range.unwrap_or(0..text.len());
                languagetool::check_within(&request, &text, range, &|| checking.cancelled())
                    .map(|found| found.map(|found| (found, text)))
            })
            .await;
        // Read what was ignored once the answer is in, so an Ignore made
        // while the request ran still applies.
        let result = result.map(|found| {
            found.map(|(mut found, text)| {
                if skip_ignored {
                    cx.update(|cx| ignored(cx)).retain(&mut found, &text);
                }
                found
            })
        });
        if let Err(CheckError::RateLimited(wait)) = &result {
            let until = Instant::now() + wait.unwrap_or(RATE_LIMIT_PAUSE);
            cx.update(|cx| cx.default_global::<Premium>().paused_until = Some(until));
        }
        if ticket.cancelled() {
            return Ok(None);
        }
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn nothing_is_scheduled_unless_settings_ask(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let checks = NoteChecks::default();
            // Defaults: the service is off.
            assert!(checks.request(Mode::Edit, "Text".into(), cx).is_none());
            let mut settings = Settings {
                enabled: true,
                ..Settings::default()
            };
            settings.read.show = false;
            settings.read.correct = false;
            assert!(checks
                .request_with(settings.clone(), Mode::Read, "Text".into(), cx)
                .is_none());
            assert!(check_sample(cx).is_none());
        });
    }

    #[gpui::test]
    fn a_newer_request_or_switch_off_cancels_the_pending_check(cx: &mut gpui::TestAppContext) {
        let settings = Settings {
            enabled: true,
            // Nothing listens here; a request that reached the network
            // would fail instead of yielding Ok(None).
            endpoint: "http://127.0.0.1:9/v2/check".into(),
            ..Settings::default()
        };
        let checks = NoteChecks::default();
        let results = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        cx.update(|cx| {
            for text in ["One", "Two"] {
                let task = checks
                    .request_with(settings.clone(), Mode::Edit, text.into(), cx)
                    .unwrap();
                let results = results.clone();
                cx.spawn(async move |_| {
                    let result = task.await;
                    results.borrow_mut().push(result);
                })
                .detach();
            }
            let mut off = settings.clone();
            off.edit.show = false;
            off.edit.correct = false;
            assert!(checks
                .request_with(off, Mode::Edit, "Three".into(), cx)
                .is_none());
        });
        cx.executor().advance_clock(spellcheck::DEBOUNCE * 2);
        cx.run_until_parked();
        assert_eq!(*results.borrow(), [Ok(None), Ok(None)]);
    }

    #[gpui::test]
    fn a_session_key_is_used_and_never_deleted_from_the_store(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let credentials = Credentials::new("me@example.org", "k3y").unwrap();
            use_for_session(credentials.clone(), cx);
            assert!(session_only(cx));
            assert!(matches!(key_state(cx), KeyState::Known(Some(c)) if c == credentials));
            let removed = remove_key(cx);
            assert!(!session_only(cx));
            assert!(matches!(key_state(cx), KeyState::Known(None)));
            drop(removed);
        });
    }

    #[gpui::test]
    fn ignoring_is_kept_for_the_session_and_filters_a_check(cx: &mut gpui::TestAppContext) {
        use okilum_core::spellcheck::languagetool::Match;
        cx.update(|cx| {
            assert!(ignored(cx).is_empty());
            ignore("MORFOLOGIK_RULE_EN_US", "teh", cx);
            let text = "teh end";
            let mut found = Checked {
                matches: vec![Match {
                    range: 0..3,
                    message: "Possible spelling mistake found.".into(),
                    short_message: String::new(),
                    replacements: vec!["the".into()],
                    rule_id: "MORFOLOGIK_RULE_EN_US".into(),
                    issue_type: "misspelling".into(),
                    category: "Possible Typo".into(),
                }],
                ..Checked::default()
            };
            assert!(ignored(cx).retain(&mut found, text));
            assert!(found.matches.is_empty());
        });
    }
}
