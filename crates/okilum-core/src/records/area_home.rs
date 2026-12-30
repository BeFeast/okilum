//! Read-only presentation of lifecycle area and context homes.

use super::{
    origin::{Origins, Page, Piece, Section},
    FieldSchema, Fields, Link, NoteRecord, Projection, Value,
};
use crate::{
    document_links::{self, IndexedResolver},
    render,
    vault::{warm::Snapshot, EntryKind},
    vault_descriptor::{suffix, Domain, Layout},
    Resolution, Vault,
};
use comrak::{nodes::NodeValue, parse_document, Arena};
use std::{cmp::Reverse, collections::BTreeMap, fmt::Write, ops::Range, sync::Arc};
use time::{Date, Duration};

const START: &str = "<!-- okilum:home:start -->";
const END: &str = "<!-- okilum:home:end -->";
const LEGACY_START: &str = "<!-- waiting:start -->";
const LEGACY_END: &str = "<!-- waiting:end -->";
const HEADINGS: [&str; 4] = ["Ждёт", "Сегодня", "Ключевые знания", "Изменилось за 7 дней"];
const LABELS: [&str; 4] = ["Waiting", "Today", "Key knowledge", "Changed in 7 days"];
const SECTIONS: [Section; 4] = [
    Section::Waiting,
    Section::Today,
    Section::KeyKnowledge,
    Section::Changed,
];

pub struct Scope<'a> {
    layout: &'a Layout,
    domain: &'a Domain,
    context: Option<&'a str>,
}

impl<'a> Scope<'a> {
    pub fn for_path(layout: &'a Layout, path: &'a str) -> Option<Self> {
        let (parent, "@index.md") = path.rsplit_once('/')? else {
            return None;
        };
        let domain = layout
            .domains
            .iter()
            .filter(|domain| parent == domain.path || suffix(parent, &domain.path).is_some())
            .max_by_key(|domain| domain.path.len())?;
        let context = suffix(parent, &domain.path);
        if context.is_some_and(|name| name.contains('/') || crate::vault_conventions::hidden(name))
        {
            return None;
        }
        Some(Self {
            layout,
            domain,
            context,
        })
    }
}

pub fn inferred_records(vault: &Vault, snapshot: &Snapshot) -> Option<Arc<Projection>> {
    let schema = FieldSchema::for_area_home(vault.folders().layout()?).ok()?;
    Some(Arc::new(Projection::from_snapshot(
        Arc::new(schema),
        snapshot,
    )))
}

#[derive(Default)]
struct Block<'a> {
    insert_at: usize,
    replace: Option<Range<usize>>,
    sections: [Option<&'a str>; 4],
    /// Offsets of `sections` in the body.
    starts: [usize; 4],
    /// The authored headings of a valid home block.
    headings: [Option<Range<usize>>; 4],
    finding: Option<&'static str>,
}

fn offset(lines: &[usize], line: usize, len: usize) -> usize {
    lines.get(line.saturating_sub(1)).copied().unwrap_or(len)
}

fn marker_range(
    markers: &[(usize, &str)],
    start: &str,
    end: &str,
) -> Result<Option<(usize, usize)>, ()> {
    let mut relevant = markers
        .iter()
        .filter(|(_, text)| *text == start || *text == end);
    match (relevant.next(), relevant.next(), relevant.next()) {
        (None, None, None) => Ok(None),
        (Some(&(a, first)), Some(&(b, second)), None) if first == start && second == end => {
            Ok(Some((a, b)))
        }
        _ => Err(()),
    }
}

