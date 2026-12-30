//! Reference code from main (a3200ccf1) for output parity.

use super::*;

pub(crate) fn before_links(text: &str) -> String {
    rewrite_math(&strip_comments(text))
}

pub(crate) fn after_links(text: &str) -> String {
    rewrite_block_ids(&rewrite_footnotes(text))
}

pub(crate) fn strip_comments(text: &str) -> String {
    let spans = comment_spans(text);
    if spans.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    for span in spans {
        let (mut start, mut end) = (span.start, span.end);
        let line_start = text[..start].rfind('\n').map_or(0, |n| n + 1);
        let line_end = text[end..].find('\n').map_or(text.len(), |n| end + n + 1);
        if line_start >= pos
            && text[line_start..start].trim().is_empty()
            && text[end..line_end].trim().is_empty()
        {
            start = line_start;
            end = line_end;
        }
        out.push_str(&text[pos..start.max(pos)]);
        pos = end.max(pos);
    }
    out.push_str(&text[pos..]);
    out
}

pub(crate) fn rewrite_math(text: &str) -> String {
    if !text.contains('$') {
        return text.to_string();
    }
    let prose = prose_spans(text);
    let lines: Vec<(usize, &str)> = text
        .split_inclusive('\n')
        .scan(0, |off, line| {
            let at = *off;
            *off += line.len();
            Some((at, line))
        })
        .collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < lines.len() {
        let (at, line) = lines[i];
        let content = line.trim_end_matches(['\n', '\r']);
        let prefix_len = container_prefix(content);
        let rest = &content[prefix_len..];
        if prefix_len == 0
            && rest.starts_with(r"$\begin{")
            && (i == 0 || lines[i - 1].1.trim().is_empty())
            && is_prose(&prose, at)
        {
            let end = lines
                .iter()
                .enumerate()
                .skip(i + 1)
                .find(|(_, (_, line))| line.trim().is_empty())
                .map_or(lines.len(), |(j, _)| j);
            let end_at = lines.get(end).map_or(text.len(), |(at, _)| *at);
            if let Some(source) = crate::tex::single_dollar_environment(&text[at..end_at]) {
                write_math_fence(&mut out, source, "");
                i = end;
                continue;
            }
        }
        if !rest.starts_with("$$") || !is_prose(&prose, at + prefix_len) {
            out.push_str(line);
            i += 1;
            continue;
        }
        let prefix = &content[..prefix_len];
        let after = &rest[2..];
        let mut body: Vec<&str> = Vec::new();
        let mut close = None;
        if let Some(end) = after.find("$$") {
            if after[end + 2..].trim().is_empty() {
                body.push(after[..end].trim());
                close = Some(i);
            }
        } else {
            if !after.trim().is_empty() {
                body.push(after.trim());
            }
            for (j, (_, next)) in lines.iter().enumerate().skip(i + 1) {
                let next = next.trim_end_matches(['\n', '\r']);
                let inner = next.strip_prefix(prefix).unwrap_or_else(|| {
                    let p = container_prefix(next);
                    &next[p..]
                });
                if let Some(end) = inner.find("$$") {
                    if !inner[end + 2..].trim().is_empty() {
                        break;
                    }
                    if !inner[..end].trim().is_empty() {
                        body.push(inner[..end].trim_end());
                    }
                    close = Some(j);
                    break;
                }
                body.push(inner);
            }
        }
        let Some(close) = close.filter(|_| body.iter().any(|l| !l.trim().is_empty())) else {
            out.push_str(line);
            i += 1;
            continue;
        };
        let source = body.join("\n");
        write_math_fence(&mut out, &source, prefix);
        i = close + 1;
    }
    replace_in_prose(&out, inline_math)
}

fn inline_math(seg: &str) -> String {
    let b = seg.as_bytes();
    let mut out = String::with_capacity(seg.len());
    let mut pos = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'$' || escaped(seg, i) {
            i += 1;
            continue;
        }
        let line_end = seg[i..].find('\n').map_or(seg.len(), |n| i + n);
        let found = if b.get(i + 1) == Some(&b'$') {
            // `$$x$$` inside a line: display math written inline.
            seg[i + 2..line_end]
                .find("$$")
                .map(|n| (i + 2, i + 2 + n, i + 4 + n))
                .filter(|(s, e, _)| !seg[*s..*e].trim().is_empty())
        } else if seg[i + 1..]
            .chars()
            .next()
            .is_some_and(|c| !c.is_whitespace())
        {
            // The next unescaped `$` closes the formula or nothing does
            // (#1645): `$1.5k/mo and $2$` is money, not `1.5k/mo and $2`.
            (i + 2..line_end)
                .find(|&j| b[j] == b'$' && !escaped(seg, j))
                .filter(|&j| {
                    !b[j - 1].is_ascii_whitespace()
                        && !b
                            .get(j + 1)
                            .is_some_and(|c| c.is_ascii_digit() || *c == b'$')
                        && crate::tex::is_inline_formula(&seg[i + 1..j])
                })
                .map(|j| (i + 1, j, j + 1))
        } else {
            None
        };
        match found {
            Some((start, end, next)) => {
                out.push_str(&seg[pos..i]);
                out.push_str(&format!(
                    "![{}]({MATH_SCHEME}{})",
                    code_span(&seg[i..next]),
                    crate::document_links::encode(seg[start..end].trim()),
                ));
                pos = next;
                i = next;
            }
            None => i += 1,
        }
    }
    out.push_str(&seg[pos..]);
    out
}

