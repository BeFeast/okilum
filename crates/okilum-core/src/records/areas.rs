//! The built-in Areas tree derived from an accepted inventory and source bank.
use super::{layout, value, NoteRecord, Projection, Value};
use crate::{
    document_links::{self, IndexedResolver},
    properties,
    vault::{EntryKind, VaultEntry},
    vault_conventions,
    vault_descriptor::{suffix, Layout},
    Resolution, Vault,
};
use comrak::{nodes::NodeValue, parse_document, Arena};
use std::{
    borrow::Cow,
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};
use time::Date;

pub(super) const NOW: &str = "Now";
pub(super) const KNOWLEDGE: &str = "Knowledge";
pub(super) const JOURNAL: &str = "Journal";
pub(super) const SOURCES: &str = "Sources";
pub const INBOX: &str = "Inbox";

pub enum Node {
    Branch {
        key: String,
        label: String,
        count: Option<usize>,
        home: Option<String>,
        initially_expanded: bool,
        children: Vec<Node>,
    },
    File {
        path: String,
        label: String,
        markdown: bool,
    },
}

#[derive(Default)]
struct Area<'a> {
    now: Vec<&'a VaultEntry>,
    home: Option<&'a str>,
    contexts: BTreeMap<&'a str, Context<'a>>,
    knowledge: Vec<&'a str>,
    sources: Vec<&'a str>,
}

#[derive(Default)]
struct Context<'a> {
    now: Vec<(&'a str, &'a VaultEntry)>,
    home: Option<&'a str>,
    journal: Vec<JournalEntry<'a>>,
}

struct JournalEntry<'a> {
    path: &'a str,
    date: Option<Date>,
    kind: &'a str,
}

struct Builder<'a, F> {
    projection: Option<&'a Projection>,
    source: F,
    links: IndexedResolver<'a>,
    related: BTreeMap<String, Vec<&'a str>>,
    layout: &'a Layout,
}

pub fn build<'a>(
    layout: &'a Layout,
    vault: &'a Vault,
    projection: Option<&'a Projection>,
    source: impl Fn(&str) -> Option<String>,
) -> Result<Vec<Node>, String> {
    let paths = layout::Layout::from_descriptor(layout).map_err(|error| error.to_string())?;
    let mut areas: Vec<Area<'_>> = layout.domains.iter().map(|_| Area::default()).collect();
    let mut builder = Builder {
        projection,
        source,
        links: IndexedResolver::new(vault),
        related: BTreeMap::new(),
        layout,
    };
    let mut related = BTreeMap::<String, Vec<_>>::new();
    for entry in &vault.entries {
        let path = entry.path.as_str();
        let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
        if vault_conventions::hidden(parent)
            || (vault_conventions::hidden(name) && name != "@index.md")
        {
            continue;
        }
        let markdown = entry.kind == EntryKind::Markdown;
        if let Some((index, relative)) = layout
            .domains
            .iter()
            .enumerate()
            .filter_map(|(i, domain)| suffix(path, &domain.path).map(|relative| (i, relative)))
            .min_by_key(|(_, relative)| relative.len())
        {
            let area = &mut areas[index];
            if let Some((context, rest)) = relative.split_once('/') {
                let context = area.contexts.entry(context).or_default();
                if entry.kind != EntryKind::Directory {
                    context.now.push((rest, entry));
                    if markdown && rest == "@index.md" {
                        context.home = Some(path);
                    }
                }
            } else if entry.kind == EntryKind::Directory {
                area.contexts.entry(relative).or_default();
            } else if markdown {
                area.now.push(entry);
                if relative == "@index.md" {
                    area.home = Some(path);
                }
            }
            continue;
        }
        if let Some((domain, relative)) =
            suffix(path, &layout.roots.log).and_then(|p| p.split_once('/'))
        {
            let Some(index) = layout.domains.iter().position(|area| area.id == domain) else {
                continue;
            };
            match relative.split_once('/') {
                Some((context, rest)) if markdown => {
                    let fields = paths.project(path);
                    let date = builder
                        .field(path, "date")
                        .and_then(|value| value.as_date());
                    areas[index]
                        .contexts
                        .entry(context)
                        .or_default()
                        .journal
                        .push(JournalEntry {
                            path,
                            date: date.or(fields.date).or_else(|| layout::leading_date(name)),
                            kind: fields
                                .kind
                                .or_else(|| rest.split_once('/').map(|(kind, _)| kind))
                                .unwrap_or("Other"),
                        });
                }
                None if entry.kind == EntryKind::Directory => {
                    areas[index].contexts.entry(relative).or_default();
                }
                _ => {}
            }
        } else if !markdown {
            continue;
        } else if suffix(path, &layout.roots.knowledge).is_some() {
            for value in
                builder
                    .field(path, "related_to")
                    .iter()
                    .flat_map(|value| match value.as_ref() {
                        Value::List(values) => values.as_slice(),
                        value => std::slice::from_ref(value),
                    })
            {
                let Value::Link(link) = value else { continue };
                if let Resolution::Resolved { path: home } = link.resolve(vault, path) {
                    related.entry(home).or_default().push(path);
                }
            }
            for area in builder.matching_areas(path) {
                areas[area].knowledge.push(path);
            }
        } else if suffix(path, &layout.roots.sources).is_some() {
            for area in builder.matching_areas(path) {
                areas[area].sources.push(path);
            }
        }
    }
    builder.related = related;
    Ok(layout
        .domains
        .iter()
        .zip(areas)
        .map(|(domain, area)| {
            builder.area(format!("builtin-sidebar/{}", domain.id), &domain.name, area)
        })
        .collect())
}

