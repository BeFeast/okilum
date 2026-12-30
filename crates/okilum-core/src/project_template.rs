//! The deterministic project template behind the Пульт project view (#3993).
//!
//! A templated project has two persistent sessions, `Manager` and
//! `Bugs & Ideas`, plus optional direction owners (for example `Mac` and
//! `Linux` for OK Player). Every binding resolves strictly by a stable thread
//! ID: the project manifest first, then this device's durable binding ledger.
//! Thread titles are never consulted.
//!
//! Nothing here asks a model to decide anything. Creating a missing session
//! makes an *empty* T3 thread (no message, no run). Enter routes by the
//! visible view only. «Исследовать» and «В работу» are explicit actions keyed
//! by an `operation_id`, so a repeated click, retry or concurrent window
//! produces exactly one research session or queue item. Free text never
//! starts execution.
//!
//! All journals live in the application's durable state directory, outside
//! the deletable index.
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_yaml::Value;
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

/// The manifest `[template] kind` this module understands.
pub const KIND: &str = "project-v1";

/// Projects that use the template without a `[template]` table: the pilot.
/// Their direction owners are fixed here; thread IDs still come only from the
/// manifest or the ledger.
const PILOTS: &[(&str, &[(&str, &str)])] = &[("ok-player", &[("mac", "Mac"), ("linux", "Linux")])];

/// Vault-relative portfolio mapping: `projects.<slug>` carries the
/// registered `manager_thread`, `bugs_ideas_thread` and
/// `directions.<id>.owner_thread` stable IDs.
pub const MAPPING_PATH: &str = "state/dev/portfolio/goals.yaml";

/// The mapping entry of `slug`, if the vault has a mapping that lists it.
pub fn mapping_entry(vault_root: &Path, slug: &str) -> Result<Option<Value>> {
    let path = vault_root.join(MAPPING_PATH);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        bytes.len() <= 4 * 1024 * 1024,
        "{MAPPING_PATH} is too large"
    );
    let document: Value = serde_yaml::from_slice(&bytes)
        .with_context(|| format!("{MAPPING_PATH} is not valid YAML"))?;
    Ok(Some(document["projects"][slug].clone()).filter(|entry| !entry.is_null()))
}

/// One persistent binding of a templated project.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Manager,
    BugsIdeas,
    Direction(String),
}

impl Role {
    /// The stable ledger key; never a title.
    pub fn key(&self) -> String {
        match self {
            Self::Manager => "manager".into(),
            Self::BugsIdeas => "bugs-ideas".into(),
            Self::Direction(id) => format!("direction:{id}"),
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        match key {
            "manager" => Some(Self::Manager),
            "bugs-ideas" => Some(Self::BugsIdeas),
            _ => key
                .strip_prefix("direction:")
                .filter(|id| valid_direction_id(id))
                .map(|id| Self::Direction(id.into())),
        }
    }
}

/// A stable session reference: the thread ID, and the T3 project it lives
/// in when that is not the project's own (the OK Player Manager lives in
/// another project).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRef {
    pub thread_id: String,
    pub t3_project_id: Option<String>,
    /// Sessions this one replaced (rotation). A ledger entry naming one of
    /// them yields to this successor instead of conflicting.
    pub previous: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Direction {
    pub id: String,
    pub label: String,
    pub owner: Option<SessionRef>,
}

/// The template of one project, read from its manifest and the vault's
/// project mapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    /// Stable identity: the manifest `project_id`, else its `slug`, else the
    /// folder name. Keys the device ledger and journals.
    pub project_key: String,
    pub slug: String,
    pub display_name: String,
    pub manager: Option<SessionRef>,
    pub bugs_ideas: Option<SessionRef>,
    pub directions: Vec<Direction>,
    /// Only a project created with the template may create its missing
    /// sessions (`[template] create_missing = true`). For every other
    /// project a missing binding stays unresolved: a session may exist that
    /// this device does not know about.
    pub create_missing: bool,
    /// Roles whose sources disagree; they never route.
    pub conflicts: BTreeMap<Role, String>,
}

