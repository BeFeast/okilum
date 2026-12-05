use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Environment, ManagerGateway, OutgoingMessage, SendReceipt};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MessageRecord {
    pub created_at_millis: u64,
    pub message: OutgoingMessage,
    pub receipt: Option<SendReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_position: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct MessageJournal {
    directory: PathBuf,
    thread_id: String,
}

impl MessageJournal {
    pub fn linked(
        state: &Path,
        origin: &str,
        environment_id: &str,
        project_id: &str,
        thread_id: &str,
    ) -> Self {
        let identity =
            serde_json::to_vec(&(origin, environment_id, project_id, thread_id)).unwrap();
        Self {
            directory: state
                .join("t3-linked-messages")
                .join(format!("{:x}", Sha256::digest(identity))),
            thread_id: thread_id.into(),
        }
    }

    fn linked_lock(&self) -> Result<std::fs::File> {
        std::fs::create_dir_all(&self.directory)?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .read(true)
            .open(self.directory.join(".lock"))?;
        file.lock()?;
        Ok(file)
    }

    /// `state` must be the application's durable state directory, outside
    /// the rebuildable index. The server origin and manager bind each intent.
    pub fn new(state: &Path, environment: &Environment, thread_id: &str) -> Self {
        let identity = serde_json::to_vec(&(environment.origin(), thread_id)).unwrap();
        let hash = format!("{:x}", Sha256::digest(identity));
        Self {
            directory: state.join("t3-messages").join(hash),
            thread_id: thread_id.into(),
        }
    }

    pub fn records(&self) -> Result<Vec<MessageRecord>> {
        let entries = match std::fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error).context("cannot read retained manager messages"),
        };
        let mut records = Vec::new();
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let record: MessageRecord = serde_json::from_slice(&std::fs::read(&path)?)
                .context("a retained manager message cannot be read; nothing was resent")?;
            self.validate(&record)?;
            records.push(record);
        }
        records.sort_by(|a, b| {
            (a.created_at_millis, &a.message.client_request_id)
                .cmp(&(b.created_at_millis, &b.message.client_request_id))
        });
        Ok(records)
    }

    /// Retain a unique identity before any network operation. A failed save
    /// never dispatches a request. Retrying reads this record, never mints an id.
    pub fn prepare(&self, text: &str) -> Result<MessageRecord> {
        self.prepare_message(OutgoingMessage::queue(&self.thread_id, text))
    }

    /// Retain the same preallocated identity whose local typed annotation has
    /// already been committed. Never mint another ID or replace a collision.
    pub fn prepare_message(&self, message: OutgoingMessage) -> Result<MessageRecord> {
        self.prepare_scoped(message, None, None)
    }

    fn prepare_scoped(
        &self,
        message: OutgoingMessage,
        linked_scope: Option<String>,
        after_position: Option<i64>,
    ) -> Result<MessageRecord> {
        ensure!(!message.text.trim().is_empty(), "the message is empty");
        ensure!(
            !message.thread_id.trim().is_empty(),
            "the manager thread is empty"
        );
        let record = MessageRecord {
            created_at_millis: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis()
                .try_into()?,
            message,
            receipt: None,
            linked_scope,
            after_position,
        };
        self.validate(&record)?;
        // Refuse to mask damaged retained operations with a new message.
        self.records()?;
        std::fs::create_dir_all(&self.directory)?;
        let path = self.path(&record)?;
        let payload = serde_json::to_vec(&record)?;
        publish(&path, |file| file.write_all(&payload))?;
        Ok(record)
    }

    /// Send, or retry after an ambiguous network failure. An acknowledged
    /// message is returned locally without dispatching it a second time.
    pub fn send(
        &self,
        gateway: &dyn ManagerGateway,
        record: &MessageRecord,
    ) -> Result<MessageRecord> {
        ensure!(
            record.linked_scope.is_none(),
            "linked message requires its explicit route"
        );
        let disk = self.retained(record)?;
        self.send_with(disk, |message| gateway.send_message(message))
    }

    pub fn send_linked(
        &self,
        gateway: &dyn ManagerGateway,
        environment_id: &str,
        project_id: &str,
        text: &str,
        retry: Option<&MessageRecord>,
    ) -> Result<MessageRecord> {
        let _lock = self.linked_lock()?;
        let retry = retry.map(|record| self.retained(record)).transpose()?;
        if let Some(record) = retry.as_ref().filter(|record| record.receipt.is_some()) {
            return Ok(record.clone());
        }
        let retained_scope = match &retry {
            Some(record) => Some(
                record
                    .linked_scope
                    .as_deref()
                    .context("Missing linked operation scope")?,
            ),
            None => {
                ensure!(
                    self.records()?
                        .iter()
                        .all(|record| record.receipt.is_some()),
                    "Resolve the pending send before sending another message."
                );
                None
            }
        };
        // Every read that can stop dispatch runs before publishing a new
        // pending record. A failed preflight leaves only the user's draft.
        let route = gateway.prepare_linked_message(
            environment_id,
            project_id,
            &self.thread_id,
            retained_scope,
        )?;
        let record = match retry {
            Some(record) => record,
            None => self.prepare_scoped(
                OutgoingMessage::queue(&self.thread_id, text),
                Some(route.scope),
                Some(route.after_position),
            )?,
        };
        self.send_with(record, route.dispatch)
    }

    /// Resolve a pending operation locally. A stale window may neither
    /// discard a different intent nor resend the one just removed.
    pub fn clear_linked(&self, record: &MessageRecord) -> Result<()> {
        let _lock = self.linked_lock()?;
        let disk = self.retained(record)?;
        ensure!(
            disk.linked_scope.is_some(),
            "Missing linked operation scope"
        );
        if disk.receipt.is_none() {
            std::fs::remove_file(self.path(&disk)?)?;
            sync_directory(&self.directory)?;
        }
        Ok(())
    }

    fn retained(&self, record: &MessageRecord) -> Result<MessageRecord> {
        let disk: MessageRecord = serde_json::from_slice(&std::fs::read(self.path(record)?)?)?;
        self.validate(&disk)?;
        ensure!(
            disk.message == record.message
                && disk.linked_scope == record.linked_scope
                && disk.created_at_millis == record.created_at_millis
                && disk.after_position == record.after_position,
            "the retained message identity changed; nothing was sent"
        );
        Ok(disk)
    }

    fn send_with(
        &self,
        disk: MessageRecord,
        dispatch: impl FnOnce(&OutgoingMessage) -> crate::gateway::GatewayResult<SendReceipt>,
    ) -> Result<MessageRecord> {
        if disk.receipt.is_some() {
            return Ok(disk);
        }
        let receipt = dispatch(&disk.message)?;
        ensure!(
            receipt.thread_id == self.thread_id,
            "T3 acknowledged another manager's message"
        );
        let acknowledged = MessageRecord {
            created_at_millis: disk.created_at_millis,
            message: disk.message,
            receipt: Some(receipt),
            linked_scope: disk.linked_scope,
            after_position: disk.after_position,
        };
        let temporary = self
            .directory
            .join(format!(".{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            file.write_all(&serde_json::to_vec(&acknowledged)?)?;
            file.sync_all()?;
            std::fs::rename(&temporary, self.path(&acknowledged)?)?;
            sync_directory(&self.directory)
        })();
        let _ = std::fs::remove_file(temporary);
        result?;
        Ok(acknowledged)
    }

    fn validate(&self, record: &MessageRecord) -> Result<()> {
        ensure!(
            record.message.thread_id == self.thread_id,
            "retained message belongs to another manager"
        );
        let key = &record.message.client_request_id;
        ensure!(
            key.starts_with("okilum-") && uuid::Uuid::parse_str(&key[7..]).is_ok(),
            "invalid retained message id"
        );
        Ok(())
    }

    fn path(&self, record: &MessageRecord) -> Result<PathBuf> {
        self.validate(record)?;
        Ok(self
            .directory
            .join(format!("{}.json", record.message.client_request_id)))
    }
}