pub(crate) fn rewrite_footnotes(text: &str) -> String {
    if !text.contains("[^") && !text.contains("^[") {
        return text.to_string();
    }
    let def_re = Regex::new(r"^ {0,3}\[\^([^\]\s]+)\]:[ \t]?(.*)$").unwrap();
    let prose = prose_spans(text);
    let lines: Vec<(usize, &str)> = text
        .split_inclusive('\n')
        .scan(0, |off, line| {
            let at = *off;
            *off += line.len();
            Some((at, line))
        })
        .collect();
    let mut notes = Footnotes {
        defs: Default::default(),
        used: Vec::new(),
        numbers: Default::default(),
    };
    let mut body_text = String::with_capacity(text.len());
    let mut i = 0;
    while i < lines.len() {
        let (at, line) = lines[i];
        let content = line.trim_end_matches(['\n', '\r']);
        let Some(cap) = def_re.captures(content).filter(|_| is_prose(&prose, at)) else {
            body_text.push_str(line);
            i += 1;
            continue;
        };
        let id = cap[1].to_string();
        let mut def = vec![cap[2].to_string()];
        i += 1;
        while i < lines.len() {
            let next = lines[i].1.trim_end_matches(['\n', '\r']);
            if next.trim().is_empty() {
                let continues = lines[i..]
                    .iter()
                    .map(|(_, l)| l.trim_end_matches(['\n', '\r']))
                    .find(|l| !l.trim().is_empty())
                    .is_some_and(is_indented);
                if !continues {
                    break;
                }
                def.push(String::new());
            } else if is_indented(next) {
                def.push(deindent(next).to_string());
            } else if def.last().is_some_and(|l| !l.trim().is_empty()) && !starts_block(next) {
                def.push(next.to_string());
            } else {
                break;
            }
            i += 1;
        }
        notes
            .defs
            .entry(id.to_lowercase())
            .or_insert((id, def.join("\n").trim().to_string()));
    }
    let mut out = replace_in_prose(&body_text, |seg| notes.rewrite_refs(seg));
    // Footnotes referenced only from other footnotes are numbered as their
    // referencing bodies are rewritten, so walk a growing list.
    let mut k = 0;
    while k < notes.used.len() {
        let body = notes.used[k].1.clone();
        let rewritten = replace_in_prose(&body, |seg| notes.rewrite_refs(seg));
        notes.used[k].1 = rewritten;
        k += 1;
    }
    if notes.used.is_empty() {
        return out;
    }
    let trimmed = out.trim_end_matches(['\n', '\r', ' ', '\t']).len();
    out.truncate(trimmed);
    out.push_str("\n\n---\n\n");
    for (n, (id, body)) in notes.used.iter().enumerate() {
        let fence = fence_for(body);
        out.push_str(&format!(
            "{fence}{FOOTNOTE_LANG} {} {}\n{body}\n{fence}\n\n",
            n + 1,
            crate::document_links::encode(id)
        ));
    }
    out
}

pub(crate) fn rewrite_block_ids(text: &str) -> String {
    if !text.contains('^') {
        return text.to_string();
    }
    let standalone = Regex::new(r"(?m)^([ \t>]*)\^([A-Za-z0-9-]+)[ \t]*(\r?)$").unwrap();
    let trailing = Regex::new(r"(?m)[ \t]+\^([A-Za-z0-9-]+)[ \t]*(\r?)$").unwrap();
    replace_in_prose(text, |seg| {
        let seg = standalone.replace_all(seg, |c: &regex::Captures| {
            format!("{}{}{}", &c[1], block_marker(&c[2]), &c[3])
        });
        trailing
            .replace_all(&seg, |c: &regex::Captures| {
                format!("{}{}", block_marker(&c[1]), &c[2])
            })
            .into_owned()
    })
}
