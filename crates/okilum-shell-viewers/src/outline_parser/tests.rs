use super::*;
use std::collections::BTreeSet;

fn find<'a>(outline: &'a Outline, label: &str) -> &'a Entry {
    outline
        .entries
        .iter()
        .find(|entry| entry.label == label)
        .unwrap_or_else(|| panic!("missing {label:?} in {outline:?}"))
}

fn parent_label<'a>(outline: &'a Outline, entry: &Entry) -> Option<&'a str> {
    entry.parent.map(|ix| outline.entries[ix].label.as_str())
}

#[test]
fn yaml_keys_keep_source_lines_nesting_and_scalar_boundaries() {
    let outline = parse("yaml", include_str!("fixtures/config.yaml"));
    assert_eq!(find(&outline, "provenance").line, 1);
    assert_eq!(
        parent_label(&outline, find(&outline, "kind")),
        Some("management_home")
    );
    assert_eq!(
        parent_label(&outline, find(&outline, "nested")),
        Some("שלום")
    );
    assert_eq!(
        parent_label(&outline, find(&outline, "debug")),
        Some("flags")
    );
    assert_eq!(parent_label(&outline, find(&outline, "name")), Some("[0]"));
    assert!(!outline
        .entries
        .iter()
        .any(|entry| entry.label == "not_a_key"));
}

#[test]
fn yaml_comments_do_not_consume_sequence_indices() {
    for source in [
        "items: [one, # comment\n two]\n",
        "items:\n  - one\n  # comment\n  - two\n",
    ] {
        let outline = parse("yaml", source);
        assert_eq!(parent_label(&outline, find(&outline, "[0]")), Some("items"));
        assert_eq!(parent_label(&outline, find(&outline, "[1]")), Some("items"));
        assert!(!outline.entries.iter().any(|entry| entry.label == "[2]"));
    }
}

#[test]
fn json_keys_arrays_and_escaped_labels_use_displayed_source_lines() {
    let source = include_str!("fixtures/config.json");
    let outline = parse("json", source);
    assert_eq!(find(&outline, "kind").line, 3);
    assert_eq!(
        parent_label(&outline, find(&outline, "enabled")),
        Some("nested")
    );
    assert_eq!(
        parent_label(&outline, find(&outline, "[0]")),
        Some("targets")
    );
    assert_eq!(parent_label(&outline, find(&outline, "name")), Some("[0]"));
    assert_eq!(find(&outline, "escaped key").line, 10);
    let raw =
        serde_json::to_string(&serde_json::from_str::<serde_json::Value>(source).unwrap()).unwrap();
    let raw_outline = parse("json", &raw);
    assert!(!raw_outline.entries.is_empty());
    assert!(raw_outline.entries.iter().all(|entry| entry.line == 0));
}

#[test]
fn toml_tables_inline_tables_and_repeated_table_arrays_keep_their_keys() {
    let outline = parse("toml", include_str!("fixtures/config.toml"));
    assert_eq!(find(&outline, "management_home").line, 1);
    assert_eq!(
        parent_label(&outline, find(&outline, "kind")),
        Some("management_home")
    );
    assert_eq!(
        parent_label(&outline, find(&outline, "enabled")),
        Some("inline")
    );
    assert_eq!(
        parent_label(&outline, find(&outline, "model")),
        Some("t3.manager")
    );
    assert_eq!(
        outline
            .entries
            .iter()
            .filter(|entry| entry.label == "targets")
            .count(),
        2
    );
}

#[test]
fn rust_symbols_group_impls_and_traits_without_scanning_strings_or_comments() {
    let outline = parse("rust", include_str!("fixtures/symbols.rs.txt"));
    assert_eq!(find(&outline, "struct Service").line, 0);
    assert_eq!(
        parent_label(&outline, find(&outline, "fn run")),
        Some("impl Service")
    );
    assert_eq!(
        parent_label(&outline, find(&outline, "fn stop")),
        Some("trait Stop")
    );
    assert_eq!(find(&outline, "fn main").line, 7);
    assert!(!outline
        .entries
        .iter()
        .any(|entry| entry.label.contains("not_a_symbol")));
}

