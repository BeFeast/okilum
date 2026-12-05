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
        let portfolio = Portfolio::load(&root).context("Cannot read the portfolio")?;
        ensure!(
            std::fs::read_to_string(&path)? == source,
            "Portfolio changed; try again"
        );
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

    pub fn create(
        self,
        state: &Path,
        gateway: &dyn ManagerGateway,
        origin: &str,
        environment: &str,
        peer: Option<&str>,
        project: &str,
        title: &str,
    ) -> Result<Portfolio> {
        use std::{fs::OpenOptions, io::Write};
        self.updated("manager-binding-preview")?;
        let hash = Sha256::digest(serde_json::to_vec(&(origin, environment, project))?);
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
                    title.to_owned(),
                );
                let mut file = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&path)?;
                file.write_all(&serde_json::to_vec(&intent)?)?;
                file.sync_all()?;
                #[cfg(unix)]
                std::fs::File::open(&directory)?.sync_all()?;
                intent
            }
            Err(error) => return Err(error.into()),
        };
        let thread = gateway.create_empty_manager(peer, project, &fixed_title, &request, &scope)?;
        self.save(state, &thread)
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
