//! «Create project folder» for a T3 project without a folder in the open
//! vault (#3400): the folder goes where the vault's layout puts current
//! project state (`state/<domain>/<context>/` in Grove, from
//! `@Schema/layout.yaml`), with an `@index.md` following
//! `@Schema/frontmatter-schema.yaml`, and T3 then tracks it.
//!
//! Every vault write is create-only through `okilum_core::note_files`
//! (writer authority, descriptor walk, NOREPLACE): an existing folder is
//! never written into. It is offered for linking instead. Undo removes the
//! tracked folder from T3 and only those created files and folders that are
//! still unchanged.
use std::path::{Component, Path};

use anyhow::{bail, ensure, Context, Result};
use okilum_core::note_files::{self, CreatedItem};

use crate::gateway::ManagerGateway;
use crate::projects::Kind;
use crate::Project;

/// The layout file the vault's own tools and Okilum both read.
pub const LAYOUT: &str = "@Schema/layout.yaml";
/// A domain's project `AGENTS.md` template, if that domain uses one.
/// `{{title}}`, `{{context}}`, `{{area}}` and `{{date}}` are filled in.
pub const AGENTS_TEMPLATE: &str = "@Schema/Templates/project/{dir}/AGENTS.md";
/// The name T3 shows for the tracked folder.
pub const TRACKED_NAME: &str = "vault";
const DEFAULT_STATE: &str = "state/{domain}/{context}/{rest}";
const DEFAULT_AREA: &str = "Dev";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Domain {
    /// The frontmatter `area:` value (`Dev`).
    pub area: String,
    /// The path segment under `state/` (`dev`).
    pub dir: String,
}

/// The part of `@Schema/layout.yaml` that places a project folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    pub domains: Vec<Domain>,
    /// `state/{domain}/{context}` with `/{rest}` removed.
    state: String,
}

fn segment(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

impl Layout {
    /// `None` when the vault has no readable layout with domains: then
    /// Okilum cannot know where a project folder belongs and offers nothing.
    pub fn read(vault: &Path) -> Option<Self> {
        let path = vault.join(LAYOUT);
        let metadata = std::fs::symlink_metadata(&path).ok()?;
        if !metadata.is_file() || metadata.len() > 1 << 20 {
            return None;
        }
        Self::parse(&std::fs::read_to_string(path).ok()?)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let value: serde_yaml::Value = serde_yaml::from_str(text).ok()?;
        let domains: Vec<Domain> = value
            .get("domains")?
            .as_sequence()?
            .iter()
            .filter_map(|row| {
                let area = row.get("area")?.as_str()?.trim();
                let dir = row.get("dir")?.as_str()?.trim();
                (!area.is_empty() && !area.contains(['\n', ':', '#']) && segment(dir)).then(|| {
                    Domain {
                        area: area.into(),
                        dir: dir.into(),
                    }
                })
            })
            .collect();
        if domains.is_empty() {
            return None;
        }
        let template = value
            .get("layers")
            .and_then(|layers| layers.get("state"))
            .and_then(serde_yaml::Value::as_str)
            .unwrap_or(DEFAULT_STATE);
        let state = template
            .trim()
            .trim_end_matches("{rest}")
            .trim_end_matches('/')
            .to_owned();
        // Only a fixed path with exactly the two placeholders is understood.
        let probe = state.replace("{domain}", "d").replace("{context}", "c");
        if state.matches("{domain}").count() != 1
            || state.matches("{context}").count() != 1
            || probe.contains(['{', '}'])
            || !relative_ok(&probe)
        {
            return None;
        }
        Some(Self { domains, state })
    }

    /// Dev for code projects, the first domain when the vault has no Dev.
    pub fn default_domain(&self, kind: Kind) -> usize {
        let _ = kind; // T3 projects without a vault folder are code projects.
        self.domains
            .iter()
            .position(|domain| domain.area.eq_ignore_ascii_case(DEFAULT_AREA))
            .unwrap_or(0)
    }

    pub fn folder(&self, domain: &Domain, context: &str) -> String {
        self.state
            .replace("{domain}", &domain.dir)
            .replace("{context}", context)
    }
}

fn relative_ok(relative: &str) -> bool {
    !relative.is_empty()
        && Path::new(relative)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

/// What is at the planned folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Nothing: the folder can be created.
    New,
    /// A real folder: it is linked, never written into.
    Existing,
    /// Something that is not a plain folder (a file, a link): left alone.
    Blocked,
}

/// What the dashboard offers for one project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    pub domains: Vec<Domain>,
    pub domain: usize,
    pub context: String,
    /// Vault-relative, `/`-separated.
    pub relative: String,
    pub target: Target,
    /// The domain's `AGENTS.md` template, vault-relative, when it has one.
    agents_template: Option<String>,
}

