//! Reference code from main (a3200ccf1) for output parity.

use super::*;
use crate::prose::replace_in_prose;

fn process_source_collect(
    body: &str,
    vault: &Vault,
    from: &str,
    expand: bool,
    reader: bool,
    identities: &mut Vec<crate::document_links::prepared::LinkIdentity>,
) -> String {
    let body = if reader {
        std::borrow::Cow::Owned({
            let _phase = crate::open_diagnostics::phase("obsidian_before_links");
            crate::obsidian::main_oracle::before_links(body)
        })
    } else {
        std::borrow::Cow::Borrowed(body)
    };
    let resolver = crate::document_links::IndexedResolver::new(vault);
    // Resolve wiki file identity before lowering to Markdown image syntax:
    // wiki root-exact lookup must not acquire Markdown's source-relative bias.
    let body = replace_in_prose(&body, |prose| {
        embed_regex()
            .replace_all(prose, |cap: &regex::Captures| {
                let base = crate::document_links::wiki_parts(cap[1].trim())
                    .0
                    .split('#')
                    .next()
                    .unwrap_or("")
                    .trim();
                if crate::excalidraw::is_drawing(base) {
                    return cap[0].to_owned();
                }
                let resolved = resolver.resolve(base, true, from);
                if resolved.status == "attachment" {
                    if let Some(url) = resolved
                        .candidates
                        .first()
                        .and_then(|path| url::Url::from_file_path(vault.root.join(path)).ok())
                    {
                        return format!("![]({url})");
                    }
                }
                if file_embed_target(base) && vault.paths_complete() {
                    return format!("![]({})", unavailable_file(base));
                }
                cap[0].to_owned()
            })
            .into_owned()
    });
    let s = if expand {
        {
            let _phase = crate::open_diagnostics::phase("embeds");
            expand_embeds_structure(&body, vault, from, identities, true)
        }
    } else {
        body
    };
    let s = {
        let _phase = crate::open_diagnostics::phase("preprocess");
        preprocess_with_files(&s, |_| false)
    };
    let s = {
        let _phase = crate::open_diagnostics::phase("images");
        rewrite_source_images_indexed(&s, vault, &resolver, from)
    };
    let s = {
        let _phase = crate::open_diagnostics::phase("links");
        rewrite_source_links_indexed(&s, &resolver, from, identities)
    };
    let s = {
        let _phase = crate::open_diagnostics::phase("highlights");
        rewrite_highlights(&s)
    };
    if reader {
        {
            let _phase = crate::open_diagnostics::phase("obsidian_after_links");
            crate::obsidian::main_oracle::after_links(&s)
        }
    } else {
        s
    }
}

fn preprocess_with_files(text: &str, is_file: impl Fn(&str) -> bool) -> String {
    replace_in_prose(text, |prose| {
        embed_regex()
            .replace_all(prose, |cap: &regex::Captures| {
                let inner = cap[1].trim();
                let base = crate::document_links::wiki_parts(inner)
                    .0
                    .split('#')
                    .next()
                    .unwrap_or("")
                    .trim();
                if crate::excalidraw::is_drawing(base) {
                    let alias = crate::document_links::wiki_parts(inner).1.unwrap_or("");
                    let title = alias.replace('"', "&quot;");
                    return format!(
                        "![]({} \"okilum-drawing-size:{}\")",
                        crate::document_links::encode(base),
                        title
                    );
                }
                if file_embed_target(base) || is_file(base) {
                    format!("![]({})", base.replace(' ', "%20"))
                } else {
                    format!("[[{inner}]]")
                }
            })
            .into_owned()
    })
}

