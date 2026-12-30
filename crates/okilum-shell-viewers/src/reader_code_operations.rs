//! Pure syntax-validation and language-picker helpers for code operations
//! below the okilum app crate (#2771, #2909, epic #3241).
use okilum_core::code_operations as model;
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[cfg(test)]
pub fn validation(language: &str, source: &str) -> String {
    validation_with_control(language, source, &model::Control::default())
}

pub fn validation_with_control(language: &str, source: &str, control: &model::Control) -> String {
    if source.len() > model::MAX_BYTES {
        return model::size_notice("Validate", source.len());
    }
    if language == "json" {
        return match model::json_validation_controlled(source, control) {
            None => "Operation cancelled.".into(),
            Some(Err(reason)) => reason,
            Some(Ok(Ok(()))) => "Valid strict JSON".into(),
            Some(Ok(Err(e))) => format!("Invalid JSON · {}:{} · {}", e.line, e.column, e.message),
        };
    }
    if language == "xml" {
        return xml_validation(source, control);
    }
    // Grammar trees can amplify their input substantially. Keep their existing
    // 256 KiB / 250 ms budget; JSON uses the allocation-bounded strict parser.
    if source.len() > 256 * 1024 {
        return format!(
            "Syntax validation for {language} works with files up to 256 KiB; this file is {:.1} MiB.",
            source.len() as f64 / 1048576.
        );
    }
    grammar_validation(language, source, control)
}

/// XML (#2912): the streaming well-formedness check is the authority, at
/// any size up to the shared limit; the highlighting grammar only colours and
/// never vetoes valid XML. Format refuses exactly what this reports as a
/// syntax error.
fn xml_validation(source: &str, control: &model::Control) -> String {
    match model::xml_validation_controlled(source, control) {
        None => "Operation cancelled.".into(),
        Some(Err(reason)) => reason,
        Some(Ok(Err(e))) => format!(
            "Syntax error (xml) · {}:{} · {}",
            e.line, e.column, e.message
        ),
        Some(Ok(Ok(()))) => "Syntax checked (xml); semantic validation is not available.".into(),
    }
}

fn grammar_validation(language: &str, source: &str, control: &model::Control) -> String {
    // A highlighting grammar is only a syntax check, never semantic validation.
    // Dialects without a matching grammar must not borrow a stricter language.
    if matches!(language, "jsonc" | "jsx" | "scss" | "text") {
        return format!("Validation unavailable for {language}; no other dialect substituted.");
    }
    let Some(grammar) = gpui_component::highlighter::LanguageRegistry::singleton()
        .language(language)
        .and_then(|config| config.language)
    else {
        return format!("Validation unavailable for {language}; no grammar installed.");
    };
    let mut parser = tree_sitter::Parser::new();
    if parser.set_language(&grammar).is_err() {
        return format!("Validation unavailable for {language}; grammar could not load.");
    }
    let deadline = Instant::now() + Duration::from_millis(250);
    let mut progress = |_: &tree_sitter::ParseState| {
        if control.cancelled() || Instant::now() >= deadline {
            std::ops::ControlFlow::Break(())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    };
    let Some(tree) = parser.parse_with_options(
        &mut |at, _| source.as_bytes().get(at..).unwrap_or_default(),
        None,
        Some(tree_sitter::ParseOptions::new().progress_callback(&mut progress)),
    ) else {
        return "Syntax check exceeded its budget; source unchanged.".into();
    };
    let mut cursor = tree.walk();
    loop {
        if control.cancelled() {
            return "Operation cancelled.".into();
        }
        let node = cursor.node();
        if node.is_error() || node.is_missing() {
            let at = node.start_position();
            return format!(
                "Syntax error ({language}) · {}:{} · {}{}",
                at.row + 1,
                at.column + 1,
                if node.is_missing() {
                    "missing "
                } else {
                    "unexpected "
                },
                node.kind()
            );
        }
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return format!(
                    "Syntax checked ({language}); semantic validation is not available."
                );
            }
        }
    }
}

