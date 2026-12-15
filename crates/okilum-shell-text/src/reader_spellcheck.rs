//! Read-mode LanguageTool underline styling (#3928).
use gpui_component::text::TextViewState;
use okilum_core::spellcheck::languagetool::Checked;

/// Wavy underline in the warning colour, like a missing link.
pub fn mark_style(color: gpui::Hsla) -> gpui::Hsla {
    color
}

pub fn rendered_ranges(
    original: &str,
    rendered: &str,
    checked: &Checked,
) -> Vec<std::ops::Range<usize>> {
    okilum_core::spellcheck::rendered::map_ranges_to_rendered(
        original,
        rendered,
        checked.matches.iter().map(|m| m.range.clone()),
    )
}

pub fn apply_marks(
    content: &gpui::Entity<TextViewState>,
    original: &str,
    checked: Option<&Checked>,
    color: gpui::Hsla,
    cx: &mut gpui::App,
) {
    content.update(cx, |state, cx| {
        let rendered = state.match_source();
        let ranges = checked
            .map(|checked| rendered_ranges(original, rendered, checked))
            .unwrap_or_default();
        let paint = (!ranges.is_empty()).then_some(color);
        state.set_spell_marks(ranges, paint, cx);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use okilum_core::spellcheck::languagetool::{Checked, Match};

    #[test]
    fn maps_checked_ranges_into_rendered_coordinates() {
        let original = "This note has a speling mistake.\n";
        let start = original.find("speling").unwrap();
        let checked = Checked {
            matches: vec![Match {
                range: start..start + 6,
                message: String::new(),
                short_message: String::new(),
                replacements: Vec::new(),
                rule_id: String::new(),
                issue_type: "misspelling".into(),
            }],
            ..Checked::default()
        };
        let ranges = rendered_ranges(original, original, &checked);
        assert_eq!(ranges.len(), 1);
        assert_eq!(original.get(ranges[0].clone()), Some("speling"));
    }
}
