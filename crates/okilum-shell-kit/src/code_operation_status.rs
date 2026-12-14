//! File-host wording for code operation results, extracted from
//! `reader_editor/code_operations/file_chrome.rs` (epic #3241).

/// A source operation on a code block or code file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Validate,
    Format,
    Repair,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Validate => "Validate",
            Self::Format => "Format",
            Self::Repair => "Repair",
        }
    }
    pub fn busy_text(self) -> &'static str {
        match self {
            Self::Validate => "Validating…",
            Self::Format => "Formatting…",
            Self::Repair => "Preparing repair…",
        }
    }
}

pub fn location(text: &str) -> Option<(usize, usize)> {
    let at = text
        .split(" · ")
        .nth(1)
        .or_else(|| text.split("invalid at ").nth(1))?;
    let (line, rest) = at.split_once(':')?;
    let column = rest.split(|c: char| !c.is_ascii_digit()).next()?;
    Some((line.parse().ok()?, column.parse().ok()?))
}

/// Translate legacy operation outcomes at the file host, leaving note wording
/// and every source-operation result/guard unchanged.
pub fn status_text(text: &str, language: &str, operation: Option<Action>, bytes: usize) -> String {
    if text == "Valid strict JSON" {
        return "Valid JSON.".into();
    }
    if let Some((line, column)) = location(text) {
        if text.starts_with("Invalid JSON") {
            return format!(
                "Not valid JSON. Line {line}, column {column}: {}",
                text.split(" · ").nth(2).unwrap_or("syntax error")
            );
        }
        if text.starts_with("Syntax error") {
            return format!(
                "Syntax problem in {}. Line {line}, column {column}.",
                language.to_uppercase()
            );
        }
        if text.starts_with("JSON is invalid") || text.starts_with("XML is invalid") {
            return format!(
                "Not formatted. The text has a syntax error on line {line}. Nothing was changed."
            );
        }
    }
    if text.starts_with("Validation unavailable above 256 KiB")
        || text.starts_with("Syntax validation for")
    {
        return format!(
            "Too large to validate. {} KB is over the 256 KB limit.",
            bytes.div_ceil(1024)
        );
    }
    if text.starts_with("Validation unavailable") {
        return format!(
            "Validation is not available for {}. Nothing was checked.",
            language.to_uppercase()
        );
    }
    if text.starts_with("Syntax checked") {
        return format!(
            "No syntax problems found. Full validation is not available for {}.",
            language.to_uppercase()
        );
    }
    if text.starts_with("Syntax check exceeded") {
        return "Syntax check stopped: it took too long. Nothing was changed.".into();
    }
    if text == "Validation not checked for this revision" {
        return "Not validated since your last change.".into();
    }
    // These model notices already name the action, limit and file size (or
    // explain the unchanged source). Keep one refusal instead of wrapping it
    // in two more sentences at the file host.
    if text == "Mixed line endings; source unchanged."
        || [
            "Validate works with files up to ",
            "Format works with files up to ",
            "Repair works with files up to ",
            "Validate supports ",
            "Format supports ",
            "Repair supports ",
        ]
        .iter()
        .any(|prefix| text.starts_with(prefix))
    {
        return text.into();
    }
    match operation {
        Some(Action::Format) => format!("Not formatted. {text} Nothing was changed."),
        Some(Action::Repair) => format!("No safe repair. {text} Nothing was changed."),
        _ => text.into(),
    }
}
