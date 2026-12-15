//! Spellcheck configuration (#3919, slice #3926): which third-party service
//! checks spelling, and whether mistakes are shown and corrections offered,
//! separately in Read and in Edit mode.
//!
//! Checking is opt-in: with `enabled` off (the default) Okilum sends no note
//! text anywhere, whatever the per-mode switches say.
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub mod languagetool;
pub mod marks;
pub mod rendered;

/// LanguageTool's public check endpoint (`/v2/check` form API).
pub const LANGUAGETOOL_ENDPOINT: &str = "https://api.languagetool.org/v2/check";
/// Let the service detect the language of each text.
pub const AUTO_LANGUAGE: &str = "auto";

/// The service that checks spelling. LanguageTool is the first; the stored
/// key leaves room for others.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    LanguageTool,
}

impl Provider {
    pub fn label(self) -> &'static str {
        match self {
            Self::LanguageTool => "LanguageTool",
        }
    }
}

/// What spellcheck does in one mode. Each switch is independent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModeOptions {
    /// Underline mistakes the service reports.
    pub show: bool,
    /// Offer the service's replacements for a mistake.
    pub correct: bool,
}

impl Default for ModeOptions {
    /// A mode stored without a field shows mistakes and offers nothing.
    fn default() -> Self {
        Self {
            show: true,
            correct: false,
        }
    }
}

/// Which note mode a switch belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Read,
    Edit,
}

/// One of the two per-mode switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Show,
    Correct,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Send note text to the service. Off by default.
    pub enabled: bool,
    pub provider: Provider,
    /// The service's check URL; see [`validate_endpoint`].
    pub endpoint: String,
    /// `auto` or a language code such as `en-US`; see [`validate_language`].
    pub language: String,
    pub read: ModeOptions,
    pub edit: ModeOptions,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: Provider::LanguageTool,
            endpoint: LANGUAGETOOL_ENDPOINT.into(),
            language: AUTO_LANGUAGE.into(),
            // Read stays a reading view: highlights only until asked.
            read: ModeOptions {
                show: true,
                correct: false,
            },
            edit: ModeOptions {
                show: true,
                correct: true,
            },
        }
    }
}

impl Settings {
    /// Replace stored values that no longer validate with defaults, field by
    /// field, so a hand-edited or newer state never blocks the rest.
    pub fn normalized(self) -> Self {
        let defaults = Self::default();
        Self {
            endpoint: validate_endpoint(&self.endpoint).unwrap_or(defaults.endpoint),
            language: validate_language(&self.language).unwrap_or(defaults.language),
            ..self
        }
    }

    pub fn mode(&self, mode: Mode) -> ModeOptions {
        match mode {
            Mode::Read => self.read,
            Mode::Edit => self.edit,
        }
    }

    pub fn switch(&self, mode: Mode, action: Action) -> bool {
        let options = self.mode(mode);
        match action {
            Action::Show => options.show,
            Action::Correct => options.correct,
        }
    }

    /// Change exactly one per-mode switch.
    pub fn with_switch(mut self, mode: Mode, action: Action, value: bool) -> Self {
        let options = match mode {
            Mode::Read => &mut self.read,
            Mode::Edit => &mut self.edit,
        };
        match action {
            Action::Show => options.show = value,
            Action::Correct => options.correct = value,
        }
        self
    }

    /// Whether `mode` may contact the service for `action`: needs the
    /// service switch and that mode's switch.
    pub fn active(&self, mode: Mode, action: Action) -> bool {
        self.enabled && self.switch(mode, action)
    }
}

/// Whether a note in `mode` is checked at all: the service switch plus at
/// least one of that mode's switches. Nothing is sent otherwise.
pub fn wants_check(settings: &Settings, mode: Mode) -> bool {
    settings.active(mode, Action::Show) || settings.active(mode, Action::Correct)
}

/// Quiet time after the last edit before a note is sent.
pub const DEBOUNCE: Duration = Duration::from_millis(800);

/// One note's checks: each new request cancels the one before it, so only
/// the latest text is ever sent or applied.
#[derive(Default)]
pub struct Scheduler {
    current: Arc<AtomicU64>,
}

/// A started check. [`Ticket::cancelled`] turns true once a newer check
/// starts or the scheduler cancels; it is cheap to call from any thread.
#[derive(Clone)]
pub struct Ticket {
    generation: u64,
    current: Arc<AtomicU64>,
}

impl Scheduler {
    /// Start a check and cancel the previous one.
    pub fn begin(&self) -> Ticket {
        let generation = self.current.fetch_add(1, Ordering::SeqCst) + 1;
        Ticket {
            generation,
            current: self.current.clone(),
        }
    }

    /// Cancel the running check, if any (the note closed, a switch went off).
    pub fn cancel(&self) {
        self.current.fetch_add(1, Ordering::SeqCst);
    }
}

impl Ticket {
    pub fn cancelled(&self) -> bool {
        self.current.load(Ordering::SeqCst) != self.generation
    }
}

/// Accept an `https` URL, or `http` only to a loopback host (a self-hosted
/// LanguageTool server). Returns the trimmed URL.
pub fn validate_endpoint(input: &str) -> Result<String, &'static str> {
    let text = input.trim();
    let url = url::Url::parse(text).map_err(|_| "Enter a full URL, like https://…/v2/check.")?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Leave credentials out of the URL.");
    }
    let loopback = match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => return Err("Enter a full URL, like https://…/v2/check."),
    };
    match url.scheme() {
        "https" => Ok(text.to_string()),
        "http" if loopback => Ok(text.to_string()),
        "http" => Err("Use https, or http only for a server on this computer."),
        _ => Err("Enter a full URL, like https://…/v2/check."),
    }
}