impl Template {
    /// `manifest` is the project's area manifest (`project.toml`);
    /// `mapping` is the project's entry in the vault's portfolio mapping
    /// (`manager_thread`, `bugs_ideas_thread`, `directions.<id>.owner_thread`).
    /// `None` when the project neither has a `[template]` table nor is a
    /// pilot. No other project is migrated.
    pub fn resolve(
        folder_name: &str,
        manifest: Option<&Value>,
        mapping: Option<&Value>,
    ) -> Result<Option<Self>> {
        let empty = Value::Null;
        let manifest = manifest.unwrap_or(&empty);
        let mapping = mapping.unwrap_or(&empty);
        let slug = text(&manifest["slug"]).unwrap_or(folder_name).to_owned();
        let table = &manifest["template"];
        let pilot = PILOTS.iter().find(|(pilot, _)| *pilot == slug);
        if table.is_null() && pilot.is_none() {
            return Ok(None);
        }
        if !table.is_null() {
            ensure!(table.is_mapping(), "[template] must be a table");
            let kind = text(&table["kind"]).context("[template] needs kind")?;
            ensure!(
                kind == KIND,
                "unsupported [template] kind {kind:?}; expected {KIND:?}"
            );
        }
        let mut conflicts = BTreeMap::new();
        let mut merge = |role: Role,
                         primary: Option<SessionRef>,
                         secondary: Option<SessionRef>|
         -> Option<SessionRef> {
            match (primary, secondary) {
                (Some(p), Some(s)) if p.thread_id != s.thread_id => {
                    conflicts.insert(
                        role,
                        format!(
                            "the manifest names {}, the project mapping {}",
                            p.thread_id, s.thread_id
                        ),
                    );
                    Some(p)
                }
                (Some(p), _) => Some(p),
                (None, s) => s,
            }
        };
        let manager = merge(
            Role::Manager,
            session(
                &manifest["t3"]["manager"]["thread_id"],
                &manifest["t3"]["manager"]["project_id"],
                &Value::Null,
                "manager",
            )?,
            session(
                &mapping["manager_thread"],
                &Value::Null,
                &Value::Null,
                "manager",
            )?,
        );
        let bugs = &table["bugs_ideas"];
        let bugs_ideas = merge(
            Role::BugsIdeas,
            session(
                &bugs["thread_id"],
                &bugs["t3_project_id"],
                &bugs["previous_thread_ids"],
                "Bugs & Ideas",
            )?,
            session(
                &mapping["bugs_ideas_thread"],
                &Value::Null,
                &Value::Null,
                "Bugs & Ideas",
            )?,
        );
        let mut directions: Vec<Direction> = Vec::new();
        match &table["directions"] {
            Value::Null => {}
            Value::Sequence(list) => {
                for item in list {
                    let id = text(&item["id"]).context("a direction needs an id")?;
                    ensure!(
                        valid_direction_id(id),
                        "direction id {id:?} must be lowercase letters, digits or '-'"
                    );
                    ensure!(
                        directions.iter().all(|d| d.id != id),
                        "direction {id:?} is listed twice"
                    );
                    directions.push(Direction {
                        id: id.into(),
                        label: text(&item["label"]).unwrap_or(id).into(),
                        owner: session(
                            &item["thread_id"],
                            &item["t3_project_id"],
                            &item["previous_thread_ids"],
                            id,
                        )?,
                    });
                }
            }
            _ => bail!("[[template.directions]] must be a list"),
        }
        if directions.is_empty() {
            for (id, label) in pilot.map(|(_, d)| *d).unwrap_or_default() {
                directions.push(Direction {
                    id: (*id).into(),
                    label: (*label).into(),
                    owner: None,
                });
            }
        }
        if let Some(mapped) = mapping["directions"].as_mapping() {
            for (id, entry) in mapped {
                let Some(id) = id.as_str().filter(|id| valid_direction_id(id)) else {
                    continue;
                };
                let owner = session(&entry["owner_thread"], &Value::Null, &Value::Null, id)?;
                match directions.iter_mut().find(|d| d.id == id) {
                    Some(direction) => {
                        direction.owner =
                            merge(Role::Direction(id.into()), direction.owner.take(), owner);
                    }
                    None => directions.push(Direction {
                        id: id.into(),
                        label: id.into(),
                        owner,
                    }),
                }
            }
        }
        let mut template = Self {
            project_key: text(&manifest["project_id"]).unwrap_or(&slug).to_owned(),
            display_name: text(&manifest["display_name"])
                .or_else(|| text(&manifest["name"]))
                .or_else(|| text(&mapping["title"]))
                .unwrap_or(&slug)
                .to_owned(),
            slug,
            manager,
            bugs_ideas,
            directions,
            create_missing: table["create_missing"].as_bool().unwrap_or(false),
            conflicts,
        };
        // The Manager may also own a direction (one session, two entries).
        // Bugs & Ideas is the intake: no other role may be that session.
        if let Some(bugs) = template
            .manifest_thread(&Role::BugsIdeas)
            .map(str::to_owned)
        {
            for role in template.roles() {
                if role != Role::BugsIdeas && template.manifest_thread(&role) == Some(&bugs) {
                    let why = format!(
                        "{} and Bugs & Ideas name the same session {bugs}",
                        template.label(&role)
                    );
                    template.conflicts.insert(Role::BugsIdeas, why.clone());
                    template.conflicts.insert(role, why);
                }
            }
        }
        Ok(Some(template))
    }

    pub fn roles(&self) -> Vec<Role> {
        let mut roles = vec![Role::Manager, Role::BugsIdeas];
        roles.extend(
            self.directions
                .iter()
                .map(|direction| Role::Direction(direction.id.clone())),
        );
        roles
    }

    pub fn session(&self, role: &Role) -> Option<&SessionRef> {
        match role {
            Role::Manager => self.manager.as_ref(),
            Role::BugsIdeas => self.bugs_ideas.as_ref(),
            Role::Direction(id) => self
                .directions
                .iter()
                .find(|direction| direction.id == *id)
                .and_then(|direction| direction.owner.as_ref()),
        }
    }

    pub fn manifest_thread(&self, role: &Role) -> Option<&str> {
        self.session(role).map(|session| session.thread_id.as_str())
    }

    pub fn label(&self, role: &Role) -> String {
        match role {
            Role::Manager => "Manager".into(),
            Role::BugsIdeas => "Bugs & Ideas".into(),
            Role::Direction(id) => self
                .directions
                .iter()
                .find(|direction| direction.id == *id)
                .map_or_else(|| id.clone(), |direction| direction.label.clone()),
        }
    }

    /// The fixed title of a session created for `role`. Only for display in
    /// T3; resolution never reads it back.
    pub fn session_title(&self, role: &Role) -> String {
        format!("{} · {}", self.display_name, self.label(role))
    }