fn parse(body: &str) -> Block<'_> {
    let lines = render::markdown_line_offsets(body);
    let arena = Arena::new();
    let root = parse_document(&arena, body, &render::comrak_options());
    let mut first_h1 = None;
    let mut headings = Vec::new();
    let mut markers = Vec::new();
    for node in root.children() {
        let data = node.data.borrow();
        let line = data.sourcepos.start.line;
        match &data.value {
            NodeValue::Heading(heading) if heading.level <= 2 => {
                if heading.level == 1 && first_h1.is_none() {
                    first_h1 = Some(data.sourcepos.end.line);
                }
                headings.push((
                    line,
                    data.sourcepos.end.line,
                    heading.level,
                    document_links::heading_text(node),
                ));
            }
            NodeValue::HtmlBlock(html) => {
                if let Some(marker) = [START, END, LEGACY_START, LEGACY_END]
                    .into_iter()
                    .find(|marker| *marker == html.literal.trim())
                {
                    markers.push((line, marker));
                }
            }
            _ => {}
        }
    }

    let at = |line| offset(&lines, line, body.len());
    let insert_at = first_h1.map_or(0, |line| at(line + 1));
    let mut block = Block {
        insert_at,
        ..Block::default()
    };
    match marker_range(&markers, START, END) {
        Ok(Some((start, end))) => {
            let inside: Vec<_> = headings
                .iter()
                .filter(|(line, ..)| (start + 1..end).contains(line))
                .collect();
            if at(start) >= insert_at && first_h1.is_some() {
                block.replace = Some(at(start)..at(end + 1));
            }
            let valid = first_h1.is_some()
                && at(start) >= insert_at
                && body[insert_at..at(start)].trim().is_empty()
                && inside.len() == HEADINGS.len()
                && body[at(start + 1)..at(inside[0].0)].trim().is_empty()
                && inside
                    .iter()
                    .zip(HEADINGS)
                    .all(|((_, _, level, title), expected)| *level == 2 && title == expected);
            if valid {
                for (index, (line, last_line, _, _)) in inside.iter().enumerate() {
                    let next = inside.get(index + 1).map_or(end, |heading| heading.0);
                    let (heading, start) = (at(*line), at(last_line + 1));
                    let len = body[heading..start].trim_end().len();
                    block.headings[index] = Some(heading..heading + len);
                    block.starts[index] = start;
                    block.sections[index] = Some(&body[start..at(next)]);
                }
                return block;
            }
        }
        Ok(None) => {
            match marker_range(&markers, LEGACY_START, LEGACY_END) {
                Ok(Some((start, end))) => {
                    block.starts[0] = at(start + 1);
                    block.sections[0] = Some(&body[at(start + 1)..at(end)]);
                    block.replace = Some(at(start)..at(end + 1));
                }
                Ok(None) => {}
                Err(()) => {
                    block.finding =
                        Some("The legacy Waiting block is malformed. Showing live sections.")
                }
            }
            return block;
        }
        Err(()) => {}
    }
    block.finding = Some("The generated home block is malformed. Showing live sections.");
    block
}

/// How many entries the home note's Waiting section lists.
pub(super) fn waiting_count(source: &str) -> usize {
    parse(render::without_frontmatter(source)).sections[0].map_or(0, |text| {
        text.lines().filter(|line| line.starts_with("- ")).count()
    })
}

/// Notes in one list block. The reader lays out whole blocks, so a topic with
/// hundreds of notes is several lists: a new bullet marker starts the next one.
const NOTES_PER_LIST: usize = 50;

/// A generated list with the other bullet marker, so that it stays a separate
/// block next to a `-` list.
fn other_bullets(list: &str) -> String {
    list.lines()
        .map(|line| format!("*{}\n", &line[1..]))
        .collect()
}

/// Whether the first bullet in `text` is a `-`. Anything may stand before it:
/// comments and footnote definitions disappear before the page is parsed.
fn first_bullet_is_dash(text: &str) -> bool {
    text.lines()
        .map(str::trim_start)
        .find(|line| {
            line.strip_prefix(['-', '*', '+'])
                .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t']))
        })
        .is_some_and(|line| line.starts_with('-'))
}

/// Every note of a topic, newest first: its state and log notes and the
/// knowledge related to its home note.
fn all_notes(
    projection: &Projection,
    vault: &Vault,
    scope: &Scope<'_>,
    home: &str,
) -> Option<String> {
    let context = scope.context?;
    let zone = projection.schema().timezone;
    let mut notes: Vec<_> = projection
        .notes()
        .filter(|note| {
            if note.path == home {
                return false;
            }
            if suffix(&note.path, &scope.layout.roots.knowledge).is_some() {
                return related_to(note, vault, home);
            }
            super::areas::locate(scope.layout, &note.path)
                == Some((scope.domain.id.as_str(), Some(context)))
        })
        .map(|note| {
            let day = |key| date(&note.fields, key, zone);
            (Reverse(day("updated").or_else(|| day("date"))), note)
        })
        .collect();
    notes.sort_by_key(|(date, note)| (*date, &note.path));
    let mut out = String::new();
    for (index, list) in notes.chunks(NOTES_PER_LIST).enumerate() {
        let start = out.len();
        for (_, note) in list {
            note_link(&mut out, note, None);
        }
        if index % 2 == 1 {
            let other = out.split_off(start);
            out.push_str(&other_bullets(&other));
        }
    }
    (!out.is_empty()).then_some(out)
}

/// How many notes [`all_notes`] would also list without `scope.exclude` in
/// `@Schema/fields.yaml`. They have no records; the projection keeps their typed
/// `related_to` links, so this reads no files.
fn hidden_notes(projection: &Projection, vault: &Vault, scope: &Scope<'_>, home: &str) -> usize {
    let Some(context) = scope.context else {
        return 0;
    };
    let schema = projection.schema();
    vault
        .entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::Markdown && entry.path != home)
        .map(|entry| entry.path.as_str())
        .filter(|path| schema.hidden_by_scope_exclude(path))
        .filter(|path| {
            if suffix(path, &scope.layout.roots.knowledge).is_some() {
                return projection
                    .hidden_related(path)
                    .iter()
                    .any(|link| links_home(link, path, vault, home));
            }
            super::areas::locate(scope.layout, path)
                == Some((scope.domain.id.as_str(), Some(context)))
        })
        .count()
}

