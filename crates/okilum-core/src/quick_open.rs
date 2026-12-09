//! Whole-vault name/path matching, independent of the full-text index.
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};

use crate::vault::{EntryKind, LinkKey, Note, VaultEntry};

/// Every file the Reader can open (#686): the Markdown notes plus the vault's
/// other files. A non-Markdown file is named by its file name with the
/// extension, so `tg.log` and `tg.md` stay distinguishable and both match.
pub fn inventory(notes: impl IntoIterator<Item = Note>, entries: &[VaultEntry]) -> Vec<Note> {
    let mut inventory: Vec<Note> = notes
        .into_iter()
        .filter(|note| !crate::vault::service_path(std::path::Path::new(&note.path)))
        .collect();
    inventory.extend(
        entries
            .iter()
            .filter(|entry| {
                entry.kind == EntryKind::Attachment
                    && !entry.markdown_document()
                    && !crate::vault::service_path(std::path::Path::new(&entry.path))
            })
            .map(|entry| Note {
                path: entry.path.clone(),
                title: entry
                    .path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&entry.path)
                    .to_owned(),
            }),
    );
    inventory
}

/// Conventional agent instruction files (#1589), matched by exact file name.
const AGENT_FILE_NAMES: [&str; 6] = [
    "AGENTS.md",
    "CLAUDE.md",
    "GEMINI.md",
    "SKILL.md",
    "CONTEXT.md",
    "ANTIGRAVITY.md",
];

/// A vault-relative path names an agent instruction file: its last segment is
/// exactly one of the conventional names, in any folder. A note that merely
/// mentions agents, or `my-AGENTS.md`, is an ordinary file.
pub fn is_agent_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    AGENT_FILE_NAMES.contains(&name)
}

/// Shims are tiny provider files containing only a local AGENTS.md import.
/// Keep this content classification separate from the broader visibility rule.
pub const AGENT_SHIM_MAX_BYTES: u64 = 4096;

pub fn is_agent_shim(path: &str, source: &str) -> bool {
    matches!(path.rsplit('/').next(), Some("CLAUDE.md" | "GEMINI.md"))
        && source.len() as u64 <= AGENT_SHIM_MAX_BYTES
        && matches!(
            source.trim().trim_start_matches('\u{feff}').trim(),
            "@AGENTS.md" | "@./AGENTS.md"
        )
}

/// Worker-only bounded read. Even a file growing after metadata inspection
/// consumes at most 4097 bytes, never its entire body.
pub fn read_agent_shim(path: &str, reader: impl std::io::Read) -> bool {
    use std::io::Read as _;
    let mut source = String::new();
    reader
        .take(AGENT_SHIM_MAX_BYTES + 1)
        .read_to_string(&mut source)
        .is_ok()
        && is_agent_shim(path, &source)
}

/// Which files the search palettes list. Transient: every explicit open starts
/// from [`FileFilter::Default`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileFilter {
    /// Everything but agent files.
    #[default]
    Default,
    /// Agent files only.
    AgentFiles,
}

impl FileFilter {
    /// Whether a file at `path` belongs to this view. The vault-root
    /// `@AgentContract.md` is an agent document like `AGENTS.md` (#2940).
    pub fn admits(self, path: &str) -> bool {
        crate::agent_imports::is_agent_document(path) == (self == FileFilter::AgentFiles)
    }
}

fn is_markdown(path: &str) -> bool {
    path.len() > 3
        && path.is_char_boundary(path.len() - 3)
        && path[path.len() - 3..].eq_ignore_ascii_case(".md")
}

/// Rank every note before limiting display rows. Recent paths are oldest first.
/// Exact beats prefix beats substring beats fuzzy; a name or title match beats
/// a path-only match. Among equal matches, recent files come first, then
/// Markdown notes, so the vault's other files never bury a note.
pub fn search(notes: &[Note], query: &str, recent: &[String], limit: usize) -> Vec<Note> {
    search_titled(notes, &HashMap::new(), query, recent, limit)
}

/// As [`search`], but also matches the display title a note resolves to
/// (frontmatter title or first H1), keyed by path. A title match ranks with
/// the file-name match; the path is always matched as well.
pub fn search_titled(
    notes: &[Note],
    titles: &HashMap<String, String>,
    query: &str,
    recent: &[String],
    limit: usize,
) -> Vec<Note> {
    search_named(
        notes,
        titles,
        &std::collections::BTreeMap::new(),
        query,
        recent,
        limit,
    )
}

/// Match declared aliases at the same rank as file names and display titles.
/// Each canonical path remains one result, including ambiguous aliases.
pub fn search_named(
    notes: &[Note],
    titles: &HashMap<String, String>,
    aliases: &std::collections::BTreeMap<String, Vec<String>>,
    query: &str,
    recent: &[String],
    limit: usize,
) -> Vec<Note> {
    search_named_first(notes, titles, aliases, query, recent, "", limit)
}