/// Accept `auto` or a language code (`en`, `en-US`, `de-DE-x-formal`).
pub fn validate_language(input: &str) -> Result<String, &'static str> {
    const ERROR: &str = "Enter auto or a language code like en-US.";
    let text = input.trim();
    if text.eq_ignore_ascii_case(AUTO_LANGUAGE) {
        return Ok(AUTO_LANGUAGE.into());
    }
    let mut parts = text.split('-');
    let primary = parts.next().unwrap_or_default();
    if !(2..=3).contains(&primary.len()) || !primary.chars().all(|c| c.is_ascii_alphabetic()) {
        return Err(ERROR);
    }
    for part in parts {
        if !(1..=8).contains(&part.len()) || !part.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(ERROR);
        }
    }
    Ok(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_off_and_point_at_languagetool() {
        let settings = Settings::default();
        assert!(!settings.enabled);
        assert_eq!(settings.provider, Provider::LanguageTool);
        assert_eq!(settings.endpoint, LANGUAGETOOL_ENDPOINT);
        assert_eq!(settings.language, AUTO_LANGUAGE);
        for mode in [Mode::Read, Mode::Edit] {
            for action in [Action::Show, Action::Correct] {
                assert!(!settings.active(mode, action), "{mode:?} {action:?}");
            }
        }
    }

    #[test]
    fn each_switch_changes_alone() {
        let base = Settings {
            enabled: true,
            ..Settings::default()
        };
        for mode in [Mode::Read, Mode::Edit] {
            for action in [Action::Show, Action::Correct] {
                let flipped = base
                    .clone()
                    .with_switch(mode, action, !base.switch(mode, action));
                for other_mode in [Mode::Read, Mode::Edit] {
                    for other_action in [Action::Show, Action::Correct] {
                        let same = (other_mode, other_action) == (mode, action);
                        assert_eq!(
                            flipped.switch(other_mode, other_action)
                                != base.switch(other_mode, other_action),
                            same,
                            "flip {mode:?} {action:?}, check {other_mode:?} {other_action:?}"
                        );
                    }
                }
                assert_eq!(flipped.active(mode, action), flipped.switch(mode, action));
            }
        }
    }

    #[test]
    fn checks_need_the_service_and_a_mode_switch() {
        let mut settings = Settings {
            enabled: true,
            ..Settings::default()
        };
        assert!(wants_check(&settings, Mode::Read));
        settings.read = ModeOptions {
            show: false,
            correct: false,
        };
        assert!(!wants_check(&settings, Mode::Read));
        assert!(wants_check(&settings, Mode::Edit));
        settings.read.correct = true;
        assert!(wants_check(&settings, Mode::Read));
        settings.enabled = false;
        assert!(!wants_check(&settings, Mode::Read));
        assert!(!wants_check(&settings, Mode::Edit));
    }

    #[test]
    fn a_newer_check_cancels_the_older() {
        let scheduler = Scheduler::default();
        let first = scheduler.begin();
        assert!(!first.cancelled());
        let second = scheduler.begin();
        assert!(first.cancelled());
        assert!(!second.cancelled());
        scheduler.cancel();
        assert!(second.cancelled());
        assert!(!scheduler.begin().cancelled());
    }

    #[test]
    fn endpoints_need_https_or_loopback_http() {
        for good in [
            LANGUAGETOOL_ENDPOINT,
            "https://lt.example.org/v2/check",
            "http://localhost:8081/v2/check",
            "http://127.0.0.1:8081/v2/check",
            "http://[::1]:8081/v2/check",
            "  https://api.languagetoolplus.com/v2/check  ",
        ] {
            assert_eq!(
                validate_endpoint(good),
                Ok(good.trim().to_string()),
                "{good}"
            );
        }
        for bad in [
            "",
            "api.languagetool.org/v2/check",
            "http://lt.example.org/v2/check",
            "ftp://localhost/v2/check",
            "https://user:secret@lt.example.org/v2/check",
            "file:///v2/check",
        ] {
            assert!(validate_endpoint(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn languages_are_auto_or_codes() {
        assert_eq!(validate_language(" AUTO ").as_deref(), Ok("auto"));
        for good in ["en", "en-US", "de-DE", "ru-RU", "de-DE-x-formal", "ast"] {
            assert_eq!(validate_language(good).as_deref(), Ok(good));
        }
        for bad in ["", "e", "english", "en_US", "en-", "en-US!", "12"] {
            assert!(validate_language(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn stored_values_fall_back_field_by_field() {
        let stored: Settings = serde_json::from_str(
            r#"{"enabled":true,"endpoint":"http://lt.example.org","language":"??",
                "read":{"show":false},"edit":{"correct":false},"future":1}"#,
        )
        .unwrap();
        let settings = stored.normalized();
        assert!(settings.enabled);
        assert_eq!(settings.endpoint, LANGUAGETOOL_ENDPOINT);
        assert_eq!(settings.language, AUTO_LANGUAGE);
        assert!(!settings.read.show);
        assert!(!settings.read.correct);
        assert!(settings.edit.show);
        assert!(!settings.edit.correct);
        let round: Settings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(round, settings);
    }
}