    /// Durable per-project state under the application state directory.
    pub fn state_dir(&self, state: &Path) -> PathBuf {
        state
            .join("project-template")
            .join(format!("{:x}", Sha256::digest(self.project_key.as_bytes())))
    }
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn valid_direction_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub fn valid_thread_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 512 && !id.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn thread_field(value: &Value, what: &str) -> Result<Option<String>> {
    match value {
        Value::Null => Ok(None),
        Value::String(id) if id.trim().is_empty() => Ok(None),
        Value::String(id) => {
            ensure!(
                valid_thread_id(id),
                "{what} thread id {id:?} is not a T3 thread id"
            );
            Ok(Some(id.clone()))
        }
        _ => bail!("{what} thread id must be a string"),
    }
}

fn session(
    thread: &Value,
    project: &Value,
    previous: &Value,
    what: &str,
) -> Result<Option<SessionRef>> {
    let Some(thread_id) = thread_field(thread, what)? else {
        return Ok(None);
    };
    let previous = match previous {
        Value::Null => Vec::new(),
        Value::Sequence(list) => list
            .iter()
            .map(|id| thread_field(id, what)?.context("empty previous thread id"))
            .collect::<Result<_>>()?,
        _ => bail!("{what} previous_thread_ids must be a list"),
    };
    Ok(Some(SessionRef {
        thread_id,
        t3_project_id: text(project).map(str::to_owned),
        previous,
    }))
}

// ---------------------------------------------------------------------------
// Bindings
// ---------------------------------------------------------------------------

/// Where a bound thread ID came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Manifest,
    /// Created (or recorded) by this device's `ensure_bindings`.
    Ledger,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Binding {
    Bound {
        thread_id: String,
        source: Source,
    },
    /// No stable ID anywhere; «Создать» makes one empty session.
    Missing,
    /// A creation whose reply was lost; a retry reuses its request id.
    Pending {
        request_id: String,
    },
    /// Facts disagree. Nothing routes here until a person resolves it.
    Conflict(String),
}

impl Binding {
    pub fn thread_id(&self) -> Option<&str> {
        match self {
            Self::Bound { thread_id, .. } => Some(thread_id),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub role: Role,
    pub binding: Binding,
}

/// The device ledger of sessions created for a project's roles, plus the
/// creation intents whose outcome is unknown.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    #[serde(default)]
    pub bound: BTreeMap<String, String>,
    #[serde(default)]
    pub intents: BTreeMap<String, Intent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    pub request_id: String,
    /// The T3 credential scope that sent the request; a request id is only
    /// idempotent under it.
    pub scope: String,
    pub title: String,
}

impl Ledger {
    fn path(dir: &Path) -> PathBuf {
        dir.join("bindings.json")
    }