/// One indentation level as the source editor indents: Reader sets no
/// TabSize of its own, so this is the editor's default (two spaces).
pub fn indent_unit() -> String {
    let tab = gpui_component::input::TabSize::default();
    if tab.hard_tabs {
        "\t".into()
    } else {
        " ".repeat(tab.tab_size.max(1))
    }
}

pub fn file_language(rel: &str) -> String {
    let ext = Path::new(rel)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    match ext.to_ascii_lowercase().as_str() {
        "jsonc" => "jsonc",
        "jsx" => "jsx",
        "scss" => "scss",
        _ => crate::reader_code_file::language(rel).unwrap_or("text"),
    }
    .into()
}

/// Whether the file type alone fixes a file's language (#2909): every
/// recognised extension or file name, data formats without a grammar (CSV,
/// TSV, INI …) included. Only plain `.txt`, unknown extensions and unnamed
/// extensionless files offer a language picker.
pub fn file_language_is_fixed(rel: &str) -> bool {
    match crate::reader_code_file::language(rel) {
        None => false,
        Some("text") => !Path::new(rel)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("txt")),
        Some(_) => true,
    }
}

/// Languages a picker offers, by human name: Plain text first, then the
/// rest alphabetically. Injection-only grammars are not choices.
pub fn picker_languages() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = model::LANGUAGES
        .iter()
        .copied()
        .chain(["jsx", "scss"])
        .filter(|l| !matches!(*l, "text" | "jsdoc" | "markdown_inline"))
        .collect();
    names.sort_by_cached_key(|l| okilum_core::code_language::display_name(l).to_lowercase());
    names.insert(0, "text");
    names
}

/// A fence that names a grammar the operations know fixes its language; an
/// unnamed or unknown fence keeps the picker.
pub fn fence_language_is_fixed(language: Option<&str>) -> bool {
    language.is_some_and(|l| l != "text" && picker_languages().contains(&l))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code2909_file_type_fixes_the_language_except_plain_and_unknown_files() {
        for rel in [
            "pom.xml",
            "schema.XSD",
            "data.json",
            "capture.har",
            "src/main.rs",
            "app.tsx",
            "table.csv",
            "table.tsv",
            "config.yaml",
            "Cargo.toml",
            "settings.ini",
            "Makefile",
            "CMakeLists.txt",
            "Dockerfile",
        ] {
            assert!(file_language_is_fixed(rel), "{rel} is fixed by its type");
        }
        for rel in ["notes.txt", "NOTES.TXT", "README", "LICENSE", "trace.log"] {
            assert!(!file_language_is_fixed(rel), "{rel} keeps a picker");
        }
    }

    #[test]
    fn code2909_picker_offers_sorted_human_names_not_grammar_ids() {
        let names: Vec<&str> = picker_languages()
            .into_iter()
            .map(okilum_core::code_language::display_name)
            .collect();
        assert_eq!(names[0], "Plain text");
        let rest = &names[1..];
        let mut sorted = rest.to_vec();
        sorted.sort_by_key(|n| n.to_lowercase());
        assert_eq!(rest, sorted.as_slice(), "alphabetical by human name");
        for human in ["C++", "C#", "Shell (bash)", "JavaScript", "XML", "Rust"] {
            assert!(names.contains(&human), "{human} offered");
        }
        for raw in [
            "cpp",
            "csharp",
            "bash",
            "javascript",
            "jsdoc",
            "markdown_inline",
        ] {
            assert!(!names.contains(&raw), "raw id {raw} not shown");
        }
    }

    #[test]
    fn code2771_validation_preserves_selected_grammar_and_dialect() {
        okilum_shell_text::source_presentation::code_languages::install();
        assert!(validation("json", "{ a: 1 }").starts_with("Invalid JSON"));
        assert!(validation("javascript", "const value = { a: 1 };").starts_with("Syntax checked"));
        assert!(validation("python", "def run(:\n print(1)").starts_with("Syntax error"));
        assert!(validation("jsonc", "// comment\n{}").contains("unavailable"));
        assert_eq!(file_language("example.JSONC"), "jsonc");
        assert_eq!(file_language("example.jsx"), "jsx");
        assert_eq!(file_language("example.scss"), "scss");
    }
}
