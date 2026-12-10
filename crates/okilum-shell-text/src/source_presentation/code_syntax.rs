//! Theme-independent code captures, computed only by the background worker.
use super::*;
use gpui::SharedString;
use gpui_base::input::HighlightStyleResolver;
use gpui_component::highlighter::{HighlightTheme, SyntaxHighlighter};
use gpui_component::Rope;

type Captures = Vec<(Range<usize>, SharedString)>;

#[derive(Default)]
pub struct CodeSyntax {
    source: Option<SourceSnapshot>,
    spans: Captures,
    ranges: Vec<Range<usize>>,
    // Local coordinates, reusable only inside a current retained CodeBlock.
    blocks: HashMap<Arc<str>, Option<Captures>>,
}

impl CodeSyntax {
    pub fn new(source: &SourceSnapshot, classified: &Classification) -> Self {
        super::code_languages::install();
        if source.text.len() > source_classifier::MAX_BYTES {
            return Self::default();
        }
        let snapshot = core_snapshot(source);
        let blocks: Vec<_> = classified
            .styles_for(&snapshot)
            .unwrap_or_default()
            .iter()
            .filter(|style| style.style == Style::CodeBlock)
            .map(|style| style.range.clone())
            .collect();
        if blocks.is_empty() {
            return Self::default();
        }

        // Parse a same-length copy with lowercase language names. The registry
        // owns only the fixed aliases installed by the app, never authored keys.
        // ASCII lowercasing preserves every byte offset and authored source.
        let mut parsing_text = None;
        for marker in classified
            .decorations_for(&snapshot)
            .unwrap_or_default()
            .iter()
            .filter(|marker| {
                matches!(
                    marker.kind,
                    source_classifier::decorations::Kind::CodeBlock { fenced: true }
                )
            })
        {
            let Some(header) = source
                .text
                .get(marker.range.clone())
                .and_then(|s| s.lines().next())
            else {
                continue;
            };
            let Some(start) = header.find(['`', '~']) else {
                continue;
            };
            let fence = header.as_bytes()[start];
            let width = header.as_bytes()[start..]
                .iter()
                .take_while(|b| **b == fence)
                .count();
            if width < 3 {
                continue;
            }
            let info = &header[start + width..];
            let Some(authored) = info.split_whitespace().next() else {
                continue;
            };
            if authored.bytes().any(|byte| byte.is_ascii_uppercase()) {
                let language_start =
                    marker.range.start + start + width + info.len() - info.trim_start().len();
                parsing_text
                    .get_or_insert_with(|| source.text.to_string())
                    .replace_range(
                        language_start..language_start + authored.len(),
                        &authored.to_ascii_lowercase(),
                    );
            }
        }

        let text = Rope::from_str(parsing_text.as_deref().unwrap_or(&source.text));
        let mut highlighter = SyntaxHighlighter::new("markdown");
        highlighter.update(None, &text, None);
        let mut spans = Vec::new();
        'captures: for (range, name) in highlighter.semantic_spans(&(0..source.text.len())) {
            let first = blocks.partition_point(|block| block.end <= range.start);
            for block in blocks[first..]
                .iter()
                .take_while(|block| block.start < range.end)
            {
                let clipped = range.start.max(block.start)..range.end.min(block.end);
                if clipped.is_empty() {
                    continue;
                }
                if spans.len() == source_classifier::MAX_STYLES_AND_REASONS {
                    break 'captures;
                }
                spans.push((clipped, name.clone()));
            }
        }
        let mut local_blocks: HashMap<Arc<str>, Option<Captures>> = HashMap::new();
        let mut ordered_spans = Vec::with_capacity(spans.len());
        for block in &blocks {
            let captures: Captures = spans
                .iter()
                .filter(|(r, _)| block.start <= r.start && r.end <= block.end)
                .map(|(r, name)| (r.start - block.start..r.end - block.start, name.clone()))
                .collect();
            // Host captures precede all injected-language captures in the
            // parser's output. Normalize both exact and retained publications
            // to block order, preserving precedence within each block, so a
            // prose edit cannot reorder unchanged metric-style inventories.
            ordered_spans.extend(
                captures
                    .iter()
                    .map(|(r, name)| (block.start + r.start..block.start + r.end, name.clone())),
            );
            let bytes: Arc<str> = source.text[block.clone()].into();
            match local_blocks.entry(bytes) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(Some(captures));
                }
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    if entry.get().as_ref() != Some(&captures) {
                        entry.insert(None);
                    }
                }
            }
        }
        Self {
            source: Some(source.clone()),
            spans: ordered_spans,
            ranges: blocks,
            blocks: local_blocks,
        }
    }

    #[cfg(test)]
    pub fn project(
        &self,
        source: &SourceSnapshot,
        map: &impl PresentationMap,
        theme: &HighlightTheme,
        styles: &mut Vec<ProjectionStyle>,
    ) {
        self.project_retained(source, map, theme, styles, None);
    }

    pub fn project_retained(
        &self,
        source: &SourceSnapshot,
        map: &impl PresentationMap,
        theme: &HighlightTheme,
        styles: &mut Vec<ProjectionStyle>,
        retained: Option<&RetainedPresentation>,
    ) {
        let Some(old) = &self.source else {
            return;
        };
        let exact = old.stamp == source.stamp && old.text == source.text;
        let current = if exact {
            None
        } else {
            let Some(current) = retained.filter(|r| {
                old.stamp.document == source.stamp.document
                    && old.stamp.generation < source.stamp.generation
                    && r.snapshot() == &core_snapshot(source)
            }) else {
                return;
            };
            Some(current)
        };
        let mut append = |range: Range<usize>, name: &SharedString| {
            if styles.len() >= source_classifier::MAX_STYLES_AND_REASONS {
                return;
            }
            let (Some(start), Some(end)) = (map.map_source(range.start), map.map_source(range.end))
            else {
                return;
            };
            let Some(style) = theme.style(name) else {
                return;
            };
            if start < end {
                styles.push(ProjectionStyle {
                    range: ProjectedByte(start)..ProjectedByte(end),
                    font_family: None,
                    color: style.color,
                    bold: style
                        .font_weight
                        .is_some_and(|w| w >= gpui::FontWeight::BOLD),
                    italic: style.font_style == Some(gpui::FontStyle::Italic),
                    strikethrough: style.strikethrough.is_some(),
                });
            }
        };
        if let Some(current) = current {
            if source.text.is_native() {
                let Some(edit) = source.text.edit_since(old.text.id()) else {
                    return;
                };
                for block in &self.ranges {
                    let mapped = if block.end <= edit.old.start {
                        Some(block.clone())
                    } else if block.start >= edit.old.end {
                        Some(edit.forward(block.start)..edit.forward(block.end))
                    } else {
                        None
                    };
                    let Some(mapped) = mapped.filter(|range| {
                        current
                            .styles()
                            .iter()
                            .any(|s| s.style == Style::CodeBlock && &s.range == range)
                    }) else {
                        continue;
                    };
                    for (range, name) in self
                        .spans
                        .iter()
                        .filter(|(r, _)| block.start <= r.start && r.end <= block.end)
                    {
                        append(
                            mapped.start + range.start - block.start
                                ..mapped.start + range.end - block.start,
                            name,
                        );
                    }
                }
                return;
            }
            // An old parser tree is never applied to a new source snapshot.
            // The current retained classification proves each literal code block;
            // only identical bytes may carry its independent local captures.
            for block in current
                .styles()
                .iter()
                .filter(|s| s.style == Style::CodeBlock)
            {
                let Some(bytes) = source.text.get(block.range.clone()) else {
                    continue;
                };
                let Some(Some(captures)) = self.blocks.get(bytes) else {
                    continue;
                };
                for (range, name) in captures {
                    append(
                        block.range.start + range.start..block.range.start + range.end,
                        name,
                    );
                }
            }
        } else {
            for (range, name) in &self.spans {
                append(range.clone(), name);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_component::highlighter::LanguageRegistry;
    use gpui_component::input::projection::SourceStamp;

    fn source(text: String) -> SourceSnapshot {
        SourceSnapshot {
            stamp: SourceStamp {
                document: 1991,
                generation: 1,
            },
            text: text.into(),
        }
    }

    #[test]
    fn authored_language_casing_never_grows_the_global_registry() {
        super::super::code_languages::install();
        let registry_names = || {
            let mut names: Vec<_> = LanguageRegistry::singleton()
                .languages()
                .iter()
                .map(ToString::to_string)
                .collect();
            names.sort();
            names
        };
        let before = registry_names();
        for revision in 0..2 {
            for mask in 0u8..16 {
                let language: String = "javascript"
                    .bytes()
                    .enumerate()
                    .map(|(index, byte)| {
                        char::from(if index < 4 && mask & (1u8 << index) != 0 {
                            byte.to_ascii_uppercase()
                        } else {
                            byte
                        })
                    })
                    .collect();
                let text = format!("# Heading\n\n```{language}\nconst value = 7;\n```\n");
                let mut note = source(text.clone());
                note.stamp.generation = revision * 16 + u64::from(mask) + 1;
                let at = text.find("const").unwrap();
                let provider = CachedProvider::classify(note.clone());
                assert!(
                    provider
                        .syntax
                        .spans
                        .iter()
                        .any(|(range, name)| { range.contains(&at) && name.as_ref() == "keyword" }),
                    "positive control: {language} is actually highlighted"
                );
                assert_eq!(&*provider.source().text, text);
            }
        }
        assert_eq!(registry_names(), before);
    }

    #[test]
    fn csharp_aliases_and_popular_code_match_reader_colors_in_both_themes() {
        for (language, body) in [
            ("csharp", "class Demo { public int N = 7; }\n"),
            ("c#", "class Demo { public int N = 7; }\n"),
            ("cs", "class Demo { public int N = 7; }\n"),
            ("C#", "class Demo { public int N = 7; }\n"),
            ("cShArP", "class Demo { public int N = 7; }\n"),
            ("rust", "fn run() { let value = 7; }\n"),
            ("RuSt", "fn run() { let value = 7; }\n"),
            ("python", "def run():\n    return 7\n"),
            ("PyThOn", "def run():\n    return 7\n"),
            ("js", "const value = 7;\n"),
            ("JaVaScRiPt", "const value = 7;\n"),
        ] {
            let note = source(format!("# Heading\n\n```{language}\n{body}```\n\nprose\n"));
            let provider = Arc::new(CachedProvider::classify(note.clone()));
            let config = LanguageRegistry::singleton()
                .language(&okilum_core::code_language::canonical(language))
                .expect("positive control: tested language grammar is registered");
            assert!(
                !config.highlights.trim().is_empty(),
                "positive control: {language} has a nonempty highlight query"
            );
            let at = note.text.find(body).unwrap();
            let active = ActiveSource {
                anchor: SourceByte(at),
                head: SourceByte(at),
                ..Default::default()
            };
            for theme in [
                HighlightTheme::default_light(),
                HighlightTheme::default_dark(),
            ] {
                let mut reader =
                    SyntaxHighlighter::new(&okilum_core::code_language::canonical(language));
                reader.update(None, &Rope::from_str(body), None);
                let expected = reader
                    .styles(&(0..body.len()), &*theme)
                    .into_iter()
                    .find_map(|(range, style)| range.contains(&0).then_some(style.color).flatten())
                    .unwrap_or_else(|| {
                        panic!("positive control: Reader colors {language} keyword")
                    });
                let colors = ProjectionColors {
                    headings: [gpui::rgb(0).into(); 6],
                    link: gpui::rgb(0).into(),
                    accent: gpui::rgb(0).into(),
                    muted: gpui::rgb(0).into(),
                    decorations: Default::default(),
                };
                let projection = provider
                    .clone()
                    .with_code_syntax(colors, CODE_FONT.to_owned(), theme)
                    .compose(&note, &active)
                    .unwrap();
                assert!(projection.blocks().is_empty(), "active code stays editable");
                let projected = projection
                    .to_projected(SourceByte(at), ConcealBias::Left)
                    .unwrap()
                    .0;
                let actual = projection
                    .styles()
                    .iter()
                    .rev()
                    .filter(|style| {
                        style.range.start.0 <= projected && projected < style.range.end.0
                    })
                    .find_map(|style| style.color);
                assert_eq!(
                    actual,
                    Some(expected),
                    "{language}: Live and Reader share syntax colors"
                );
                assert!(projection.styles().iter().any(|style| {
                    style.range.start.0 <= projected
                        && projected < style.range.end.0
                        && style.font_family.as_deref() == Some(CODE_FONT)
                }));
                let prose = projection.text().find("prose").unwrap();
                assert!(
                    !projection.styles().iter().any(|style| {
                        style.range.start.0 <= prose
                            && prose < style.range.end.0
                            && style.color.is_some()
                    }),
                    "code colors do not escape into prose"
                );
                assert_eq!(&*projection.source().text, &*note.text);
            }
        }
    }

    #[test]
    fn unchanged_code_captures_survive_prose_edits_but_changed_blocks_do_not() {
        let note = source(
            "prefix prose\n\n```rust\nfn run() {}\n```\n\nmiddle prose\n\n```rust\nfn run() {}\n```\n\nend"
                .into(),
        );
        let provider = CachedProvider::classify(note.clone());
        let theme = HighlightTheme::default_light();
        let keyword_color = |snapshot: &SourceSnapshot, needle: &str| {
            let at = snapshot.text.find(needle).unwrap();
            let active = ActiveSource {
                anchor: SourceByte(snapshot.text.len()),
                head: SourceByte(snapshot.text.len()),
                ..Default::default()
            };
            let projection = provider
                .compose_with_syntax(snapshot, &active, None, CODE_FONT, Some(&theme))
                .expect("retained classification supports this local edit");
            let projected = projection
                .to_projected(SourceByte(at), ConcealBias::Left)
                .unwrap()
                .0;
            projection
                .styles()
                .iter()
                .rev()
                .filter(|s| s.range.start.0 <= projected && projected < s.range.end.0)
                .find_map(|s| s.color)
        };
        let expected = keyword_color(&note, "fn");
        assert!(
            expected.is_some(),
            "positive control: original Rust keyword is colored"
        );
        let shifted = SourceSnapshot {
            stamp: SourceStamp {
                generation: 2,
                ..note.stamp
            },
            text: note.text.replacen("prefix", "longer prefix", 1).into(),
        };
        assert_eq!(
            keyword_color(&shifted, "fn"),
            expected,
            "unchanged code keeps its local captures after its source offsets move"
        );
        let retained = provider.retained.lock().unwrap();
        let map = retained.prepare_reveal(&Active::default()).unwrap();
        let mut styles = Vec::new();
        provider.syntax.project_retained(
            &shifted,
            map.projection().as_ref(),
            &theme,
            &mut styles,
            Some(&retained),
        );
        let offset = shifted.text.len() - note.text.len();
        let actual: Vec<_> = styles
            .iter()
            .map(|s| s.range.start.0..s.range.end.0)
            .collect();
        let expected_ranges: Vec<_> = provider
            .syntax
            .spans
            .iter()
            .filter(|(_, name)| theme.style(name).is_some())
            .map(|(r, _)| r.start + offset..r.end + offset)
            .collect();
        assert_eq!(
            actual, expected_ranges,
            "multiple blocks keep exact capture order across a prose edit"
        );
        drop(retained);
        let changed = SourceSnapshot {
            stamp: SourceStamp {
                generation: 3,
                ..note.stamp
            },
            text: shifted.text.replacen("fn", "fx", 1).into(),
        };
        assert_eq!(
            keyword_color(&changed, "fx"),
            None,
            "edited code cannot inherit stale keyword captures"
        );
        assert_eq!(
            keyword_color(&changed, "fn"),
            expected,
            "the second identical block keeps independent local captures"
        );
        let language_changed = SourceSnapshot {
            stamp: SourceStamp {
                generation: 4,
                ..note.stamp
            },
            text: changed
                .text
                .replacen("```rust\nfn", "```text\nfn", 1)
                .into(),
        };
        assert_eq!(
            keyword_color(&language_changed, "fn"),
            None,
            "identical code under a different language cannot inherit captures"
        );
    }

    #[test]
    fn semantic_span_api_clips_utf8_and_stale_source_never_gets_old_token_offsets() {
        let mut highlighter = SyntaxHighlighter::new("rust");
        let code = "fn café() { let n = 7; }\n";
        highlighter.update(None, &Rope::from_str(code), None);
        let spans = highlighter.semantic_spans(&(0..code.len()));
        assert!(spans
            .iter()
            .any(|(range, name)| range.contains(&0) && name.as_ref() == "keyword"));
        let inside = code.find('é').unwrap() + 1;
        for (range, _) in highlighter.semantic_spans(&(inside..code.len())) {
            assert!(code.is_char_boundary(range.start) && code.is_char_boundary(range.end));
        }
        assert!(highlighter
            .semantic_spans(&(code.len()..code.len()))
            .is_empty());

        let note = source(format!("```rust\n{code}```\n\nend"));
        let provider = CachedProvider::classify(note.clone());
        let map = provider
            .retained
            .lock()
            .unwrap()
            .prepare_reveal(&Active::default())
            .unwrap()
            .projection()
            .clone();
        let mut styles = Vec::new();
        provider
            .syntax
            .project(&note, &map, &HighlightTheme::default_light(), &mut styles);
        assert!(!styles.is_empty(), "exact-snapshot positive control");
        let changed = SourceSnapshot {
            stamp: SourceStamp {
                generation: 2,
                ..note.stamp
            },
            text: format!("prefix\n{}", note.text).into(),
        };
        styles.clear();
        provider.syntax.project(
            &changed,
            &map,
            &HighlightTheme::default_light(),
            &mut styles,
        );
        assert!(styles.is_empty(), "pending edits never reuse stale offsets");
    }
}