#[test]
fn python_symbols_include_decorated_classes_methods_and_async_functions() {
    let outline = parse("python", include_str!("fixtures/symbols.py.txt"));
    assert_eq!(find(&outline, "class Service").line, 2);
    assert_eq!(find(&outline, "def name").line, 4);
    assert_eq!(
        parent_label(&outline, find(&outline, "def run")),
        Some("class Service")
    );
    assert_eq!(find(&outline, "def main").line, 10);
    assert!(!outline
        .entries
        .iter()
        .any(|entry| entry.label.contains("not_a_symbol")));
}

#[test]
fn malformed_yaml_is_partial_or_empty_and_never_an_error() {
    // Positive control: the same parser finds actual YAML keys.
    assert!(!parse("yaml", "valid:\n  child: true\n").entries.is_empty());
    let source = include_str!("fixtures/malformed.yaml");
    let outline = parse("yaml", source);
    for entry in &outline.entries {
        assert!(entry.line < source.lines().count());
        assert!(matches!(
            entry.label.as_str(),
            "valid" | "child" | "broken" | "after" | "[0]" | "[1]"
        ));
    }
    for language in ["yaml", "json", "toml", "rust", "python"] {
        assert!(parse(language, "").entries.is_empty());
    }
    for (lang, source) in [
        ("text", "key: value"),
        ("csv", "a,b\n1,2"),
        ("yaml", "just ordinary words"),
    ] {
        assert!(parse(lang, source).entries.is_empty());
    }
}

#[test]
fn parsing_and_tree_expansion_are_capped() {
    let now = std::time::Instant::now();
    assert!(parse_with_clock("json", &" ".repeat(MAX_BYTES + 1), || now)
        .entries
        .is_empty());
    // A deadline cannot decide a test of the independent entry cap.
    let capped = parse_with_clock("json", &many_json_keys(), || now);
    assert_eq!(capped.entries.len(), 1000);
    assert_eq!(capped.entries.first().unwrap().label, "key0");
    assert_eq!(capped.entries.last().unwrap().label, "key999");
    let outline = parse_with_clock("yaml", "first:\n  child: true\nsecond: true\n", || now);
    let mut expanded = BTreeSet::new();
    assert_eq!(outline.visible(&expanded), vec![0, 2]);
    expanded.insert(0);
    assert_eq!(outline.visible(&expanded), vec![0, 1, 2]);
}

fn many_json_keys() -> String {
    format!(
        "{{{}}}",
        (0..3000)
            .map(|ix| format!("\"key{ix}\":{ix}"))
            .collect::<Vec<_>>()
            .join(",")
    )
}

#[test]
fn parsing_deadline_stops_at_the_budget_boundary() {
    let source = many_json_keys();
    let started = std::time::Instant::now();
    for (elapsed_ms, expected_entries) in [(99, 1000), (100, 0), (101, 0)] {
        let mut clock_calls = 0;
        let outline = parse_with_clock("json", &source, || {
            let elapsed = if clock_calls == 0 { 0 } else { elapsed_ms };
            clock_calls += 1;
            started + Duration::from_millis(elapsed)
        });
        assert!(clock_calls > 1, "the deadline check must actually run");
        assert_eq!(outline.entries.len(), expected_entries, "{elapsed_ms} ms");
    }
}

#[test]
fn current_child_maps_to_the_visible_ancestor() {
    let now = std::time::Instant::now();
    let outline = parse_with_clock("yaml", "first:\n  child: true\nsecond: true\n", || now);
    let mut expanded = BTreeSet::new();
    assert_eq!(outline.current(1, &outline.visible(&expanded)), Some(0));
    expanded.insert(0);
    assert_eq!(outline.current(1, &outline.visible(&expanded)), Some(1));
    assert_eq!(outline.current(2, &outline.visible(&expanded)), Some(2));
    assert_eq!(outline.current(0, &[]), None);
}
