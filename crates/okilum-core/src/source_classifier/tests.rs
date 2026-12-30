use super::*;
use crate::source_projection::{project, Bias, FallbackReason};

fn snapshot(source: &str) -> Snapshot {
    Snapshot::new("synthetic.md", 7, source)
}
fn display(source: &str) -> String {
    let current = snapshot(source);
    let classified = classify(&current);
    project(&current, classified.plan(), &Active::default())
        .unwrap()
        .display()
        .to_owned()
}

#[test]
fn background_refresh_reuses_indexes_through_classification_and_publication() {
    use crate::source_projection::boundary_index::INDEXED_BYTES;
    for bytes in [130 * 1024, MAX_BYTES] {
        let paragraph = format!(
            "Paragraph **bold** e\u{301} 👩\u{200d}💻 {}\r\n\r\n",
            "a".repeat(2048)
        );
        let mut text = paragraph.repeat(bytes / paragraph.len());
        text.push_str(&"z".repeat(bytes - text.len()));
        let original = snapshot(&text);
        let mut previous = RetainedPresentation::new(&classify(&original));
        for (generation, at) in [0, text.rfind("aaaa").unwrap()].into_iter().enumerate() {
            text.replace_range(at..at + 1, "q");
            let current = Snapshot::new("synthetic.md", generation as u64 + 8, text.as_str());
            INDEXED_BYTES.with(|n| n.set(0));
            let cold = classify(&current);
            let cold = RetainedPresentation::new(&cold);
            assert!(
                INDEXED_BYTES.with(|n| n.get()) > bytes,
                "positive control: cold canonical classification and publication segment the note"
            );
            INDEXED_BYTES.with(|n| n.set(0));
            let classified = classify_reusing(&current, Some(&previous));
            let retained = RetainedPresentation::new_reusing(&classified, Some(&previous));
            assert!(
                INDEXED_BYTES.with(|n| n.get()) < 32 * 1024,
                "worker refresh must segment only edited lines, including validation and adoption"
            );
            assert_eq!(retained.styles(), cold.styles());
            let actual = retained.project(&Active::default()).unwrap();
            let expected = cold.project(&Active::default()).unwrap();
            assert_eq!(actual.display(), expected.display());
            assert!(
                !actual.display().contains("**"),
                "Markdown is actually projected"
            );
            previous = retained;
        }
    }
}

#[test]
fn supported_forms_have_exact_authored_display() {
    for (source, expected) in [
        ("", ""),
        ("plain paragraph", "plain paragraph"),
        ("# heading", "heading"),
        ("### **bold** ###", "bold"),
        (
            "**bold** *italic* __under__ _em_ ~~strike~~",
            "bold italic under em strike",
        ),
        ("***nested***", "nested"),
        ("` x ` and `` a ` b ``", " x  and  a ` b "),
        ("[label](https://example.test/a)", "label"),
        ("[[Target]] [[Target|alias]]", "Target alias"),
        ("**b&amp;d** and [a\\]b](target)", "b&amp;d and a\\]b"),
        ("escaped \\*star\\* **bold**", "escaped \\*star\\* bold"),
    ] {
        assert_eq!(display(source), expected, "{source:?}");
    }
}

#[test]
fn semantic_styles_are_raw_canonical_ranges() {
    let current = snapshot("# **é** and [label](dest)");
    let result = classify(&current);
    assert_eq!(
        result.styles_for(&current).unwrap(),
        &[
            StyleSpan {
                range: 2..26,
                style: Style::Heading(1)
            },
            StyleSpan {
                range: 4..6,
                style: Style::Strong
            },
            StyleSpan {
                range: 14..19,
                style: Style::Link
            },
        ]
    );
    let current = snapshot("***nested***");
    let result = classify(&current);
    assert_eq!(
        result.styles_for(&current).unwrap(),
        &[
            StyleSpan {
                range: 1..11,
                style: Style::Emphasis
            },
            StyleSpan {
                range: 3..9,
                style: Style::Strong
            },
        ]
    );
}