/// No final record exists until the complete, synced intent is published.
/// Interrupted temporary writes cannot poison a subsequent journal read.
pub(crate) fn publish(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<()> {
    let directory = path.parent().context("message directory is missing")?;
    let temporary = directory.join(format!(".message-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        write(&mut file)?;
        file.sync_all()?;
        // Atomic create without replacing an existing operation identity.
        std::fs::hard_link(&temporary, path)?;
        sync_directory(directory)
    })();
    let _ = std::fs::remove_file(temporary);
    result
}

pub(crate) fn sync_directory(directory: &Path) -> Result<()> {
    #[cfg(unix)]
    std::fs::File::open(directory)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn journal() -> (PathBuf, MessageJournal) {
        let state = std::env::temp_dir().join(format!("okilum-journal-{}", uuid::Uuid::new_v4()));
        let environment = Environment::new("fixture", "https://journal.invalid").unwrap();
        let journal = MessageJournal::new(&state, &environment, "mcp:fixture-manager");
        (state, journal)
    }

    #[test]
    fn typed_1478_preallocated_message_retains_exact_identity_and_never_replaces_a_collision() {
        let (state, journal) = journal();
        let message = OutgoingMessage::queue("mcp:fixture-manager", "FR:  original\r\n🧠 ");
        let record = journal.prepare_message(message.clone()).unwrap();
        assert_eq!(record.message, message);
        let path = journal.path(&record).unwrap();
        let original = std::fs::read(&path).unwrap();
        // Even an identical prepare is create-only: retry uses the retained
        // record rather than publishing a second intent with a new timestamp.
        assert!(journal.prepare_message(message.clone()).is_err());
        let mut changed = message.clone();
        changed.text.push_str("different");
        assert!(journal.prepare_message(changed).is_err());
        let mut foreign = message;
        foreign.thread_id = "mcp:another-manager".into();
        assert!(journal.prepare_message(foreign).is_err());
        assert_eq!(std::fs::read(path).unwrap(), original);
        assert_eq!(journal.records().unwrap(), vec![record]);
        assert_eq!(std::fs::read_dir(&journal.directory).unwrap().count(), 1);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn typed_1478_invalid_preallocated_identity_or_text_never_creates_a_directory() {
        let (state, journal) = journal();
        for id in ["", "okilum-not-a-uuid", "../escape", "okilum-../../escape"] {
            let mut message = OutgoingMessage::queue("mcp:fixture-manager", "body");
            message.client_request_id = id.into();
            assert!(journal.prepare_message(message).is_err(), "{id:?}");
            assert!(!state.exists());
        }
        for (thread, text) in [
            ("another-manager", "body"),
            ("", "body"),
            ("mcp:fixture-manager", " \n\t"),
        ] {
            assert!(journal
                .prepare_message(OutgoingMessage::queue(thread, text))
                .is_err());
            assert!(!state.exists());
        }
        // Positive control: the legacy entry point still mints one identity
        // and publishes the same lossless text through the shared path.
        let record = journal.prepare("  legacy\r\nbody  ").unwrap();
        assert_eq!(record.message.text, "  legacy\r\nbody  ");
        assert_eq!(journal.records().unwrap(), vec![record]);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn a_partial_write_never_publishes_a_broken_intent() {
        let directory =
            std::env::temp_dir().join(format!("okilum-journal-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let final_path = directory.join("operation.json");
        assert!(publish(&final_path, |file| {
            file.write_all(b"{partial")?;
            Err(std::io::Error::other("simulated disk full"))
        })
        .is_err());
        assert!(!final_path.exists());
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);
        publish(&final_path, |file| file.write_all(b"{}\n")).unwrap();
        assert_eq!(std::fs::read(&final_path).unwrap(), b"{}\n");
        assert!(publish(&final_path, |file| file.write_all(b"replacement")).is_err());
        assert_eq!(std::fs::read(&final_path).unwrap(), b"{}\n");
        std::fs::remove_dir_all(directory).unwrap();
    }
}