/// As [`search_named`], but every match inside `first` (a vault-relative
/// folder, such as the active project) ranks above every match outside it
/// (#1518). An empty `first` is the whole vault and changes nothing.
pub fn search_named_first(
    notes: &[Note],
    titles: &HashMap<String, String>,
    aliases: &std::collections::BTreeMap<String, Vec<String>>,
    query: &str,
    recent: &[String],
    first: &str,
    limit: usize,
) -> Vec<Note> {
    let first = first.trim_end_matches('/');
    let inside = |path: &str| {
        first.is_empty()
            || path
                .strip_prefix(first)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    search_named_first_by(notes, titles, aliases, query, recent, inside, limit)
}

/// Rank matching notes from a caller's contextual scope before other results.
pub fn search_named_first_by(
    notes: &[Note],
    titles: &HashMap<String, String>,
    aliases: &std::collections::BTreeMap<String, Vec<String>>,
    query: &str,
    recent: &[String],
    inside: impl Fn(&str) -> bool,
    limit: usize,
) -> Vec<Note> {
    search_named_first_where(
        notes,
        titles,
        aliases,
        query,
        recent,
        |_| true,
        inside,
        limit,
    )
}

/// Rank admitted matching notes from a caller's contextual scope before other
/// results, applying `admit` before ranking without cloning the full inventory.
#[allow(clippy::too_many_arguments)]
pub fn search_named_first_where(
    notes: &[Note],
    titles: &HashMap<String, String>,
    aliases: &std::collections::BTreeMap<String, Vec<String>>,
    query: &str,
    recent: &[String],
    admit: impl Fn(&str) -> bool,
    inside: impl Fn(&str) -> bool,
    limit: usize,
) -> Vec<Note> {
    if limit == 0 || notes.is_empty() {
        return Vec::new();
    }
    let prepared = PreparedQuery::new(query);
    let recent_rank: HashMap<&str, usize> = if recent.is_empty() {
        HashMap::new()
    } else {
        let mut map = HashMap::with_capacity(recent.len());
        for (i, path) in recent.iter().enumerate() {
            map.insert(path.as_str(), i + 1);
        }
        map
    };
    let mut scratch = String::new();
    // When `titles` is sparse or `aliases` is a BTreeMap with at most `notes.len()`
    // entries, pre-score them once so non-matching queries do zero per-note map lookups.
    let prescored_titles: Option<HashMap<&str, i64>> =
        if !prepared.lower.is_empty() && !titles.is_empty() && titles.len() * 2 <= notes.len() {
            let mut map = HashMap::new();
            for (path, title) in titles {
                if let Some(s) = score_raw(title, &prepared, true, &mut scratch) {
                    map.insert(path.as_str(), s);
                }
            }
            Some(map)
        } else {
            None
        };
    let prescored_aliases: Option<HashMap<&str, i64>> =
        if !prepared.lower.is_empty() && !aliases.is_empty() && aliases.len() <= notes.len() {
            let mut map = HashMap::new();
            for (path, note_aliases) in aliases {
                let mut best: Option<i64> = None;
                for alias in note_aliases {
                    if let Some(s) = score_raw(alias, &prepared, true, &mut scratch) {
                        best = Some(best.map_or(s, |b| b.max(s)));
                    }
                }
                if let Some(s) = best {
                    map.insert(path.as_str(), s);
                }
            }
            Some(map)
        } else {
            None
        };
    let has_titles = !titles.is_empty();
    let has_aliases = !aliases.is_empty();
    let mut heap: BinaryHeap<Candidate<'_>> =
        BinaryHeap::with_capacity(limit.min(notes.len()).min(1024));

    for (ix, note) in notes.iter().enumerate() {
        if !admit(&note.path) {
            continue;
        }
        let note_score = if prepared.lower.is_empty() {
            0
        } else {
            let mut best = score_raw(&note.title, &prepared, true, &mut scratch);
            if let Some(map) = &prescored_titles {
                if let Some(&s) = (!map.is_empty())
                    .then(|| map.get(note.path.as_str()))
                    .flatten()
                {
                    best = Some(best.map_or(s, |b| b.max(s)));
                }
            } else if let Some(display) = has_titles.then(|| titles.get(&note.path)).flatten() {
                if let Some(s) = score_raw(display, &prepared, true, &mut scratch) {
                    best = Some(best.map_or(s, |b| b.max(s)));
                }
            }
            if let Some(map) = &prescored_aliases {
                if let Some(&s) = (!map.is_empty())
                    .then(|| map.get(note.path.as_str()))
                    .flatten()
                {
                    best = Some(best.map_or(s, |b| b.max(s)));
                }
            } else if let Some(note_aliases) =
                has_aliases.then(|| aliases.get(&note.path)).flatten()
            {
                for alias in note_aliases {
                    if let Some(s) = score_raw(alias, &prepared, true, &mut scratch) {
                        best = Some(best.map_or(s, |b| b.max(s)));
                    }
                }
            }
            let mut best = best.map(|s| s + 1000);
            if let Some(s) = score_raw(&note.path, &prepared, false, &mut scratch) {
                best = Some(best.map_or(s, |b| b.max(s)));
            }
            let Some(score) = best else {
                continue;
            };
            score
        };
        let in_scope = inside(&note.path);
        if heap.len() == limit {
            let worst = heap.peek().unwrap();
            if (!in_scope && worst.inside) || (in_scope == worst.inside && note_score < worst.score)
            {
                continue;
            }
        }
        let recency = if recent_rank.is_empty() {
            0
        } else {
            recent_rank.get(note.path.as_str()).copied().unwrap_or(0)
        };
        let cand = Candidate {
            note,
            inside: in_scope,
            score: note_score,
            recency,
            markdown: is_markdown(&note.path),
            date_rank: name_date_rank(&note.path),
            ix,
        };
        if heap.len() < limit {
            heap.push(cand);
        } else if let Some(mut worst) = heap.peek_mut() {
            if cand.cmp_best_first(&worst).is_lt() {
                *worst = cand;
            }
        }
    }

    heap.into_sorted_vec()
        .into_iter()
        .map(|cand| cand.note.clone())
        .collect()
}

struct Candidate<'a> {
    note: &'a Note,
    inside: bool,
    score: i64,
    recency: usize,
    markdown: bool,
    date_rank: u32,
    ix: usize,
}

impl Candidate<'_> {
    /// Best-first total order: returns `Less` when `self` ranks ahead of `other`.
    /// Because `BinaryHeap` pops the maximum, keeping the worst of top-`limit`
    /// at the root and calling `into_sorted_vec()` yields exact ranked order.
    #[inline]
    fn cmp_best_first(&self, other: &Self) -> Ordering {
        other
            .inside
            .cmp(&self.inside)
            .then_with(|| other.score.cmp(&self.score))
            .then_with(|| other.recency.cmp(&self.recency))
            .then_with(|| other.markdown.cmp(&self.markdown))
            // Equal rank: undated names (`u32::MAX`) keep their place; dated
            // names (`YYYYMMDD`) list newest first (#3350).
            .then_with(|| other.date_rank.cmp(&self.date_rank))
            .then_with(|| self.note.path.cmp(&other.note.path))
            .then_with(|| self.ix.cmp(&other.ix))
    }
}

impl PartialEq for Candidate<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp_best_first(other).is_eq()
    }
}