    pub fn read(dir: &Path) -> Result<Self> {
        match fs::read(Self::path(dir)) {
            Ok(bytes) => {
                let ledger: Self = serde_json::from_slice(&bytes)
                    .context("The project binding ledger cannot be read; nothing was created")?;
                for (key, thread) in &ledger.bound {
                    ensure!(
                        Role::from_key(key).is_some() && valid_thread_id(thread),
                        "The project binding ledger has an invalid entry {key:?}"
                    );
                }
                Ok(ledger)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn write(&self, dir: &Path) -> Result<()> {
        publish(&Self::path(dir), &serde_json::to_vec_pretty(self)?)
    }
}

/// Every role's binding, by stable ID only. The manifest wins; a ledger entry
/// that disagrees with it is a visible conflict, not a silent choice.
pub fn resolve(template: &Template, ledger: &Ledger) -> Vec<Resolved> {
    template
        .roles()
        .into_iter()
        .map(|role| {
            let key = role.key();
            let manifest = template.session(&role);
            let recorded = ledger.bound.get(&key).map(String::as_str);
            let binding = match (manifest, recorded) {
                _ if template.conflicts.contains_key(&role) => Binding::Conflict(format!(
                    "{}: {}",
                    template.label(&role),
                    template.conflicts[&role]
                )),
                (Some(m), Some(r)) if m.thread_id != r && !m.previous.iter().any(|p| p == r) => {
                    Binding::Conflict(format!(
                        "{}: the manifest names {}, this device created {r}",
                        template.label(&role),
                        m.thread_id
                    ))
                }
                (Some(session), _) => Binding::Bound {
                    thread_id: session.thread_id.clone(),
                    source: Source::Manifest,
                },
                (None, Some(thread)) => Binding::Bound {
                    thread_id: thread.into(),
                    source: Source::Ledger,
                },
                (None, None) => match ledger.intents.get(&key) {
                    Some(intent) => Binding::Pending {
                        request_id: intent.request_id.clone(),
                    },
                    None => Binding::Missing,
                },
            };
            Resolved { role, binding }
        })
        .collect()
}

/// Read-only resolution for rendering; never creates anything.
pub fn resolve_bindings(template: &Template, state: &Path) -> Result<Vec<Resolved>> {
    Ok(resolve(
        template,
        &Ledger::read(&template.state_dir(state))?,
    ))
}

/// Creates empty T3 sessions. An implementation must not send a message or
/// start a run: the T3 `t3_thread_launch` without a message, whose reply
/// carries no run id.
pub trait SessionCreator {
    /// The credential scope `request_id` is idempotent under.
    fn scope(&self) -> Result<String>;
    fn create_empty_session(&self, title: &str, request_id: &str, scope: &str) -> Result<String>;
}

/// Sends one message with a caller-fixed client request id. T3 delivers a
/// repeated id once.
pub trait SessionMessenger {
    fn send(&self, thread_id: &str, text: &str, client_request_id: &str) -> Result<()>;
}

/// Makes every missing role except the Manager bound, idempotently.
///
/// - A bound role (manifest or ledger) is reused; nothing is created.
/// - A missing role first retains an intent with a fresh request id, then
///   creates one empty session; a lost reply is retried with the same id.
/// - If the credential scope changed since that intent, nothing is created:
///   the role becomes a visible conflict.
/// - A conflict is never touched.
///
/// Concurrent callers serialise on the project's ledger lock, so two windows
/// opening the same project create each session at most once.
pub fn ensure_bindings(
    template: &Template,
    state: &Path,
    creator: &dyn SessionCreator,
) -> Result<Vec<Resolved>> {
    let dir = template.state_dir(state);
    let _lock = lock(&dir)?;
    let mut ledger = Ledger::read(&dir)?;
    let mut scope: Option<String> = None;
    for resolved in resolve(template, &ledger) {
        let key = resolved.role.key();
        let intent = match resolved.binding {
            Binding::Bound { .. } | Binding::Conflict(_) => continue,
            // The Manager is bound only through the manifest's existing
            // `[t3.manager]` (or its chooser): creating one here could
            // duplicate a Manager another device already made.
            _ if resolved.role == Role::Manager => continue,
            Binding::Missing if !template.create_missing => continue,
            Binding::Pending { .. } => ledger.intents[&key].clone(),
            Binding::Missing => {
                let current = match &scope {
                    Some(scope) => scope.clone(),
                    None => scope.insert(creator.scope()?).clone(),
                };
                let intent = Intent {
                    request_id: format!("okilum-template-{}", uuid::Uuid::new_v4()),
                    scope: current,
                    title: template.session_title(&resolved.role),
                };
                // Retained before any network call: a crash leaves a retry,
                // never a second request.
                ledger.intents.insert(key.clone(), intent.clone());
                ledger.write(&dir)?;
                intent
            }
        };
        let current = match &scope {
            Some(scope) => scope.clone(),
            None => scope.insert(creator.scope()?).clone(),
        };
        if current != intent.scope {
            // Retrying under another credential could create a second
            // session; resolve() reports it as a pending creation.
            continue;
        }
        let thread =
            creator.create_empty_session(&intent.title, &intent.request_id, &intent.scope)?;
        ensure!(
            valid_thread_id(&thread),
            "T3 returned an invalid thread id for {}",
            template.label(&resolved.role)
        );
        ledger.intents.remove(&key);
        ledger.bound.insert(key, thread);
        ledger.write(&dir)?;
    }
    let mut resolved = resolve(template, &ledger);
    let current = scope.unwrap_or_default();
    for entry in &mut resolved {
        if let Some(intent) = ledger.intents.get(&entry.role.key()) {
            if !current.is_empty() && intent.scope != current {
                entry.binding = Binding::Conflict(format!(
                    "{}: T3 sign-in changed after an earlier «Создать»; it may already have made \"{}\"",
                    template.label(&entry.role),
                    intent.title
                ));
            }
        }
    }
    Ok(resolved)
}

// ---------------------------------------------------------------------------
// Enter routing
// ---------------------------------------------------------------------------

/// What the project view shows, and so where Enter goes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum View {
    #[default]
    Overview,
    Direction(String),
    BugsIdeas,
}

impl View {
    pub fn role(&self) -> Role {
        match self {
            Self::Overview => Role::Manager,
            Self::Direction(id) => Role::Direction(id.clone()),
            Self::BugsIdeas => Role::BugsIdeas,
        }
    }
}

/// The only outcomes of Enter. There is deliberately no variant that starts
/// research or execution: those need «Исследовать» / «В работу».
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnterRoute {
    /// Continue the conversation in this persistent session.
    Send { role: Role, thread_id: String },
    /// Save the entry in the Bugs & Ideas store, then discuss it in the
    /// persistent Bugs & Ideas session.
    SaveAndDiscuss { thread_id: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouteError {
    Empty,
    UnknownDirection(String),
    Unbound(Role),
    Conflict(String),
}

impl std::fmt::Display for RouteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "Nothing to send"),
            Self::UnknownDirection(id) => write!(f, "No direction {id:?} in this project"),
            Self::Unbound(_) => write!(f, "This session is not bound yet: press «Создать»"),
            Self::Conflict(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for RouteError {}

pub fn route_enter(
    resolved: &[Resolved],
    view: &View,
    text: &str,
) -> std::result::Result<EnterRoute, RouteError> {
    if text.trim().is_empty() {
        return Err(RouteError::Empty);
    }
    let role = view.role();
    let binding = &resolved
        .iter()
        .find(|entry| entry.role == role)
        .ok_or_else(|| match &role {
            Role::Direction(id) => RouteError::UnknownDirection(id.clone()),
            _ => RouteError::Unbound(role.clone()),
        })?
        .binding;
    let thread_id = match binding {
        Binding::Bound { thread_id, .. } => thread_id.clone(),
        Binding::Conflict(why) => return Err(RouteError::Conflict(why.clone())),
        Binding::Missing | Binding::Pending { .. } => return Err(RouteError::Unbound(role)),
    };
    Ok(match view {
        View::BugsIdeas => EnterRoute::SaveAndDiscuss { thread_id },
        _ => EnterRoute::Send { role, thread_id },
    })
}

// ---------------------------------------------------------------------------
// Bugs & Ideas store
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BugIdea {
    pub operation_id: String,
    pub text: String,
    pub created_at: String,
    /// Set once the entry reached the Bugs & Ideas session.
    #[serde(default)]
    pub discussed_in: Option<String>,
}

/// The project's canonical Bugs & Ideas entries on this device, one file per
/// `operation_id`.
pub struct BugsIdeas {
    dir: PathBuf,
}

impl BugsIdeas {
    pub fn open(template: &Template, state: &Path) -> Self {
        Self {
            dir: template.state_dir(state).join("bugs-ideas"),
        }
    }

    /// Saves once. The same `operation_id` with the same text returns the
    /// saved entry; with other text it is refused.
    pub fn save(&self, operation_id: &str, text: &str) -> Result<BugIdea> {
        ensure!(!text.trim().is_empty(), "The entry is empty");
        let path = record_path(&self.dir, operation_id)?;
        let _lock = lock(&self.dir)?;
        if let Some(existing) = read_record::<BugIdea>(&path)? {
            ensure!(
                existing.text == text,
                "operation {operation_id} already saved another entry"
            );
            return Ok(existing);
        }
        let entry = BugIdea {
            operation_id: operation_id.into(),
            text: text.into(),
            created_at: chrono::Utc::now().to_rfc3339(),
            discussed_in: None,
        };
        publish(&path, &serde_json::to_vec_pretty(&entry)?)?;
        Ok(entry)
    }

    /// Records the discussion message; sent with a fixed client request id so
    /// a retry is delivered once.
    pub fn discuss(
        &self,
        entry: &BugIdea,
        thread_id: &str,
        messenger: &dyn SessionMessenger,
    ) -> Result<BugIdea> {
        let path = record_path(&self.dir, &entry.operation_id)?;
        let _lock = lock(&self.dir)?;
        let mut current = read_record::<BugIdea>(&path)?.context("The entry is not saved")?;
        if current.discussed_in.as_deref() == Some(thread_id) {
            return Ok(current);
        }
        messenger.send(
            thread_id,
            &current.text,
            &format!("{}-discuss", current.operation_id),
        )?;
        current.discussed_in = Some(thread_id.into());
        publish(&path, &serde_json::to_vec_pretty(&current)?)?;
        Ok(current)
    }

    pub fn entries(&self) -> Result<Vec<BugIdea>> {
        read_records(&self.dir)
    }
}

// ---------------------------------------------------------------------------
// «Исследовать»
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Research {
    pub operation_id: String,
    pub title: String,
    pub brief: String,
    pub scope: String,
    pub created_at: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub brief_sent: bool,
}

pub struct ResearchJournal {
    dir: PathBuf,
}

/// Fixed first line of a research brief, so the session is recognisable in
/// T3 without reading titles back.
pub const RESEARCH_PREFIX: &str = "Okilum research request (v1)";

impl ResearchJournal {
    pub fn open(template: &Template, state: &Path) -> Self {
        Self {
            dir: template.state_dir(state).join("research"),
        }
    }

    /// One dedicated research session per `operation_id`. The intent is
    /// retained before T3 is called; the session is created with
    /// `operation_id` as its client request id, and the brief is sent with a
    /// derived fixed id. Any repeat resumes the same record.
    pub fn dispatch<T: SessionCreator + SessionMessenger + ?Sized>(
        &self,
        operation_id: &str,
        title: &str,
        brief: &str,
        t3: &T,
    ) -> Result<Research> {
        ensure!(!brief.trim().is_empty(), "The research brief is empty");
        let path = record_path(&self.dir, operation_id)?;
        let _lock = lock(&self.dir)?;
        let mut record = match read_record::<Research>(&path)? {
            Some(record) => {
                ensure!(
                    record.brief == brief,
                    "operation {operation_id} already requested other research"
                );
                record
            }
            None => {
                let record = Research {
                    operation_id: operation_id.into(),
                    title: title.into(),
                    brief: brief.into(),
                    scope: t3.scope()?,
                    created_at: chrono::Utc::now().to_rfc3339(),
                    thread_id: None,
                    brief_sent: false,
                };
                publish(&path, &serde_json::to_vec_pretty(&record)?)?;
                record
            }
        };
        if record.thread_id.is_none() {
            ensure!(
                t3.scope()? == record.scope,
                "T3 sign-in changed after this research was requested; it may already exist in T3. Nothing was launched."
            );
            let thread =
                t3.create_empty_session(&record.title, &record.operation_id, &record.scope)?;
            ensure!(valid_thread_id(&thread), "T3 returned an invalid thread id");
            record.thread_id = Some(thread);
            publish(&path, &serde_json::to_vec_pretty(&record)?)?;
        }
        if !record.brief_sent {
            let thread = record.thread_id.clone().unwrap_or_default();
            t3.send(
                &thread,
                &format!("{RESEARCH_PREFIX}\n\n{}", record.brief),
                &format!("{}-brief", record.operation_id),
            )?;
            record.brief_sent = true;
            publish(&path, &serde_json::to_vec_pretty(&record)?)?;
        }
        Ok(record)
    }

    pub fn records(&self) -> Result<Vec<Research>> {
        read_records(&self.dir)
    }
}

// ---------------------------------------------------------------------------
// «В работу»: the Launch queue (`launch-queue-request/v1`)
// ---------------------------------------------------------------------------

/// Vault-relative home of the Launch queue (agreed with Launch, #3993).
pub const QUEUE_DIR: &str = "state/dev/launch/ops/queue";
pub const REQUEST_SCHEMA: &str = "launch-queue-request/v1";
pub const STATE_SCHEMA: &str = "launch-queue-state/v1";
/// The guard Launch requires on every request: only a button writes it.
pub const TRIGGER: &str = "explicit_button";
/// Vault-relative path of Launch's queue state.
pub const STATE_PATH: &str = "state/dev/launch/ops/queue/state.json";

/// Whether a vault change may have touched Launch's queue state.
pub fn queue_state_changed(changes: &crate::Changes) -> bool {
    changes.rescan
        || changes
            .changed
            .iter()
            .chain(&changes.removed)
            .any(|path| path == STATE_PATH)
        || changes.directories.iter().any(|path| {
            path == STATE_PATH
                || STATE_PATH
                    .strip_prefix(path.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueAction {
    ToWork,
    Research,
}

/// One request file. Written once by Okilum, never overwritten; pickup,
/// role routing beyond this fixed value, stops and quotas belong to Launch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueRequest {
    pub schema: String,
    pub operation_id: String,
    pub action: QueueAction,
    pub trigger: String,
    pub project: String,
    pub direction: Option<String>,
    pub t3_project_id: String,
    pub parent_thread_id: Option<String>,
    pub title: String,
    pub prompt: String,
    pub role: String,
    pub kind: String,
    pub tier: String,
    pub risk: String,
    pub model_selection: Option<serde_json::Value>,
    pub source_ref: Option<String>,
    pub created_at: String,
}

/// What a «В работу» click supplies. There is no constructor from free text
/// alone: the caller is the button handler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToWork<'a> {
    pub operation_id: &'a str,
    pub direction: Option<&'a str>,
    pub t3_project_id: &'a str,
    pub parent_thread_id: Option<&'a str>,
    pub prompt: &'a str,
    pub source_ref: Option<&'a str>,
}

/// One item of `state.json`, written only by Launch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct QueueStateItem {
    pub operation_id: String,
    pub project: String,
    pub direction: Option<String>,
    pub action: Option<QueueAction>,
    pub status: String,
    pub wait_reason: Option<String>,
    pub thread_id: Option<String>,
    pub thread_link: Option<String>,
    pub title: Option<String>,
    pub source_ref: Option<String>,
    pub result_summary: Option<String>,
    pub result_links: Vec<String>,
    pub result_present: bool,
    /// Non-empty on `completed_no_result`.
    pub next_step: Option<String>,
    pub error: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct QueueState {
    schema: String,
    #[serde(default)]
    items: BTreeMap<String, QueueStateItem>,
}

/// A queue entry as the Пульт shows it: a local request merged with
/// Launch's state, one per `operation_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueueEntry {
    pub operation_id: String,
    pub title: String,
    pub direction: Option<String>,
    pub created_at: String,
    pub action: Option<QueueAction>,
    /// `queued` until Launch reports it.
    pub status: String,
    pub state: Option<QueueStateItem>,
    pub stopped: bool,
}

pub struct WorkQueue {
    dir: PathBuf,
}

impl WorkQueue {
    /// The queue under `vault_root`.
    pub fn in_vault(vault_root: &Path) -> Self {
        Self::at(vault_root.join(QUEUE_DIR))
    }

    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    fn requests(&self) -> PathBuf {
        self.dir.join("requests")
    }

    /// Writes the request once (temp file, then a no-replace link). Returns
    /// `(request, created)`; a repeat with the same `operation_id` returns
    /// the existing request and `false`, never a second item.
    pub fn enqueue(&self, template: &Template, work: &ToWork<'_>) -> Result<(QueueRequest, bool)> {
        ensure!(!work.prompt.trim().is_empty(), "Nothing to put into work");
        ensure!(
            !work.t3_project_id.trim().is_empty(),
            "The project has no T3 project id"
        );
        // Only a vault that hosts Launch gets a queue; never create one.
        ensure!(
            self.dir.parent().is_some_and(Path::is_dir),
            "This vault has no Launch queue ({QUEUE_DIR}); nothing was queued"
        );
        let path = record_path(&self.requests(), work.operation_id)?;
        if let Some(existing) = read_record::<QueueRequest>(&path)? {
            return check_same(existing, template, work);
        }
        let request = QueueRequest {
            schema: REQUEST_SCHEMA.into(),
            operation_id: work.operation_id.into(),
            action: QueueAction::ToWork,
            trigger: TRIGGER.into(),
            project: template.slug.clone(),
            direction: work.direction.map(str::to_owned),
            t3_project_id: work.t3_project_id.into(),
            parent_thread_id: work.parent_thread_id.map(str::to_owned),
            title: short_title(work.prompt),
            prompt: work.prompt.into(),
            role: "implementation".into(),
            kind: "code".into(),
            tier: "strong".into(),
            risk: "normal".into(),
            model_selection: None,
            source_ref: work.source_ref.map(str::to_owned),
            created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        };
        if publish_new(&path, &serde_json::to_vec_pretty(&request)?)? {
            Ok((request, true))
        } else {
            // Another window or device won the race: theirs is the item.
            let existing = read_record::<QueueRequest>(&path)?.context("queue request vanished")?;
            check_same(existing, template, work)
        }
    }

    /// Asks Launch to stop one item. Idempotent; never edits the request.
    pub fn stop(&self, operation_id: &str) -> Result<()> {
        let path = self.requests().join(format!("{operation_id}.stop"));
        record_path(&self.requests(), operation_id)?;
        let marker = serde_json::json!({
            "operation_id": operation_id,
            "stopped_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        });
        publish_new(&path, &serde_json::to_vec_pretty(&marker)?)?;
        Ok(())
    }

    /// Every item of Launch's `state.json`, of all projects, in key order;
    /// empty when Launch has not written one. Read only.
    pub fn state_items(&self) -> Result<Vec<QueueStateItem>> {
        let items = match read_record::<QueueState>(&self.dir.join("state.json"))? {
            Some(state) if state.schema == STATE_SCHEMA => state.items,
            Some(state) => bail!("unsupported Launch queue schema {:?}", state.schema),
            None => BTreeMap::new(),
        };
        Ok(items
            .into_iter()
            .map(|(key, mut item)| {
                if item.operation_id.is_empty() {
                    item.operation_id = key;
                }
                item
            })
            .collect())
    }

    /// This project's queue: every local request (shown `queued` until
    /// Launch reports it) merged with `state.json`, deduplicated by
    /// `operation_id`.
    pub fn entries(&self, template: &Template) -> Result<Vec<QueueEntry>> {
        let state = self.state_items()?;
        let mut entries: BTreeMap<String, QueueEntry> = BTreeMap::new();
        for request in read_records::<QueueRequest>(&self.requests())? {
            if request.project != template.slug || request.schema != REQUEST_SCHEMA {
                continue;
            }
            let stopped = self
                .requests()
                .join(format!("{}.stop", request.operation_id))
                .exists();
            entries.insert(
                request.operation_id.clone(),
                QueueEntry {
                    operation_id: request.operation_id.clone(),
                    title: request.title,
                    direction: request.direction,
                    created_at: request.created_at,
                    action: Some(request.action),
                    status: "queued".into(),
                    state: None,
                    stopped,
                },
            );
        }
        for item in state {
            if item.project != template.slug {
                continue;
            }
            let entry = entries
                .entry(item.operation_id.clone())
                .or_insert_with(|| QueueEntry {
                    operation_id: item.operation_id.clone(),
                    title: item
                        .title
                        .clone()
                        .unwrap_or_else(|| item.operation_id.clone()),
                    direction: item.direction.clone(),
                    created_at: item.created_at.clone().unwrap_or_default(),
                    action: item.action,
                    status: String::new(),
                    state: None,
                    stopped: false,
                });
            entry.status = item.status.clone();
            entry.state = Some(item);
        }
        Ok(entries.into_values().collect())
    }
}

fn check_same(
    existing: QueueRequest,
    template: &Template,
    work: &ToWork<'_>,
) -> Result<(QueueRequest, bool)> {
    ensure!(
        existing.project == template.slug && existing.prompt == work.prompt,
        "operation {} already queued other work",
        work.operation_id
    );
    Ok((existing, false))
}

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

/// What T3 currently says about a thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Running,
    WaitingForUser,
    /// Not running any more. `result` is what it produced (a PR), if anything.
    Finished {
        result: Option<String>,
    },
    /// Not (yet) in the live directory.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowState {
    /// Waiting for pickup; Launch's wait reason or a pending stop, if any.
    Queued(Option<String>),
    /// An empty session exists; no run is confirmed yet.
    Starting,
    Running,
    WaitingForUser,
    Failed(String),
    /// Finished without a result: stays open and visible with its next step.
    NoResult {
        next_step: Option<String>,
    },
    /// Finished with a result: collapsed under it.
    Done(String),
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub operation_id: String,
    pub title: String,
    pub direction: Option<String>,
    pub thread_id: Option<String>,
    pub thread_link: Option<String>,
    pub state: RowState,
}

impl Row {
    pub fn is_open(&self) -> bool {
        !matches!(self.state, RowState::Done(_) | RowState::Stopped)
    }

    /// Needs the person: an answer, a failure or a no-result commission.
    pub fn needs_decision(&self) -> bool {
        matches!(
            self.state,
            RowState::WaitingForUser | RowState::Failed(_) | RowState::NoResult { .. }
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sections {
    /// Decision-requiring rows for the top of the view.
    pub decisions: Vec<Row>,
    pub research: Vec<Row>,
    pub execution: Vec<Row>,
}

impl Sections {
    pub fn research_open(&self) -> usize {
        self.research.iter().filter(|row| row.is_open()).count()
    }

    pub fn execution_open(&self) -> usize {
        self.execution.iter().filter(|row| row.is_open()).count()
    }
}

/// Every commission stays listed: its record is durable, whatever the thread
/// did. A finished commission without a result stays open; one that needs the
/// person is also lifted into `decisions`. `phase` reads the live T3 state of
/// a thread.
pub fn sections(
    research: &[Research],
    queue: &[QueueEntry],
    phase: impl Fn(&str) -> Phase,
) -> Sections {
    let mut out = Sections::default();
    let mut research: Vec<_> = research.iter().collect();
    research
        .sort_by(|a, b| (&b.created_at, &b.operation_id).cmp(&(&a.created_at, &a.operation_id)));
    for record in research {
        let state = match record.thread_id.as_deref().map(&phase) {
            None | Some(Phase::Unknown) => RowState::Starting,
            Some(Phase::Running) => RowState::Running,
            Some(Phase::WaitingForUser) => RowState::WaitingForUser,
            Some(Phase::Finished { result: Some(r) }) => RowState::Done(r),
            Some(Phase::Finished { result: None }) => RowState::NoResult { next_step: None },
        };
        out.research.push(Row {
            operation_id: record.operation_id.clone(),
            title: record.title.clone(),
            direction: None,
            thread_id: record.thread_id.clone(),
            thread_link: None,
            state,
        });
    }
    let mut queue: Vec<_> = queue.iter().collect();
    queue.sort_by(|a, b| (&b.created_at, &b.operation_id).cmp(&(&a.created_at, &a.operation_id)));
    for entry in queue {
        let item = entry.state.as_ref();
        let thread_id = item.and_then(|item| item.thread_id.clone());
        let result = item.and_then(|item| {
            item.result_summary
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| item.result_links.first().cloned())
        });
        let next_step = item.and_then(|item| item.next_step.clone());
        let mut state = match entry.status.as_str() {
            "queued" if entry.stopped => RowState::Queued(Some("остановка запрошена".into())),
            "queued" => RowState::Queued(None),
            "waiting_resources" => RowState::Queued(item.and_then(|item| item.wait_reason.clone())),
            "starting" => RowState::Starting,
            "running" => RowState::Running,
            "completed" => match result {
                Some(result) if item.is_some_and(|item| item.result_present) => {
                    RowState::Done(result)
                }
                _ => RowState::NoResult { next_step },
            },
            "completed_no_result" => RowState::NoResult { next_step },
            "failed" | "rejected" => RowState::Failed(
                item.and_then(|item| item.error.clone())
                    .unwrap_or_else(|| entry.status.clone()),
            ),
            "stopped" => RowState::Stopped,
            other => RowState::Queued(Some(format!("статус Launch: {other}"))),
        };
        if state == RowState::Running
            && thread_id.as_deref().map(&phase) == Some(Phase::WaitingForUser)
        {
            state = RowState::WaitingForUser;
        }
        let row = Row {
            operation_id: entry.operation_id.clone(),
            title: entry.title.clone(),
            direction: entry.direction.clone(),
            thread_id,
            thread_link: item.and_then(|item| item.thread_link.clone()),
            state,
        };
        match entry.action {
            Some(QueueAction::Research) => out.research.push(row),
            _ => out.execution.push(row),
        }
    }
    out.decisions = out
        .research
        .iter()
        .chain(&out.execution)
        .filter(|row| row.needs_decision())
        .cloned()
        .collect();
    out
}

/// A one-line title for a commission made from free text.
pub fn short_title(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    let mut title: String = line.chars().take(80).collect();
    if line.chars().count() > 80 {
        title.push('…');
    }
    title
}

// ---------------------------------------------------------------------------
// Durable files
// ---------------------------------------------------------------------------

fn valid_operation_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn record_path(dir: &Path, operation_id: &str) -> Result<PathBuf> {
    ensure!(
        valid_operation_id(operation_id),
        "operation id {operation_id:?} must be ASCII letters, digits, '-' or '_'"
    );
    Ok(dir.join(format!("{operation_id}.json")))
}

fn read_record<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("{} cannot be read; nothing was resent", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn read_records<T: for<'de> Deserialize<'de>>(dir: &Path) -> Result<Vec<T>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut paths: Vec<_> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.extension().is_some_and(|e| e == "json")
                && !path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with('.'))
        })
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| read_record(path))
        .collect::<Result<Vec<Option<T>>>>()
        .map(|records| records.into_iter().flatten().collect())
}

/// Exclusive lock for one journal directory, held for the whole operation.
fn lock(dir: &Path) -> Result<fs::File> {
    fs::create_dir_all(dir)?;
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(".lock"))?;
    file.lock()?;
    Ok(file)
}

/// Write `.okilum-save-<name>.tmp` (ignored by vault sync), then link it into
/// place without replacing an existing file. `false`: the file existed.
fn publish_new(path: &Path, bytes: &[u8]) -> Result<bool> {
    let dir = path.parent().context("queue path has no directory")?;
    let name = if path.extension().is_some_and(|e| e == "json") {
        path.file_stem()
    } else {
        path.file_name()
    }
    .context("queue path has no name")?
    .to_string_lossy()
    .into_owned();
    fs::create_dir_all(dir)?;
    if path.exists() {
        return Ok(false);
    }
    let temporary = dir.join(format!(".okilum-save-{name}.tmp"));
    // The agreed temp name doubles as this device's writer lock: another
    // writer of the same operation holds it until its file is in place.
    let mut file = None;
    for _ in 0..200 {
        match fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
        {
            Ok(opened) => {
                file = Some(opened);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if path.exists() {
                    return Ok(false);
                }
                let stale = fs::metadata(&temporary)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|m| m.elapsed().ok())
                    .is_some_and(|age| age > std::time::Duration::from_secs(60));
                if stale {
                    let _ = fs::remove_file(&temporary);
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    let mut file = file.context("another save of this operation is still in progress")?;
    if path.exists() {
        drop(file);
        let _ = fs::remove_file(&temporary);
        return Ok(false);
    }
    let written = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    let linked = written.and_then(|()| match fs::hard_link(&temporary, path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        // Filesystems without hard links: rename only when still absent.
        Err(_) if !path.exists() => fs::rename(&temporary, path)
            .map(|()| true)
            .map_err(Into::into),
        Err(error) => Err(error.into()),
    });
    let _ = fs::remove_file(&temporary);
    linked
}

/// Write a temporary sibling, flush it, then rename it into place.
fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("journal path has no directory")?;
    fs::create_dir_all(dir)?;
    let temporary = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}
