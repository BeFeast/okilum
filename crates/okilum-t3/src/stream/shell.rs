//! Live thread directory over T3's subscribeShell RPC. A reconnect requests a
//! fresh complete snapshot; no cursor survives without its projection.
use super::*;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub status: String,
    #[serde(default)]
    pub active_run_id: Option<String>,
    #[serde(default)]
    pub latest_run_id: Option<String>,
    #[serde(default)]
    pub archived_at: Option<String>,
    #[serde(default)]
    pub deleted_at: Option<String>,
    pub pinned_at: Option<String>,
    pub pinned: Option<bool>,
    pub activity_run_status: Option<String>,
    #[serde(default)]
    pub has_pending_user_input: bool,
    #[serde(default)]
    pub has_pending_approvals: bool,
    pub activity_run_started_at: Option<String>,
    pub latest_run_started_at: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub settled_at: Option<String>,
    pub settled_override: Option<String>,
    #[serde(default)]
    pub settled: bool,
    pub parent_thread_id: Option<String>,
    pub lineage: Option<Lineage>,
    pub model_selection: Option<crate::ModelSelection>,
    pub model: Option<String>,
    #[serde(default)]
    pub pending_background_tasks: Vec<BackgroundTask>,
    pub pull_requests: Option<Vec<PullRequest>>,
    pub linked_pull_request: Option<PullRequest>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Lineage {
    pub parent_thread_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct BackgroundTask {
    pub kind: Option<String>,
    pub awaited: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PullRequest {
    pub url: String,
    pub number: u64,
    pub source: Option<String>,
    pub state: Option<String>,
    pub snapshot: Option<PullRequestSnapshot>,
    pub watch: Option<PullRequestWatch>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestSnapshot {
    pub state: Option<String>,
    pub checks_state: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestWatch {
    #[serde(default)]
    pub failed_checks: Vec<String>,
}

impl PullRequest {
    pub fn state(&self) -> Option<&str> {
        self.snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.state.as_deref())
            .or(self.state.as_deref())
    }

    pub fn failing(&self) -> bool {
        match self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.checks_state.as_deref())
        {
            Some(state) => state == "failing",
            None => self
                .watch
                .as_ref()
                .is_some_and(|watch| !watch.failed_checks.is_empty()),
        }
    }
}

impl Thread {
    pub fn is_pinned(&self) -> bool {
        self.pinned.unwrap_or_else(|| self.pinned_at.is_some())
    }

    pub fn parent(&self) -> Option<&str> {
        self.lineage
            .as_ref()
            .and_then(|lineage| lineage.parent_thread_id.as_deref())
            .or(self.parent_thread_id.as_deref())
    }

    pub fn effective_status(&self) -> &str {
        if let Some(status) = &self.activity_run_status {
            status
        } else if self.status != "failed"
            && self.pending_background_tasks.iter().any(|task| {
                task.awaited == Some(true)
                    || matches!(task.kind.as_deref(), Some("subagent" | "background_task"))
            })
        {
            "waiting"
        } else {
            &self.status
        }
    }

    /// An open thread that waits on the user: a pending user input or
    /// approval. Waiting on subagents or background tasks is not this.
    pub fn needs_user(&self) -> bool {
        !self.is_settled()
            && self.effective_status() == "waiting"
            && (self.has_pending_user_input || self.has_pending_approvals)
    }

    /// An open thread whose run is live (or waits on its own subagents).
    pub fn is_active(&self) -> bool {
        !self.is_settled()
            && matches!(
                self.effective_status(),
                "queued" | "preparing" | "starting" | "running" | "waiting"
            )
    }

    pub fn is_failed(&self) -> bool {
        !self.is_settled() && self.effective_status() == "failed"
    }

    pub fn is_settled(&self) -> bool {
        self.settled_override.as_deref() == Some("settled")
            || (self.settled_override.is_none() && (self.settled || self.settled_at.is_some()))
    }
}

#[derive(Clone, Debug)]
pub enum Update {
    Snapshot(Vec<Thread>),
    /// The server's requested completion marker, distinct from directory data.
    Synchronized,
    Thread(Box<Thread>, bool),
    RemoveThread(String),
    RemoveProject(String),
    Projects(Vec<crate::Project>),
    Project(Box<crate::Project>),
    RepositoryIdentities(Vec<crate::Project>),
    Unchanged,
}

/// Only the explicitly bound Manager/executor projects enter the UI. A server
/// directory cannot redirect an action to a similarly named foreign project.
pub struct Directory {
    allowed: BTreeSet<String>,
    pub threads: BTreeMap<String, Thread>,
    pub synchronized: bool,
}
impl Directory {
    pub fn new(projects: impl IntoIterator<Item = String>) -> Self {
        Self {
            allowed: projects.into_iter().filter(|s| !s.is_empty()).collect(),
            threads: BTreeMap::new(),
            synchronized: false,
        }
    }
    fn visible(&self, thread: &Thread) -> bool {
        self.allowed.contains(&thread.project_id)
            && thread.archived_at.is_none()
            && thread.deleted_at.is_none()
    }
    pub fn apply(&mut self, updates: &[Update]) -> bool {
        let mut changed = false;
        for update in updates {
            match update {
                Update::Snapshot(threads) => {
                    let next = threads
                        .iter()
                        .filter(|t| self.visible(t))
                        .map(|t| (t.id.clone(), t.clone()))
                        .collect();
                    changed |= self.threads != next || !self.synchronized;
                    self.threads = next;
                    self.synchronized = true;
                }
                Update::Thread(thread, active) => {
                    let thread = thread.as_ref();
                    if *active && self.visible(thread) {
                        if self.threads.get(&thread.id) != Some(thread) {
                            self.threads.insert(thread.id.clone(), thread.clone());
                            changed = true;
                        }
                    } else {
                        changed |= self.threads.remove(&thread.id).is_some();
                    }
                }
                Update::RemoveThread(id) => changed |= self.threads.remove(id).is_some(),
                Update::RemoveProject(id) => {
                    let before = self.threads.len();
                    self.threads.retain(|_, t| &t.project_id != id);
                    changed |= self.threads.len() != before;
                }
                // Snapshot application already makes the directory usable.
                // The wire marker is exposed for completion-sensitive clients
                // without changing existing UI readiness or causing a redraw.
                Update::Synchronized
                | Update::Unchanged
                | Update::Projects(_)
                | Update::Project(_)
                | Update::RepositoryIdentities(_) => {}
            }
        }
        changed
    }
}

fn invalid() -> StreamError {
    StreamError::Protocol("invalid thread directory")
}
fn id(value: &Value, name: &str) -> StreamResult<String> {
    value[name]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(invalid)
}
fn sequence(value: &Value) -> StreamResult<u64> {
    value
        .as_u64()
        .filter(|s| *s <= 9_007_199_254_740_991)
        .ok_or_else(invalid)
}
fn thread(value: &Value) -> StreamResult<Thread> {
    let row: Thread = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
    if row.id.trim().is_empty() || row.project_id.trim().is_empty() || row.status.trim().is_empty()
    {
        return Err(invalid());
    }
    Ok(row)
}
fn project(value: &Value) -> StreamResult<crate::Project> {
    let row: crate::Project = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
    if row.id.trim().is_empty() || row.workspace_root.trim().is_empty() {
        return Err(invalid());
    }
    Ok(row)
}

fn projects(value: &Value) -> StreamResult<Vec<crate::Project>> {
    let mut seen = BTreeSet::new();
    value
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|value| {
            let row = project(value)?;
            if !seen.insert(row.id.clone()) {
                return Err(invalid());
            }
            Ok(row)
        })
        .collect()
}

fn decode(value: &Value, mut cursor: Option<u64>) -> StreamResult<(Vec<Update>, Option<u64>)> {
    let values = value["values"]
        .as_array()
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)?;
    let mut updates = Vec::with_capacity(values.len());
    for value in values {
        if value["kind"] == "snapshot" {
            let snapshot = &value["snapshot"];
            let next = sequence(&snapshot["snapshotSequence"])?;
            if let Some(roots) = value.get("resolvedRepositoryIdentityRoots") {
                // T3's shellReducer treats this as repository-identity enrichment:
                // it changes neither thread structure nor the replay sequence.
                // Its empty threads array is not an authoritative replacement.
                if cursor.is_none()
                    || !roots
                        .as_array()
                        .is_some_and(|roots| roots.iter().all(Value::is_string))
                {
                    return Err(invalid());
                }
                if let Some(rows) = snapshot.get("projects") {
                    updates.push(Update::RepositoryIdentities(projects(rows)?));
                }
                continue;
            }
            let rows = snapshot["threads"].as_array().ok_or_else(invalid)?;
            let mut seen = BTreeSet::new();
            let mut threads = Vec::with_capacity(rows.len());
            for row in rows {
                let row = thread(row)?;
                if !seen.insert(row.id.clone()) {
                    return Err(invalid());
                }
                threads.push(row);
            }
            updates.push(Update::Snapshot(threads));
            if let Some(rows) = snapshot.get("projects") {
                updates.push(Update::Projects(projects(rows)?));
            }
            cursor = Some(next);
            continue;
        }
        if cursor.is_none() {
            return Err(invalid());
        }
        if value["kind"] == "synchronized" {
            updates.push(Update::Synchronized);
            continue;
        }
        let next = sequence(&value["sequence"])?;
        if cursor.is_some_and(|old| next <= old) {
            continue;
        }
        let update = match value["kind"].as_str() {
            Some("thread.updated") => {
                let active = match value["location"].as_str() {
                    Some("active") => true,
                    Some("archive") => false,
                    _ => return Err(invalid()),
                };
                Update::Thread(Box::new(thread(&value["thread"])?), active)
            }
            Some("thread.removed") => Update::RemoveThread(id(value, "threadId")?),
            Some("project.removed") => Update::RemoveProject(id(value, "projectId")?),
            Some("project.updated") => Update::Project(Box::new(project(&value["project"])?)),
            _ => return Err(invalid()),
        };
        updates.push(update);
        cursor = Some(next);
    }
    Ok((updates, cursor))
}