impl Eq for Candidate<'_> {}

impl PartialOrd for Candidate<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Candidate<'_> {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_best_first(other)
    }
}

struct PreparedQuery {
    lower: String,
    is_ascii: bool,
    first_lower: u8,
    first_upper: u8,
    nonws_chars: Vec<char>,
    nonws_ascii: Option<Vec<u8>>,
    /// True when `nonws_ascii` contains an ASCII byte reachable via NFC +
    /// lowercase from a non-ASCII Unicode code point (`i` from U+0130, `k` from
    /// U+212A, `;` from U+037E, `` ` `` from U+1FEF).
    has_special_ascii: bool,
}

impl PreparedQuery {
    fn new(query: &str) -> Self {
        let lower = query.trim().link_key();
        let is_ascii = lower.is_ascii();
        let (first_lower, first_upper) = lower
            .as_bytes()
            .first()
            .map_or((0, 0), |&b| (b, b.to_ascii_uppercase()));
        let nonws_chars: Vec<char> = lower.chars().filter(|c| !c.is_whitespace()).collect();
        let nonws_ascii: Option<Vec<u8>> = nonws_chars
            .iter()
            .all(char::is_ascii)
            .then(|| nonws_chars.iter().map(|&c| c as u8).collect());
        let has_special_ascii = nonws_ascii.as_deref().is_some_and(|bytes| {
            bytes
                .iter()
                .any(|&b| matches!(b, b'k' | b'i' | b';' | b'`'))
        });
        Self {
            lower,
            is_ascii,
            first_lower,
            first_upper,
            nonws_chars,
            nonws_ascii,
            has_special_ascii,
        }
    }
}

#[inline]
fn find_ascii_ci(
    hay: &[u8],
    needle_lower: &[u8],
    first_lower: u8,
    first_upper: u8,
) -> Option<usize> {
    let n = needle_lower.len();
    if hay.len() < n {
        return None;
    }
    let last_start = hay.len() - n;
    let mut pos = 0;
    while pos <= last_start {
        let rel = if first_lower == first_upper {
            memchr::memchr(first_lower, &hay[pos..=last_start])
        } else {
            memchr::memchr2(first_lower, first_upper, &hay[pos..=last_start])
        }?;
        let at = pos + rel;
        if hay[at + 1..at + n].eq_ignore_ascii_case(&needle_lower[1..]) {
            return Some(at);
        }
        pos = at + 1;
    }
    None
}

#[inline]
fn fuzzy_ascii(hay: &[u8], wanted_lower: &[u8]) -> Option<i64> {
    if wanted_lower.is_empty() || hay.len() < wanted_lower.len() {
        return None;
    }
    let mut qi = 0usize;
    let mut gaps = 0i64;
    let mut next = wanted_lower[0];
    let mut next_upper = next.to_ascii_uppercase();
    for &b in hay {
        if b == next || b == next_upper {
            qi += 1;
            if qi == wanted_lower.len() {
                return Some(1000 - gaps);
            }
            next = wanted_lower[qi];
            next_upper = next.to_ascii_uppercase();
        } else {
            gaps += 1;
        }
    }
    None
}

#[inline]
fn fuzzy_ascii_after_first(hay_tail: &[u8], wanted_tail: &[u8], mut gaps: i64) -> Option<i64> {
    if wanted_tail.is_empty() {
        return Some(1000 - gaps);
    }
    if hay_tail.len() < wanted_tail.len() {
        return None;
    }
    let mut qi = 0usize;
    let mut next = wanted_tail[0];
    let mut next_upper = next.to_ascii_uppercase();
    for &b in hay_tail {
        if b == next || b == next_upper {
            qi += 1;
            if qi == wanted_tail.len() {
                return Some(1000 - gaps);
            }
            next = wanted_tail[qi];
            next_upper = next.to_ascii_uppercase();
        } else {
            gaps += 1;
        }
    }
    None
}

/// Soundness-preserving pre-filter for ASCII queries against non-ASCII text:
/// returns `false` only when `raw_text.link_key()` is guaranteed not to contain
/// `wanted` as a subsequence, avoiding Unicode lowercasing and NFC checks on
/// non-matching Cyrillic/Hebrew/CJK paths.
#[inline]
fn non_ascii_may_match_ascii_subseq(hay: &[u8], wanted: &[u8], has_special_ascii: bool) -> bool {
    if wanted.is_empty() {
        return false;
    }
    let mut qi = 0usize;
    let mut next = wanted[0];
    let mut next_upper = next.to_ascii_uppercase();
    for &b in hay {
        // Non-ASCII code points whose `link_key()` (lowercase + NFC) contains an
        // ASCII byte (`\u{0130}` -> `i`, `\u{037E}` -> `;`, `\u{1FEF}` -> `` ` ``,
        // `\u{212A}` -> `k`) have UTF-8 lead bytes 0xC4, 0xCD, 0xE1, 0xE2.
        if has_special_ascii && matches!(b, 0xC4 | 0xCD | 0xE1 | 0xE2) {
            return true;
        }
        if b == next || b == next_upper {
            qi += 1;
            if qi == wanted.len() {
                return true;
            }
            next = wanted[qi];
            next_upper = next.to_ascii_uppercase();
        }
    }
    false
}

fn link_key_into(text: &str, buf: &mut String) {
    use unicode_normalization::{is_nfc_quick, IsNormalized, UnicodeNormalization};
    buf.clear();
    // Greek capital sigma (Σ) has context-dependent final-sigma lowercasing in
    // `str::to_lowercase`; fall back to `str::to_lowercase` when present.
    if text.contains('\u{03A3}') {
        buf.push_str(&text.to_lowercase());
    } else {
        let mut trivially_nfc = true;
        for ch in text.chars() {
            if ch.is_ascii() {
                buf.push(ch.to_ascii_lowercase());
            } else if ('\u{0410}'..='\u{042F}').contains(&ch) {
                buf.push(char::from_u32(ch as u32 + 0x20).unwrap());
            } else if ch == 'Ё' {
                buf.push('ё');
            } else if matches!(ch, 'а'..='я' | 'ё' | '\u{05D0}'..='\u{05EA}') {
                buf.push(ch);
            } else {
                trivially_nfc = false;
                for lower in ch.to_lowercase() {
                    buf.push(lower);
                }
            }
        }
        if trivially_nfc {
            return;
        }
    }
    if is_nfc_quick(buf.chars()) != IsNormalized::Yes {
        let normalized: String = buf.nfc().collect();
        buf.clear();
        buf.push_str(&normalized);
    }
}