fn rewrite_source_images_indexed(
    text: &str,
    vault: &Vault,
    resolver: &crate::document_links::IndexedResolver<'_>,
    note_rel: &str,
) -> String {
    rewrite_source_images_with(text, |url| {
        if url.contains("://") {
            return None;
        }
        let raw = percent_decode(url);
        if crate::excalidraw::is_drawing(&raw) {
            let link = resolver.resolve(&raw, true, note_rel);
            let mut candidates = if link.status == "ambiguous" {
                link.candidates.clone()
            } else {
                Vec::new()
            };
            let candidate = match link {
                link if link.status == "attachment" && link.candidates.len() == 1 => {
                    Some(vault.root.join(&link.candidates[0]))
                }
                _ => match vault.resolve_from(&raw, note_rel) {
                    crate::Resolution::Resolved { path } => Some(vault.root.join(path)),
                    crate::Resolution::Ambiguous {
                        candidates: matches,
                    } => {
                        candidates = matches;
                        None
                    }
                    _ => None,
                },
            };
            return Some(
                candidate
                    .and_then(|p| url::Url::from_file_path(p).ok().map(String::from))
                    .unwrap_or_else(|| {
                        format!(
                            "okilum-drawing-unavailable:{}",
                            crate::document_links::encode(
                                &serde_json::to_string(&crate::excalidraw::UnavailableDrawing {
                                    target: raw.clone(),
                                    candidates,
                                })
                                .expect("serializable drawing failure")
                            )
                        )
                    }),
            );
        }
        Some(
            image_file_url(url, vault, resolver, note_rel).unwrap_or_else(|| unavailable_file(url)),
        )
    })
}

fn rewrite_source_images_with(
    text: &str,
    mut resolve: impl FnMut(&str) -> Option<String>,
) -> String {
    let arena = Arena::new();
    let root = {
        let _phase = crate::open_diagnostics::phase("parse");
        parse_document(&arena, text, &comrak_options())
    };
    let lines = markdown_line_offsets(text);
    let mut replacements = Vec::new();
    for node in root.descendants() {
        // Image labels are alt text. Avoid overlapping replacement ranges for
        // nested image syntax inside a label.
        if node
            .ancestors()
            .skip(1)
            .any(|parent| matches!(parent.data.borrow().value, NodeValue::Image(_)))
        {
            continue;
        }
        let data = node.data.borrow();
        let NodeValue::Image(image) = &data.value else {
            continue;
        };
        let Some(range) = html_source_range(&lines, data.sourcepos) else {
            continue;
        };
        if text.get(range.clone()).is_none() {
            continue;
        }
        let Some(url) = resolve(&image.url) else {
            continue;
        };
        // Preserve authored alt formatting, including brackets in code spans.
        let label = node
            .first_child()
            .zip(node.last_child())
            .and_then(|(first, last)| {
                let a = first.data.borrow().sourcepos.start;
                let b = last.data.borrow().sourcepos.end;
                text.get(html_source_range(
                    &lines,
                    comrak::nodes::Sourcepos { start: a, end: b },
                )?)
            })
            .unwrap_or("");
        let title = if image.title.is_empty() {
            String::new()
        } else {
            format!(
                " \"{}\"",
                image.title.replace('\\', "\\\\").replace('"', "\\\"")
            )
        };
        let destination = if url.contains(['(', ')', ' ', '\t', '\n']) {
            format!("<{url}>")
        } else {
            url
        };
        replacements.push((range, format!("![{}]({}{})", label, destination, title)));
    }
    splice(text, replacements)
}

fn rewrite_source_links_indexed(
    text: &str,
    resolver: &crate::document_links::IndexedResolver<'_>,
    from_note: &str,
    identities: &mut Vec<crate::document_links::prepared::LinkIdentity>,
) -> String {
    let mut edits = Vec::new();
    let mut resolutions = std::collections::BTreeMap::new();
    let mut known: std::collections::HashSet<_> = identities.iter().cloned().collect();
    let links = crate::document_links::main_oracle::parse_with(
        text,
        |target| resolver.resolve(target, false, from_note),
        false,
    );
    for link in links.into_iter().rev() {
        let resolved = resolutions
            .entry((link.wiki, link.target.clone()))
            .or_insert_with(|| resolver.resolve(&link.target, link.wiki, from_note));
        let identity = crate::document_links::prepared::LinkIdentity {
            from: from_note.into(),
            target: link.target.clone(),
            wiki: link.wiki,
            url: resolved.url.clone(),
        };
        if known.insert(identity.clone()) {
            identities.push(identity);
        }
        // An unverified range keeps the link as authored rather than splice
        // the rewrite into the wrong bytes (#650).
        if resolved.status == "external" || !link.exact_range {
            continue;
        }
        let label = if link.wiki {
            link.label.replace("\\|", "|").replace('|', "\\|")
        } else {
            link.label
        };
        let title = if link.title.is_empty() {
            String::new()
        } else {
            format!(
                " \"{}\"",
                link.title.replace('\\', "\\\\").replace('"', "\\\"")
            )
        };
        edits.push((link.range, format!("[{label}]({}{title})", resolved.url)));
    }
    // Collected last link first, the order the identities record.
    edits.reverse();
    splice(text, edits)
}

