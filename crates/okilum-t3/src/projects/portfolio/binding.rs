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
        let bootstrap = !Portfolio::source_present(&root);
        let source = if bootstrap {
            "discover_unbound_managers: true\nprojects: {}\n".to_owned()
        } else {
            ensure!(
                path.canonicalize()? == path,
                "Portfolio path has changed or contains a symlink"
            );
            std::fs::read_to_string(&path)?
        };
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
        let mut edit = Self {
            root,
            path,
            source,
            slug,
            new_row,
            environment: environment.into(),
            project: project.into(),
            linked: entry.peer.is_some(),
            title: format!("{} Manager", entry.project.name),
        };
        if bootstrap {
            // Record the unbound target before launching so a lost reply cannot
            // turn the newly created thread into a title-based Manager.
            let relative = Path::new(GOALS);
            let seed = edit.updated(None)?;
            okilum_core::note_files::create_folders(&edit.root, relative.parent().unwrap(), false)?;
            okilum_core::note_files::create_attachment_with_source(
                &edit.root,
                relative,
                seed.as_bytes(),
            )?;
            edit.source = seed;
            edit.new_row = None;
        }
        Ok(edit)
    }

    fn updated(&self, thread: Option<&str>) -> Result<String> {
        let thread = thread.map(crate::projects::thread_id).transpose()?;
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
            row["manager_thread"] = serde_yaml::to_value(thread)?;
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
            expected["projects"][&self.slug]["manager_thread"] = serde_yaml::to_value(thread)?;
        }
        ensure!(
            serde_yaml::from_str::<Value>(&updated)? == expected,
            "Editing the Manager binding would change unrelated portfolio fields"
        );
        Ok(updated)
    }

    pub fn save(self, state: &Path, thread: &str) -> Result<Portfolio> {
        let updated = self.updated(Some(thread))?;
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

    pub fn create(
        self,
        state: &Path,
        gateway: &dyn ManagerGateway,
        origin: &str,
    ) -> Result<Portfolio> {
        use std::{fs::OpenOptions, io::Write};
        self.updated(Some("manager-binding-preview"))?;
        let peer = self.linked.then_some(self.environment.as_str());
        let hash = Sha256::digest(serde_json::to_vec(&(
            origin,
            &self.environment,
            &self.project,
        ))?);
        let directory = state.join("t3-manager-creates").join(format!("{hash:x}"));
        std::fs::create_dir_all(&directory)?;
        let lock = OpenOptions::new()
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
        let path = directory.join("intent.json");
        let (scope, request, fixed_title): (String, String, String) = match std::fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).context("Cannot read retained Manager creation")?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let intent = (
                    gateway.manager_operation_scope(peer)?,
                    format!("okilum-{}", uuid::Uuid::new_v4()),
                    self.title.clone(),
                );
                let bytes = serde_json::to_vec(&intent)?;
                crate::chat::publish_intent(&path, |file| file.write_all(&bytes))?;
                intent
            }
            Err(error) => return Err(error.into()),
        };
        let thread =
            gateway.create_empty_manager(peer, &self.project, &fixed_title, &request, &scope)?;
        let portfolio = self.save(state, &thread)?;
        std::fs::remove_file(path)
            .context("Manager bound, but its creation journal could not be cleared")?;
        crate::chat::sync_directory(&directory)?;
        Ok(portfolio)
    }
}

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
        assert_eq!(edit.updated(Some("cedar-manager")).unwrap(), expected);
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
}
