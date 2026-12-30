use super::*;
use crate::ManagerGateway;
use anyhow::{ensure, Context, Result};
use okilum_core::file_editor::{FileEditor, Save};
use serde_yaml::Value;
use sha2::{Digest, Sha256};
use tree_sitter::{Node, Parser};

/// One explicit Manager binding against the exact portfolio source revision.
pub struct ManagerBindingEdit {
    root: PathBuf,
    path: PathBuf,
    source: String,
    slug: String,
    new_row: Option<Value>,
    environment: String,
    project: String,
    linked: bool,
    title: String,
}

impl ManagerBindingEdit {
    pub fn open(vault: &Path, entry: &T3Entry, environment: &str, project: &str) -> Result<Self> {
        let root = vault.canonicalize()?;
        let path = root.join(GOALS);
        ensure!(
            path.canonicalize()? == path,
            "Portfolio path has changed or contains a symlink"
        );
        let source = std::fs::read_to_string(&path)?;
        let portfolio =
            Portfolio::from_source(&root, &root, &source).context("Cannot read the portfolio")?;
        let (slug, new_row) = match portfolio
            .manager_goal(entry, Some(environment))
            .map_err(anyhow::Error::msg)?
        {
            Some((_, Some(_))) => anyhow::bail!("A manager is already bound in the portfolio"),
            Some((slug, None)) => (slug.to_owned(), None),
            None => {
                let hash = Sha256::digest(serde_json::to_vec(&(environment, project))?);
                let slug = format!("t3-{:x}", hash)[..19].to_owned();
                ensure!(
                    !portfolio.projects.contains_key(&slug),
                    "A conflicting portfolio row already exists"
                );
                let row = serde_yaml::to_value(serde_json::json!({
                    "env": environment,
                    "t3": [project],
                    "title": &entry.project.name,
                }))?;
                (slug, Some(row))
            }
        };
        Ok(Self {
            root,
            path,
            source,
            slug,
            new_row,
            environment: environment.into(),
            project: project.into(),
            linked: entry.peer.is_some(),
            title: format!("{} Manager", entry.project.name),
        })
    }