fn splice(text: &str, edits: Vec<(std::ops::Range<usize>, String)>) -> String {
    let ordered = edits
        .windows(2)
        .all(|pair| pair[0].0.end <= pair[1].0.start);
    if !ordered {
        let mut output = text.to_owned();
        for (range, replacement) in edits.into_iter().rev() {
            output.replace_range(range, &replacement);
        }
        return output;
    }
    let extra: usize = edits.iter().map(|(_, replacement)| replacement.len()).sum();
    let mut output = String::with_capacity(text.len() + extra);
    let mut copied = 0;
    for (range, replacement) in edits {
        output.push_str(&text[copied..range.start]);
        output.push_str(&replacement);
        copied = range.end;
    }
    output.push_str(&text[copied..]);
    output
}

fn rewrite_highlights(text: &str) -> String {
    let re = Regex::new(r"==([^\s=](?:[^=\n]*[^\s=])?)==").unwrap();
    replace_in_prose(text, |prose| {
        re.replace_all(prose, "<mark>$1</mark>").into_owned()
    })
}

fn expand_embeds_structure(
    text: &str,
    vault: &Vault,
    from_note: &str,
    identities: &mut Vec<crate::document_links::prepared::LinkIdentity>,
    read_bodies: bool,
) -> String {
    let embed_re = Regex::new(r"^[ \t]*!\[\[([^\]\[]+?)\]\][ \t]*$").unwrap();
    replace_in_prose(text, |prose| {
        let mut out = String::with_capacity(prose.len());
        for line in prose.split_inclusive('\n') {
            let Some(cap) = embed_re.captures(line.trim_end_matches('\n')) else {
                out.push_str(line);
                continue;
            };
            crate::open_diagnostics::count("embeds", 1);
            let inner = cap[1].trim();
            let target = inner.split('|').next().unwrap_or("").trim();
            let (base, heading) = split_fragment(target);
            // `![[note#^id]]` embeds one block (#651); split_fragment drops it.
            let block = target
                .split_once('#')
                .and_then(|(_, f)| f.trim().strip_prefix('^'))
                .filter(|id| !id.is_empty());
            let heading = block.map_or(heading, |_| "");
            let ext = base.rsplit('.').next().unwrap_or("").to_lowercase();
            if crate::excalidraw::is_drawing(base)
                || (!base.is_empty() && base.contains('.') && ext != "md")
            {
                // An image or other asset: not ours.
                out.push_str(line);
                continue;
            }
            if !(vault.paths_complete() || vault.single_file && vault.inventory_scanned) {
                if let Some(id) = block {
                    let info = block_embed::Info {
                        path: None,
                        title: Vault::title_of(base),
                        id: id.into(),
                        status: block_embed::Status::Pending,
                    };
                    out.push_str(&format!(
                        "\n~~~~{EMBED_LANG} {}\n~~~~\n\n",
                        info.fence_meta()
                    ));
                    continue;
                }
                out.push_str(&format!(
                    "\n~~~~{EMBED_LANG} {EMBED_PENDING} {target}\n~~~~\n\n"
                ));
                continue;
            }
            let path = if base.is_empty() {
                from_note.to_string()
            } else {
                match vault.resolve_from(base, from_note) {
                    Resolution::Resolved { path } => path,
                    // Several notes answer: leave the ambiguous link for the
                    // reader to pick from, as with a plain wikilink.
                    Resolution::Ambiguous { .. } => {
                        out.push_str(line);
                        continue;
                    }
                    Resolution::Unresolved => String::new(),
                }
            };
            if !read_bodies {
                // Match the rendering branch's prose boundaries without reading
                // embedded notes (resolved, missing, self, and unreadable alike).
                out.push_str(&format!("\n~~~~{EMBED_LANG}\n~~~~\n\n"));
                continue;
            }
            if let Some(id) = block {
                use block_embed::{Info, Status};
                let mut info = Info {
                    path: (!path.is_empty()).then(|| path.clone()),
                    title: Vault::title_of(if path.is_empty() { base } else { &path }),
                    id: id.into(),
                    status: Status::MissingNote,
                };
                let body = if path.is_empty() {
                    None
                } else if path == from_note {
                    info.status = Status::SelfReference;
                    None
                } else {
                    match vault.read_note(&path) {
                        Ok(raw) => {
                            info.title = crate::note_title::from_prefix(
                                &raw.as_bytes()[..raw.len().min(16 * 1024)],
                            )
                            .unwrap_or(info.title);
                            match crate::obsidian::block_section_result(
                                without_frontmatter(&raw),
                                id,
                            ) {
                                Ok(body) => {
                                    info.status = Status::Ready;
                                    Some(body)
                                }
                                Err(crate::obsidian::BlockSectionFailure::Missing) => {
                                    info.status = Status::MissingBlock;
                                    None
                                }
                                Err(crate::obsidian::BlockSectionFailure::Ambiguous) => {
                                    info.status = Status::DuplicateBlock;
                                    None
                                }
                            }
                        }
                        Err(_) => {
                            info.status = Status::UnreadableNote;
                            None
                        }
                    }
                };
                let body = body
                    .map(|body| {
                        process_source_collect(&body, vault, &path, false, true, identities)
                    })
                    .unwrap_or_default();
                let fence = "~".repeat(tilde_fence_len(&body));
                out.push_str(&format!(
                    "\n{fence}{EMBED_LANG} {}\n{}{fence}\n\n",
                    info.fence_meta(),
                    if body.is_empty() {
                        String::new()
                    } else {
                        format!("{}\n", body.trim_end_matches('\n'))
                    }
                ));
                continue;
            }
            let body = if path.is_empty() || path == from_note {
                None
            } else {
                vault
                    .read_note(&path)
                    .ok()
                    .and_then(|raw| embed_section(&raw, block, heading))
            };
            match body {
                Some(body) => {
                    let body = process_source_collect(&body, vault, &path, false, true, identities);
                    let fence = "~".repeat(tilde_fence_len(&body));
                    let fragment = match block {
                        Some(id) => format!("#^{id}"),
                        None => fragment_suffix(heading),
                    };
                    out.push_str(&format!(
                        "\n{fence}{EMBED_LANG} {}{}\n{}\n{fence}\n\n",
                        path.replace(' ', "%20"),
                        fragment,
                        body.trim_end_matches('\n')
                    ));
                }
                None => {
                    out.push_str(&format!(
                        "\n~~~~{EMBED_LANG} {EMBED_MISSING} {target}\n~~~~\n\n"
                    ));
                }
            }
        }
        out
    })
}