#[test]
fn code_block_metric_styles_preserve_literal_bytes_and_container_prefixes() {
    for code in [
        "```csharp\nclass C {}\n```",
        "- ```c#\r\n  class C {}\r\n  ```",
        "> ```cs\n> class C {}\n> ```",
        "- item\n\n      class C {}",
    ] {
        let text = format!("{code}\n\nprose\n");
        let current = snapshot(&text);
        let result = classify(&current);
        let at = text.find("class").unwrap();
        let code_style = result
            .styles_for(&current)
            .unwrap()
            .iter()
            .find(|span| span.style == Style::CodeBlock && span.range.contains(&at))
            .expect("literal code has a code-font metric span");
        assert!(code_style.range.end <= text.find("prose").unwrap());
        assert_eq!(
            display(&text),
            text,
            "font metadata never conceals or rewrites code"
        );
    }
}

#[test]
fn unsupported_and_malformed_blocks_have_positive_neighbor() {
    for unsupported in [
        "```md\n**code**\n```",
        "    **indented**",
        "| a | b |\n|---|---|\n|**x**|y|",
        "![image](url) **bold**",
        "![[embed]] **bold**",
        "title\n=====",
        "<div>**html**</div>",
        "---",
        "**bold** [broken",
        "**bold** `broken",
        "**bold** ~single~",
        "**bold** [label](<a<b.md>)",
        "**bold** [label](<a\nb.md>)",
        "**bold** <https://example.test>",
        "**bold** [[Target|]]",
        "**bold** [[A|B|C]]",
        "**bold** `one\ntwo`",
        "**bold** [[a\\|b]]",
        "**bold** *unfinished",
        "**bold** ==highlight==",
    ] {
        // Place valid neighbor first so a thematic break cannot become frontmatter.
        let source = format!("# neighbor\n\n{unsupported}");
        let expected = format!("neighbor\n\n{unsupported}");
        assert_eq!(display(&source), expected, "unsupported={unsupported:?}");
    }
    assert_eq!(
        display("---\na: **raw**\n---\n\n# neighbor"),
        "---\na: **raw**\n---\n\nneighbor"
    );
    assert_eq!(
        display("+++\na: **raw**\n+++\n\n# neighbor"),
        "+++\na: **raw**\n+++\n\nneighbor"
    );
    let unclosed = "---\na: **raw**\n\n# neighbor";
    assert_eq!(display(unclosed), unclosed);
}

/// #1645: an inline formula conceals its `$` and styles its TeX as Math;
/// money and bare numbers stay exact text while their neighbours render.
#[test]
fn inline_math_is_conservative_and_money_stays_text() {
    let math = |source: &str| -> Vec<String> {
        let snapshot = Snapshot::new("doc", 1, source);
        let classified = classify(&snapshot);
        classified
            .styles_for(&snapshot)
            .unwrap()
            .iter()
            .filter(|s| s.style == Style::Math)
            .map(|s| source[s.range.clone()].to_owned())
            .collect()
    };
    for (source, shown, formulas) in [
        ("**bold** $math$", "bold math", vec!["math"]),
        ("Area $x^2$ here", "Area x^2 here", vec!["x^2"]),
        // TeX subscripts are not emphasis.
        ("$a_i$ and $b_j$", "a_i and b_j", vec!["a_i", "b_j"]),
        ("$a*b*c$", "a*b*c", vec!["a*b*c"]),
        // The issue's financial cases: text, with the rest still rendered.
        (
            "About $1.5k/mo and $2$ **net**",
            "About $1.5k/mo and $2$ net",
            vec![],
        ),
        // A lone `~` keeps its block exact source, as before; still no formula.
        ("~$1.5k/mo and $2$", "~$1.5k/mo and $2$", vec![]),
        ("$5 and $10 *each*", "$5 and $10 each", vec![]),
        ("costs $5,$10", "costs $5,$10", vec![]),
        ("pay $5 and $2$ *now*", "pay $5 and $2$ now", vec![]),
        (
            "between $-3.50$ and $12%$",
            "between $-3.50$ and $12%$",
            vec![],
        ),
        ("$x$5 stays", "$x$5 stays", vec![]),
        // Display math written inline and escapes stay exact.
        ("a $$x$$ b", "a $$x$$ b", vec![]),
        (r"\$x\$ *y*", r"\$x\$ y", vec![]),
        ("`$x$` *y*", "$x$ y", vec![]),
    ] {
        assert_eq!(display(source), shown, "{source:?}");
        assert_eq!(math(source), formulas, "{source:?}");
    }
    // A multi-line display block keeps its exact source.
    let block = "$$\na*b*c\n$$";
    assert_eq!(display(block), block);
    // A caret on the formula reveals both delimiters, nothing else.
    let source = "*x* and $y^2$";
    let snapshot = Snapshot::new("doc", 1, source);
    let retained = RetainedPresentation::new(&classify(&snapshot));
    let caret = source.find('y').unwrap();
    let revealed = retained
        .project(&Active {
            selection: Some(caret..caret),
            composition: None,
        })
        .unwrap();
    assert_eq!(revealed.display(), "x and $y^2$");
}

