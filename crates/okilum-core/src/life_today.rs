//! Read-only projection of the Grove daily plan.
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use chrono_tz::Asia::Jerusalem;
use serde::Deserialize;

use crate::dashboard_feed::{self, parse_date, validate_note};

const NAME: &str = "life-today.json";
pub const PATH: &str = "@views/out/life-today.json";
pub const MAX_ITEMS: usize = 8;

pub type Outcome = dashboard_feed::Outcome<Plan>;

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct Plan {
    generated_at: String,
    #[serde(deserialize_with = "deserialize_date")]
    pub date: NaiveDate,
    #[serde(rename = "final")]
    pub finalized: bool,
    pub note_path: Option<String>,
    pub items: Vec<Item>,
    week: Option<PeriodLink>,
    month: Option<PeriodLink>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub time: Option<String>,
    pub title: String,
    pub done: bool,
    pub source: Option<Source>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(untagged, deny_unknown_fields)]
pub enum Source {
    Note {
        path: String,
    },
    Web {
        #[serde(deserialize_with = "deserialize_https_url")]
        url: String,
    },
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct PeriodLink {
    period: String,
    path: String,
}

pub fn load(root: &Path) -> Outcome {
    dashboard_feed::load(root, NAME, parse)
}

pub fn changed(changes: &crate::Changes) -> bool {
    dashboard_feed::changed(changes, PATH)
}

pub fn until_next_day(now: DateTime<Utc>) -> Duration {
    now.with_timezone(&Jerusalem)
        .date_naive()
        .succ_opt()
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .and_then(|midnight| midnight.and_local_timezone(Jerusalem).earliest())
        .and_then(|midnight| (midnight.to_utc() - now).to_std().ok())
        .unwrap_or(Duration::from_secs(60))
}

fn parse(bytes: &[u8]) -> Outcome {
    dashboard_feed::parse_v1(bytes, |value| {
        let plan: Plan = serde_json::from_value(value).map_err(|error| error.to_string())?;
        plan.validate()?;
        Ok(plan)
    })
}

fn deserialize_date<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<NaiveDate, D::Error> {
    let date = String::deserialize(deserializer)?;
    parse_date(&date).ok_or_else(|| serde::de::Error::custom("invalid plan date"))
}

fn deserialize_https_url<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    let url = String::deserialize(deserializer)?;
    let invalid = || serde::de::Error::custom("invalid HTTPS source URL");
    if url.chars().any(char::is_control) {
        return Err(invalid());
    }
    url::Url::parse(&url)
        .ok()
        .filter(|url| url.scheme() == "https" && url.has_host())
        .map(Into::into)
        .ok_or_else(invalid)
}

impl Plan {
    pub fn is_today(&self, now: DateTime<Utc>) -> bool {
        self.date == now.with_timezone(&Jerusalem).date_naive()
    }

