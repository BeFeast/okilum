use super::*;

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