#[test]
fn containers_project_inline_and_keep_container_syntax_visible() {
    for (source, expected) in [
        ("> **quote**", "> quote"),
        ("- **list**", "- list"),
        ("10) **ten**", "10) ten"),
        (
            "1. *one*\n   - `two`\n     > **three** [[T|alias]]",
            "1. one\n   - two\n     > three alias",
        ),
        (
            "- [ ] task **b**\n- [x] done ~~s~~",
            "- [ ] task b\n- [x] done s",
        ),
        ("> a **b\n> c** d\nlazy *x*", "> a b\n> c d\nlazy x"),
        ("> # **T**\n> [l](d)", "> T\n> l"),
        ("-\t**tab**", "-\ttab"),
        ("\u{feff}- **a**\r\n> *b*\r\n", "\u{feff}- a\r\n> b\r\n"),
        (
            "- **привет** *שָׁלוֹם* e\u{301} 😀",
            "- привет שָׁלוֹם e\u{301} 😀",
        ),
        // Unsupported blocks inside containers stay exact; siblings project.
        (
            "- **a**\n\n      code **x**\n- *b*",
            "- a\n\n      code **x**\n- b",
        ),
        ("> ```\n> **x**\n> ```\n> *y*", "> ```\n> **x**\n> ```\n> y"),
        (
            "> | a |\n> |---|\n> | **x** |",
            "> | a |\n> |---|\n> | **x** |",
        ),
        (
            "> title **x**\n> ===\n\n- *y*",
            "> title **x**\n> ===\n\n- y",
        ),
        ("- **a** ![i](x)\n- *b*", "- **a** ![i](x)\n- b"),
    ] {
        assert_eq!(display(source), expected, "{source:?}");
    }
    let source = "- [[yes]]\n> [[also]]";
    let current = snapshot(source);
    let targets: Vec<_> = classify(&current)
        .links_for(&current)
        .unwrap()
        .iter()
        .map(|link| link.target.clone())
        .collect();
    assert_eq!(targets, ["yes", "also"]);
}

#[test]
fn resolved_references_and_wrapped_labels_project_and_definitions_stay_quiet() {
    let source = "[full][Id] [Id][] [Id] [raw][nope]\n[wrapped\nlabel](dest)\n\n[Id]: /x \"t\"\n   [two]: y\n";
    let current = snapshot(source);
    let result = classify(&current);
    // The unresolved reference stays as written; its resolved neighbours
    // render (#1092).
    assert_eq!(
        project(&current, result.plan(), &Active::default())
            .unwrap()
            .display(),
        "full Id Id [raw][nope]\nwrapped\nlabel\n\n[Id]: /x \"t\"\n   [two]: y\n"
    );
    let source =
        "[full][Id] [Id][] [Id]\n[wrapped\r\nlabel](dest)\r\n\r\n[Id]: /x \"t\"\r\n   [two]: y\r\n";
    let current = snapshot(source);
    let result = classify(&current);
    assert_eq!(
        project(&current, result.plan(), &Active::default())
            .unwrap()
            .display(),
        "full Id Id\nwrapped\r\nlabel\r\n\r\n[Id]: /x \"t\"\r\n   [two]: y\r\n"
    );
    let links = result.links_for(&current).unwrap();
    let targets: Vec<_> = links.iter().map(|l| l.target.as_str()).collect();
    assert_eq!(targets, ["/x", "/x", "/x", "dest"]);
    assert_eq!(&source[links[3].label.clone()], "wrapped\r\nlabel");
    let quiet: Vec<_> = result
        .styles_for(&current)
        .unwrap()
        .iter()
        .filter(|s| s.style == Style::Definition)
        .map(|s| &source[s.range.clone()])
        .collect();
    assert_eq!(quiet, ["[Id]: /x \"t\"", "   [two]: y"]);
    // A wrapped label must not style the next quote prefix.
    assert_eq!(display("> [a\n> b](d)"), "> [a\n> b](d)");
    assert_eq!(display("- [a\n  b](d)"), "- a\n  b");
}