    fn validate(&self) -> Result<(), &'static str> {
        if !DateTime::parse_from_rfc3339(&self.generated_at)
            .is_ok_and(|at| at.offset().local_minus_utc() == 0)
        {
            return Err("invalid UTC generation time");
        }
        match &self.note_path {
            Some(path) => validate_note(path)?,
            None if !self.items.is_empty() => return Err("items have no daily note"),
            None => {}
        }
        for link in self.week.iter().chain(&self.month) {
            validate_note(&link.path)?;
            if link.period.trim().is_empty() {
                return Err("missing period");
            }
        }
        let mut ids = HashSet::new();
        for item in &self.items {
            if item.id.trim().is_empty() || !ids.insert(&item.id) {
                return Err("missing or repeated item id");
            }
            if item.title.trim().is_empty() {
                return Err("missing item title");
            }
            if item.time.as_deref().is_some_and(|time| {
                !NaiveTime::parse_from_str(time, "%H:%M")
                    .is_ok_and(|parsed| parsed.format("%H:%M").to_string() == time)
            }) {
                return Err("invalid item time");
            }
            if let Some(Source::Note { path }) = &item.source {
                validate_note(path)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const FIXTURE: &[u8] =
        include_bytes!("../../../tests/fixtures/verify-life-today/@views/out/life-today.json");

    fn fixture() -> Value {
        serde_json::from_slice(FIXTURE).unwrap()
    }

    fn parse_value(value: &Value) -> Outcome {
        parse(&serde_json::to_vec(value).unwrap())
    }

    #[test]
    fn reads_v1_and_distinguishes_empty_missing_and_invalid_inputs() {
        let Outcome::Ready(plan) = parse(FIXTURE) else {
            panic!("v1 plan did not load");
        };
        assert_eq!(plan.items.len(), 10);
        assert_eq!(plan.items[0].time.as_deref(), Some("09:30"));
        assert!(plan.items[0].done);
        assert!(!plan.items[1].done);
        assert!(plan.items[2].time.is_none());

        let mut value = fixture();
        value["note_path"] = Value::Null;
        assert!(matches!(parse_value(&value), Outcome::Invalid(_)));
        value["items"] = json!([]);
        assert!(matches!(parse_value(&value), Outcome::Ready(plan) if plan.items.is_empty()));

        let root = tempfile::tempdir().unwrap();
        assert_eq!(load(root.path()), Outcome::Missing);
        assert!(matches!(parse(b"{ malformed"), Outcome::Invalid(_)));
        assert!(matches!(parse(b"{}"), Outcome::Invalid(_)));
        assert_eq!(
            parse(br#"{"version":2,"items":false}"#),
            Outcome::Unsupported(2)
        );
    }

    #[test]
    fn validates_every_note_target_including_hidden_items() {
        for path in [
            "../Daily.md",
            "/Daily.md",
            "C:\\Daily.md",
            "plan/../Daily.md",
            "plan/Bad\nName.md",
            ".okilum/Daily.md",
            "plan/Daily.json",
        ] {
            for target in [
                "/note_path",
                "/items/9/source/path",
                "/week/path",
                "/month/path",
            ] {
                let mut value = fixture();
                value["items"][9]["source"] = json!({"path":"plan/Daily.md"});
                value["week"] = json!({"period":"2031-W07","path":"plan/Week.md"});
                value["month"] = json!({"period":"2031-02","path":"plan/Month.md"});
                *value.pointer_mut(target).unwrap() = json!(path);
                assert!(
                    matches!(parse_value(&value), Outcome::Invalid(_)),
                    "{target}: {path}"
                );
            }
        }
    }

    #[test]
    fn source_must_be_one_https_url_or_one_note_path() {
        let mut value = fixture();
        value["items"][0]["source"] = json!({"url":"https://192.0.2.1/reference"});
        assert!(matches!(parse_value(&value), Outcome::Ready(_)));
        for source in [
            json!({"url":"http://192.0.2.1/reference"}),
            json!({"url":"https://"}),
            json!({"url":"https://192.0.2.1","path":"plan/Daily.md"}),
        ] {
            value["items"][0]["source"] = source;
            assert!(matches!(parse_value(&value), Outcome::Invalid(_)));
        }
    }

    #[test]
    fn rejects_invalid_dates_timestamps_and_times() {
        for (target, bad) in [
            ("/date", "2031-2-13"),
            ("/date", "2031-02-29"),
            ("/generated_at", "2031-02-13T00:15:00+02:00"),
            ("/items/0/time", "9:30"),
            ("/items/0/time", " 9:30"),
            ("/items/0/time", "09:30:00"),
            ("/items/0/time", "24:01"),
        ] {
            let mut value = fixture();
            *value.pointer_mut(target).unwrap() = json!(bad);
            assert!(
                matches!(parse_value(&value), Outcome::Invalid(_)),
                "{target}: {bad}"
            );
        }
    }

    #[test]
    fn uses_the_jerusalem_date_on_each_side_of_midnight() {
        let Outcome::Ready(plan) = parse(FIXTURE) else {
            panic!("v1 plan did not load");
        };
        for (at, current) in [
            ("2031-02-12T21:59:59Z", false),
            ("2031-02-12T22:00:00Z", true),
            ("2031-02-13T21:59:59Z", true),
            ("2031-02-13T22:00:00Z", false),
        ] {
            assert_eq!(plan.is_today(at.parse().unwrap()), current, "{at}");
        }
        assert_eq!(
            until_next_day("2031-07-01T20:59:59Z".parse().unwrap()),
            Duration::from_secs(1),
        );
    }
}