pub struct Subscription {
    inner: ThreadSubscription,
    sequence: Option<u64>,
}
impl NativeClient {
    pub fn subscribe_shell(&self) -> StreamResult<Subscription> {
        if !self.access.allowed() {
            return Err(StreamError::Closed);
        }
        self.token.validate(&self.environment, crate::unix_now())?;
        let (socket, cancel, phases) = self.open_socket()?;
        let mut inner = ThreadSubscription {
            access: self.access.clone(),
            socket,
            cancel,
            phases,
            origin: self.environment.origin(),
            thread_id: String::new(),
            cursor: None,
            closed: false,
        };
        inner.send(json!({"_tag":"Request","id":"1","tag":"orchestration.subscribeShell","payload":{"requestCompletionMarker":true},"headers":[]}))?;
        Ok(Subscription {
            inner,
            sequence: None,
        })
    }
}
impl Subscription {
    pub fn cancellation(&self) -> StreamResult<CancelSubscription> {
        self.inner.cancellation()
    }
    /// Validate the whole chunk, apply it atomically, then acknowledge it.
    pub fn receive(
        &mut self,
        apply: impl FnOnce(&[Update]) -> StreamResult<()>,
    ) -> StreamResult<()> {
        let result = (|| {
            if self.inner.closed || !self.inner.access.allowed() {
                return Err(StreamError::Closed);
            }
            let value = self.inner.read_chunk()?;
            let (updates, next) = decode(&value, self.sequence)?;
            apply(&updates)?;
            self.sequence = next;
            self.inner.send(json!({"_tag":"Ack","requestId":"1"}))
        })();
        if result.is_err() {
            self.inner.closed = true;
            let _ = self.inner.cancel.shutdown(Shutdown::Both);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(id: &str, project: &str) -> Value {
        json!({"id":id,"projectId":project,"title":"Fixture","status":"idle"})
    }
    #[test]
    fn scoped_directory_tracks_live_changes_and_snapshot_replacement() {
        let mut directory = Directory::new(["bound".into()]);
        let (updates, sequence) = decode(&json!({"values":[{"kind":"snapshot","snapshot":{"snapshotSequence":20,"threads":[row("manager","bound"),row("foreign","other")]}}]}), None).unwrap();
        assert!(directory.apply(&updates));
        assert_eq!(
            directory.threads.keys().collect::<Vec<_>>(),
            [&"manager".to_owned()]
        );
        let mut running = row("manager", "bound");
        running["status"] = "running".into();
        running["activeRunId"] = "run-a".into();
        let (updates, _) = decode(&json!({"values":[{"kind":"thread.updated","location":"active","sequence":23,"thread":running}]}),sequence).unwrap();
        assert!(directory.apply(&updates));
        assert_eq!(
            directory.threads["manager"].active_run_id.as_deref(),
            Some("run-a")
        );
        assert!(
            !directory.apply(&updates),
            "unchanged metadata does not redraw"
        );
        let (updates, _) = decode(&json!({"values":[{"kind":"snapshot","snapshot":{"snapshotSequence":1,"threads":[row("replacement","bound")]}}]}),Some(23)).unwrap();
        assert!(directory.apply(&updates));
        assert!(!directory.threads.contains_key("manager"));
        assert!(directory.threads.contains_key("replacement"));
    }
    #[test]
    fn completion_marker_is_exposed_only_when_received_without_mutating_directory() {
        let snapshot = json!({"kind":"snapshot","snapshot":{"snapshotSequence":20,"threads":[row("manager","bound")]}});
        let (snapshot_only, cursor) = decode(&json!({"values":[snapshot.clone()]}), None).unwrap();
        assert!(
            matches!(&snapshot_only[..], [Update::Snapshot(_)]),
            "a snapshot must not fabricate a server completion marker"
        );
        let mut directory = Directory::new(["bound".into()]);
        assert!(directory.apply(&snapshot_only));
        assert!(
            directory.synchronized,
            "snapshot readiness remains unchanged"
        );
        let before = directory.threads.clone();

        let (marker, marker_cursor) =
            decode(&json!({"values":[{"kind":"synchronized"}]}), cursor).unwrap();
        assert!(
            matches!(&marker[..], [Update::Synchronized]),
            "positive control: the real server marker reaches the consumer"
        );
        assert_eq!(
            marker_cursor, cursor,
            "completion is not a structural event"
        );
        assert!(
            !directory.apply(&marker),
            "completion does not trigger a data redraw"
        );
        assert_eq!(directory.threads, before);
        assert!(directory.synchronized);

        let (together, _) =
            decode(&json!({"values":[snapshot,{"kind":"synchronized"}]}), None).unwrap();
        assert!(matches!(
            &together[..],
            [Update::Snapshot(_), Update::Synchronized]
        ));
        assert!(
            decode(&json!({"values":[{"kind":"synchronized"}]}), None).is_err(),
            "a completion marker cannot stand in for the initial snapshot"
        );
    }

    #[test]
    fn project_stream_cannot_revive_stale_status_or_rename() {
        use crate::projects::catalog::Catalog;
        let project = |id: &str, title: &str| {
            json!({
                "id": id, "title": title, "workspaceRoot": "/fixture",
            })
        };
        let mut thread = row("worker", "first");
        thread["status"] = json!("failed");
        let batch = json!({"values":[
            {"kind":"snapshot","snapshot":{"snapshotSequence":12,
              "projects":[project("first", "Before"), project("other", "Same folder")],
              "threads":[thread.clone()]}},
            {"kind":"project.updated","sequence":13,"project":project("first", "Renamed")},
            {"kind":"thread.removed","sequence":14,"threadId":"worker"},
            {"kind":"thread.updated","sequence":13,"location":"active","thread":thread.clone()},
            {"kind":"project.updated","sequence":12,"project":project("first", "Before")}
        ]});
        let (updates, cursor) = decode(&batch, None).unwrap();
        let mut catalog = Catalog::default();
        assert!(catalog.apply(updates));
        assert_eq!(catalog.projects["first"].title, "Renamed");
        assert!(catalog.activity().is_empty());
        let batch = json!({"values":[
            {"kind":"thread.updated","sequence":15,"location":"active","thread":thread}
        ]});
        let (updates, cursor) = decode(&batch, cursor).unwrap();
        assert!(catalog.apply(updates));
        assert_eq!(catalog.activity()["first"].failed, 1);
        assert_eq!(catalog.activity()["first"].count(), 1);
        assert!(!catalog.activity().contains_key("other"));
        let batch = json!({"values":[
            {"kind":"project.removed","sequence":16,"projectId":"first"}
        ]});
        let (updates, _) = decode(&batch, cursor).unwrap();
        assert!(catalog.apply(updates));
        assert!(catalog.activity().is_empty());
        assert_eq!(
            catalog.projects.keys().collect::<Vec<_>>(),
            [&"other".to_owned()]
        );
    }

    #[test]
    fn malformed_chunk_does_not_publish_a_partial_directory() {
        let mut directory = Directory::new(["bound".into()]);
        let chunk = json!({"values":[{"kind":"snapshot","snapshot":{"snapshotSequence":4,"threads":[row("valid","bound"),{"id":"invalid"}]}}]});
        assert!(decode(&chunk, None).is_err());
        assert!(!directory.synchronized && directory.threads.is_empty());
        let (updates, _) = decode(&json!({"values":[{"kind":"snapshot","snapshot":{"snapshotSequence":4,"threads":[row("valid","bound")]}}]}),None).unwrap();
        assert!(
            directory.apply(&updates),
            "positive control: the valid snapshot publishes"
        );
        let (updates, _) = decode(&json!({"values":[{"kind":"thread.updated","sequence":5,"location":"archive","thread":row("valid","bound")}]}),Some(4)).unwrap();
        assert!(directory.apply(&updates));
        assert!(
            directory.threads.is_empty(),
            "archived threads do not remain actionable"
        );
    }

    #[test]
    fn repository_enrichment_keeps_threads_and_does_not_advance_the_structural_cursor() {
        let mut directory = Directory::new(["bound".into()]);
        let mut running = row("manager", "bound");
        running["status"] = json!("running");
        let batch = json!({"values":[
            {"kind":"snapshot","snapshot":{"snapshotSequence":20,"threads":[row("manager","bound")]}},
            {"kind":"snapshot","resolvedRepositoryIdentityRoots":["/repo"],"snapshot":{"snapshotSequence":900,"threads":[],"projects":[]}},
            {"kind":"thread.updated","location":"active","sequence":21,"thread":running}
        ]});
        let (updates, cursor) = decode(&batch, None).unwrap();
        directory.apply(&updates);
        assert_eq!(cursor, Some(21));
        assert_eq!(directory.threads.len(), 1);
        assert_eq!(directory.threads["manager"].status, "running");
        let invalid = json!({"values":[{"kind":"snapshot","resolvedRepositoryIdentityRoots":false,"snapshot":{"snapshotSequence":22,"threads":[]}}]});
        assert!(decode(&invalid, cursor).is_err());
        // An authoritative empty snapshot must still clear the directory.
        let empty =
            json!({"values":[{"kind":"snapshot","snapshot":{"snapshotSequence":1,"threads":[]}}]});
        directory.apply(&decode(&empty, cursor).unwrap().0);
        assert!(directory.threads.is_empty());
    }
}
