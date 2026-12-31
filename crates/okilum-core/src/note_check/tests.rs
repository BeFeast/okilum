use super::*;
use crate::obsidian;

fn resolve(target: &str, _wiki: bool) -> (ResolvedLink, LinkState) {
    let status = match target {
        "missing" => LinkStatus::MissingDocument,
        "manual.pdf" | "photo.png" => LinkStatus::MissingFile,
        "#gone" | "#^gone" | "Release notes.md#gone" => LinkStatus::MissingHeading,
        _ => LinkStatus::Resolved,
    };
    let mut state = LinkState::unknown();
    state.status = status;
    state.reason = format!("Missing: {target}");
    let resolved = ResolvedLink {
        url: String::new(),
        status: if matches!(status, LinkStatus::Resolved | LinkStatus::MissingHeading) {
            "resolved"
        } else {
            "unresolved"
        },
        candidates: Vec::new(),
        heading: None,
        reason: None,
    };
    (resolved, state)
}

fn expect(source: &str, expected: &[(usize, &str, &str)]) {
    let findings = check(source, resolve);
    let actual: Vec<_> = findings
        .iter()
        .map(|f| (f.line, &source[f.range.clone()], f.message.as_str()))
        .collect();
    assert_eq!(actual.len(), expected.len(), "{actual:?}");
    for ((line, range, text), (want_line, want_range, message)) in actual.into_iter().zip(expected)
    {
        assert_eq!((line, range), (*want_line, *want_range));
        assert!(
            text.contains(message),
            "{text:?} should contain {message:?}"
        );
    }
}

#[test]
fn missing_links_and_image_in_rtl_crlf_source() {
    expect(
        "# אבג\r\n\r\nאבג [[missing]] [heading](#gone) [[#^gone]]\r\n[file](manual.pdf) ![image](photo.png)\r\nSee [notes](Release notes.md#gone).\r\n",
        &[
            (3, "[[missing]]", "missing"),
            (3, "[heading](#gone)", "#gone"),
            (3, "[[#^gone]]", "#^gone"),
            (4, "[file](manual.pdf)", "manual.pdf"),
            (4, "![image](photo.png)", "photo.png"),
            (5, "[notes](Release notes.md#gone)", "Release notes.md#gone"),
        ],
    );
}

#[test]
fn unclosed_fence_in_container() {
    expect(
        "> ~~~rust\n> example\n",
        &[(1, "~~~", "Unclosed code fence")],
    );
}

#[test]
fn invalid_frontmatter_includes_reason() {
    expect(
        "---\r\n- item\r\n---\r\n",
        &[(1, "---", "key/value mapping")],
    );
}

#[test]
fn short_and_long_table_rows() {
    expect(
        "| Item | Qty |\n| --- | --- |\n| one |\n| two | 2 | extra |\n",
        &[
            (3, "| one |", "1 cell"),
            (4, "| two | 2 | extra |", "3 cells"),
        ],
    );
}

#[test]
fn missing_footnote_definition() {
    expect(
        "אבג[^lost].\r\n",
        &[(1, "[^lost]", "Footnote definition not found")],
    );
}

#[test]
fn missing_reference_definition() {
    expect(
        "See [the report][absent] and [another][].\n",
        &[
            (1, "[the report][absent]", "Reference definition not found"),
            (1, "[another][]", "Reference definition not found"),
        ],
    );
}