impl Offer {
    pub fn area(&self) -> &str {
        &self.domains[self.domain].area
    }
}

/// The offer for `title`, in the domain `chosen` (a `dir`) or the default.
pub fn offer(vault: &Path, title: &str, kind: Kind, chosen: Option<&str>) -> Option<Offer> {
    let layout = Layout::read(vault)?;
    let domain = chosen
        .and_then(|dir| layout.domains.iter().position(|domain| domain.dir == dir))
        .unwrap_or_else(|| layout.default_domain(kind));
    let context = super::create::slug(title);
    let relative = layout.folder(&layout.domains[domain], &context);
    let target = match std::fs::symlink_metadata(vault.join(&relative)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Target::New,
        Ok(metadata) if metadata.is_dir() && real_inside(vault, &relative) => Target::Existing,
        _ => Target::Blocked,
    };
    let template = AGENTS_TEMPLATE.replace("{dir}", &layout.domains[domain].dir);
    let agents_template = std::fs::symlink_metadata(vault.join(&template))
        .is_ok_and(|metadata| metadata.is_file() && real_inside(vault, &template))
        .then_some(template);
    Some(Offer {
        domains: layout.domains,
        domain,
        context,
        relative,
        target,
        agents_template,
    })
}

/// No component on the way is a symbolic link out of the vault.
fn real_inside(vault: &Path, relative: &str) -> bool {
    let Ok(root) = vault.canonicalize() else {
        return false;
    };
    vault
        .join(relative)
        .canonicalize()
        .is_ok_and(|path| path == root.join(relative))
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The new `@index.md`: the cross-vault minimum of the frontmatter schema
/// (`type`, `updated`, `tags`) plus `area`/`status`, which an index
/// (`area-inventory`) requires, and its lifecycle placement.
pub fn index_source(offer: &Offer, title: &str, workspace_root: &str, today: &str) -> String {
    let domain = &offer.domains[offer.domain];
    let title = one_line(title);
    format!(
        "---\ntype: area-inventory\ncreated: {today}\nupdated: {today}\ntags: [{dir}, {context}]\n\
         area: {area}\nstatus: active\nlayer: state\ncontext: {context}\n---\n\n\
         # {title}\n\nProject folder for the T3 project {title}. Workspace: `{root}`.\n",
        dir = domain.dir,
        context = offer.context,
        area = domain.area,
        root = one_line(workspace_root).replace('`', "'"),
    )
}

fn agents_source(vault: &Path, offer: &Offer, title: &str, today: &str) -> Result<Option<String>> {
    let Some(template) = &offer.agents_template else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(vault.join(template))
        .with_context(|| format!("Cannot read the template {template}"))?;
    Ok(Some(
        text.replace("{{title}}", &one_line(title))
            .replace("{{context}}", &offer.context)
            .replace("{{area}}", offer.area())
            .replace("{{date}}", today),
    ))
}

/// The files and folders one «Create project folder» wrote, in creation
/// order: the folders it made itself, then the notes. Each carries the
/// receipt of that creation; a folder another writer made meanwhile is not
/// in the list, so neither Undo nor a T3 refusal removes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Created {
    pub items: Vec<CreatedItem>,
}

impl Created {
    /// Remove what is unchanged, newest first. Returns what was kept, why.
    pub fn remove(&self, vault: &Path) -> Vec<String> {
        let mut kept = Vec::new();
        for item in self.items.iter().rev() {
            if let Err(error) = item.undo(vault) {
                kept.push(format!("{error:#}"));
            }
        }
        kept
    }
}

/// Create the planned folder with its `@index.md` (and `AGENTS.md` when the
/// domain has a template). Fails, writing nothing into it, when the folder
/// exists by now.
pub fn create_folder(
    vault: &Path,
    offer: &Offer,
    title: &str,
    workspace_root: &str,
    today: &str,
) -> Result<Created> {
    ensure!(
        offer.target == Target::New,
        "{} already exists",
        offer.relative
    );
    ensure!(
        relative_ok(&offer.relative),
        "Choose a folder inside the vault"
    );
    let agents = agents_source(vault, offer, title, today)?;
    #[cfg(test)]
    hooks::run(&hooks::BEFORE_FOLDERS);
    // The last folder is exclusive: one that appeared meanwhile is refused.
    // Only the folders this call made come back with receipts.
    let folders = note_files::create_folders_receipted(vault, Path::new(&offer.relative), true)
        .with_context(|| format!("{} already exists or cannot be created", offer.relative))?;
    let mut created = Created { items: folders };
    #[cfg(test)]
    hooks::run(&hooks::AFTER_FOLDERS);
    let result = (|| -> Result<()> {
        // The notes go only into the folder this call made, checked against
        // its receipt when each is published.
        let leaf = created
            .items
            .last()
            .filter(|item| item.relative == offer.relative)
            .cloned()
            .with_context(|| {
                format!(
                    "{} was created but could not be identified; nothing was written into it",
                    offer.relative
                )
            })?;
        let mut notes = vec![(
            "@index.md",
            index_source(offer, title, workspace_root, today),
        )];
        if let Some(agents) = agents {
            notes.push(("AGENTS.md", agents));
        }
        for (name, source) in notes {
            let relative = format!("{}/{name}", offer.relative);
            created.items.push(note_files::create_with_source_receipted(
                vault,
                Path::new(&relative),
                source.as_bytes(),
                &leaf,
            )?);
        }
        Ok(())
    })();
    if let Err(error) = result {
        let kept = created.remove(vault);
        if kept.is_empty() {
            return Err(error);
        }
        return Err(error.context(format!("Kept: {}", kept.join("; "))));
    }
    Ok(created)
}