fn related_to(note: &NoteRecord, vault: &Vault, home: &str) -> bool {
    let related = match note.fields.get("related_to") {
        Some(Value::List(values)) => values.as_slice(),
        Some(value) => std::slice::from_ref(value),
        None => &[],
    };
    related.iter().any(
        |value| matches!(value, Value::Link(link) if links_home(link, &note.path, vault, home)),
    )
}

fn links_home(link: &Link, from: &str, vault: &Vault, home: &str) -> bool {
    matches!(link.resolve(vault, from), Resolution::Resolved { path } if path == home)
}

fn label<'a>(fields: &'a Fields, key: &str) -> Option<&'a str> {
    match fields.get(key)? {
        Value::String(text) => Some(text),
        _ => None,
    }
}

fn date(fields: &Fields, key: &str, zone: chrono_tz::Tz) -> Option<Date> {
    let value = fields.get(key)?;
    match value {
        Value::DateTime(stamp) => super::value::local_day(*stamp, zone),
        Value::String(text) => super::value::date(text),
        _ => value.as_date(),
    }
}

fn note_link(out: &mut String, note: &NoteRecord, text: Option<&str>) {
    let label = text
        .or_else(|| label(&note.fields, "title"))
        .unwrap_or(&note.path);
    let mut escaped = String::new();
    for ch in label.chars() {
        if matches!(ch, '\r' | '\n' | '\t') {
            escaped.push(' ');
        } else {
            if ch.is_ascii_punctuation() {
                escaped.push('\\');
            }
            escaped.push(ch);
        }
    }
    let url = document_links::encode(&note.path);
    writeln!(out, "- [{escaped}]({}{url})", render::WIKI_SCHEME).unwrap();
}

fn live(
    projection: &Projection,
    vault: &Vault,
    scope: &Scope<'_>,
    home: &str,
    today: Date,
    authored_knowledge: &[String],
) -> [String; 4] {
    let zone = projection.schema().timezone;
    let day = |fields: &Fields, key| date(fields, key, zone);
    let log_root = format!("{}/{}", scope.layout.roots.log, scope.domain.id);
    let mut waiting = Vec::new();
    let mut active = String::new();
    let mut knowledge = Vec::new();
    let mut changed = Vec::new();
    for note in projection.notes() {
        let fields = &note.fields;
        let layer = label(fields, "layer");
        if suffix(&note.path, &scope.layout.roots.knowledge).is_some() {
            let matches = if scope.context.is_some() {
                authored_knowledge.contains(&note.path) || related_to(note, vault, home)
            } else {
                label(fields, "area") == Some(scope.domain.name.as_str())
            };
            if matches {
                knowledge.push((
                    Reverse(day(fields, "updated").or_else(|| day(fields, "date"))),
                    note,
                ));
            }
            continue;
        }
        let relative =
            suffix(&note.path, &scope.domain.path).or_else(|| suffix(&note.path, &log_root));
        let Some(relative) = relative else { continue };
        if note.path == home
            || crate::vault_conventions::hidden(
                relative.strip_suffix("/@index.md").unwrap_or(relative),
            )
        {
            continue;
        }
        if scope
            .context
            .is_some_and(|context| suffix(relative, context).is_none())
        {
            continue;
        }
        if !matches!(layer, Some("state" | "log"))
            || label(fields, "area") != Some(scope.domain.name.as_str())
        {
            continue;
        }
        let due = day(fields, "due");
        let next_check = day(fields, "next_check");
        let needs_decision = ["status", "case_status", "decision_status"]
            .into_iter()
            .any(|key| label(fields, key) == Some("needs-decision"));
        if needs_decision || due.is_some() {
            waiting.push((due, 0, note, None));
        }
        if due == Some(today) || next_check == Some(today) {
            note_link(&mut active, note, None);
        }
        for task in &note.tasks {
            if task.fields.get("checked") != Some(&Value::Bool(false)) {
                continue;
            }
            let due = day(&task.fields, "due");
            let text = label(&task.fields, "text");
            let priority = match task.fields.get("priority") {
                Some(Value::Number(value)) => value.as_i64().unwrap_or(0),
                _ => 0,
            };
            waiting.push((due, priority, note, text));
            if due == Some(today) || day(&task.fields, "next_check") == Some(today) {
                note_link(&mut active, note, text);
            }
        }
        let recent = day(
            fields,
            if layer == Some("log") {
                "date"
            } else {
                "updated"
            },
        )
        .or_else(|| day(fields, "updated"))
        .or_else(|| day(fields, "date"));
        if let Some(recent) =
            recent.filter(|date| *date >= today - Duration::days(7) && *date <= today)
        {
            changed.push((Reverse(recent), note));
        }
    }
    waiting.sort_by_key(|(due, priority, note, _)| (due.is_none(), *due, *priority, &note.path));
    knowledge.sort_by_key(|(date, note)| (*date, &note.path));
    changed.sort_by_key(|(date, note)| (*date, &note.path));
    let mut pending = String::new();
    for (_, _, note, text) in waiting.into_iter().take(25) {
        note_link(&mut pending, note, text);
    }
    let mut key = String::new();
    for (_, note) in knowledge.into_iter().take(5) {
        note_link(&mut key, note, None);
    }
    let mut recent = String::new();
    for (_, note) in changed.into_iter().take(10) {
        note_link(&mut recent, note, None);
    }
    [pending, active, key, recent]
}