#[test]
fn an_unresolved_reference_does_not_keep_its_resolved_neighbours_raw() {
    // The #1092 minimal note: every resolved use renders, the unresolved one
    // stays as written, before or after the definition.
    let source = "[docs][Id], [Id][], [Id], [docs][ID]\n[nothing][Missing]\n\n[Id]: https://example.com/after\n\n[again][Id]\n\nControl **bold**\n";
    let current = snapshot(source);
    let result = classify(&current);
    assert_eq!(
        project(&current, result.plan(), &Active::default())
            .unwrap()
            .display(),
        "docs, Id, Id, docs\n[nothing][Missing]\n\n[Id]: https://example.com/after\n\nagain\n\nControl bold\n"
    );
    let targets: Vec<_> = result
        .links_for(&current)
        .unwrap()
        .iter()
        .map(|link| link.target.clone())
        .collect();
    assert_eq!(targets, ["https://example.com/after"; 5]);
    // Next to an unresolved reference, formatting renders and the reference
    // stays as written: plain text, as in CommonMark and Obsidian.
    assert_eq!(display("**bold** [ref][id]"), "bold [ref][id]");
    // Control: a malformed inline link, a footnote, an embed or a wikilink
    // left as text still keeps its whole block Source, formatting included.
    for raw in [
        "[docs](http://x **bold**\n",
        "see [a](b c) **bold**\n",
        "[^1] **bold**\n",
        "![[embed]] **bold**\n",
        "[[unclosed **bold**\n",
        // Footnotes, also when `[^a]: …` parses as a link definition (#1092).
        "**bold** [^a]\n\n[^a]: Alpha.\n",
        "**bold** ^[inline note]\n",
    ] {
        assert_eq!(display(raw), raw, "{raw:?}");
    }
}

#[test]
fn line_endings_unicode_and_raw_spaces_survive() {
    for (source, expected) in [
        (
            "\u{feff}# כותרת 🧠\r\n\r\né **жир**\r\n",
            "\u{feff}כותרת 🧠\r\n\r\né жир\r\n",
        ),
        ("#\tTitle\n\ntext\t**bold**", "Title\n\ntext\tbold"),
        ("**one\r\ntwo**", "one\r\ntwo"),
        ("plain\r\n**two**", "plain\r\ntwo"),
        ("  # heading  ", "  heading  "),
        ("**e\u{301}**", "e\u{301}"),
        ("**👩‍👩‍👧‍👦**", "👩‍👩‍👧‍👦"),
    ] {
        assert_eq!(display(source), expected, "{source:?}");
    }
    for source in ["**one**\r# two", "**a\0b** [x](d)"] {
        let current = snapshot(source);
        let result = classify(&current);
        assert_eq!(result.reasons(), &[SourceReason::ParserCoordinates]);
        assert_eq!(display(source), source);
    }
}

#[test]
fn grapheme_join_is_exact_source_fallback() {
    let source = "🇦**🇧**";
    let current = snapshot(source);
    let result = classify(&current);
    assert_eq!(result.reasons(), &[SourceReason::ProjectionBoundary]);
    assert_eq!(display(source), source);
}