#[cfg(test)]
pub(crate) mod hooks {
    use std::cell::Cell;
    type Hook = Cell<Option<Box<dyn FnOnce()>>>;
    thread_local! {
        /// Another writer acting before the folders are made.
        pub static BEFORE_FOLDERS: Hook = const { Cell::new(None) };
        /// Another writer acting after the folders are made, before the notes.
        pub static AFTER_FOLDERS: Hook = const { Cell::new(None) };
    }
    // The tests that set hooks are Unix-only.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn set(slot: &'static std::thread::LocalKey<Hook>, hook: impl FnOnce() + 'static) {
        slot.with(|cell| cell.set(Some(Box::new(hook))));
    }
    pub(super) fn run(slot: &'static std::thread::LocalKey<Hook>) {
        if let Some(hook) = slot.with(Cell::take) {
            hook();
        }
    }
}

/// The folder's path as T3 should track it: on the T3 host's copy of the
/// vault when T3 projects show where that is, else this machine's path.
pub fn tracked_path(vault: &Path, relative: &str, listing: &[Project]) -> String {
    match super::create::server_vault_root(vault, listing) {
        Some(root) => format!("{root}/{relative}"),
        None => okilum_core::vault::note_path(&vault.join(relative)),
    }
}

/// The result of one click, kept for its Undo.
#[derive(Clone, Debug)]
pub struct Done {
    pub project_id: String,
    pub relative: String,
    pub tracked: String,
    /// `None` when an existing folder was linked.
    pub created: Option<Created>,
    pub project: Project,
}

/// Create (or, for an existing folder, only link) the project folder and
/// have T3 track it. When T3 refuses, the files just created are removed
/// again. Blocks; run it off the UI thread.
pub fn apply(
    gateway: &dyn ManagerGateway,
    vault: &Path,
    project: &Project,
    offer: &Offer,
    listing: &[Project],
    today: &str,
) -> Result<Done> {
    let created = match offer.target {
        Target::New => Some(create_folder(
            vault,
            offer,
            &project.title,
            &project.workspace_root,
            today,
        )?),
        Target::Existing => {
            ensure!(
                std::fs::symlink_metadata(vault.join(&offer.relative)).is_ok_and(|m| m.is_dir())
                    && real_inside(vault, &offer.relative),
                "{} is no longer a folder in the vault",
                offer.relative
            );
            None
        }
        Target::Blocked => bail!("{} exists and is not a folder", offer.relative),
    };
    let tracked = tracked_path(vault, &offer.relative, listing);
    match gateway.track_folder(&project.id, &tracked, TRACKED_NAME) {
        Ok(updated) => Ok(Done {
            project_id: project.id.clone(),
            relative: offer.relative.clone(),
            tracked,
            created,
            project: updated,
        }),
        Err(error) => {
            let kept = created
                .map(|created| created.remove(vault))
                .unwrap_or_default();
            let mut message = format!("T3 did not track the folder: {error}");
            if !kept.is_empty() {
                message.push_str(&format!(". Kept: {}", kept.join("; ")));
            }
            bail!(message)
        }
    }
}

/// What Undo did.
#[derive(Clone, Debug)]
pub struct Undone {
    pub project: Project,
    /// Created items that changed since and stayed, with the reason.
    pub kept: Vec<String>,
}

/// T3 stops tracking the folder, then the unchanged created files and
/// folders go. When T3 refuses, nothing in the vault is touched.
pub fn undo(gateway: &dyn ManagerGateway, vault: &Path, done: &Done) -> Result<Undone> {
    let project = gateway
        .untrack_folder(&done.project_id, &done.tracked)
        .map_err(|error| anyhow::anyhow!("T3 still tracks the folder: {error}"))?;
    let kept = done
        .created
        .as_ref()
        .map(|created| created.remove(vault))
        .unwrap_or_default();
    Ok(Undone { project, kept })
}

#[cfg(all(test, unix))]
mod tests;
