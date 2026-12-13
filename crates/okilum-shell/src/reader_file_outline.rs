//! Bind the right-panel Contents view to the current Reader pane.
use super::super::*;
#[cfg(test)]
use okilum_shell_viewers::contents_tree as tree;
use okilum_shell_viewers::outline_parser as parse;
pub(crate) use okilum_shell_viewers::reader_file_outline::View;
use reader_code_file::contents::ContentsSource;

/// Called only when the right panel is actually shown. Loading, large and
/// unsupported files cost no parse; no text is copied on scroll notifications.
pub(crate) fn bind(view: &Entity<View>, reader: &Reader, cx: &mut App) {
    let code = reader
        .pane
        .file_preview
        .as_ref()
        .and_then(|file| file.code.clone());
    // Edit mode of a data file: rows from the edit buffer's last valid text.
    if let Some((input, language)) = reader.source_input().zip(edit_contents_language(reader)) {
        let chrome = (language == "json")
            .then(|| reader.file_editor_parse())
            .flatten();
        let file = reader.selected_file().to_owned();
        view.update(cx, |this, cx| {
            this.bind_edit(
                input,
                chrome,
                |chrome| (chrome.last_valid.clone(), chrome.current.clone()),
                language,
                file,
                cx,
            )
        });
        return;
    }
    // Read mode of a JSON file: rows come from the viewer's own tree.
    if let Some(code) = code.clone().filter(|_| reader.source_input().is_none()) {
        let source = code.read(cx).contents_source();
        let table = code.read(cx).contents_table().is_some();
        if table || !matches!(source, ContentsSource::Absent) || snapshot_file(reader) {
            let file = reader.selected_file().to_owned();
            view.update(cx, |this, cx| this.bind_snapshot(code, file, source, cx));
            return;
        }
    }
    view.update(cx, |this, cx| this.leave_snapshot(cx));
    let language = reader
        .pane
        .file_preview
        .as_ref()
        .and_then(|file| reader_code_file::language(&file.rel))
        .filter(|lang| parse::supported(lang));
    let input = language.and_then(|_| {
        reader
            .source_input()
            .or_else(|| code.as_ref().and_then(|code| code.read(cx).outline_input()))
    });
    view.update(cx, |this, cx| this.bind_outline(code, language, input, cx));
}

fn snapshot_file(reader: &Reader) -> bool {
    let rel = reader.selected_file();
    rel.to_ascii_lowercase().ends_with(".json")
        || matches!(
            reader_code_file::language(rel),
            Some("yaml" | "toml" | "xml")
        )
}

/// The edit language Contents reads, or `None` for the private outline
/// (Rust, Python, `.jsonc`) and for notes.
fn edit_contents_language(reader: &Reader) -> Option<&'static str> {
    reader.pane.file_preview.as_ref()?;
    let rel = reader.selected_file();
    let ext = Path::new(rel).extension()?.to_str()?.to_ascii_lowercase();
    if ext == "json" {
        return Some("json");
    }
    reader_code_file::language(rel).filter(|l| matches!(*l, "yaml" | "toml" | "xml"))
}

#[cfg(test)]
#[path = "reader_file_outline/contents_tests.rs"]
mod contents_tests;
#[cfg(test)]
#[path = "reader_file_outline/tests.rs"]
mod tests;