    fn updated(&self, thread: &str) -> Result<String> {
        let thread = crate::projects::thread_id(thread)?;
        let mut expected: Value = serde_yaml::from_str(&self.source)?;
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_yaml::LANGUAGE.into())?;
        let tree = parser
            .parse(&self.source, None)
            .context("Cannot parse portfolio source")?;
        ensure!(
            !tree.root_node().has_error(),
            "Cannot edit malformed portfolio YAML"
        );
        let root = mapping(tree.root_node()).context("Expected a portfolio mapping")?;
        let projects = pair(root, "projects", &self.source)
            .and_then(|node| node.child_by_field_name("value"))
            .and_then(mapping)
            .context("Expected a projects mapping")?;
        let encoded = serde_json::to_string(&thread)?;
        let mut updated = self.source.clone();
        if let Some(mut row) = self.new_row.clone() {
            row["manager_thread"] = Value::String(thread);
            let entry = format!("{}: {}", self.slug, serde_json::to_string(&row)?);
            insert_pair(&mut updated, projects, &entry)?;
            expected["projects"][&self.slug] = row;
        } else {
            let goal = pair(projects, &self.slug, &self.source)
                .and_then(|node| node.child_by_field_name("value"))
                .and_then(mapping)
                .context("Expected a project goal mapping")?;
            match pair(goal, "manager_thread", &self.source) {
                Some(existing) => match existing.child_by_field_name("value") {
                    Some(value) => updated.replace_range(value.byte_range(), &encoded),
                    None => updated.insert_str(existing.end_byte(), &format!(" {encoded}")),
                },
                None => insert_pair(&mut updated, goal, &format!("manager_thread: {encoded}"))?,
            }
            expected["projects"][&self.slug]["manager_thread"] = Value::String(thread);
        }
        ensure!(
            serde_yaml::from_str::<Value>(&updated)? == expected,
            "Editing the Manager binding would change unrelated portfolio fields"
        );
        Ok(updated)
    }

    pub fn save(self, state: &Path, thread: &str) -> Result<Portfolio> {
        let updated = self.updated(thread)?;
        ensure!(
            self.path.canonicalize()? == self.path,
            "Portfolio path changed"
        );
        ensure!(
            FileEditor::replace_bytes(
                &self.path,
                state,
                self.source.as_bytes(),
                updated.as_bytes()
            )? == Save::Saved,
            "Portfolio changed; reload the project"
        );
        Portfolio::load(&self.root).context("Cannot reload the saved portfolio")
    }

    fn creation_directory(&self, state: &Path, origin: &str) -> Result<PathBuf> {
        let hash = Sha256::digest(serde_json::to_vec(&(
            origin,
            &self.environment,
            &self.project,
        ))?);
        Ok(state.join("t3-manager-creates").join(format!("{hash:x}")))
    }

    /// Holds the per-project creation lock and checks that the portfolio
    /// still matches the revision this edit was opened against.
    fn lock_creation(&self, directory: &Path) -> Result<std::fs::File> {
        std::fs::create_dir_all(directory)?;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join(".lock"))?;
        lock.lock()?;
        ensure!(
            std::fs::read_to_string(&self.path)? == self.source,
            "Portfolio changed; try again"
        );
        Ok(lock)
    }

    fn peer(&self) -> Option<&str> {
        self.linked.then_some(self.environment.as_str())
    }

    /// A Manager creation whose launch outcome is still unknown, if any.
    pub fn retained_creation(
        &self,
        state: &Path,
        origin: &str,
    ) -> Result<Option<RetainedManagerCreation>> {
        let path = self.creation_directory(state, origin)?.join("intent.json");
        read_intent(&path).map(|intent| intent.map(RetainedManagerCreation::from))
    }

    pub fn create(
        self,
        state: &Path,
        gateway: &dyn ManagerGateway,
        origin: &str,
    ) -> Result<Portfolio> {
        use std::io::Write;
        self.updated("manager-binding-preview")?;
        let peer = self.peer();
        let directory = self.creation_directory(state, origin)?;
        let _lock = self.lock_creation(&directory)?;
        let path = directory.join("intent.json");
        let (scope, request, fixed_title) = match read_intent(&path)? {
            Some(intent) => {
                // The launch may already have created a thread. Its request id
                // is only meaningful under the credential and link that sent
                // it; under any other scope a retry could create a second
                // thread, so recovery is the explicit bind or forget below.
                if gateway.manager_operation_scope(peer)? != intent.0 {
                    return Err(RetainedCreationScopeChanged {
                        title: intent.2.clone(),
                    }
                    .into());
                }
                intent
            }
            None => {
                let intent = (
                    gateway.manager_operation_scope(peer)?,
                    format!("okilum-{}", uuid::Uuid::new_v4()),
                    self.title.clone(),
                );
                let bytes = serde_json::to_vec(&intent)?;
                crate::chat::publish_intent(&path, |file| file.write_all(&bytes))?;
                intent
            }
        };
        let thread =
            gateway.create_empty_manager(peer, &self.project, &fixed_title, &request, &scope)?;
        let portfolio = self.save(state, &thread)?;
        std::fs::remove_file(path)
            .context("Manager bound, but its creation journal could not be cleared")?;
        crate::chat::sync_directory(&directory)?;
        Ok(portfolio)
    }

    /// Binds a thread the user chose. This is also how a retained creation
    /// is resolved after a lost reply: the chosen thread is the outcome, so
    /// the retained intent is cleared and nothing is launched.
    pub fn bind_existing(
        self,
        state: &Path,
        gateway: &dyn ManagerGateway,
        origin: &str,
        thread: &str,
    ) -> Result<Portfolio> {
        self.updated(thread)?;
        let directory = self.creation_directory(state, origin)?;
        let _lock = self.lock_creation(&directory)?;
        gateway.verify_manager_target(self.peer(), &self.project, thread)?;
        let portfolio = self.save(state, thread)?;
        clear_intent(&directory)
            .context("Manager bound, but the earlier creation attempt could not be cleared")?;
        Ok(portfolio)
    }

    /// Explicitly forgets a retained creation without launching anything.
    /// A later «Create manager thread» starts a new request.
    pub fn forget_retained_creation(&self, state: &Path, origin: &str) -> Result<()> {
        let directory = self.creation_directory(state, origin)?;
        let _lock = self.lock_creation(&directory)?;
        clear_intent(&directory)
    }
}

