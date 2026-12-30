//! Pure top-level table command classification and source edit application
//! (#1624, epic #3241).
use super::lists::ListEdit;
use super::table_model::{self as model, Command};
use okilum_core::source_classifier::{self, decorations::Kind};
use okilum_core::source_projection::Snapshot;
use std::ops::Range;

/// Use a fresh classification of the exact editor draft. A table-shaped code
/// fence, HTML block, quote or frontmatter must never acquire table commands.
pub fn change(text: &str, selection: Range<usize>, command: Command) -> Option<ListEdit> {
    if text.len() > source_classifier::MAX_BYTES
        || selection.start > selection.end
        || selection.end > text.len()
    {
        return None;
    }
    let snapshot = Snapshot::new("table-command", 0, text);
    let classified = source_classifier::classify(&snapshot);
    let table = classified
        .decorations_for(&snapshot)
        .ok()?
        .iter()
        .find(|marker| {
            marker.kind == Kind::Table
                && marker.range.start <= selection.start
                && selection.end <= marker.range.end
        })?;
    let start = table.range.start;
    let updated = model::edit(
        text.get(table.range.clone())?,
        selection.start - start..selection.end - start,
        command,
    )?;
    Some(ListEdit {
        edits: vec![(table.range.clone(), updated.source)],
        selection: start + updated.selection.start..start + updated.selection.end,
        revert: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_current_top_level_table_accepts_commands() {
        let table = "| A | B |\n|---|---|\n| one | two |";
        let note = format!("Before\n\n{table}\n\nAfter\n");
        let at = note.find("one").unwrap();
        let edit = change(&note, at..at, Command::Next).expect("positive control: actual table");
        let mut edited = note.clone();
        for (range, text) in edit.edits.iter().rev() {
            edited.replace_range(range.clone(), text);
        }
        assert_eq!(&edited[edit.selection], "two");
        assert!(edited.starts_with("Before\n\n"));
        assert!(edited.ends_with("\n\nAfter\n"));
        for note in [
            format!("```md\n{table}\n```"),
            format!("~~~\n{table}\n~~~"),
            format!("---\ntitle: x\n{table}\n---\n"),
            format!("<div>\n{table}\n</div>"),
            table.lines().map(|line| format!("> {line}\n")).collect(),
        ] {
            let at = note.find("one").unwrap();
            assert!(
                change(&note, at..at, Command::Next).is_none(),
                "literal or container source: {note:?}"
            );
        }
    }

    #[test]
    fn final_row_and_bare_column_deletion_keep_exact_classifier_ranges() {
        let source = "Before\n\nA | B\n--- | ---\none | two\n\nAfter\n";
        for (cell, command) in [("one", Command::DeleteRow), ("two", Command::DeleteColumn)] {
            let at = source.find(cell).unwrap();
            let edit = change(source, at..at, command)
                .expect("positive control: admitted structural edit");
            let mut updated = source.to_owned();
            for (range, replacement) in edit.edits.iter().rev() {
                updated.replace_range(range.clone(), replacement);
            }
            let snapshot = Snapshot::new("table-delete-regression", 0, updated.as_str());
            let classified = source_classifier::classify(&snapshot);
            let table = classified
                .decorations_for(&snapshot)
                .unwrap()
                .iter()
                .find(|marker| marker.kind == Kind::Table)
                .expect("the edited table remains classified");
            assert_eq!(table.range.start, "Before\n\n".len());
            assert_eq!(
                table.range.end,
                updated.find("\n\nAfter").unwrap(),
                "a grid lease excludes the surrounding newline"
            );
        }
    }

    #[test]
    fn deleting_the_first_of_three_columns_keeps_literal_block_markers_in_the_table() {
        for newline in ["\n", "\r\n"] {
            for value in ["", "# Heading 😀", "> quote", "<div>", "- item", "1. task"] {
                let source = [
                    format!("Remove|{value}|Last"),
                    "---|---|---".to_owned(),
                    format!("remove|{value}|tail"),
                ]
                .join(newline);
                let at = source.find("Remove").unwrap();
                let changed = model::edit(&source, at..at, Command::DeleteColumn).unwrap();
                let table = model::Table::parse(&changed.source).unwrap();
                assert_eq!(table.rows[0], [value, "Last"]);
                assert_eq!(table.rows[1], [value, "tail"]);
                let snapshot = Snapshot::new("delete-leading-cell", 0, changed.source.as_str());
                let classified = source_classifier::classify(&snapshot);
                assert!(
                    classified
                        .decorations_for(&snapshot)
                        .unwrap()
                        .iter()
                        .any(|marker| marker.kind == Kind::Table
                            && marker.range == (0..changed.source.len())),
                    "positive control: column deletion preserves the complete GFM table"
                );
            }
        }
    }

    #[test]
    fn editing_bare_cell_block_markers_keeps_a_classified_table_and_exact_values() {
        let source = "Name|Value\n---|---\nold|neighbor";
        for row in [0, 1] {
            for value in [
                "# Heading 😀",
                "> quote",
                "- item",
                "```",
                "<div>",
                "1. task",
                "    indented",
                "[ref]: target",
            ] {
                let (cells, changed) = model::CellGrid::new(source)
                    .unwrap()
                    .replace_text(source, row, 0, value)
                    .unwrap();
                assert_eq!(model::cell_text(cells.value(row, 0).unwrap()), value);
                let snapshot = Snapshot::new("literal-table-cell", 0, changed.source.as_str());
                let classified = source_classifier::classify(&snapshot);
                assert!(
                    classified
                        .decorations_for(&snapshot)
                        .unwrap()
                        .iter()
                        .any(|marker| marker.kind == Kind::Table
                            && marker.range == (0..changed.source.len())),
                    "positive control: {value:?} remains inside the complete GFM table"
                );
            }
        }
    }

    #[test]
    fn clearing_either_bare_cell_keeps_empty_cell_identity_and_gfm_shape() {
        let source = "Name|Value\n---|---\nold|neighbor";
        for row in [0, 1] {
            for column in [0, 1] {
                for value in ["", "    "] {
                    let (cells, changed) = model::CellGrid::new(source)
                        .unwrap()
                        .replace_text(source, row, column, value)
                        .unwrap();
                    assert_eq!(model::cell_text(cells.value(row, column).unwrap()), value);
                    let (cells, typed) = cells
                        .replace_text(&changed.source, row, column, "fresh😀")
                        .unwrap();
                    assert_eq!(
                        model::cell_text(cells.value(row, column).unwrap()),
                        "fresh😀",
                        "positive control: the empty cell accepts new text"
                    );
                    for text in [&changed.source, &typed.source] {
                        let snapshot = Snapshot::new("empty-table-cell", 0, text.as_str());
                        let classified = source_classifier::classify(&snapshot);
                        assert!(classified
                            .decorations_for(&snapshot)
                            .unwrap()
                            .iter()
                            .any(|marker| marker.kind == Kind::Table
                                && marker.range == (0..text.len())));
                    }
                }
            }
        }
    }
}