/// `projection` is `None` while the vault's records are still being read. The
/// page then has the sections its note holds and says that the list is coming.
pub fn document(
    vault: &Vault,
    home: &str,
    scope: &Scope<'_>,
    source: &str,
    projection: Option<Result<&Projection, &str>>,
) -> Presentation {
    let pending = projection.is_none();
    let failed = matches!(projection, Some(Err(_)));
    let projection = projection.and_then(Result::ok);
    let body = render::without_frontmatter(source);
    let block = parse(body);
    let missing = block.sections.iter().any(Option::is_none);
    let fallback = if missing {
        projection.map(|projection| {
            let authored_knowledge = if scope.context.is_some() && block.finding.is_none() {
                key_knowledge_links(body, home, scope.layout, &IndexedResolver::new(vault))
            } else {
                Vec::new()
            };
            live(
                projection,
                vault,
                scope,
                home,
                projection.schema().today_now(),
                &authored_knowledge,
            )
        })
    } else {
        None
    };
    // The generated sections go to `insert_at`, and the home block goes away.
    let insert_at = block.insert_at;
    let cut = block.replace.clone().unwrap_or(insert_at..insert_at);
    let after = [
        insert_at..cut.start.max(insert_at),
        cut.end.max(insert_at)..body.len(),
    ];
    let mut page = Page::default();
    page.source(body, 0..cut.start.min(insert_at));
    page.source(body, cut.end.min(insert_at)..insert_at);
    let notice = Piece::Generated(Section::Notice);
    if let Some(finding) = block.finding {
        page.push(notice.clone(), &format!("\n> {finding}\n"));
    }
    if missing && failed {
        page.push(
            notice.clone(),
            "\n> Live home sections are unavailable. Check the vault field contract.\n",
        );
    }
    let sections: Vec<_> = (0..LABELS.len())
        .filter_map(|index| {
            let text = block.sections[index]
                .or_else(|| fallback.as_ref().map(|sections| sections[index].as_str()))
                .unwrap_or_default()
                .trim_matches(['\n', '\r']);
            // A live section with nothing in it is left out, not shown as a bare heading.
            (!text.trim().is_empty()).then_some((index, text))
        })
        .collect();
    for (position, (index, text)) in sections.iter().enumerate() {
        let (index, section) = (*index, SECTIONS[*index]);
        let heading = block.headings[index]
            .clone()
            .map_or(Piece::Heading(section), Piece::SourceHeading);
        page.push(Piece::Generated(section), "\n");
        page.push(heading, &format!("## {}\n\n", LABELS[index]));
        if let Some(copied) = block.sections[index] {
            let trimmed = copied.len() - copied.trim_start_matches(['\n', '\r']).len();
            page.push(Piece::Source(block.starts[index] + trimmed), text);
        } else if position + 1 == sections.len()
            && first_bullet_is_dash(&after.clone().map(|range| &body[range]).concat())
        {
            page.push(
                Piece::Generated(section),
                other_bullets(text).trim_end_matches('\n'),
            );
        } else {
            page.push(Piece::Generated(section), text);
        }
        page.push(Piece::Generated(section), "\n");
    }
    page.push(notice, "\n");
    for range in after {
        page.source(body, range);
    }
    if let Some(projection) = projection {
        let notes = all_notes(projection, vault, scope, home);
        let hidden = hidden_notes(projection, vault, scope, home);
        if notes.is_some() || hidden > 0 {
            page.push(Piece::Heading(Section::AllNotes), "\n\n## All notes\n\n");
        }
        let list = Piece::Generated(Section::AllNotes);
        if hidden > 0 {
            let noun = if hidden == 1 { "note" } else { "notes" };
            let caption = format!("> {hidden} {noun} hidden by @Schema/fields.yaml\n\n");
            page.push(list.clone(), &caption);
        }
        page.push(list, &notes.unwrap_or_default());
    } else if pending && scope.context.is_some() {
        page.push(Piece::Heading(Section::AllNotes), "\n\n## All notes\n\n");
        page.push(Piece::Generated(Section::AllNotes), "Preparing the list…\n");
    }
    let frontmatter = &source[..source.len() - body.len()];
    let (document, origins) = page.render(vault, home, frontmatter);
    Presentation {
        markdown: document.rendered,
        original_body: body.to_owned(),
        identities: document.links,
        origins,
        heading_labels: if missing {
            BTreeMap::new()
        } else {
            HEADINGS
                .into_iter()
                .zip(LABELS)
                .map(|(from, to)| (from.to_owned(), to.to_owned()))
                .collect()
        },
    }
}

