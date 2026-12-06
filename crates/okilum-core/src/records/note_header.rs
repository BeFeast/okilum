//! Location and purpose from the accepted source publication.
use super::{areas, layout, project_sources};
use crate::{
    properties::frontmatter_block,
    vault::warm::Snapshot,
    vault_descriptor::{suffix, Layout},
};
use serde_yaml::Value;
use std::{collections::BTreeMap, sync::LazyLock};

#[derive(Default)]
pub struct Header {
    pub area: Option<Crumb>,
    pub context: Option<Crumb>,
    pub layer: Option<&'static str>,
    pub purpose: Option<String>,
}

pub struct Crumb {
    pub label: String,
    pub home: Option<String>,
}

struct Frontmatter {
    area: Option<String>,
    short_description: Option<String>,
    alternate_purpose: Option<String>,
}

static TEMPLATE_PURPOSE: LazyLock<regex::Regex> = LazyLock::new(|| {
    // Gardener's two generated home descriptions, before Stage 4c.
    regex::Regex::new(
        r"\A(?:Материалы контекста «[^»]+» в области «[^»]+»|Показывает текущие дела и знания области «[^»]+»)\.?\z",
    )
    .expect("valid Gardener template pattern")
});

fn frontmatter(source: &str) -> Option<Frontmatter> {
    let values: Value = serde_yaml::from_str(frontmatter_block(source)?).ok()?;
    let values = values.as_mapping()?;
    let field = |key: &str| values.get(key)?.as_str();
    let purpose = |key| {
        let text = field(key)?.trim();
        (!text.is_empty() && !TEMPLATE_PURPOSE.is_match(text))
            .then(|| text.split_whitespace().collect::<Vec<_>>().join(" "))
    };
    Some(Frontmatter {
        area: field("area")
            .map(str::trim)
            .filter(|area| !area.is_empty())
            .map(str::to_owned),
        short_description: purpose("short_description"),
        alternate_purpose: ["summary", "purpose", "description"]
            .into_iter()
            .find_map(purpose),
    })
}

pub fn build(layout: &Layout, snapshot: &Snapshot) -> BTreeMap<String, Header> {
    let Ok(paths) = layout::Layout::from_descriptor(layout) else {
        return BTreeMap::new();
    };
    let notes: Vec<_> = snapshot.source_paths().collect();
    let fields = project_sources(&notes, |path| frontmatter(&snapshot.source(path)?));
    let fields: BTreeMap<_, _> = notes.iter().copied().zip(fields).collect();
    let home = |folder: &str| {
        let path = format!("{folder}/@index.md");
        snapshot.is_note_source(&path).then_some(path)
    };
    notes
        .into_iter()
        .filter_map(|path| {
            let projected = paths.project(path);
            // State domains can live below an extra directory in the state root.
            let state_domain = layout
                .domains
                .iter()
                .filter(|domain| suffix(path, &domain.path).is_some())
                .max_by_key(|domain| domain.path.len());
            let record = fields.get(path).and_then(Option::as_ref);
            let area_name = state_domain
                .map(|domain| domain.name.as_str())
                .or(projected.area)
                .or_else(|| record?.area.as_deref());
            let domain = state_domain.or_else(|| {
                layout
                    .domains
                    .iter()
                    .find(|domain| Some(domain.name.as_str()) == area_name)
            });
            let area = area_name.map(|name| Crumb {
                label: name.to_owned(),
                home: domain.and_then(|domain| home(&domain.path)),
            });
            let context = layout.context(path).and_then(|context| {
                let domain = layout
                    .domains
                    .iter()
                    .find(|domain| domain.id == context.id.domain)?;
                let relative = match context.layer {
                    crate::vault_descriptor::ContextLayer::State => suffix(path, &domain.path)?,
                    crate::vault_descriptor::ContextLayer::Log => {
                        suffix(path, &layout.roots.log)?.split_once('/')?.1
                    }
                };
                // Directly filed domain notes are in the area, above its contexts.
                relative.split_once('/')?;
                Some(Crumb {
                    label: context.id.name.to_owned(),
                    home: home(&format!("{}/{}", domain.path, context.id.name)),
                })
            });
            let roots = &layout.roots;
            let layer = [
                (&roots.state, areas::NOW),
                (&roots.knowledge, areas::KNOWLEDGE),
                (&roots.log, areas::JOURNAL),
                (&roots.sources, areas::SOURCES),
                (&roots.inbox, areas::INBOX),
            ]
            .into_iter()
            .find_map(|(root, label)| suffix(path, root).map(|_| label));
            let purpose = record
                .and_then(|fields| {
                    fields
                        .short_description
                        .as_ref()
                        .or(fields.alternate_purpose.as_ref())
                })
                .or_else(|| {
                    fields
                        .get(context.as_ref()?.home.as_deref()?)?
                        .as_ref()?
                        .short_description
                        .as_ref()
                })
                .cloned();
            (area.is_some() || layer.is_some() || purpose.is_some()).then(|| {
                (
                    path.to_owned(),
                    Header {
                        area,
                        context,
                        layer,
                        purpose,
                    },
                )
            })
        })
        .collect()
}