impl<'a, F: Fn(&str) -> Option<String>> Builder<'a, F> {
    fn note(&self, path: &str) -> Option<&NoteRecord> {
        self.projection?.note(path)
    }

    fn field(&self, path: &str, key: &str) -> Option<Cow<'_, Value>> {
        if let Some(record) = self.note(path) {
            return record.fields.get(key).map(Cow::Borrowed);
        }
        // Layout descriptors can exist before the vault has a field contract.
        let source = (self.source)(path)?;
        let properties =
            properties::parse_for_records(properties::frontmatter_block(&source)?).ok()?;
        let property = properties.iter().find(|property| property.key == key)?;
        value::inferred(&property.value, chrono_tz::UTC).map(Cow::Owned)
    }

    fn matching_areas(&self, path: &str) -> impl Iterator<Item = usize> + '_ {
        let name = self.field(path, "area");
        self.layout
            .domains
            .iter()
            .enumerate()
            .filter_map(move |(index, area)| {
                matches!(name.as_deref(), Some(Value::String(name)) if name == &area.name)
                    .then_some(index)
            })
    }

    fn file(&self, path: &str, markdown: bool) -> Node {
        let label = if markdown {
            match self.note(path).and_then(|note| note.fields.get("title")) {
                Some(Value::String(title)) => title.clone(),
                _ => Vault::title_of(path),
            }
        } else {
            path.rsplit('/').next().unwrap_or(path).to_owned()
        };
        Node::File {
            path: path.into(),
            label,
            markdown,
        }
    }

    fn area(&self, key: String, label: &str, area: Area<'a>) -> Node {
        let mut children = Vec::new();
        let count = area.now.len();
        let now = self.state_files(
            &key,
            area.home,
            area.now.into_iter().map(|entry| ("", entry)).collect(),
        );
        children.extend(layer(&key, NOW, now, count, false));

        let mut contexts: Vec<_> = area
            .contexts
            .into_iter()
            .map(|(name, context)| {
                let status = context.home.and_then(|home| self.field(home, "status"));
                let rank = match status.as_deref() {
                    Some(Value::String(status)) if status == "parked" => 1,
                    Some(Value::String(status)) if status == "done" => 2,
                    _ => 0,
                };
                (rank, name.to_lowercase(), name, context)
            })
            .collect();
        contexts.sort_unstable_by(|a, b| (&a.0, &a.1, &a.2).cmp(&(&b.0, &b.1, &b.2)));
        let mut more = Vec::new();
        for (rank, _, name, context) in contexts {
            let node = self.context(format!("{key}/context/{name}"), name, context);
            if rank == 0 {
                children.push(node);
            } else {
                more.push(node);
            }
        }
        if !more.is_empty() {
            children.push(branch(
                format!("{key}/More"),
                &format!("More ({})", more.len()),
                None,
                None,
                false,
                more,
            ));
        }
        self.add_notes(&mut children, &key, KNOWLEDGE, area.knowledge);
        self.add_notes(&mut children, &key, SOURCES, area.sources);
        branch(key, label, None, area.home, false, children)
    }

    fn context(&self, key: String, name: &str, mut context: Context<'a>) -> Node {
        let mut children = Vec::new();
        let count = context.now.len();
        let now = self.state_files(&key, context.home, context.now);
        children.extend(layer(&key, NOW, now, count, true));

        context
            .journal
            .sort_unstable_by_key(|entry| (Reverse(entry.date), entry.path));
        let count = context.journal.len();
        let journal = if count > 20 {
            let mut groups: BTreeMap<&str, Vec<Node>> = BTreeMap::new();
            for entry in context.journal {
                groups
                    .entry(entry.kind)
                    .or_default()
                    .push(self.file(entry.path, true));
            }
            groups
                .into_iter()
                .flat_map(|(kind, notes)| {
                    let count = notes.len();
                    layer(&format!("{key}/{JOURNAL}"), kind, notes, count, false)
                })
                .collect()
        } else {
            context
                .journal
                .into_iter()
                .map(|entry| self.file(entry.path, true))
                .collect()
        };
        children.extend(layer(&key, JOURNAL, journal, count, false));

        if let Some(home) = context.home {
            let mut knowledge = self.key_knowledge(home);
            knowledge.extend(
                self.related
                    .get(home)
                    .into_iter()
                    .flatten()
                    .map(|path| (*path).to_owned()),
            );
            let mut seen = BTreeSet::new();
            knowledge.retain(|path| seen.insert(path.clone()));
            let notes = knowledge.iter().map(|path| self.file(path, true)).collect();
            children.extend(layer(&key, KNOWLEDGE, notes, knowledge.len(), false));
        }
        branch(key, name, None, context.home, false, children)
    }

    fn state_files(
        &self,
        key: &str,
        home: Option<&str>,
        entries: Vec<(&str, &VaultEntry)>,
    ) -> Vec<Node> {
        let mut folders = BTreeMap::<&str, Vec<_>>::new();
        let mut files = Vec::new();
        for (relative, entry) in entries {
            if let Some((folder, rest)) = relative.split_once('/') {
                folders.entry(folder).or_default().push((rest, entry));
            } else {
                files.push(entry);
            }
        }
        files.sort_by_cached_key(|entry| (entry.path.to_lowercase(), entry.path.clone()));
        let (home, files): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|entry| Some(entry.path.as_str()) == home);
        let folders = folders.into_iter().map(|(folder, entries)| {
            let key = format!("{key}/folder/{folder}");
            let count = entries.len();
            let children = self.state_files(&key, None, entries);
            branch(key, folder, Some(count), None, false, children)
        });
        home.into_iter()
            .map(|entry| self.file(&entry.path, true))
            .chain(folders)
            .chain(
                files
                    .into_iter()
                    .map(|entry| self.file(&entry.path, entry.kind == EntryKind::Markdown)),
            )
            .collect()
    }

    fn add_notes(&self, children: &mut Vec<Node>, key: &str, label: &str, paths: Vec<&str>) {
        let count = paths.len();
        let notes = paths
            .into_iter()
            .map(|path| self.file(path, true))
            .collect();
        children.extend(layer(key, label, notes, count, false));
    }

    fn key_knowledge(&self, home: &str) -> Vec<String> {
        let Some(source) = (self.source)(home) else {
            return Vec::new();
        };
        let body = crate::render::without_frontmatter(&source);
        let block = body
            .split_once("<!-- okilum:home:start -->")
            .and_then(|(_, block)| block.split_once("<!-- okilum:home:end -->"))
            .map_or(body, |(block, _)| block);
        key_knowledge_links(block, home, self.layout, &self.links)
    }
}