#[test]
fn ordinary_project_note_is_clean() {
    let source = r#"---
status: active
tags: [release, planning]
---
# Release plan

Review [the manual][guide], [[overview|the overview]], and the [issue tracker](https://example.org/issues).
The label [draft] is ordinary prose. Use `[[missing]] ![image](photo.png) [^lost]` in examples.

| Owner | Description |
| --- | --- |
| Sam | Ship A \| B |
| Lee | Read [[overview|summary]] |

> ```markdown
> [[missing]]
> ![[photo.png]]
> [^lost]
> ```

The report is ready.[^detail]

[^detail]: The run finished on Friday.

[guide]: overview.md
"#;
    let resolver = |target: &str, wiki| {
        assert!(!target.starts_with("https:"));
        resolve(target, wiki)
    };
    assert_eq!(check(source, resolver), []);
}

#[test]
fn hidden_comments_are_not_reported() {
    expect(
        "%% [[missing]] ![[missing]] [^wip] %%\n\n%%\nאבג [file](manual.pdf)\n| a |\n[x][y]\n%%\n\n%% note %% [heading](#gone)\n",
        &[(9, "[heading](#gone)", "#gone")],
    );
    // A comment between or inside table rows is no row and no cell.
    expect(
        "| a | b |\n|---|---|\n| 1 | %% x | y %% 2 |\n%% later %%\n| 3 | 4 |\n",
        &[],
    );
    // After the closing pipe it is no cell either, and a wrong row stays wrong.
    expect(
        "| a | b |\n|---|---|\n| 1 | 2 | %% note %%\n| 3 | 4 | %% two\nlines %%\n",
        &[],
    );
    expect(
        "| a | b |\n|---|---|\n| 1 | 2 | 3 | %% note %%\n",
        &[(3, "| 1 | 2 | 3 | %% note %%", "3 cells")],
    );
    // In code the marks are text, and a single mark hides nothing.
    expect(
        "`%%` [[missing]] `%%`\n\n100 %% [[missing]]\n",
        &[(1, "[[missing]]", "missing"), (3, "[[missing]]", "missing")],
    );
}

fn reader_source(source: &str) -> String {
    let vault = crate::Vault::from_note_paths([]);
    render::reader_document_from_source(&vault, "note.md", source).rendered
}

#[test]
fn comments_before_a_table_row() {
    let source = "a | b\r\n--- | ---\r\n%% הערה %% | א | ב |\r\n";
    let rendered = reader_source(source);
    assert!(rendered.contains(" | א | ב |"));
    let html = markdown::to_html_with_options(&rendered, &markdown::Options::gfm()).unwrap();
    assert!(
        html.contains("<td>א</td>") && html.contains("<td>ב</td>"),
        "{html}"
    );
    expect(source, &[]);
}

#[test]
fn comment_only_lines_do_not_end_a_table() {
    expect(
        "a | b\n---|---\n1 | 2\n%% hidden %%\n3 | 4 | 5\n",
        &[(5, "3 | 4 | 5", "3 cells")],
    );
}

#[test]
fn a_hidden_prefix_does_not_hide_a_bad_row() {
    expect(
        "%% hidden %%| a | b |\n|---|---|\n%% x %%| 1 |\n",
        &[(3, "%% x %%| 1 |", "1 cell")],
    );
}

#[test]
fn comments_before_definitions() {
    expect(
        "%% note %% [guide]: guide.md\n\n[here][guide]\n\n%% note %% [^n]: text\n\nSee[^n].\n",
        &[],
    );
}

#[test]
fn comments_before_code_fences() {
    expect("%% x %% ```md\n[[missing]]\n```\n", &[]);
}

#[test]
fn comments_preserve_authored_ranges() {
    expect(
        "\u{feff}---\r\ntitle: אב\r\n---\r\n%% א %%\r\n%% ב\r\nג %%[[missing]]%% ד %% [^lost]\r\n",
        &[(6, "[[missing]]", "Missing"), (6, "[^lost]", "Footnote")],
    );
}

#[test]
fn nested_code_and_sized_embeds_in_rtl_notes() {
    let source = concat!(
        "> [!note]+ שלום\r\n> > [!warning]- זהירות\r\n> > טקסט ^block-id\r\n\r\n",
        "- parent\r\n  - child `![[missing]] [^x]`\r\n",
        "    ```md\r\n    [[missing]] [x][y] ![[photo.png]]\r\n    ```\r\n\r\n",
        "שם | תמונה\r\n--- | ---\r\nא | ![[img.png|300]]\r\nב | ![[img.png|300x200]]\r\n",
        "ג | ![[img.png|כותרת]]\r\nד | [[#^block-id|קישור]]\r\n"
    );
    let mut targets = Vec::new();
    let findings = check(source, |target, wiki| {
        targets.push((target.to_owned(), wiki));
        resolve(target, wiki)
    });
    assert_eq!(findings, []);
    assert_eq!(
        targets,
        [
            ("img.png".into(), true),
            ("img.png".into(), true),
            ("img.png".into(), true),
            ("#^block-id".into(), true)
        ]
    );
}

#[test]
fn html_comment_before_a_table_pipe() {
    let source = "a | b\n--- | ---\n<!-- hidden --> | 1 | 2 |\n";
    let html =
        markdown::to_html_with_options(&reader_source(source), &markdown::Options::gfm()).unwrap();
    assert!(
        html.contains("</table>") && !html.contains("<td>"),
        "{html}"
    );
    expect(source, &[]);
}

#[test]
fn adjacent_footnotes_are_not_reference_links() {
    let source = "Text[^a][^b]\r\n\r\n[^a]: First\r\n[^b]: Second\r\n";
    assert_eq!(
        crate::obsidian::rewrite_footnotes(source)
            .matches(crate::obsidian::FOOTNOTE_SCHEME)
            .count(),
        2
    );
    expect(source, &[]);
}

#[test]
fn plain_callout_titles_and_markdown_bodies() {
    let source = "> [!example] [x][y]\n> > [!quote] [[missing]]\n> > [[missing]]\n";
    expect(source, &[(3, "[[missing]]", "Missing")]);
}

#[test]
fn formulas_are_not_markdown_links() {
    let source = "$$\n[[missing]]\n$$\n\n$x[^n]$ [[missing]]\n";
    let rendered = reader_source(source);
    assert!(
        rendered.contains("~~~~math") && rendered.contains(obsidian::MATH_SCHEME),
        "{rendered}"
    );
    expect(source, &[(5, "[[missing]]", "Missing")]);
}

#[test]
fn table_block_id_is_not_an_extra_row() {
    expect("a | b\n---|---\n1 | 2\n^block-id\n", &[]);
}

#[test]
fn trailing_table_metadata_is_not_a_cell() {
    expect("a | b\n---|---\n| 1 | 2 | ^block-id\n", &[]);
    expect(
        "a | b\n---|---\n| 1 | ^block-id\n",
        &[(3, "| 1 | ^block-id", "1 cell")],
    );
    expect(
        "a | b\n---|---\n| 1 | 2 | next ^block-id\n",
        &[(3, "| 1 | 2 | next ^block-id", "3 cells")],
    );
}

#[test]
fn trailing_html_comment_is_not_a_cell() {
    expect("a | b\n---|---\n| 1 | 2 | <!-- x -->\n", &[]);
    expect(
        "a | b\n---|---\n| 1 | 2 | <!-- x --> extra\n",
        &[(3, "| 1 | 2 | <!-- x --> extra", "3 cells")],
    );
}

#[test]
fn consecutive_trailing_comments_are_not_cells() {
    expect("a | b\n---|---\n| 1 | 2 | %% x %% %% y %%\n", &[]);
}

#[test]
fn embeds_in_image_descriptions_are_text() {
    expect(
        "![alt ![[missing]]](image.png) ![[photo.png|300]]\n",
        &[(1, "![[photo.png|300]]", "photo.png")],
    );
}

#[test]
fn adjacent_footnotes_still_report_missing_definitions() {
    expect(
        "Text[^a][^b]\n\n[^a]: First\n",
        &[(1, "[^b]", "Footnote definition not found: b")],
    );
    expect(
        "Text[^a][^b]\n\n[^b]: Second\n",
        &[(1, "[^a]", "Footnote definition not found: a")],
    );
}

#[test]
fn comments_in_nested_table_rows_preserve_real_findings() {
    expect(
        "> [!note]\n> a | b\n> ---|---\n> %%c%% | 1 | [[missing]] |\n",
        &[(4, "[[missing]]", "Missing")],
    );
}

#[test]
fn prose_after_a_table_id_is_not_a_table_row() {
    let source = "a | b\n---|---\n1 | 2\n^block-id\nAfter the table\n";
    let rendered = reader_source(source);
    let html = markdown::to_html_with_options(&rendered, &markdown::Options::gfm()).unwrap();
    assert!(html.contains("<p>After the table</p>"), "{html}");
    expect(source, &[]);
}

#[test]
fn bracketed_prose_followed_by_a_footnote() {
    let source = "[draft][^a]\n\n[^a]: Source\n";
    assert!(reader_source(source).contains(obsidian::FOOTNOTE_SCHEME));
    expect(source, &[]);
}
