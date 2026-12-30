//! Which Recent gallery card stays selected when the visible cards change.
//! Pure, so it is exercised without starting a native GPUI harness.

/// Keep the selected card by identity, following one unambiguous explicit
/// rename; otherwise its nearest surviving neighbour, then the first card.
pub fn reconcile(
    selected: Option<&str>,
    old: &[String],
    visible: &[String],
    renames: &[(String, String)],
) -> Option<String> {
    let mapped = |path: &str| -> String {
        let mut matches = renames.iter().filter(|(from, _)| from == path);
        match (matches.next(), matches.next()) {
            (Some((_, to)), None)
                if renames.iter().filter(|(_, target)| target == to).count() == 1 =>
            {
                to.clone()
            }
            _ => path.to_owned(),
        }
    };
    if let Some(path) = selected {
        let path = mapped(path);
        if visible.contains(&path) {
            return Some(path);
        }
    }
    // Deleting a different card never moves selection. When the selected
    // card is gone, prefer its surviving successor, then predecessor.
    if let Some(index) = selected.and_then(|path| old.iter().position(|p| p == path)) {
        for path in old[index + 1..].iter().chain(old[..index].iter().rev()) {
            let path = mapped(path);
            if visible.contains(&path) {
                return Some(path);
            }
        }
    }
    visible.first().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn paths(values: &[&str]) -> Vec<String> {
        values.iter().map(|p| (*p).into()).collect()
    }
    #[test]
    fn deletion_preserves_identity_and_uses_nearest_survivor() {
        let old = paths(&["a.md", "nested/a.md", "c.md"]);
        assert_eq!(
            reconcile(
                Some("nested/a.md"),
                &old,
                &paths(&["nested/a.md", "c.md"]),
                &[]
            )
            .as_deref(),
            Some("nested/a.md")
        );
        assert_eq!(
            reconcile(Some("nested/a.md"), &old, &paths(&["a.md", "c.md"]), &[]).as_deref(),
            Some("c.md")
        );
        assert_eq!(
            reconcile(Some("c.md"), &old, &paths(&["a.md"]), &[]).as_deref(),
            Some("a.md")
        );
        assert_eq!(reconcile(Some("c.md"), &old, &[], &[]), None);
    }
    #[test]
    fn only_unambiguous_explicit_rename_preserves_selected_identity() {
        let old = paths(&["a.md", "nested/a.md"]);
        let visible = paths(&["a.md", "renamed.md"]);
        assert_eq!(
            reconcile(
                Some("nested/a.md"),
                &old,
                &visible,
                &[("nested/a.md".into(), "renamed.md".into())]
            )
            .as_deref(),
            Some("renamed.md")
        );
        assert_eq!(
            reconcile(Some("nested/a.md"), &old, &visible, &[]).as_deref(),
            Some("a.md")
        );
        assert_eq!(
            reconcile(
                Some("nested/a.md"),
                &old,
                &visible,
                &[
                    ("nested/a.md".into(), "renamed.md".into()),
                    ("nested/a.md".into(), "a.md".into())
                ]
            )
            .as_deref(),
            Some("a.md")
        );
    }
}