#[test]
fn active_selection_and_composition_reveal_complete_blocks() {
    let source = "# title\n\n**bold** and [[target|label]]";
    let current = snapshot(source);
    let result = classify(&current);
    for active in [
        Active {
            selection: Some(12..12),
            composition: None,
        },
        Active {
            selection: None,
            composition: Some(11..14),
        },
    ] {
        let projection = project(&current, result.plan(), &active).unwrap();
        assert_eq!(
            projection.display(),
            "title\n\n**bold** and [[target|label]]"
        );
    }
    let projection = project(&current, result.plan(), &Active::default()).unwrap();
    assert_eq!(projection.display(), "title\n\nbold and label");
    assert_eq!(
        projection
            .display_to_source(&current, 0, Bias::Left)
            .unwrap(),
        0
    );
    assert_eq!(
        projection
            .display_to_source(&current, 0, Bias::Right)
            .unwrap(),
        2
    );
    assert_eq!(current.copy_source(9..17).unwrap(), "**bold**");
}

#[test]
fn styles_and_projection_reject_every_stale_identity() {
    let source = "**bold**";
    let original = snapshot(source);
    let result = classify(&original);
    for current in [
        Snapshot::new("other.md", 7, source),
        Snapshot::new("synthetic.md", 8, source),
        snapshot("**changed**"),
    ] {
        assert_eq!(result.styles_for(&current), Err(MapError::StaleSnapshot));
        let fallback = project(&current, result.plan(), &Active::default()).unwrap_err();
        assert_eq!(fallback.reason, FallbackReason::StaleSnapshot);
        assert_eq!(fallback.source(), current.source());
    }
}

#[test]
fn input_and_structure_limits_preserve_exact_source() {
    let at_limit = format!("# {}", "a".repeat(MAX_BYTES - 2));
    assert_eq!(display(&at_limit), &at_limit[2..]);
    let over = "a".repeat(MAX_BYTES + 1);
    assert_eq!(
        classify(&snapshot(&over)).reasons(),
        &[SourceReason::InputLimit]
    );
    // Classification and native projection now share the same byte ceiling.
    // Oversized bytes travel through SourceFallback, not a projected identity map.
    let current = snapshot(&over);
    let rejected = project(&current, classify(&current).plan(), &Active::default()).unwrap_err();
    assert_eq!(rejected.reason, FallbackReason::SourceLimit);
    assert_eq!(rejected.source(), over);
    let nodes = "**x** ".repeat(1500);
    assert_eq!(
        classify(&snapshot(&nodes)).reasons(),
        &[SourceReason::StructureLimit]
    );
    assert_eq!(display(&nodes), nodes);
    let deep = format!("{}x", "> ".repeat(MAX_DEPTH + 2));
    assert_eq!(
        classify(&snapshot(&deep)).reasons(),
        &[SourceReason::StructureLimit]
    );
    assert_eq!(display(&deep), deep);
}

#[test]
fn generated_syntax_has_independent_source_edit_and_mapping_oracle() {
    for count in 1..65 {
        let labels: Vec<_> = (0..count).map(|i| format!("word{i}")).collect();
        let source = labels
            .iter()
            .map(|label| format!("**{label}**"))
            .collect::<Vec<_>>()
            .join(" ");
        let expected = labels.join(" ");
        let current = snapshot(&source);
        let result = classify(&current);
        let projection = project(&current, result.plan(), &Active::default()).unwrap();
        assert_eq!(projection.display(), expected);
        for offset in 0..=expected.len() {
            for bias in [Bias::Left, Bias::Right] {
                let raw = projection
                    .display_to_source(&current, offset, bias)
                    .unwrap();
                assert_eq!(projection.source_to_display(&current, raw).unwrap(), offset);
            }
        }
        let changed = current
            .replace_source(&current, 2..7, "replacement")
            .unwrap();
        assert_eq!(changed.source(), format!("**replacement{}", &source[7..]));
        assert_eq!(current.copy_source(0..source.len()).unwrap(), source);
    }
}

#[test]
fn caret_in_authored_indentation_reveals_heading() {
    let current = snapshot("  # heading");
    let result = classify(&current);
    let active = Active {
        selection: Some(0..0),
        composition: None,
    };
    assert_eq!(
        project(&current, result.plan(), &active).unwrap().display(),
        current.source()
    );
}

#[test]
fn range_limit_has_a_positive_below_limit_control() {
    let block = format!("{}x{}", "*".repeat(58), "*".repeat(58));
    let below = vec![block.as_str(); 69].join("\n\n");
    assert_eq!(display(&below), vec!["x"; 69].join("\n\n"));
    let over = vec![block.as_str(); 70].join("\n\n");
    assert_eq!(
        classify(&snapshot(&over)).reasons(),
        &[SourceReason::StructureLimit]
    );
    assert_eq!(display(&over), over);
}