pub struct Presentation {
    pub markdown: String,
    pub original_body: String,
    pub identities: Vec<document_links::prepared::LinkIdentity>,
    /// The origin of each top-level block of `markdown`; `None` when it cannot
    /// be told exactly.
    pub origins: Option<Origins>,
    pub heading_labels: BTreeMap<String, String>,
}

fn key_knowledge_links(
    block: &str,
    home: &str,
    layout: &Layout,
    links: &IndexedResolver<'_>,
) -> Vec<String> {
    let arena = Arena::new();
    let root = parse_document(&arena, block, &crate::render::comrak_options());
    let mut headings = root.children().filter_map(|node| {
        let data = node.data.borrow();
        match &data.value {
            NodeValue::Heading(heading) if heading.level <= 2 => Some((
                heading.level,
                data.sourcepos.start.line,
                document_links::heading_text(node),
            )),
            _ => None,
        }
    });
    let Some((_, start, _)) =
        headings.find(|(level, _, label)| *level == 2 && label == "Ключевые знания")
    else {
        return Vec::new();
    };
    let end = headings.next().map_or(usize::MAX, |(_, line, _)| line - 1);
    let section = block
        .lines()
        .take(end)
        .skip(start)
        .collect::<Vec<_>>()
        .join("\n");
    links
        .parse(&section, home)
        .into_iter()
        .filter_map(|link| {
            let resolved = links.resolve(&link.target, link.wiki, home);
            let [path] = resolved.candidates.as_slice() else {
                return None;
            };
            (resolved.status == "resolved" && suffix(path, &layout.roots.knowledge).is_some())
                .then(|| path.clone())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{records::Source, vault::warm};

    const HOME: &str = "# Context\n\n<!-- okilum:home:start -->\n## Ждёт\n\nWait.\n## Сегодня\n\nNow.\n## Ключевые знания\n\nRead.\n## Изменилось за 7 дней\n\nChanged.\n<!-- okilum:home:end -->\n\nOriginal text.\n";

    #[test]
    fn generated_block_preserves_section_markdown_and_bounds() {
        let block = parse(HOME);
        assert_eq!(block.finding, None);
        assert_eq!(
            block.sections,
            [
                Some("\nWait.\n"),
                Some("\nNow.\n"),
                Some("\nRead.\n"),
                Some("\nChanged.\n")
            ]
        );
        assert_eq!(&HOME[block.replace.unwrap().end..], "\nOriginal text.\n");
        for ending in ["\r\n", "\r"] {
            let source = HOME.replace('\n', ending);
            let block = parse(&source);
            assert_eq!(block.finding, None);
            assert_eq!(block.sections[0].unwrap().trim(), "Wait.");
        }
    }

    #[test]
    fn legacy_block_supplies_only_waiting() {
        let source = "# Context\n\nParagraph.\n\n<!-- waiting:start -->\n- [[Queue]]\n<!-- waiting:end -->\nTail.\n";
        let block = parse(source);
        assert_eq!(block.finding, None);
        assert_eq!(block.sections, [Some("- [[Queue]]\n"), None, None, None]);
        assert_eq!(&source[block.replace.unwrap().end..], "Tail.\n");
    }

    #[test]
    fn missing_block_and_literal_markers_in_code_use_live_sections() {
        let block = parse("# Context\n\n```md\n<!-- okilum:home:start -->\n```\n");
        assert_eq!(block.sections, [None; 4]);
        assert_eq!(block.finding, None);
        assert_eq!(block.replace, None);
    }

    #[test]
    fn malformed_block_uses_live_sections_and_reports_the_finding() {
        for source in [
            HOME.replace(END, ""),
            HOME.replace("## Сегодня", "## Ждёт"),
            HOME.replace(START, &format!("{END}\n{START}")),
            HOME.replace("# Context", "# Context\n\nBefore the block."),
        ] {
            let block = parse(&source);
            assert_eq!(block.sections, [None; 4]);
            assert_eq!(
                block.finding,
                Some("The generated home block is malformed. Showing live sections.")
            );
        }
    }

    #[test]
    fn live_sections_use_scoped_records_and_note_ages() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/lifecycle-vault");
        let vault = Vault::scan(&root).unwrap();
        let layout = vault.folders().layout().unwrap();
        let home = "state/health/sleep/@index.md";
        let scope = Scope::for_path(layout, home).unwrap();
        let schema = Arc::new(FieldSchema::for_area_home(layout).unwrap());
        let notes = [
            (
                "state/health/sleep/plan.md",
                "---
next_check: 2026-12-06
---
# Review sleep

- [ ] Pack earplugs",
                "2026-11-28T12:00:00Z",
            ),
            (
                "state/health/sleep/new.md",
                "# New routine",
                "2026-12-06T12:00:00Z",
            ),
            (
                "state/health/fitness/other.md",
                "# Outside context

- [ ] Other task",
                "2026-12-06T12:00:00Z",
            ),
            (
                "knowledge/guides/quiet-room.md",
                "---
related_to: '[[state/health/sleep/@index]]'
---
# Quiet room",
                "2026-12-06T12:00:00Z",
            ),
        ];
        let projection = Projection::build(
            schema,
            notes.into_iter().map(|(path, source, mtime)| Source {
                path,
                bytes: source.as_bytes(),
                mtime: Some(chrono::DateTime::parse_from_rfc3339(mtime).unwrap()),
            }),
        );
        let today = super::super::value::date("2026-12-06").unwrap();
        let [waiting, today, knowledge, changed] =
            live(&projection, &vault, &scope, home, today, &[]);
        assert!(waiting.contains("Pack earplugs"));
        assert!(!waiting.contains("Other task"));
        assert!(today.contains("Review sleep"));
        assert!(knowledge.contains("Quiet room"));
        assert!(changed.contains("New routine"));
        assert!(!changed.contains("Review sleep"));
        assert!(!changed.contains("Outside context"));

        let malformed = HOME.replace("## Сегодня", "## Ждёт");
        let presentation = document(&vault, home, &scope, &malformed, Some(Ok(&projection)));
        assert!(presentation
            .markdown
            .contains("generated home block is malformed"));
        assert!(presentation.markdown.contains("Pack earplugs"));
        let (body, notes) = presentation.markdown.split_once("## All notes").unwrap();
        assert!(body.trim_end().ends_with("Original text."));
        for title in ["Review sleep", "New routine", "Quiet room"] {
            assert!(notes.contains(title), "{notes}");
        }
        assert!(!notes.contains("Outside context"));
        assert_eq!(presentation.original_body, malformed);

        // Every note is listed, the oldest related knowledge included.
        let many: Vec<_> = (0..320)
            .map(|index| format!("state/health/sleep/many-{index}.md"))
            .collect();
        let old =
            "---\nrelated_to: '[[state/health/sleep/@index]]'\nupdated: 2020-01-01\n---\n# Oldest";
        let large = Projection::build(
            Arc::new(FieldSchema::for_area_home(layout).unwrap()),
            many.iter()
                .map(|path| (path.as_str(), "# Many"))
                .chain([("knowledge/guides/oldest.md", old)])
                .map(|(path, source)| Source {
                    path,
                    bytes: source.as_bytes(),
                    mtime: Some(
                        chrono::DateTime::parse_from_rfc3339("2026-12-06T12:00:00Z").unwrap(),
                    ),
                }),
        );
        let listed = all_notes(&large, &vault, &scope, home).unwrap();
        assert_eq!(listed.lines().count(), 321);
        assert!(listed.lines().last().unwrap().contains("Oldest"));
        let arena = Arena::new();
        let lists = parse_document(&arena, &listed, &render::comrak_options());
        assert_eq!(lists.children().count(), 7, "lists the reader can skip");
    }

    /// The sleep topic's All notes section under a contract with these
    /// `scope.exclude` globs.
    fn all_notes_section(exclude: &str) -> String {
        all_notes_section_in("**/*.md", exclude, "[]")
    }

    fn all_notes_section_in(include: &str, exclude: &str, ignore: &str) -> String {
        all_notes_section_with(include, exclude, ignore, &[])
    }

    fn all_notes_section_with(
        include: &str,
        exclude: &str,
        ignore: &str,
        extra: &[(&'static str, String)],
    ) -> String {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/lifecycle-vault");
        let home = "state/health/sleep/@index.md";
        let related = "---\nrelated_to: '[[state/health/sleep/@index]]'\n---\n";
        let mut notes = vec![
            (home, "# Sleep\n".to_owned()),
            ("state/health/sleep/plan.md", "# Plan\n".to_owned()),
            ("state/health/sleep/old/a.md", "# Old state\n".to_owned()),
            ("log/health/sleep/old/b.md", "# Old log\n".to_owned()),
            (
                "state/health/fitness/old/c.md",
                "# Other topic\n".to_owned(),
            ),
            ("knowledge/old/d.md", format!("{related}# Old knowledge\n")),
            (
                "knowledge/old/e.md",
                "# Only mentions\n\n[[state/health/sleep/@index]]\n".to_owned(),
            ),
            (
                "knowledge/prose/f.md",
                "---\nrelated_to: 'See [[state/health/sleep/@index]]'\n---\n# Prose\n".to_owned(),
            ),
        ];
        notes.extend_from_slice(extra);
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir(root.join(".okilum")).unwrap();
        std::fs::copy(
            fixture.join(".okilum/vault.json"),
            root.join(".okilum/vault.json"),
        )
        .unwrap();
        for (path, source) in &notes {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, source).unwrap();
        }
        std::fs::create_dir(root.join("@Schema")).unwrap();
        for name in ["fields.yaml", "frontmatter-schema.yaml", "tags.yaml"] {
            let text = std::fs::read_to_string(fixture.join("@Schema").join(name)).unwrap();
            let text = text
                .replace("include: '**/*.md'", &format!("include: '{include}'"))
                .replace("exclude: []", &format!("exclude: {exclude}"))
                .replace("ignore_globs: []", &format!("ignore_globs: {ignore}"));
            std::fs::write(root.join("@Schema").join(name), text).unwrap();
        }
        let vault = Vault::scan(root).unwrap();
        let projection = Projection::build(
            Arc::new(FieldSchema::load(root).unwrap()),
            notes.iter().map(|(path, source)| Source {
                path,
                bytes: source.as_bytes(),
                mtime: None,
            }),
        );
        let scope = Scope::for_path(vault.folders().layout().unwrap(), home).unwrap();
        // The page comes from the index alone: no note is read to render it.
        for (path, _) in &notes {
            std::fs::remove_file(root.join(path)).unwrap();
        }
        let page = document(&vault, home, &scope, &notes[0].1, Some(Ok(&projection)));
        let (_, section) = page.markdown.split_once("## All notes").unwrap();
        section.to_owned()
    }

    #[test]
    fn all_notes_says_nothing_when_the_contract_hides_none_of_the_topic() {
        for exclude in ["[]", "['state/health/fitness/**', 'knowledge/old/e.md']"] {
            let section = all_notes_section(exclude);
            assert!(!section.contains("hidden by"), "{section}");
            for path in ["plan.md", "old/a.md", "old/b.md", "old/d.md"] {
                assert!(section.contains(path), "{path}: {section}");
            }
        }
    }

    #[test]
    fn all_notes_counts_only_what_scope_exclude_alone_hides() {
        // The log notes are outside `scope.include` with or without the exclusion.
        let section = all_notes_section_in("state/**/*.md", "['log/**']", "[]");
        assert!(!section.contains("hidden by"), "{section}");
        assert!(section.contains("plan.md"), "{section}");
        assert!(!section.contains("old/b.md"), "{section}");

        for (include, ignore) in [
            ("state/**/*.md", "[]"),
            ("**/*.md", "['log/**', 'knowledge/**']"),
        ] {
            let section = all_notes_section_in(include, "['**/old/**']", ignore);
            assert!(
                section.contains("> 1 note hidden by @Schema/fields.yaml\n"),
                "{include} {ignore}: {section}"
            );
        }
    }

    #[test]
    fn all_notes_does_not_count_knowledge_with_a_link_inside_related_to_prose() {
        // The link graph has it as a `related_to` backlink; the list never does.
        for exclude in ["[]", "['knowledge/prose/**']"] {
            let section = all_notes_section(exclude);
            assert!(!section.contains("hidden by"), "{exclude}: {section}");
            assert!(!section.contains("prose/f.md"), "{exclude}: {section}");
        }
        // The same exclusion does count knowledge whose `related_to` is a link.
        let section = all_notes_section("['knowledge/**']");
        assert!(
            section.contains("> 1 note hidden by @Schema/fields.yaml\n"),
            "{section}"
        );
    }

    #[test]
    fn all_notes_counts_hidden_knowledge_whose_link_yaml_escapes() {
        // No literal `[[` in the source, so the link graph has no such backlink.
        let escaped = r#"---
related_to: "\x5b\x5bstate/health/sleep/@index]]"
---
# Escaped
"#;
        let extra = [("knowledge/escaped/g.md", escaped.to_owned())];
        let section = all_notes_section_with("**/*.md", "[]", "[]", &extra);
        assert!(section.contains("escaped/g.md"), "{section}");
        assert!(!section.contains("hidden by"), "{section}");

        let section = all_notes_section_with("**/*.md", "['knowledge/escaped/**']", "[]", &extra);
        assert!(!section.contains("escaped/g.md"), "{section}");
        assert!(
            section.contains("> 1 note hidden by @Schema/fields.yaml\n"),
            "{section}"
        );
    }

    #[test]
    fn all_notes_counts_hidden_knowledge_of_any_size() {
        let link = "related_to: '[[state/health/sleep/@index]]'";
        let filler = "x".repeat(1024 * 1024);
        let extra = [
            (
                "knowledge/big/body.md",
                format!("---\n{link}\n---\n# Body\n\n{filler}\n"),
            ),
            (
                "knowledge/big/frontmatter.md",
                format!("---\nnote: {filler}\n{link}\n---\n# Frontmatter\n"),
            ),
            // Neither has a `related_to`: the block never closes, or it is body text.
            (
                "knowledge/big/open.md",
                format!("---\n{link}\n\n{filler}\n"),
            ),
            (
                "knowledge/big/late.md",
                format!("# Late\n\n{filler}\n\n---\n{link}\n---\n"),
            ),
        ];
        let section = all_notes_section_with("**/*.md", "['knowledge/big/**']", "[]", &extra);
        assert!(
            section.contains("> 2 notes hidden by @Schema/fields.yaml\n"),
            "{section}"
        );
    }

    #[test]
    fn hidden_related_links_follow_note_changes() {
        let schema =
            "version: '1'\ntimezone: UTC\nscope: {include: '**/*.md', exclude: ['old/**']}\n\
            path_projection: {templates_from: 'layout.yaml#layers'}\n\
            fields: {}\nbuiltins: {}\ntask_fields: {}\nsection_fields: {}\n";
        let schema = FieldSchema::from_documents(|name| {
            Ok(match name {
                "fields.yaml" => schema,
                "layout.yaml" => "layers: {}\ndomains: []\n",
                _ => "ignore_globs: []\n",
            }
            .into())
        })
        .unwrap();
        let note = |target: &str| format!("---\nrelated_to: '[[{target}]]'\n---\n# Note\n");
        let (first, second) = (note("one"), note("two"));
        let source = |bytes| Source {
            path: "old/a.md",
            bytes,
            mtime: None,
        };
        let targets = |projection: &Projection| -> Vec<String> {
            let links = projection.hidden_related("old/a.md");
            links.iter().map(|link| link.target.clone()).collect()
        };
        let mut projection = Projection::build(Arc::new(schema), [source(first.as_bytes())]);
        assert!(projection.note("old/a.md").is_none());
        assert_eq!(targets(&projection), ["one"]);
        projection.apply([source(second.as_bytes())], []);
        assert_eq!(targets(&projection), ["two"]);
        projection.apply([source(b"# Note\n")], []);
        assert!(targets(&projection).is_empty());
        projection.apply([source(first.as_bytes())], []);
        projection.apply([], ["old/a.md"]);
        assert!(targets(&projection).is_empty());

        // The reader's path: the accepted snapshot, then its incremental batches.
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("old/a.md");
        std::fs::create_dir(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &first).unwrap();
        let snapshot = || {
            warm::reconcile(temp.path(), None, true, &mut |_, _| Ok(()))
                .unwrap()
                .1
        };
        let batch = |changed: &[&str], removed: &[&str]| warm::incremental::Batch {
            affected: Default::default(),
            changed: changed.iter().map(|&path| path.into()).collect(),
            removed: removed.iter().map(|&path| path.into()).collect(),
            read: 0,
            topology_changed: false,
        };
        let mut projection = Projection::from_snapshot(projection.schema_arc(), &snapshot());
        assert_eq!(targets(&projection), ["one"]);
        std::fs::write(&path, &second).unwrap();
        projection.apply_snapshot(&snapshot(), &batch(&["old/a.md"], &[]));
        assert_eq!(targets(&projection), ["two"]);
        std::fs::remove_file(&path).unwrap();
        projection.apply_snapshot(&snapshot(), &batch(&[], &["old/a.md"]));
        assert!(targets(&projection).is_empty());
    }

    #[test]
    fn all_notes_counts_the_notes_the_contract_hides() {
        for (exclude, caption, listed, hidden) in [
            (
                "['state/health/sleep/old/**']",
                "> 1 note hidden by @Schema/fields.yaml\n",
                &["plan.md", "old/b.md", "old/d.md"][..],
                &["old/a.md"][..],
            ),
            // Another topic's note and knowledge that only mentions the topic
            // are excluded too, but were never part of this list.
            (
                "['**/old/**']",
                "> 3 notes hidden by @Schema/fields.yaml\n",
                &["plan.md"],
                &["old/a.md", "old/b.md", "old/c.md", "old/d.md", "old/e.md"],
            ),
            // The caption stands alone when nothing is left to list.
            (
                "['**/old/**', '**/plan.md']",
                "> 4 notes hidden by @Schema/fields.yaml\n",
                &[],
                &["plan.md", "old/a.md"],
            ),
        ] {
            let section = all_notes_section(exclude);
            assert!(section.contains(caption), "{section}");
            for path in listed {
                assert!(section.contains(path), "{path}: {section}");
            }
            for path in hidden {
                assert!(!section.contains(path), "{path}: {section}");
            }
        }
    }
}