/// `name` gives a prefix its own tier above any other substring; a path
/// prefix is only the top-level folder, so it ranks as a plain substring.
/// Equivalent to `score(&raw_text.link_key(), &pq.lower, name)` without
/// allocating per-candidate `String` keys.
fn score_raw(raw_text: &str, pq: &PreparedQuery, name: bool, scratch: &mut String) -> Option<i64> {
    if raw_text.is_ascii() {
        let hay = raw_text.as_bytes();
        if pq.is_ascii {
            let q = pq.lower.as_bytes();
            let first_pos = if pq.first_lower == pq.first_upper {
                memchr::memchr(pq.first_lower, hay)
            } else {
                memchr::memchr2(pq.first_lower, pq.first_upper, hay)
            }?;
            if first_pos == 0 {
                if hay.len() == q.len() && hay.eq_ignore_ascii_case(q) {
                    return Some(10000);
                }
                if name && hay.len() >= q.len() && hay[..q.len()].eq_ignore_ascii_case(q) {
                    return Some(7000);
                }
            }
            // A leading date is the vault's naming convention for reports and logs,
            // not part of the name: `2026-11-28-call-prep` starts with `call` (#3350).
            if name
                && first_pos <= 11
                && hay.len() >= 11 + q.len()
                && strip_date(raw_text)
                    .is_some_and(|rest| rest.as_bytes()[..q.len()].eq_ignore_ascii_case(q))
            {
                return Some(7000);
            }
            if first_pos + q.len() <= hay.len() {
                if hay[first_pos + 1..first_pos + q.len()].eq_ignore_ascii_case(&q[1..]) {
                    return Some(5000 - first_pos.min(4000) as i64);
                }
                if let Some(rel) =
                    find_ascii_ci(&hay[first_pos + 1..], q, pq.first_lower, pq.first_upper)
                {
                    return Some(5000 - (first_pos + 1 + rel).min(4000) as i64);
                }
            }
            let wanted = pq.nonws_ascii.as_deref()?;
            return fuzzy_ascii_after_first(&hay[first_pos + 1..], &wanted[1..], first_pos as i64);
        }
        return pq
            .nonws_ascii
            .as_deref()
            .and_then(|wanted| fuzzy_ascii(hay, wanted));
    }

    if let Some(wanted) = pq.nonws_ascii.as_deref() {
        if !non_ascii_may_match_ascii_subseq(raw_text.as_bytes(), wanted, pq.has_special_ascii) {
            return None;
        }
    }

    link_key_into(raw_text, scratch);
    score_lower(scratch, &pq.lower, &pq.nonws_chars, name)
}

fn score_lower(text: &str, query: &str, nonws: &[char], name: bool) -> Option<i64> {
    if text == query {
        return Some(10000);
    }
    if name && text.starts_with(query) {
        return Some(7000);
    }
    if name && strip_date(text).is_some_and(|rest| rest.starts_with(query)) {
        return Some(7000);
    }
    if let Some(offset) = text.find(query) {
        return Some(5000 - offset.min(4000) as i64);
    }
    if nonws.is_empty() {
        return None;
    }
    let mut qi = 0usize;
    let mut next = nonws[0];
    let mut gaps = 0i64;
    for c in text.chars() {
        if c == next {
            qi += 1;
            if qi == nonws.len() {
                return Some(1000 - gaps);
            }
            next = nonws[qi];
        } else {
            gaps += 1;
        }
    }
    None
}

/// The text after a leading `YYYY-MM-DD` and one separator, if it has one.
fn strip_date(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| {
        bytes
            .get(range)
            .is_some_and(|part| part.iter().all(u8::is_ascii_digit))
    };
    (digits(0..4)
        && bytes.get(4) == Some(&b'-')
        && digits(5..7)
        && bytes.get(7) == Some(&b'-')
        && digits(8..10)
        && matches!(bytes.get(10), Some(b'-' | b'_' | b' ')))
    .then(|| &text[11..])
}

/// The leading `YYYY-MM-DD` of a path's file name; ISO dates sort as text.
pub fn name_date(path: &str) -> Option<&str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    strip_date(name).map(|_| &name[..10])
}

/// Descending tie-break key for [`name_date`]: undated names map to `u32::MAX`
/// (ahead of all dated names); dated names map to `YYYYMMDD` (`0..=99_999_999`),
/// preserving exact lexicographical ordering without allocations.
pub(crate) fn name_date_rank(path: &str) -> u32 {
    let Some(date) = name_date(path) else {
        return u32::MAX;
    };
    let b = date.as_bytes();
    let d = |i: usize| u32::from(b[i] - b'0');
    let year = d(0) * 1000 + d(1) * 100 + d(2) * 10 + d(3);
    let month = d(5) * 10 + d(6);
    let day = d(8) * 10 + d(9);
    year * 10_000 + month * 100 + day
}