pub(super) fn key_knowledge_links(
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

fn layer(
    key: &str,
    label: &str,
    children: Vec<Node>,
    count: usize,
    expanded: bool,
) -> Option<Node> {
    (!children.is_empty()).then(|| {
        branch(
            format!("{key}/{label}"),
            label,
            Some(count),
            None,
            expanded,
            children,
        )
    })
}

fn branch(
    key: String,
    label: &str,
    count: Option<usize>,
    home: Option<&str>,
    initially_expanded: bool,
    children: Vec<Node>,
) -> Node {
    Node::Branch {
        key,
        label: label.into(),
        count,
        home: home.map(str::to_owned),
        initially_expanded,
        children,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{records::FieldSchema, vault::warm};
    use std::{fs, path::Path, sync::Arc};

    fn fixture() -> &'static Path {
        Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/lifecycle-vault"
        ))
    }

    fn project(root: &Path) -> Vec<Node> {
        let (vault, snapshot, _) = warm::reconcile(root, None, false, &mut |_, _| Ok(())).unwrap();
        let schema = FieldSchema::load(root).unwrap();
        let projection = Projection::from_snapshot(Arc::new(schema), &snapshot);
        build(
            vault.folders().layout().unwrap(),
            &vault,
            Some(&projection),
            |path| snapshot.source(path),
        )
        .unwrap()
    }

    fn row<'a>(nodes: &'a [Node], label: &str) -> &'a Node {
        nodes
            .iter()
            .find(|node| match node {
                Node::Branch { label: name, .. } | Node::File { label: name, .. } => name == label,
            })
            .unwrap_or_else(|| panic!("Missing {label:?}"))
    }

    fn children(node: &Node) -> &[Node] {
        let Node::Branch { children, .. } = node else {
            panic!("Expected a branch")
        };
        children
    }

    fn paths(nodes: &[Node]) -> Vec<&str> {
        nodes
            .iter()
            .map(|node| match node {
                Node::File { path, .. } => path.as_str(),
                _ => panic!("Expected a file"),
            })
            .collect()
    }

    #[test]
    fn areas_publish_home_notes_and_hide_empty_layers() {
        let tree = project(fixture());
        assert!(
            matches!(&tree[0], Node::Branch { label, children, .. } if label == "Dev" && children.is_empty())
        );
        let health = row(&tree, "Health");
        assert!(
            matches!(health, Node::Branch { home: Some(path), .. } if path == "state/health/@index.md")
        );
        let health = children(health);
        assert_eq!(
            paths(children(row(health, "Now"))),
            ["state/health/@index.md"]
        );
        let sleep = children(row(health, "sleep"));
        let now = row(sleep, "Now");
        assert!(matches!(
            now,
            Node::Branch {
                initially_expanded: true,
                ..
            }
        ));
        assert_eq!(paths(&children(now)[..1]), ["state/health/sleep/@index.md"]);
        assert_eq!(
            paths(children(row(sleep, "Knowledge"))),
            ["knowledge/evening-light.md", "knowledge/quiet-room.md"]
        );
        let more = children(row(health, "More (1)"));
        assert_eq!(
            children(row(more, "fitness")).len(),
            1,
            "only Now has files"
        );
        assert_eq!(
            paths(children(row(health, "Sources"))),
            ["sources/web/2026/11/24/Curtains.md"]
        );
    }

    #[test]
    fn journal_includes_a_log_only_context_and_groups_large_timelines() {
        let root = tempfile::tempdir().unwrap();
        for relative in [
            ".okilum/vault.json",
            "@Schema/fields.yaml",
            "@Schema/frontmatter-schema.yaml",
            "@Schema/tags.yaml",
        ] {
            let path = root.path().join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::copy(fixture().join(relative), path).unwrap();
        }
        let write = |relative: &str, text: &str| {
            let path = root.path().join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        for day in 1..=20 {
            write(
                &format!("log/health/survey/reports/2026-04-{day:02}-report.md"),
                "# Survey",
            );
        }
        write(
            "log/health/survey/decisions/unfiled.md",
            "---\ndate: 2026-04-21\n---\n# Adopt survey",
        );
        write(
            "knowledge/unrelated.md",
            "---\narea: Health\nrelated_to: ['[[state/health/survey/@index]]']\n---\n# Unrelated",
        );
        write("inbox/@index.md", "# The unrelated index");
        write(
            "state/health/ambiguous/@index.md",
            "# Context\n\n## Ключевые знания\n\n- [[guide]]\n\n## Other\n\n- [[knowledge/unrelated]]",
        );
        write("knowledge/first/guide.md", "# First guide");
        write("knowledge/second/guide.md", "# Second guide");
        let tree = project(root.path());
        let health = children(row(&tree, "Health"));
        assert_eq!(
            children(row(health, "ambiguous")).len(),
            1,
            "ambiguous targets and links in another section stay out of Knowledge"
        );
        let context = row(health, "survey");
        assert!(matches!(context, Node::Branch { home: None, .. }));
        assert_eq!(
            children(context).len(),
            1,
            "an unresolved path does not create a home or Knowledge layer"
        );
        let journal = children(row(children(context), "Journal"));
        assert_eq!(
            paths(children(row(journal, "decisions"))),
            ["log/health/survey/decisions/unfiled.md"]
        );
        let reports = paths(children(row(journal, "reports")));
        assert_eq!(reports.len(), 20);
        assert!(reports[0].ends_with("2026-04-20-report.md"));
        assert!(reports[19].ends_with("2026-04-01-report.md"));
    }
}