#[test]
fn reader_pipeline_matches_main_across_large_notes_and_review_cases() {
    let dir = tempfile::tempdir().unwrap();
    for (file, contents) in [
        ("note.md", "# Note"),
        ("target.md", "# Target\n\nEmbedded body"),
        ("target with spaces.md", "# Space target"),
        ("pic.png", "fixture"),
    ] {
        std::fs::write(dir.path().join(file), contents).unwrap();
    }
    let vault = Vault::scan(dir.path()).unwrap();
    let prefix = "Padding prose before the candidate.\n".repeat(1250);
    let suffix = "Padding prose after the candidate.\n".repeat(1050);
    let candidate = "# Still code\n\n[target](target.md)\n\n";
    let fixtures = [
        (
            "HTML block followed by a fence",
            format!("<div>\n~~~\n\n~~~\n{prefix}\n{candidate}{suffix}"),
        ),
        (
            "BOM before a fence",
            format!("\u{feff}~~~\n{prefix}\n{candidate}{suffix}"),
        ),
        (
            "NBSP after a false fence close",
            format!("~~~\n{prefix}~~~\u{00a0}\n\n{candidate}{suffix}"),
        ),
        (
            "BOM frontmatter",
            format!("\u{feff}---\ntitle: Hidden\nlink: '[[target]]'\n---\n\n{prefix}\n{candidate}{suffix}"),
        ),
        (
            "list and quote exits, setext, references and footnotes",
            format!("{prefix}\n- list\n  > quote\n\n# Outside\n\nSetext\n===\n\n[ref][id] [^n]\n\n[id]: target.md\n[^n]: note\n\n{suffix}"),
        ),
        (
            "wiki pipes in GFM image title and alt text",
            format!("{prefix}\n| photo |\n| --- |\n| ![p](pic.png \"[[A|B]]\") |\n| ![[[A|B]]](pic.png) |\n| ![p](pic.png \"[[A\\|B]]\") |\n\n{suffix}"),
        ),
        (
            "image title introduces a GFM table delimiter before the link pass",
            format!("{prefix}\n| photo |\n| --- |\n| [![p](pic.png \"a&#124;b\")](target.md) |\n\n{suffix}"),
        ),
        (
            "image inside a link, references and link titles",
            format!("{prefix}\n[![p](pic.png)](target.md) [![outer ![inner](pic.png)](pic.png)][t]\n\n[t]: target.md\n\n![p][im]\n\n[im]: pic.png\n\n[t](target.md \"[[A|B]]\")\n\n{suffix}"),
        ),
        (
            "fused parse with unchanged remote images and a fallback destination",
            format!("{prefix}\n![remote](https://example.test/p.png) [spaced](target with spaces.md) [target](target.md)\n\n{suffix}"),
        ),
        (
            "EOF escape in link label",
            format!("{prefix}\n{suffix}\n[ok](target.md) [unfinished\\"),
        ),
        (
            "EOF escape in link destination",
            format!("{prefix}\n{suffix}\n[ok](target.md) [unfinished](target with spaces.md\\"),
        ),
        (
            "Obsidian transforms and untouched code",
            format!("{prefix}\n%%Comment%%\n\n==highlight== and $x+y$, $2$ literal. ^block\n\n> $$x+y$$\n\n\x60\x60\x60md\n%% literal %% ==literal== $x$ [[target]]\n\x60\x60\x60\n\nFootnote[^n]\n\n[^n]: ![image](pic.png)\n\n![[target]]\n\n![[pic.png]]\n\n{suffix}"),
        ),
    ];
    for (name, raw) in fixtures {
        assert!(raw.len() > 64 * 1024, "{name}");
        let body = without_frontmatter(&raw);
        for (expand, reader) in [(false, false), (true, false), (true, true)] {
            let mut expected_ids = Vec::new();
            let mut actual_ids = Vec::new();
            let expected =
                process_source_collect(body, &vault, "note.md", expand, reader, &mut expected_ids);
            let actual = super::process_source_collect(
                body,
                &vault,
                "note.md",
                expand,
                reader,
                &mut actual_ids,
            );
            assert!(
                actual == expected,
                "{name}: different rendered source (expand={expand}, reader={reader})"
            );
            assert_eq!(actual_ids, expected_ids, "{name}: link identity sequence");
            if name.starts_with("fused parse") {
                assert!(
                    expected.contains("[spaced](okilum://open/target%20with%20spaces.md)"),
                    "the oracle must resolve the unescaped-space link"
                );
            }
        }
        if name.contains("fence") {
            // Main's Comrak reader semantics keep the candidate inside code.
            assert!(
                crate::document_links::HeadingInventory::new(body)
                    .entries
                    .is_empty(),
                "{name}"
            );
        }
    }
}

#[test]
fn commonmark_and_gfm_inputs_keep_their_exact_reader_source() {
    #[derive(serde::Deserialize)]
    struct Example {
        markdown: String,
        example: u32,
    }

    let mut vault = Vault::from_note_paths([]);
    vault.root = std::env::temp_dir().join("okilum-render-conformance-empty-vault");
    for (name, json) in [
        (
            "CommonMark",
            include_str!("../../tests/fixtures/markdown-spec/commonmark-0.31.2.json"),
        ),
        (
            "GFM",
            include_str!("../../tests/fixtures/markdown-spec/gfm-0.29.json"),
        ),
    ] {
        for example in serde_json::from_str::<Vec<Example>>(json).unwrap() {
            let original = process_source_collect(
                without_frontmatter(&example.markdown),
                &vault,
                "note.md",
                true,
                true,
                &mut Vec::new(),
            );
            assert_eq!(
                reader_document_from_source(&vault, "note.md", &example.markdown).rendered,
                original,
                "{name} example {}",
                example.example
            );
        }
    }
}
