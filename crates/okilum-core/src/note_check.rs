//! Read-only diagnostics for a Markdown source snapshot.
use crate::document_links::prepared::LinkStatus;
use std::ops::Range;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub range: Range<usize>,
    pub line: usize,
    pub message: String,
}

pub fn check(
    _source: &str,
    _resolve: impl FnMut(&str, bool) -> (LinkStatus, String),
) -> Vec<Finding> {
    Vec::new()
}

#[cfg(test)]
mod tests;