type Intent = (String, String, String);

fn read_intent(path: &Path) -> Result<Option<Intent>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .context("Cannot read retained Manager creation"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn clear_intent(directory: &Path) -> Result<()> {
    match std::fs::remove_file(directory.join("intent.json")) {
        Ok(()) => crate::chat::sync_directory(directory),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// A Manager creation kept after its launch reply was lost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedManagerCreation {
    /// The title the launch used; the created thread, if any, carries it.
    pub title: String,
}

impl From<Intent> for RetainedManagerCreation {
    fn from((_, _, title): Intent) -> Self {
        Self { title }
    }
}

/// The T3 sign-in or link changed after a creation whose reply was lost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedCreationScopeChanged {
    pub title: String,
}

impl std::fmt::Display for RetainedCreationScopeChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "T3 sign-in or link changed after an earlier Create. It may already have made \"{}\" in T3: choose that thread to bind it, or forget the earlier attempt.",
            self.title
        )
    }
}

impl std::error::Error for RetainedCreationScopeChanged {}

fn mapping(node: Node<'_>) -> Option<Node<'_>> {
    match node.kind() {
        "block_mapping" | "flow_mapping" => Some(node),
        "stream" | "document" | "block_node" | "flow_node" => {
            let mut cursor = node.walk();
            let result = node.named_children(&mut cursor).find_map(mapping);
            result
        }
        _ => None,
    }
}

fn pair<'tree>(node: Node<'tree>, key: &str, source: &str) -> Option<Node<'tree>> {
    let mut cursor = node.walk();
    let result = node.named_children(&mut cursor).find(|child| {
        child.child_by_field_name("key").is_some_and(|part| {
            serde_yaml::from_str::<String>(&source[part.byte_range()]).is_ok_and(|name| name == key)
        })
    });
    result
}