/// Tantivy emits escaped text and `<b>` marks. Use the actual matched token,
/// not query syntax or its stem, when landing in the rendered document.
pub fn matched_text(html: &str) -> Option<String> {
    let (_, rest) = html.split_once("<b>")?;
    let (text, _) = rest.split_once("</b>")?;
    Some(
        text.replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&#39;", "'")
            .replace("&#x27;", "'")
            .replace("&amp;", "&"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dated_names_match_after_the_date_and_list_newest_first() {
        let notes: Vec<_> = [
            "reports/2026-09-09-zephyr-rent-coverage.md",
            "reports/2026-11-28-zephyr-call-prep.md",
            "reports/2026-10-04-zephyr-cash-flow.md",
            "reports/2026-11-26-case-fines-zephyr.md",
            "reports/zephyr-summary.md",
        ]
        .iter()
        .map(|path| Note {
            path: (*path).into(),
            title: path
                .rsplit('/')
                .next()
                .unwrap()
                .trim_end_matches(".md")
                .into(),
        })
        .collect();
        // A title that starts with the word ranks with a dated name that does.
        let titles = HashMap::from([(
            "reports/2026-09-09-zephyr-rent-coverage.md".to_string(),
            "Zephyr: rent coverage".to_string(),
        )]);
        let found: Vec<_> = search_titled(&notes, &titles, "zephyr", &[], 10)
            .into_iter()
            .map(|note| note.path)
            .collect();
        assert_eq!(
            found,
            [
                // An undated name keeps its place above dated ones.
                "reports/zephyr-summary.md",
                "reports/2026-11-28-zephyr-call-prep.md",
                "reports/2026-10-04-zephyr-cash-flow.md",
                "reports/2026-09-09-zephyr-rent-coverage.md",
                // The word inside the name, not after the date: a lower tier.
                "reports/2026-11-26-case-fines-zephyr.md",
            ]
        );
        assert_eq!(name_date("a/2026-11-28-x.md"), Some("2026-11-28"));
        assert_eq!(name_date("2026-11-28.md"), None);
        assert_eq!(name_date("a/notes-2026-11-28.md"), None);
    }

    #[test]
    fn project_ranking_keeps_the_same_context_across_state_and_log() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/lifecycle-vault");
        let folders = crate::vault_conventions::Folders::load(&root);
        let paths = [
            "log/health/other/decisions/Plan.md",
            "state/health/sleep/Plan.md",
            "log/health/sleep/decisions/Plan.md",
        ];
        let notes = paths.map(|path| Note {
            path: path.into(),
            title: "Plan".into(),
        });
        let aliases = paths
            .iter()
            .map(|path| ((*path).into(), vec!["Evening marker".into()]))
            .collect();
        let found = search_named_first_by(
            &notes,
            &HashMap::new(),
            &aliases,
            "evening marker",
            &[],
            |path| folders.project_contains("state/health/sleep", path),
            3,
        );
        assert_eq!(
            found
                .iter()
                .map(|note| note.path.as_str())
                .collect::<Vec<_>>(),
            [paths[2], paths[1], paths[0]]
        );
    }

    #[test]
    fn issue1587_shims_require_only_a_local_agents_import() {
        for source in [
            "@AGENTS.md",
            "@./AGENTS.md",
            " \r\n\u{feff}  @./AGENTS.md \r\n ",
            "\u{feff}@AGENTS.md\n",
        ] {
            for path in ["CLAUDE.md", "Project/GEMINI.md"] {
                assert!(is_agent_shim(path, source), "{path}: {source:?}");
            }
        }
        for source in [
            "",
            "# Own rules",
            "@AGENTS.md\nOwn rules",
            "@../AGENTS.md",
            "@agents.md",
            "@AGENTS.md\n@AGENTS.md",
            "@ AGENTS.md",
            "@AGENTS.md # comment",
        ] {
            assert!(!is_agent_shim("CLAUDE.md", source), "{source:?}");
        }
        for path in ["AGENTS.md", "my-CLAUDE.md", "claude.md", "CLAUDE.md.bak"] {
            assert!(!is_agent_shim(path, "@AGENTS.md"));
        }
    }

    #[test]
    fn issue1587_two_megabyte_provider_file_read_is_bounded() {
        let body = vec![b' '; 2 * 1024 * 1024];
        let mut reader = std::io::Cursor::new(body);
        assert!(!read_agent_shim("CLAUDE.md", &mut reader));
        assert_eq!(reader.position(), AGENT_SHIM_MAX_BYTES + 1);
        assert!(read_agent_shim("CLAUDE.md", "@AGENTS.md\r\n".as_bytes()));
        assert!(!read_agent_shim("CLAUDE.md", [0xff].as_slice()));
    }

    #[test]
    fn ranks_whole_vault_names_paths_unicode_and_recent() {
        let notes: Vec<_> = (0..5000)
            .map(|i| Note {
                path: format!("area-{i}/Note {i}.md"),
                title: format!("Note {i}"),
            })
            .collect();
        let recent = vec![notes[4999].path.clone()];
        assert_eq!(search(&notes, "", &recent, 30)[0].path, notes[4999].path);
        assert_eq!(
            search(&notes, "Note 4999", &[], 30)[0].path,
            notes[4999].path
        );
        assert_eq!(
            search(&notes, "a4999/n4999", &[], 30)[0].path,
            notes[4999].path
        );
        assert!(search(&notes, "absent", &[], 30).is_empty());
        let russian = vec![Note {
            path: "Работа/Заметка.md".into(),
            title: "Заметка".into(),
        }];
        assert_eq!(search(&russian, "ЗМТ", &[], 30).len(), 1);
        for length in 1..="Note 4999".len() {
            assert!(!search(&notes, &"Note 4999"[..length], &recent, 30).is_empty());
        }
    }
    #[test]
    fn display_titles_match_alongside_names_and_paths() {
        let notes = vec![
            Note {
                path: "Projects/2026-10-06-kickoff.md".into(),
                title: "2026-10-06-kickoff".into(),
            },
            Note {
                path: "Projects/Roadmap.md".into(),
                title: "Roadmap".into(),
            },
        ];
        let titles = HashMap::from([(
            "Projects/2026-10-06-kickoff.md".to_string(),
            "Quarterly planning".to_string(),
        )]);
        let paths = |query: &str| -> Vec<String> {
            search_titled(&notes, &titles, query, &[], 30)
                .into_iter()
                .map(|note| note.path)
                .collect()
        };
        // Resolved title: substring and fuzzy.
        assert_eq!(paths("quarterly"), ["Projects/2026-10-06-kickoff.md"]);
        assert_eq!(paths("qplan"), ["Projects/2026-10-06-kickoff.md"]);
        // File name and path still match.
        assert_eq!(paths("kickoff"), ["Projects/2026-10-06-kickoff.md"]);
        assert_eq!(paths("proj/road"), ["Projects/Roadmap.md"]);
        // Without titles, the resolved title is not searchable (positive control).
        assert!(search(&notes, "quarterly", &[], 30).is_empty());
    }
    #[test]
    fn inventory_lists_every_openable_file_with_its_extension() {
        let notes = vec![Note {
            path: "Health/medications.md".into(),
            title: "medications".into(),
        }];
        let entry = |path: &str, kind| VaultEntry {
            path: path.into(),
            kind,
        };
        let entries = [
            entry("Health", EntryKind::Directory),
            entry("Health/medications.md", EntryKind::Markdown),
            entry("Health/medications-data.toml", EntryKind::Attachment),
            entry("tg.log", EntryKind::Attachment),
        ];
        let files: Vec<_> = inventory(notes, &entries)
            .into_iter()
            .map(|note| (note.path, note.title))
            .collect();
        assert_eq!(
            files,
            [
                ("Health/medications.md".into(), "medications".into()),
                (
                    "Health/medications-data.toml".into(),
                    "medications-data.toml".into()
                ),
                ("tg.log".into(), "tg.log".into()),
            ] as [(String, String); 3]
        );
    }
    #[test]
    fn non_markdown_files_match_without_burying_notes() {
        let entries: Vec<_> = [
            "tg.log",
            "Health/medications-data.toml",
            "Archive/old-medications.csv",
            "Media/medications-chart.png",
        ]
        .into_iter()
        .map(|path| VaultEntry {
            path: path.into(),
            kind: EntryKind::Attachment,
        })
        .collect();
        let notes = inventory(
            [
                ("Health/medications.md", "medications"),
                ("Health/Telegram.md", "Telegram"),
                ("medical/Plan.md", "Plan"),
            ]
            .map(|(path, title)| Note {
                path: path.into(),
                title: title.into(),
            }),
            &entries,
        );
        let titles = HashMap::from([(
            "Health/medications.md".to_string(),
            "Medications".to_string(),
        )]);
        let paths = |query: &str| -> Vec<String> {
            search_titled(&notes, &titles, query, &[], 30)
                .into_iter()
                .map(|note| note.path)
                .collect()
        };
        // Non-Markdown files are found by name, extension included.
        assert_eq!(paths("tg.log"), ["tg.log"]);
        assert_eq!(paths("tg")[0], "tg.log");
        assert_eq!(paths("toml"), ["Health/medications-data.toml"]);
        // Name prefix beats substring; at equal strength the note comes first.
        assert_eq!(
            paths("medications"),
            [
                "Health/medications.md",
                "Health/medications-data.toml",
                "Media/medications-chart.png",
                "Archive/old-medications.csv",
            ]
        );
        // A folder prefix is not a name prefix.
        assert_eq!(paths("med")[..3], paths("medications")[..3]);
        // The empty query lists notes before other files; recency still wins.
        let all: Vec<_> = search(&notes, "", &[], 30)
            .into_iter()
            .map(|note| note.path)
            .collect();
        assert_eq!(all.len(), 7);
        assert!(all[..3].iter().all(|path| path.ends_with(".md")));
        let recent = vec!["tg.log".to_string()];
        assert_eq!(search(&notes, "", &recent, 30)[0].path, "tg.log");
    }
    #[test]
    fn project_matches_rank_before_the_rest_of_the_vault() {
        // #1518: inside a project, Files lists the project first.
        let note = |path: &str| Note {
            path: path.into(),
            title: path
                .rsplit('/')
                .next()
                .unwrap()
                .trim_end_matches(".md")
                .into(),
        };
        let notes = vec![
            note("plan.md"),
            note("Dev/App/design/plan draft.md"),
            note("Dev/Apps/plan.md"),
            note("Dev/App/notes.md"),
        ];
        let empty = HashMap::new();
        let aliases = std::collections::BTreeMap::new();
        let paths = |first: &str, recent: &[String]| -> Vec<String> {
            search_named_first(&notes, &empty, &aliases, "plan", recent, first, 30)
                .into_iter()
                .map(|n| n.path)
                .collect()
        };
        // Whole vault: the exact name wins, a sibling folder is not the project.
        assert_eq!(
            paths("", &[]),
            [
                "Dev/Apps/plan.md",
                "plan.md",
                "Dev/App/design/plan draft.md"
            ]
        );
        assert_eq!(paths("", &[]), {
            search_named(&notes, &empty, &aliases, "plan", &[], 30)
                .into_iter()
                .map(|n| n.path)
                .collect::<Vec<_>>()
        });
        // In the project its weaker match leads; the rest keeps its order.
        assert_eq!(
            paths("Dev/App", &[]),
            [
                "Dev/App/design/plan draft.md",
                "Dev/Apps/plan.md",
                "plan.md"
            ]
        );
        assert_eq!(paths("Dev/App/", &[]), paths("Dev/App", &[]));
        // Recency still orders equal matches inside each part.
        let recent = vec!["Dev/Apps/plan.md".to_string(), "plan.md".to_string()];
        assert_eq!(
            paths("Dev/App", &recent),
            [
                "Dev/App/design/plan draft.md",
                "plan.md",
                "Dev/Apps/plan.md"
            ]
        );
    }
    #[test]
    fn agent_files_are_exact_conventional_names_in_any_folder() {
        for path in [
            "AGENTS.md",
            "CLAUDE.md",
            "GEMINI.md",
            "SKILL.md",
            "CONTEXT.md",
            "ANTIGRAVITY.md",
            "Dev/Areas/okilum/AGENTS.md",
            "Dev/Areas/okilum/CLAUDE.md",
            "_Assets/Skills/review/SKILL.md",
            "Работа/Проект/GEMINI.md",
        ] {
            assert!(is_agent_file(path), "{path}");
            assert!(FileFilter::AgentFiles.admits(path), "{path}");
            assert!(!FileFilter::Default.admits(path), "{path}");
        }
        for path in [
            "my-AGENTS.md",
            "Dev/my-AGENTS.md",
            "Dev/AGENTS.md.bak",
            "Dev/AGENTS",
            "Dev/agents.md",
            "agent.md",
            "Dev/AGENT.md",
            "Dev/context.md",
            "Dev/Claude.md",
            "Dev/AGENTS.md/notes.md",
            "Agents/Agent notes.md",
            "Dev/agent-handbook.md",
            "Dev/SKILLS.md",
            "Dev/AGENTS .md",
            "Area/@AgentContract.md",
            "_AgentContract.md",
            "AgentContract.md",
        ] {
            assert!(!is_agent_file(path), "{path}");
            assert!(FileFilter::Default.admits(path), "{path}");
            assert!(!FileFilter::AgentFiles.admits(path), "{path}");
        }
        assert_eq!(FileFilter::default(), FileFilter::Default);
        // #2940: the vault-root contract joins the Agent files view, while the
        // naming rule (tree visibility, Rules discovery) stays unchanged.
        assert!(!is_agent_file("@AgentContract.md"));
        assert!(FileFilter::AgentFiles.admits("@AgentContract.md"));
        assert!(!FileFilter::Default.admits("@AgentContract.md"));
    }
    #[test]
    fn filtering_the_inventory_precedes_the_result_limit() {
        // Excluded exact matches outnumber the limit; the only admitted match
        // ranks below all of them, so a post-limit filter would lose it.
        let mut notes: Vec<_> = (0..150)
            .map(|i| Note {
                path: format!("Area {i}/AGENTS.md"),
                title: "AGENTS".into(),
            })
            .collect();
        notes.push(Note {
            path: "Zone/agents-handbook-review.md".into(),
            title: "agents-handbook-review".into(),
        });
        let empty = HashMap::new();
        let aliases = std::collections::BTreeMap::new();
        let ranked = |notes: &[Note]| -> Vec<String> {
            search_named_first(notes, &empty, &aliases, "agents", &[], "", 100)
                .into_iter()
                .map(|n| n.path)
                .collect()
        };
        let unfiltered = ranked(&notes);
        assert_eq!(unfiltered.len(), 100);
        assert!(
            !unfiltered.contains(&"Zone/agents-handbook-review.md".to_string()),
            "positive control: a post-limit filter would find nothing"
        );
        let admitted: Vec<_> = notes
            .iter()
            .filter(|n| FileFilter::Default.admits(&n.path))
            .cloned()
            .collect();
        assert_eq!(ranked(&admitted), ["Zone/agents-handbook-review.md"]);
        let agents: Vec<_> = notes
            .iter()
            .filter(|n| FileFilter::AgentFiles.admits(&n.path))
            .cloned()
            .collect();
        let agents = ranked(&agents);
        assert_eq!(agents.len(), 100);
        assert!(agents.iter().all(|path| path.ends_with("/AGENTS.md")));
    }
    #[test]
    fn landing_uses_literal_match_not_query_expression() {
        assert_eq!(
            matched_text("a <b>running</b> example"),
            Some("running".into())
        );
        assert_eq!(matched_text("<b>A&amp;B&lt;C</b>"), Some("A&B<C".into()));
        assert_eq!(matched_text("no marks"), None);
    }

    #[test]
    fn optimized_ranking_matches_reference_implementation_exactly() {
        fn ref_score(text: &str, query: &str, name: bool) -> Option<i64> {
            if text == query {
                return Some(10000);
            }
            if name && text.starts_with(query) {
                return Some(7000);
            }
            if name && strip_date(text).is_some_and(|rest| rest.starts_with(query)) {
                return Some(7000);
            }
            if let Some(offset) = text.find(query) {
                return Some(5000 - offset.min(4000) as i64);
            }
            let mut wanted = query.chars().filter(|c| !c.is_whitespace());
            let mut next = wanted.next()?;
            let mut gaps = 0;
            for c in text.chars() {
                if c == next {
                    match wanted.next() {
                        Some(c) => next = c,
                        None => return Some(1000 - gaps),
                    }
                } else {
                    gaps += 1;
                }
            }
            None
        }

        #[allow(clippy::too_many_arguments)]
        fn reference_search(
            notes: &[Note],
            titles: &HashMap<String, String>,
            aliases: &std::collections::BTreeMap<String, Vec<String>>,
            query: &str,
            recent: &[String],
            admit: impl Fn(&str) -> bool,
            inside: impl Fn(&str) -> bool,
            limit: usize,
        ) -> Vec<Note> {
            let query = query.trim().link_key();
            let mut matches: Vec<_> = notes
                .iter()
                .filter(|note| admit(&note.path))
                .filter_map(|note| {
                    let score =
                        if query.is_empty() {
                            0
                        } else {
                            let display = titles.get(&note.path).map(|t| t.link_key());
                            ref_score(&note.title.link_key(), &query, true)
                                .into_iter()
                                .chain(display.and_then(|title| ref_score(&title, &query, true)))
                                .chain(
                                    aliases.get(&note.path).into_iter().flatten().filter_map(
                                        |name| ref_score(&name.link_key(), &query, true),
                                    ),
                                )
                                .map(|s| s + 1000)
                                .chain(ref_score(&note.path.link_key(), &query, false))
                                .max()?
                        };
                    let recency = recent
                        .iter()
                        .rposition(|p| p == &note.path)
                        .map(|i| i + 1)
                        .unwrap_or(0);
                    Some((note, score, recency, inside(&note.path)))
                })
                .collect();
            matches.sort_by(|a, b| {
                b.3.cmp(&a.3)
                    .then(b.1.cmp(&a.1))
                    .then(b.2.cmp(&a.2))
                    .then(is_markdown(&b.0.path).cmp(&is_markdown(&a.0.path)))
                    .then(
                        name_date(&a.0.path)
                            .map(std::cmp::Reverse)
                            .cmp(&name_date(&b.0.path).map(std::cmp::Reverse)),
                    )
                    .then(a.0.path.cmp(&b.0.path))
            });
            matches
                .into_iter()
                .take(limit)
                .map(|(note, _, _, _)| note.clone())
                .collect()
        }

        let notes = vec![
            Note {
                path: "Proj/2026-11-28-Alpha-Report.md".into(),
                title: "2026-11-28-Alpha-Report".into(),
            },
            Note {
                path: "Proj/2026-09-01-Alpha-Report.md".into(),
                title: "2026-09-01-Alpha-Report".into(),
            },
            Note {
                path: "Proj/0000-00-00-Alpha-Zero.md".into(),
                title: "0000-00-00-Alpha-Zero".into(),
            },
            Note {
                path: "Proj/Alpha.md".into(),
                title: "Alpha".into(),
            },
            Note {
                path: "Proj/Alpha.toml".into(),
                title: "Alpha.toml".into(),
            },
            Note {
                path: "Other/Alpha.md".into(),
                title: "Alpha".into(),
            },
            Note {
                path: "Other/AGENTS.md".into(),
                title: "AGENTS".into(),
            },
            Note {
                path: "Работа/2026-10-10-Заметка.md".into(),
                title: "2026-10-10-Заметка".into(),
            },
            Note {
                path: "Работа/И\u{0306}огурт.md".into(), // NFD decomposed Й
                title: "И\u{0306}огурт".into(),
            },
            Note {
                path: "Greek/ΟΔΟΣ.md".into(), // final sigma Σ -> ς
                title: "ΟΔΟΣ".into(),
            },
            Note {
                path: "Hebrew/שלום.md".into(),
                title: "שלום".into(),
            },
            Note {
                path: "Unicode/\u{212A}elvin.md".into(),
                title: "\u{212A}elvin".into(),
            },
            Note {
                path: "Unicode/\u{0130}stanbul.md".into(),
                title: "\u{0130}stanbul".into(),
            },
            Note {
                path: "plan.md".into(),
                title: "Plan".into(),
            },
            Note {
                path: "grave.md".into(),
                title: "Code\u{1FEF}block".into(),
            },
            Note {
                path: "Space/ab.md".into(),
                title: "ab".into(),
            },
            // Duplicate path to verify stable tie-breaking.
            Note {
                path: "Dup/Same.md".into(),
                title: "First".into(),
            },
            Note {
                path: "Dup/Same.md".into(),
                title: "Second".into(),
            },
        ];
        let titles = HashMap::from([
            (
                "Proj/2026-09-01-Alpha-Report.md".to_string(),
                "Executive Alpha Summary".to_string(),
            ),
            ("Hebrew/שלום.md".to_string(), "Shalom Greeting".to_string()),
            ("plan.md".to_string(), "Plan\u{037E}draft".to_string()),
        ]);
        let aliases = std::collections::BTreeMap::from([
            (
                "Other/Alpha.md".to_string(),
                vec!["Main Alpha".to_string(), "α-alias".to_string()],
            ),
            (
                "Работа/2026-10-10-Заметка.md".to_string(),
                vec!["Зам-алиас".to_string()],
            ),
        ]);
        let recent = vec![
            "Other/Alpha.md".to_string(),
            "Proj/Alpha.toml".to_string(),
            "Other/Alpha.md".to_string(), // duplicate: last index wins
        ];

        for query in [
            "",
            "   ",
            "alpha",
            "ALPHA",
            "al",
            "p/ar",
            "a\u{00A0}r",
            "main alpha",
            "executive",
            "зам",
            "змт",
            "йог",
            "οδος",
            "שלום",
            "shalom",
            "kelvin",
            "istanbul",
            "plan;draft",
            "plan\u{037E}draft",
            "code`block",
            "a b",
            "same",
            "absent-xyz",
        ] {
            for filter in [FileFilter::Default, FileFilter::AgentFiles] {
                for first in ["", "Proj"] {
                    for limit in [0, 1, 3, 7, 100, usize::MAX] {
                        let admit = |p: &str| filter.admits(p);
                        let inside = |p: &str| {
                            first.is_empty()
                                || p.strip_prefix(first).is_some_and(|r| r.starts_with('/'))
                        };
                        let expected = reference_search(
                            &notes, &titles, &aliases, query, &recent, admit, inside, limit,
                        );
                        let actual = search_named_first_where(
                            &notes, &titles, &aliases, query, &recent, admit, inside, limit,
                        );
                        assert_eq!(
                            actual
                                .iter()
                                .map(|n| (&n.path, &n.title))
                                .collect::<Vec<_>>(),
                            expected
                                .iter()
                                .map(|n| (&n.path, &n.title))
                                .collect::<Vec<_>>(),
                            "mismatch for query={query:?} filter={filter:?} first={first:?} limit={limit}"
                        );
                    }
                }
            }
        }
        // Confirm canonically equivalent Greek question mark (U+037E -> ';') and
        // Greek varia (U+1FEF -> '`') match their ASCII queries.
        let semi_hits = search_named_first_where(
            &notes,
            &titles,
            &aliases,
            "plan;draft",
            &recent,
            |_| true,
            |_| false,
            10,
        );
        assert!(
            semi_hits.iter().any(|n| n.path == "plan.md"),
            "expected Plan\\u{{037E}}draft to match ASCII `plan;draft`: {semi_hits:?}"
        );
        let grave_hits = search_named_first_where(
            &notes,
            &titles,
            &aliases,
            "code`block",
            &recent,
            |_| true,
            |_| false,
            10,
        );
        assert!(
            grave_hits.iter().any(|n| n.path == "grave.md"),
            "expected Code\\u{{1FEF}}block to match ASCII `code`block`: {grave_hits:?}"
        );
    }

    #[test]
    fn exhaustive_unicode_link_key_ascii_preimages_covered_by_prefilter() {
        let mut buf = [0u8; 4];
        for ch in '\u{80}'..=char::MAX {
            let s = ch.encode_utf8(&mut buf);
            let lead = s.as_bytes()[0];
            let key = s.link_key();
            for b in key.bytes() {
                if b.is_ascii() {
                    assert!(
                        matches!(b, b'k' | b'i' | b';' | b'`'),
                        "unexpected non-ASCII char U+{:04X} link_key produces ASCII byte {:?} ({key:?})",
                        ch as u32,
                        b as char
                    );
                    assert!(
                        matches!(lead, 0xC4 | 0xCD | 0xE1 | 0xE2),
                        "unexpected UTF-8 lead byte 0x{lead:02X} for U+{:04X}",
                        ch as u32
                    );
                }
            }
        }
    }
}
