use super as tree;
use crate::reader_code_file::document::Document;
use std::sync::Arc;

fn doc(text: &str) -> Arc<Document> {
    crate::source_presentation::code_languages::install();
    Arc::new(Document::for_file(text.to_owned(), "json", true))
}

fn labels(doc: &Document, rows: &[tree::Row]) -> Vec<String> {
    rows.iter()
        .map(|row| match row {
            tree::Row::Node { index, depth, .. } => format!(
                "{}{} {}",
                "  ".repeat(depth - 1),
                tree::row_key(doc, *index),
                tree::row_value(doc, *index)
            ),
            tree::Row::Group { depth, .. } => {
                let (key, value) = tree::group_label(doc, row);
                format!("{}[{key}] {value}", "  ".repeat(depth - 1))
            }
        })
        .collect()
}

fn find_row(doc: &Document, rows: &[tree::Row], key: &str) -> tree::Row {
    rows.iter()
        .find(
            |row| matches!(row, tree::Row::Node { index, .. } if tree::row_key(doc, *index) == key),
        )
        .cloned()
        .unwrap_or_else(|| panic!("row {key}"))
}

/// Open a node by its visible row, as the chevron does.
fn open(doc: &Document, expansion: &mut tree::Expansion, key: &str) {
    let row = find_row(doc, &tree::visible_rows(doc, expansion), key);
    if !expansion.row_open(&row) {
        expansion.toggle(&row);
    }
}

#[test]
fn contents2814_two_levels_open_counts_short_values_and_plain_ordinals() {
    let routes: Vec<String> = (0..26).map(|i| format!("{{\"id\":{i}}}")).collect();
    let d = doc(&format!(
        "{{\"upstreams\":{{\"accounts\":{{\"retry\":{{\"count\":3}},\"tls\":true}}}},\"routes\":[{}],\"name\":\"a fairly long gateway name\",\"empty\":{{}},\"list\":[\"x\",null]}}",
        routes.join(",")
    ));
    let rows = tree::visible_rows(&d, &tree::Expansion::default());
    assert_eq!(
        labels(&d, &rows),
        [
            "upstreams 1 key",
            "  accounts 2 keys",
            "    retry 1 key",
            "    tls true",
            "routes 26 items",
            "name \"a fairly long g…",
            "empty { }",
            "list 2 items",
            "  0 \"x\"",
            "  1 null",
        ],
        "two levels open; more than 20 children start closed; 0 not [0]"
    );
    let retry = (0..d.structure.len())
        .find(|&i| d.key_text(i) == Some("retry"))
        .unwrap();
    assert_eq!(tree::row_tooltip(&d, retry), "upstreams › accounts › retry");
}

#[test]
fn contents2814_groups_of_100_and_10000_with_a_bounded_click() {
    for (count, groups) in [(101, 2), (1204, 13), (10_001, 2)] {
        let items: Vec<String> = (0..count).map(|i| i.to_string()).collect();
        let d = doc(&format!("{{\"a\":[{}]}}", items.join(",")));
        let mut expansion = tree::Expansion::default();
        open(&d, &mut expansion, "a");
        let rows = tree::visible_rows(&d, &expansion);
        assert_eq!(
            rows.len(),
            1 + groups,
            "{count}: one group row per 100 (10,000)"
        );
        let shown = labels(&d, &rows);
        if count == 1204 {
            assert_eq!(shown[1], "  [0 … 99] ");
            assert_eq!(shown[2], "  [100 … 199] ");
            assert_eq!(shown[13], "  [1,200 … 1,203] ");
        }
        // Opening any group adds at most 100 rows.
        expansion.toggle(&rows[1]);
        let opened = tree::visible_rows(&d, &expansion);
        assert!(
            opened.len() - rows.len() <= tree::GROUP,
            "{count}: no click adds more than 100 rows"
        );
    }
    let keys: Vec<String> = (0..150).map(|i| format!("\"/v1/k{i:03}\":{i}")).collect();
    let d = doc(&format!("{{\"paths\":{{{}}}}}", keys.join(",")));
    let mut expansion = tree::Expansion::default();
    open(&d, &mut expansion, "paths");
    let shown = labels(&d, &tree::visible_rows(&d, &expansion));
    assert_eq!(shown[1], "  [/v1/k000 … /v1/k099] 1–100");
    assert_eq!(shown[2], "  [/v1/k100 … /v1/k149] 101–150");
}

#[test]
fn contents2814_group_labels_cost_no_child_walk() {
    let items: Vec<String> = (0..200_000).map(|i| i.to_string()).collect();
    let d = doc(&format!("{{\"a\":[{}]}}", items.join(",")));
    let mut expansion = tree::Expansion::default();
    open(&d, &mut expansion, "a");
    let rows = tree::visible_rows(&d, &expansion);
    assert_eq!(rows.len(), 1 + 20, "positive: 20 groups of 10,000");
    d.child_steps.store(0, std::sync::atomic::Ordering::Relaxed);
    let shown = labels(&d, &rows);
    assert_eq!(shown[20], "  [190,000 … 199,999] ");
    assert_eq!(
        d.child_steps.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "drawing group rows walks no children"
    );
}

#[test]
fn contents2814_children_of_an_opened_group_start_closed() {
    let objects: Vec<String> = (0..150)
        .map(|i| {
            let fields: Vec<String> = (0..20).map(|f| format!("\"f{f}\":{i}")).collect();
            format!("{{{}}}", fields.join(","))
        })
        .collect();
    let d = doc(&format!("{{\"a\":[{}]}}", objects.join(",")));
    let mut expansion = tree::Expansion::default();
    open(&d, &mut expansion, "a");
    let rows = tree::visible_rows(&d, &expansion);
    expansion.toggle(&rows[1]);
    let opened = tree::visible_rows(&d, &expansion);
    assert_eq!(
        opened.len() - rows.len(),
        100,
        "one click adds exactly the group's 100 rows"
    );
}

#[test]
fn contents2814_repeated_keys_open_and_close_independently() {
    let d = doc("{\"x\":{\"a\":1},\"x\":{\"b\":2}}");
    let mut expansion = tree::Expansion::default();
    let rows = tree::visible_rows(&d, &expansion);
    assert_eq!(labels(&d, &rows), ["x 1 key", "  a 1", "x 1 key", "  b 2"]);
    expansion.toggle(&rows[0]);
    assert_eq!(
        labels(&d, &tree::visible_rows(&d, &expansion)),
        ["x 1 key", "x 1 key", "  b 2"],
        "closing the first x leaves the second one open"
    );
}

#[test]
fn contents2814_expansion_is_keyed_by_path_and_survives_a_rebuild() {
    let before = doc("{\"a\":{\"b\":{\"c\":{\"d\":1}}},\"z\":1}");
    let mut expansion = tree::Expansion::default();
    open(&before, &mut expansion, "c");
    assert!(labels(&before, &tree::visible_rows(&before, &expansion))
        .iter()
        .any(|row| row.trim() == "d 1"));
    // A rebuilt document with a new key in front: indices move, paths do not.
    let after = doc("{\"new\":0,\"a\":{\"b\":{\"c\":{\"d\":1}}},\"z\":1}");
    assert!(labels(&after, &tree::visible_rows(&after, &expansion))
        .iter()
        .any(|row| row.trim() == "d 1"));
}