#[test]
fn open_link_descriptors_preserve_raw_unicode_ranges_and_snapshot_identity() {
    let raw = "\u{feff}# Header\r\n\r\n[[ notes/План.md |😀 alias]] [local](../notes/space%20name.md)\r\n";
    let snap = snapshot(raw);
    let result = classify(&snap);
    let links = result.links_for(&snap).unwrap();
    assert_eq!(links.len(), 2);
    assert_eq!(&raw[links[0].range.clone()], "[[ notes/План.md |😀 alias]]");
    assert_eq!(&raw[links[0].label.clone()], "😀 alias");
    assert_eq!(links[0].target, " notes/План.md ");
    assert!(links[0].wiki);
    assert_eq!(links[1].target, "../notes/space%20name.md");
    assert!(!links[1].wiki);
    assert_eq!(display(raw), "\u{feff}Header\r\n\r\n😀 alias local\r\n");
    assert!(result
        .links_for(&Snapshot::new("other.md", 7, raw))
        .is_err());
    assert!(result
        .links_for(&Snapshot::new("synthetic.md", 8, raw))
        .is_err());
}

#[test]
fn open_link_descriptors_never_escape_rejected_blocks_or_global_caps() {
    for rejected in [
        "> ```\n> [[no]]\n> ```",
        "- [[no]] ![image](x)",
        "```\n[[no]]\n```",
        "[[no]] ![image](x)",
        "[**nested**](x.md)",
        "[ref][missing]\n\n[id]: x.md",
    ] {
        let raw = format!("{rejected}\n\n[[yes]]\n");
        let snap = snapshot(&raw);
        let result = classify(&snap);
        let links = result.links_for(&snap).unwrap();
        assert_eq!(links.len(), 1, "{rejected}");
        assert_eq!(links[0].target, "yes", "positive accepted neighbor");
    }
    for raw in [
        format!("[[x]]{}", "a".repeat(MAX_BYTES)),
        "[[x]] ".repeat(MAX_NODES),
        "[[x]]\rbroken".into(),
    ] {
        let snap = snapshot(&raw);
        assert!(classify(&snap).links_for(&snap).unwrap().is_empty());
    }
}

#[test]
fn heading_navigation_uses_exact_raw_atx_offsets_and_reader_normalization() {
    let raw = "\u{feff}---\r\ntype: Note\r\n---\r\n# Origin\r\n\r\n## **Decision** `C#` 😀 ###\r\nBody\r\n";
    let c = classify(&snapshot(raw));
    assert_eq!(
        c.heading_offset("  decision   C# 😀  "),
        Ok(raw.find("## **Decision").unwrap())
    );
    assert!(c.heading_offset("decision-c#-😀").is_err());
    assert!(c.heading_offset("absent").is_err());
}

#[test]
fn heading_navigation_refuses_duplicates_and_unsupported_targets() {
    let c = classify(&snapshot("# **Same**\n\n# same\n"));
    assert!(c
        .heading_offset("SAME")
        .unwrap_err()
        .to_ascii_lowercase()
        .contains("multiple"));
    let c = classify(&snapshot(
        "# Same\n\n# [**Same**](https://example.com) extra\n",
    ));
    assert!(c.heading_offset("Same extra").is_err());
    let c = classify(&snapshot(
        "# Same extra\n\n# [**Same**](https://example.com) extra\n",
    ));
    assert!(c
        .heading_offset("Same extra")
        .unwrap_err()
        .to_ascii_lowercase()
        .contains("multiple"));
    for raw in [
        "```\n# Hidden\n```\n",
        "> # Hidden\n",
        "Hidden\n======\n",
        "---\nheading: Hidden\n---\n",
        "    # Hidden\n",
    ] {
        assert!(classify(&snapshot(raw)).heading_offset("Hidden").is_err());
    }
    let raw = format!("# Huge\n{}", "x".repeat(MAX_BYTES));
    assert!(classify(&snapshot(&raw))
        .heading_offset("Huge")
        .unwrap_err()
        .contains("1 MiB"));
}