fn insert_pair(source: &mut String, mapping: Node<'_>, entry: &str) -> Result<()> {
    let mut cursor = mapping.walk();
    let first = mapping
        .named_children(&mut cursor)
        .find(|node| node.kind() != "comment");
    if mapping.kind() == "flow_mapping" {
        if let Some(first) = first {
            source.insert_str(first.start_byte(), &format!("{entry}, "));
        } else {
            source.insert_str(mapping.start_byte() + 1, entry);
        }
        return Ok(());
    }
    let first = first.context("Expected a YAML mapping entry")?;
    let indent = " ".repeat(first.start_position().column);
    let newline = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    source.insert_str(first.start_byte(), &format!("{entry}{newline}{indent}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::entry;
    use super::*;
    use crate::mcp::tests::{current_tools, fake_t3_with_tools, gateway, structured, token};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    const SOURCE: &str = "projects:\n  # Keep Cedar’s note\n  cedar: {env: peer, t3: [cedar], manager_thread: null} # Keep inline\n  other:\n    t3: [other]\n    title: 'Other #2'\n";

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let path = root.join(GOALS);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, SOURCE).unwrap();
        (temp, root, path)
    }

    #[test]
    fn binding_updates_only_the_selected_yaml_scalar_and_checks_the_source_revision() {
        let (temp, root, path) = fixture();
        let entry = entry("cedar", "/workspace/cedar");
        let edit = ManagerBindingEdit::open(&root, &entry, "peer", "cedar").unwrap();
        let expected = SOURCE.replace("manager_thread: null", "manager_thread: \"cedar-manager\"");
        assert_eq!(edit.updated("cedar-manager").unwrap(), expected);
        let state = temp.path().join("state");
        let saved = edit.save(&state, "cedar-manager").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(
            saved.manager_goal(&entry, Some("peer")).unwrap(),
            Some(("cedar", Some("cedar-manager")))
        );
        std::fs::write(&path, SOURCE).unwrap();
        let edit = ManagerBindingEdit::open(&root, &entry, "peer", "cedar").unwrap();
        let changed = format!("# Updated elsewhere\n{SOURCE}");
        std::fs::write(&path, &changed).unwrap();
        assert!(edit.save(&state, "cedar-manager").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), changed);
    }

    #[test]
    fn lost_creation_reply_reuses_intent_and_success_allows_a_fresh_creation() {
        let (temp, root, path) = fixture();
        let mut entry = entry("cedar", "/workspace/cedar");
        entry.peer = Some(crate::ServerIdentity {
            environment_id: "peer".into(),
            label: "Peer".into(),
        });
        let state = temp.path().join("state");
        let requests = Arc::new(Mutex::new(Vec::<String>::new()));
        let observed = requests.clone();
        let mut tools = current_tools();
        tools["tools"].as_array_mut().unwrap().extend([
            json!({"name": "t3_thread_launch"}),
            json!({"name": "t3_environment_links"}),
        ]);
        let server = fake_t3_with_tools(tools, move |tool, args| match tool {
            "t3_environment_links" => structured(json!({"links":[{
                "environmentId":"peer", "status":"reachable", "expiresAt":"2099-01-01T00:00:00Z"
            }]})),
            "t3_thread_launch" => {
                assert_eq!(args["environmentId"], "peer");
                assert_eq!(args["projectId"], "cedar");
                assert!(args.get("message").is_none());
                let key = args["clientRequestId"].as_str().unwrap().to_owned();
                let mut requests = observed.lock().unwrap();
                requests.push(key.clone());
                if requests.len() == 1 {
                    return serde_json::Value::Null;
                }
                structured(
                    json!({"threadId":format!("created-{key}"), "projectId":"cedar", "runId":null}),
                )
            }
            "t3_thread_read" => structured(json!({
                "thread": {"threadId":args["threadId"],"projectId":"cedar"}
            })),
            _ => panic!("unexpected tool {tool}"),
        });
        let gateway = gateway(&server, Some(token("good")));
        let create = || {
            ManagerBindingEdit::open(&root, &entry, "peer", "cedar")
                .unwrap()
                .create(&state, &gateway, &server.origin)
        };
        assert!(create().is_err(), "the first launch had no receipt");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SOURCE);
        let directory = std::fs::read_dir(state.join("t3-manager-creates"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(directory.join("intent.json").is_file());
        create().unwrap();
        assert!(!directory.join("intent.json").exists());
        let first = requests.lock().unwrap()[0].clone();
        assert_eq!(requests.lock().unwrap()[1], first);
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains(&format!("created-{first}")));
        std::fs::write(&path, SOURCE).unwrap();
        create().unwrap();
        let second = requests.lock().unwrap()[2].clone();
        assert_ne!(first, second);
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains(&format!("created-{second}")));
        assert!(!directory.join("intent.json").exists());
    }

    type Repair = (
        tempfile::TempDir,
        PathBuf,
        PathBuf,
        T3Entry,
        crate::testing::FakeServer,
        Arc<Mutex<Vec<String>>>,
        Arc<Mutex<&'static str>>,
    );

    /// A launch whose reply was lost, then a re-pair (the link's identity
    /// changes), must neither retry the old request under the new scope nor
    /// launch a second thread. The user resolves it by binding the thread
    /// the first launch made, or by forgetting the attempt.
    fn repaired_after_lost_reply() -> Repair {
        let (temp, root, path) = fixture();
        let mut entry = entry("cedar", "/workspace/cedar");
        entry.peer = Some(crate::ServerIdentity {
            environment_id: "peer".into(),
            label: "Peer".into(),
        });
        let launches = Arc::new(Mutex::new(Vec::<String>::new()));
        let observed = launches.clone();
        let expires = Arc::new(Mutex::new("2099-01-01T00:00:00Z"));
        let link = expires.clone();
        let mut tools = current_tools();
        tools["tools"].as_array_mut().unwrap().extend([
            json!({"name": "t3_thread_launch"}),
            json!({"name": "t3_environment_links"}),
        ]);
        let server = fake_t3_with_tools(tools, move |tool, args| match tool {
            "t3_environment_links" => structured(json!({"links":[{
                "environmentId":"peer", "status":"reachable", "expiresAt": *link.lock().unwrap()
            }]})),
            "t3_thread_launch" => {
                let key = args["clientRequestId"].as_str().unwrap().to_owned();
                let mut launches = observed.lock().unwrap();
                launches.push(key.clone());
                if launches.len() == 1 {
                    return serde_json::Value::Null;
                }
                structured(
                    json!({"threadId":format!("created-{key}"), "projectId":"cedar", "runId":null}),
                )
            }
            "t3_thread_read" => {
                assert_eq!(args["environmentId"], "peer");
                structured(json!({
                    "thread": {"threadId":args["threadId"],"projectId":"cedar"}
                }))
            }
            _ => panic!("unexpected tool {tool}"),
        });
        (temp, root, path, entry, server, launches, expires)
    }

    #[test]
    fn changed_scope_after_lost_creation_reply_is_resolved_by_an_explicit_bind() {
        let (temp, root, path, entry, server, launches, expires) = repaired_after_lost_reply();
        let state = temp.path().join("state");
        let gateway = gateway(&server, Some(token("good")));
        let edit = || ManagerBindingEdit::open(&root, &entry, "peer", "cedar").unwrap();
        assert!(edit().create(&state, &gateway, &server.origin).is_err());
        let retained = edit().retained_creation(&state, &server.origin).unwrap();
        assert_eq!(
            retained.as_ref().map(|r| r.title.as_str()),
            Some("cedar Manager")
        );
        *expires.lock().unwrap() = "2099-02-01T00:00:00Z";
        for _ in 0..2 {
            let error = edit().create(&state, &gateway, &server.origin).unwrap_err();
            let changed = error
                .downcast_ref::<RetainedCreationScopeChanged>()
                .expect("a changed scope is reported as recoverable");
            assert_eq!(changed.title, "cedar Manager");
        }
        assert_eq!(launches.lock().unwrap().len(), 1, "no second launch");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SOURCE);

        let first = launches.lock().unwrap()[0].clone();
        let created = format!("created-{first}");
        let saved = edit()
            .bind_existing(&state, &gateway, &server.origin, &created)
            .unwrap();
        assert_eq!(
            saved.manager_goal(&entry, Some("peer")).unwrap(),
            Some(("cedar", Some(created.as_str())))
        );
        let directory = std::fs::read_dir(state.join("t3-manager-creates"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(!directory.join("intent.json").exists());
        assert_eq!(
            launches.lock().unwrap().len(),
            1,
            "binding launches nothing"
        );
    }

    #[test]
    fn forgetting_a_retained_creation_launches_nothing_until_create_is_pressed_again() {
        let (temp, root, path, entry, server, launches, expires) = repaired_after_lost_reply();
        let state = temp.path().join("state");
        let gateway = gateway(&server, Some(token("good")));
        let edit = || ManagerBindingEdit::open(&root, &entry, "peer", "cedar").unwrap();
        assert!(edit().create(&state, &gateway, &server.origin).is_err());
        *expires.lock().unwrap() = "2099-02-01T00:00:00Z";
        edit()
            .forget_retained_creation(&state, &server.origin)
            .unwrap();
        assert_eq!(
            edit().retained_creation(&state, &server.origin).unwrap(),
            None
        );
        assert_eq!(launches.lock().unwrap().len(), 1);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SOURCE);
        edit().create(&state, &gateway, &server.origin).unwrap();
        let launches = launches.lock().unwrap();
        assert_eq!(launches.len(), 2);
        assert_ne!(launches[0], launches[1], "a new, explicit request");
    }

    fn fixture_with(source: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        let path = root.join(GOALS);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, source).unwrap();
        (temp, root, path)
    }

    #[test]
    fn binding_updates_and_inserts_in_block_mappings_preserving_comments_and_other_entries() {
        // 1. Existing null scalar in a block mapping.
        let with_null = concat!(
            "# Portfolio header comment\n",
            "projects:\n",
            "  # Keep Cedar's block note\n",
            "  cedar:\n",
            "    env: peer # peer env\n",
            "    t3: [cedar]\n",
            "    manager_thread: null # inline manager comment\n",
            "  # Keep Other untouched\n",
            "  other:\n",
            "    t3: [other]\n",
            "    title: 'Other #2'\n",
        );
        let (temp, root, path) = fixture_with(with_null);
        let cedar = entry("cedar", "/workspace/cedar");
        let edit = ManagerBindingEdit::open(&root, &cedar, "peer", "cedar").unwrap();
        let expected = with_null.replace(
            "manager_thread: null # inline manager comment",
            "manager_thread: \"cedar-manager\" # inline manager comment",
        );
        assert_eq!(edit.updated("cedar-manager").unwrap(), expected);
        let saved = edit
            .save(&temp.path().join("state"), "cedar-manager")
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(
            saved.manager_goal(&cedar, Some("peer")).unwrap(),
            Some(("cedar", Some("cedar-manager")))
        );

        // 2. Absent manager_thread key inserted into a block mapping.
        let without_key = concat!(
            "# Portfolio header comment\n",
            "projects:\n",
            "  cedar:\n",
            "    # Leading comment inside cedar\n",
            "    env: peer\n",
            "    t3: [cedar] # keep t3 list\n",
            "  other:\n",
            "    t3: [other]\n",
            "    title: 'Other #2'\n",
        );
        let (temp, root, path) = fixture_with(without_key);
        let edit = ManagerBindingEdit::open(&root, &cedar, "peer", "cedar").unwrap();
        let expected = without_key.replace(
            "    env: peer\n",
            "    manager_thread: \"cedar-manager\"\n    env: peer\n",
        );
        assert_eq!(edit.updated("cedar-manager").unwrap(), expected);
        let saved = edit
            .save(&temp.path().join("state"), "cedar-manager")
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(
            saved.manager_goal(&cedar, Some("peer")).unwrap(),
            Some(("cedar", Some("cedar-manager")))
        );
    }

    #[test]
    fn binding_preserves_crlf_comments_and_unrelated_entries() {
        let cedar = entry("cedar", "/workspace/cedar");

        // 1. CRLF flow mapping with existing null scalar.
        let flow_crlf = SOURCE.replace('\n', "\r\n");
        let (temp, root, path) = fixture_with(&flow_crlf);
        let edit = ManagerBindingEdit::open(&root, &cedar, "peer", "cedar").unwrap();
        let expected_flow =
            flow_crlf.replace("manager_thread: null", "manager_thread: \"cedar-manager\"");
        assert_eq!(edit.updated("cedar-manager").unwrap(), expected_flow);
        let saved = edit
            .save(&temp.path().join("state"), "cedar-manager")
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected_flow);
        assert_eq!(
            saved.manager_goal(&cedar, Some("peer")).unwrap(),
            Some(("cedar", Some("cedar-manager")))
        );

        // 2. CRLF block mapping inserting absent manager_thread.
        let block_crlf = concat!(
            "# Header comment\r\n",
            "projects:\r\n",
            "  # Keep Cedar\r\n",
            "  cedar:\r\n",
            "    env: peer\r\n",
            "    t3: [cedar]\r\n",
            "  other:\r\n",
            "    t3: [other]\r\n",
            "    title: 'Other #2'\r\n",
        );
        let (temp, root, path) = fixture_with(block_crlf);
        let edit = ManagerBindingEdit::open(&root, &cedar, "peer", "cedar").unwrap();
        let expected_block = block_crlf.replace(
            "    env: peer\r\n",
            "    manager_thread: \"cedar-manager\"\r\n    env: peer\r\n",
        );
        assert_eq!(edit.updated("cedar-manager").unwrap(), expected_block);
        let saved = edit
            .save(&temp.path().join("state"), "cedar-manager")
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected_block);
        assert!(
            !std::fs::read_to_string(&path)
                .unwrap()
                .replace("\r\n", "")
                .contains('\n'),
            "CRLF file must not gain bare LF line endings"
        );
        assert_eq!(
            saved.manager_goal(&cedar, Some("peer")).unwrap(),
            Some(("cedar", Some("cedar-manager")))
        );

        // 3. CRLF block mapping with empty `manager_thread:` (no scalar value).
        let empty_value_crlf = concat!(
            "projects:\r\n",
            "  cedar:\r\n",
            "    env: peer\r\n",
            "    t3: [cedar]\r\n",
            "    manager_thread:\r\n",
            "  other:\r\n",
            "    t3: [other]\r\n",
        );
        let (temp, root, path) = fixture_with(empty_value_crlf);
        let edit = ManagerBindingEdit::open(&root, &cedar, "peer", "cedar").unwrap();
        let expected_empty = empty_value_crlf.replace(
            "    manager_thread:\r\n",
            "    manager_thread: \"cedar-manager\"\r\n",
        );
        assert_eq!(edit.updated("cedar-manager").unwrap(), expected_empty);
        let saved = edit
            .save(&temp.path().join("state"), "cedar-manager")
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected_empty);
        assert_eq!(
            saved.manager_goal(&cedar, Some("peer")).unwrap(),
            Some(("cedar", Some("cedar-manager")))
        );
    }

    #[test]
    fn binding_inserts_new_row_preserving_comments_line_endings_and_unrelated_entries() {
        let birch = entry("birch", "/workspace/birch");
        let lf_source = concat!(
            "# Portfolio header\n",
            "projects:\n",
            "  # Keep Cedar's note\n",
            "  cedar: {env: peer, t3: [cedar], manager_thread: null} # Keep inline\n",
            "  other:\n",
            "    t3: [other]\n",
            "    title: 'Other #2'\n",
        );
        let crlf_source = lf_source.replace('\n', "\r\n");

        for (label, source, newline) in [
            ("LF", lf_source, "\n"),
            ("CRLF", crlf_source.as_str(), "\r\n"),
        ] {
            let (temp, root, path) = fixture_with(source);
            let edit = ManagerBindingEdit::open(&root, &birch, "peer", "birch").unwrap();
            let slug = edit.slug.clone();
            assert!(slug.starts_with("t3-"), "{label}: {slug}");
            let inserted = format!(
                "{slug}: {{\"env\":\"peer\",\"t3\":[\"birch\"],\"title\":\"birch\",\"manager_thread\":\"birch-manager\"}}"
            );
            let expected = source.replace("  cedar: ", &format!("  {inserted}{newline}  cedar: "));
            assert_eq!(edit.updated("birch-manager").unwrap(), expected, "{label}");
            let saved = edit
                .save(&temp.path().join("state"), "birch-manager")
                .unwrap();
            let on_disk = std::fs::read_to_string(&path).unwrap();
            assert_eq!(on_disk, expected, "{label}");
            if newline == "\r\n" {
                assert!(
                    !on_disk.replace("\r\n", "").contains('\n'),
                    "CRLF new-row insertion must not introduce bare LF"
                );
            }
            assert!(on_disk.contains("# Portfolio header"), "{label}");
            assert!(on_disk.contains("# Keep Cedar's note"), "{label}");
            assert!(on_disk.contains("# Keep inline"), "{label}");
            assert!(on_disk.contains("title: 'Other #2'"), "{label}");
            assert_eq!(
                saved.manager_goal(&birch, Some("peer")).unwrap(),
                Some((slug.as_str(), Some("birch-manager"))),
                "{label}"
            );
        }
    }
}
