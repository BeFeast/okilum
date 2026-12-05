//! Read-only projection of the Gardener's AI news rollup.
use std::path::Path;

use serde::Deserialize;

use crate::dashboard_feed::{self, parse_date, validate_note};

const NAME: &str = "ai-news.json";
pub const PATH: &str = "@views/out/ai-news.json";
const MAX_HIGHLIGHTS: usize = 5;

pub type Outcome = dashboard_feed::Outcome<News>;

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct News {
    pub issue: Option<Issue>,
    pub highlights: Vec<Highlight>,
    pub weekly: Option<Weekly>,
    pub previous: Vec<Previous>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct Issue {
    pub date: String,
    pub path: String,
    #[serde(rename = "final")]
    pub finalized: bool,
    pub counts: Counts,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct Counts {
    pub items: u64,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct Highlight {
    pub title: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct Weekly {
    pub period: String,
    pub path: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
pub struct Previous {
    pub date: String,
    pub path: String,
}

pub fn load(root: &Path) -> Outcome {
    dashboard_feed::load(root, NAME, parse)
}

pub fn changed(changes: &crate::Changes) -> bool {
    dashboard_feed::changed(changes, PATH)
}

fn parse(bytes: &[u8]) -> Outcome {
    dashboard_feed::parse_v1(bytes, |value| {
        if value.get("issue").is_none() {
            return Err("missing field `issue`".into());
        }
        let mut news: News = serde_json::from_value(value).map_err(|error| error.to_string())?;
        news.validate()?;
        news.highlights.truncate(MAX_HIGHLIGHTS);
        Ok(news)
    })
}

impl News {
    fn validate(&self) -> Result<(), &'static str> {
        if let Some(issue) = &self.issue {
            validate_note(&issue.path)?;
            validate_date(&issue.date)?;
        } else if !self.highlights.is_empty() {
            return Err("highlights have no issue");
        }
        if self
            .highlights
            .iter()
            .any(|highlight| highlight.title.trim().is_empty())
        {
            return Err("a highlight is missing its title");
        }
        if let Some(weekly) = &self.weekly {
            validate_note(&weekly.path)?;
            if weekly.period.trim().is_empty() {
                return Err("the weekly report is missing its period");
            }
        }
        for previous in &self.previous {
            validate_note(&previous.path)?;
            validate_date(&previous.date)?;
        }
        Ok(())
    }
}

fn validate_date(date: &str) -> Result<(), &'static str> {
    parse_date(date).map(|_| ()).ok_or("invalid issue date")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &[u8] =
        include_bytes!("../../../tests/fixtures/verify-ai-news/@views/out/ai-news.json");

    #[test]
    fn reads_v1_and_limits_headlines() {
        let Outcome::Ready(news) = parse(FIXTURE) else {
            panic!("v1 rollup did not load");
        };
        let issue = news.issue.unwrap();
        assert_eq!(issue.date, "2026-12-05");
        assert_eq!(issue.path, "news/Daily.md");
        assert_eq!(issue.counts.items, 12);
        assert!(!issue.finalized);
        assert_eq!(news.highlights.len(), 5);
        assert_eq!(news.highlights[0].title, "Quartz models arrive");
        assert_eq!(news.weekly.unwrap().path, "news/Weekly.md");
        assert_eq!(news.previous[0].path, "news/Previous.md");
    }

    #[test]
    fn recognizes_empty_day_with_or_without_an_issue() {
        let mut value: serde_json::Value = serde_json::from_slice(FIXTURE).unwrap();
        value["highlights"] = serde_json::json!([]);
        let Outcome::Ready(news) = parse(&serde_json::to_vec(&value).unwrap()) else {
            panic!("empty day with an issue did not load");
        };
        assert!(news.issue.is_some());
        assert!(news.highlights.is_empty());
        value["issue"] = serde_json::Value::Null;
        let Outcome::Ready(news) = parse(&serde_json::to_vec(&value).unwrap()) else {
            panic!("empty day without an issue did not load");
        };
        assert!(news.issue.is_none());
        assert!(news.highlights.is_empty());
    }

    #[test]
    fn distinguishes_absent_invalid_and_unsupported_rollups() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(load(root.path()), Outcome::Missing);
        let file = root.path().join(PATH);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, br#"{"version":2,"issue":{"different":"schema"}}"#).unwrap();
        assert_eq!(load(root.path()), Outcome::Unsupported(2));
        std::fs::write(&file, b"{ malformed").unwrap();
        assert!(matches!(load(root.path()), Outcome::Invalid(_)));
    }

    #[test]
    fn rejects_paths_outside_the_vault() {
        let mut value: serde_json::Value = serde_json::from_slice(FIXTURE).unwrap();
        for path in [
            "../Daily.md",
            "/Daily.md",
            "C:\\Daily.md",
            "news/../Daily.md",
        ] {
            value["issue"]["path"] = serde_json::json!(path);
            assert!(matches!(
                parse(&serde_json::to_vec(&value).unwrap()),
                Outcome::Invalid(_)
            ));
        }
    }
}