#[test]
fn wikilink_whitespace_preserves_source_and_reveals_exact_syntax() {
    for (raw, expected, target) in [
        ("[[Target|alias ]]", "alias", "Target"),
        ("[[Target| alias ]]", "alias", "Target"),
        ("[[ Target#Heading | alias ]]", "alias", " Target#Heading "),
        ("[[Target#^block| שם ]]", "שם", "Target#^block"),
        ("[[ Target ]]", "Target", " Target "),
        ("[[Target|\talias\t]]", "alias", "Target"),
    ] {
        let snap = snapshot(raw);
        let classified = classify(&snap);
        assert_eq!(display(raw), expected, "{raw:?}");
        let links = classified.links_for(&snap).unwrap();
        assert_eq!(links.len(), 1, "{raw:?}");
        assert_eq!(&raw[links[0].label.clone()], expected);
        assert_eq!(links[0].target, target);
        assert_eq!(snap.copy_source(0..raw.len()).unwrap(), raw);
        let active = Active {
            selection: Some(links[0].label.start..links[0].label.start),
            composition: None,
        };
        assert_eq!(
            project(&snap, classified.plan(), &active)
                .unwrap()
                .display(),
            raw
        );
    }
}

#[test]
fn breaks_and_br_rows_keep_prose_projected_with_exact_source() {
    // #3259: a <br> row conceals its tag and stays an empty row; a row-edge
    // tag and a backslash break conceal; a mid-row tag stays for the shell
    // overlay to draw as a line break; trailing-space breaks keep their bytes.
    for (source, expected) in [
        ("**a**<br>b", "a<br>b"),
        ("**a**<br>\nb", "a\nb"),
        ("**a**\n<BR />b", "a\nb"),
        ("**a**\\\nb", "a\nb"),
        ("**a**  \nb", "a  \nb"),
        ("x\n\n<br>\n\ny", "x\n\n\n\ny"),
        ("x\n\n<br />\n<br/>\n\ny", "x\n\n\n\n\ny"),
        ("**a** &nbsp; &#38;", "a &nbsp; &#38;"),
    ] {
        assert_eq!(display(source), expected, "{source:?}");
    }
    // Positive control: any other raw HTML keeps its whole block Source.
    assert_eq!(display("**a**<b>b</b>"), "**a**<b>b</b>");
    assert_eq!(display("x\n\n<div>\n\ny"), "x\n\n<div>\n\ny");
}

#[test]
fn break_tags_and_character_references_are_recognised_exactly() {
    for (text, len) in [
        ("<br>", Some(4)),
        ("<BR/>x", Some(5)),
        ("<br  />", Some(7)),
        ("<bra>", None),
        ("<br", None),
        ("<b>", None),
    ] {
        assert_eq!(break_tag(text), len, "{text:?}");
    }
    for (text, decoded) in [
        ("&nbsp;x", Some((6, "\u{a0}"))),
        ("&amp;", Some((5, "&"))),
        ("&#38;", Some((5, "&"))),
        ("&#x2014;", Some((8, "—"))),
        ("&copy;", Some((6, "©"))),
        ("&nosuch;", None),
        ("&#10;", None),
        ("&amp", None),
        ("& amp;", None),
    ] {
        assert_eq!(
            character_reference(text),
            decoded.map(|(n, s)| (n, s.to_owned())),
            "{text:?}"
        );
    }
}

#[test]
fn issue3487_inline_tags_match_facets_on_the_same_fixture() {
    let fixture = concat!(
        "# Heading\n\n",
        "Tag #project/alpha, #inline-tag and #v2 here.\n\n",
        "Not tags: #123 `#code` foo#bar [#inlink](https://example.com) ",
        "[link](https://example.com/#frag) [[Note#sec]]\n\n",
        "```md\n#fenced\n```\n",
    );
    let source = Snapshot::new("tags", 1, fixture);
    let classified = classify(&source);
    let mut classified_tags: Vec<String> = classified
        .styles_for(&source)
        .unwrap()
        .iter()
        .filter(|span| span.style == Style::Tag)
        .map(|span| {
            fixture[span.range.clone()]
                .trim_start_matches('#')
                .to_lowercase()
        })
        .collect();
    classified_tags.sort();
    classified_tags.dedup();
    let facets = crate::facets::extract(fixture);
    assert_eq!(classified_tags, facets.tags);
    assert_eq!(classified_tags, vec!["inline-tag", "project/alpha", "v2"]);
}

#[test]
fn issue4538_angle_bracket_links_project_reveal_and_match_reader_parsing() {
    for (source, expected_display, expected_label) in [
        (
            "[Missing Folder](Nope/)",
            "Missing Folder",
            "Missing Folder",
        ),
        ("[Live Target](<LiveFolder/>)", "Live Target", "Live Target"),
        ("[a b](<a b.md>)", "a b", "a b"),
        ("[X(Y)](<X(Y)/>)", "X(Y)", "X(Y)"),
        ("[Web](<https://example.test/a b>)", "Web", "Web"),
        ("[Titled](<a b.md> \"My title\")", "Titled", "Titled"),
        ("[Single](<a b.md> 'Single title')", "Single", "Single"),
        (
            "[Paren title](<a b.md> (Paren title))",
            "Paren title",
            "Paren title",
        ),
        (
            "[Plain titled](dest.md \"Plain title\")",
            "Plain titled",
            "Plain titled",
        ),
        ("[Parens](a(b)c)", "Parens", "Parens"),
        ("[Escaped](a\\)b)", "Escaped", "Escaped"),
    ] {
        let snap = snapshot(source);
        let classified = classify(&snap);
        assert_eq!(display(source), expected_display, "{source:?}");
        let links = classified.links_for(&snap).unwrap();
        assert_eq!(links.len(), 1, "{source:?}");
        assert_eq!(
            &source[links[0].label.clone()],
            expected_label,
            "{source:?}"
        );
        assert_eq!(links[0].range, 0..source.len(), "{source:?}");
        assert!(!links[0].wiki, "{source:?}");
        let reader_links = crate::document_links::parse(source);
        assert_eq!(reader_links.len(), 1, "{source:?}");
        assert_eq!(links[0].target, reader_links[0].target, "{source:?}");
        assert!(
            classified
                .styles_for(&snap)
                .unwrap()
                .iter()
                .any(|s| s.style == Style::Link && s.range == links[0].label),
            "{source:?}"
        );
        let active = Active {
            selection: Some(links[0].label.start..links[0].label.start),
            composition: None,
        };
        assert_eq!(
            project(&snap, classified.plan(), &active)
                .unwrap()
                .display(),
            source,
            "caret on link must reveal exact source: {source:?}"
        );
        assert_eq!(snap.copy_source(0..source.len()).unwrap(), source);
    }

    // Reference link whose definition uses angle brackets with spaces.
    let ref_source = "[a b][sp]\n\n[sp]: <a b.md>\n";
    let ref_snap = snapshot(ref_source);
    let ref_classified = classify(&ref_snap);
    assert_eq!(display(ref_source), "a b\n\n[sp]: <a b.md>\n");
    let ref_links = ref_classified.links_for(&ref_snap).unwrap();
    assert_eq!(ref_links.len(), 1);
    assert_eq!(
        ref_links[0].target,
        crate::document_links::parse(ref_source)[0].target
    );

    // Non-links must stay text and emit no NoteLink.
    for (raw, expected_display) in [
        ("`[a b](<a b.md>)`", "[a b](<a b.md>)"),
        ("```\n[a b](<a b.md>)\n```", "```\n[a b](<a b.md>)\n```"),
        ("\\[a b](<a b.md>)", "\\[a b](<a b.md>)"),
        ("[a b](<a\nb.md>)", "[a b](<a\nb.md>)"),
        ("[a b](<a<b.md>)", "[a b](<a<b.md>)"),
        ("[a b](<>)", "[a b](<>)"),
    ] {
        let snap = snapshot(raw);
        let classified = classify(&snap);
        assert_eq!(display(raw), expected_display, "{raw:?}");
        assert!(
            classified.links_for(&snap).unwrap().is_empty(),
            "non-link must not produce a NoteLink: {raw:?}"
        );
    }
}
