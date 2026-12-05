use super::*;
use crate::Environment;
use anyhow::{ensure, Result};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub command: Command,
    #[serde(deserialize_with = "required_sequence")]
    pub sequence: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_answer: Option<TopicAnswer>,
    /// Topic answers only: persisted before the first RPC. From then on T3 may
    /// hold a receipt for this command ID even without an acknowledgement, so
    /// the payload is immutable and only a retry of it can settle the outcome.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dispatch_started: bool,
    /// Topic answers only: T3 confirmed a rejected receipt for this command.
    /// Older records used `rejected` for any failed exit. Ignore that field
    /// so an unsettled answer can be retried with its original command ID.
    #[serde(
        default,
        rename = "rejected_receipt",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub rejected: bool,
    /// A discarded answer whose dispatch had started. Kept as a tombstone so no
    /// other text is ever retained under the command ID T3 may have recorded.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub discarded: bool,
}

/// Local correlation data. Only the command is serialized onto the T3 wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicAnswer {
    pub item_id: String,
    pub item_revision: u64,
    pub environment_id: String,
    pub text: String,
}

impl Record {
    pub fn operation_id(&self) -> &str {
        self.command
            .command_id
            .strip_prefix("okilum-")
            .unwrap_or(&self.command.command_id)
    }
}
/// The operation ID of an inline answer to one control-plane item revision.
/// It depends only on vault-shared data (the item's project, topic, ULID and
/// revision), never on the device, its vault path or the answer text, so two
/// devices that answer the same revision send the same T3 command ID and T3's
/// command receipts accept it once.
pub fn topic_operation_id(project: &str, topic: &str, item_id: &str, revision: u64) -> String {
    let mut hash = Sha256::new();
    for part in [
        "okilum/control-plane-answer/v1",
        project,
        topic,
        item_id,
        &revision.to_string(),
    ] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&hash.finalize()[..16]);
    // RFC 9562 version 8 (custom), so the ID still parses as a UUID.
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).to_string()
}
fn required_sequence<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<u64>, D::Error> {
    Option::<u64>::deserialize(deserializer)
}

fn semantic_target(intent: &Intent) -> Option<(&'static str, &str)> {
    match intent {
        Intent::Interrupt { run_id } => Some(("run", run_id)),
        Intent::Respond { request_id, .. } | Intent::Dismiss { request_id } => {
            Some(("request", request_id))
        }
        Intent::Message { .. } => None,
    }
}
#[derive(Clone)]
pub struct Journal {
    directory: PathBuf,
    thread: Option<String>,
}
impl Journal {
    /// Durable operational state, deliberately outside the disposable index and
    /// separate from the pre-native MCP journal. No migration or cross-protocol retry.
    pub fn new(state: &Path, environment: &Environment, thread: &str) -> Self {
        let key = serde_json::to_vec(&(environment.origin(), thread)).unwrap();
        Self {
            directory: state
                .join("t3-native-commands")
                .join(format!("{:x}", Sha256::digest(key))),
            thread: Some(thread.into()),
        }
    }

    /// Dashboard topic answers use the native command journal's durability and
    /// acknowledgement rules, with a vault/origin scope so the outbox can be
    /// recovered before opening any individual thread.
    pub fn topic_answers(state: &Path, environment: &Environment, vault: &Path) -> Self {
        let key = serde_json::to_vec(&(environment.origin(), vault)).unwrap();
        Self {
            directory: state
                .join("t3-native-commands")
                .join("topic-answers")
                .join(format!("{:x}", Sha256::digest(key))),
            thread: None,
        }
    }

    fn path(&self, command: &Command) -> Result<PathBuf> {
        command.wire()?;
        ensure!(
            self.thread
                .as_ref()
                .is_none_or(|thread| command.thread_id == *thread),
            "retained command belongs to another manager"
        );
        Ok(self.directory.join(format!("{}.json", command.command_id)))
    }
    fn lock(&self) -> Result<File> {
        std::fs::create_dir_all(&self.directory)?;
        // All operations share this stable inode, never an atomically replaced
        // JSON record. Keep the file after releasing the advisory lock.
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.directory.join(".lock"))?;
        lock.lock()?;
        Ok(lock)
    }
    pub fn records(&self) -> Result<Vec<Record>> {
        let _lock = self.lock()?;
        self.records_unlocked()
    }
    fn records_unlocked(&self) -> Result<Vec<Record>> {
        let entries = match std::fs::read_dir(&self.directory) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut result = Vec::new();
        for e in entries {
            let path = e?.path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let record: Record = serde_json::from_slice(&std::fs::read(&path)?).map_err(|_| {
                anyhow::anyhow!("Cannot read retained T3 command; nothing was resent")
            })?;
            ensure!(
                self.path(&record.command)? == path,
                "retained command identity changed"
            );
            ensure!(
                record.topic_answer.is_some() == self.thread.is_none(),
                "retained command is in the wrong journal"
            );
            ensure!(
                record
                    .sequence
                    .is_none_or(|sequence| sequence <= 9_007_199_254_740_991),
                "retained command acknowledgement is invalid; nothing was resent"
            );
            ensure!(
                (!record.dispatch_started || record.topic_answer.is_some())
                    && (!record.rejected || (record.dispatch_started && record.sequence.is_none()))
                    && (!record.discarded
                        || (record.dispatch_started && record.sequence.is_none())),
                "retained command state is invalid; nothing was resent"
            );
            result.push(record);
        }
        result.sort_by(|a, b| a.command.command_id.cmp(&b.command.command_id));
        Ok(result)
    }
    /// Singleton run/request actions reuse their immutable retained identity.
    /// Messages require explicit retry while a previous message is uncertain;
    /// identical text after acknowledgement is still a distinct user message.
    pub fn prepare(&self, intent: Intent) -> Result<Record> {
        let thread = self
            .thread
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("topic answer requires item metadata"))?;
        ensure!(
            intent.validate(),
            "invalid command intent; nothing was retained"
        );
        let _lock = self.lock()?;
        let records = self.records_unlocked()?;
        if let Some(target) = semantic_target(&intent) {
            let matching: Vec<_> = records
                .iter()
                .filter(|record| semantic_target(&record.command.intent) == Some(target))
                .collect();
            ensure!(
                matching.len() <= 1,
                "multiple retained actions target the same run or request; nothing was prepared"
            );
            if let Some(existing) = matching.first() {
                ensure!(existing.command.intent == intent,
                    "another retained action already targets this request; retry it or refresh before responding");
                return Ok((**existing).clone());
            }
        } else {
            ensure!(
                !records.iter().any(|record| record.sequence.is_none()
                    && matches!(record.command.intent, Intent::Message { .. })),
                "a retained message is unconfirmed; retry that message before preparing another"
            );
        }
        let record = Record {
            command: Command::new(thread, intent),
            sequence: None,
            topic_answer: None,
            dispatch_started: false,
            rejected: false,
            discarded: false,
        };
        let path = self.path(&record.command)?;
        self.publish(&path, &record, false)?;
        Ok(record)
    }

    /// Retains one answer for one item revision under `operation_id`, which
    /// callers derive with [`topic_operation_id`] so every device produces the
    /// same command for the same revision. A different text for an already
    /// retained revision, or a revision while an older one is still unsent,
    /// fails closed: nothing new is retained.
    pub fn prepare_topic_answer(
        &self,
        thread: &str,
        operation_id: &str,
        answer: TopicAnswer,
        build_intent: impl FnOnce(&str) -> Intent,
    ) -> Result<Record> {
        ensure!(self.thread.is_none(), "expected a topic answer journal");
        ensure!(
            !operation_id.is_empty(),
            "topic answer needs an operation ID"
        );
        let _lock = self.lock()?;
        let records = self.records_unlocked()?;
        for existing in records {
            let Some(previous) = existing.topic_answer.as_ref() else {
                continue;
            };
            if previous.item_id != answer.item_id {
                continue;
            }
            if existing.operation_id() == operation_id {
                // A discarded answer whose dispatch had started reserves the
                // command ID: T3 may hold its receipt, and would report that
                // earlier answer for any new text sent under the same ID.
                ensure!(
                    !existing.discarded,
                    "an answer to this item revision may already have reached T3; answer it in T3"
                );
                ensure!(
                    *previous == answer,
                    "a different answer is already retained for this item revision; nothing was sent"
                );
                return Ok(existing);
            }
            // Keyed by item, not revision: an answer T3 may already hold
            // blocks every later revision until it is settled, so a new
            // revision never gets a second answer under a new command ID.
            ensure!(
                existing.sequence.is_some()
                    || existing.discarded
                    || !existing.dispatch_started
                    || existing.rejected,
                "an earlier answer to this item may already be in T3; resend it or answer in T3"
            );
            ensure!(
                existing.sequence.is_some() || existing.discarded,
                "an unsent answer for an earlier revision of this item is retained; discard it first"
            );
        }
        let record = Record {
            command: Command {
                command_id: format!("okilum-{operation_id}"),
                thread_id: thread.into(),
                intent: build_intent(operation_id),
            },
            sequence: None,
            topic_answer: Some(answer),
            dispatch_started: false,
            rejected: false,
            discarded: false,
        };
        ensure!(
            record.command.intent.validate(),
            "invalid command intent; nothing was retained"
        );
        self.publish(&self.path(&record.command)?, &record, false)?;
        Ok(record)
    }

    /// Drops an unacknowledged topic answer so it is never dispatched. The
    /// record on disk must still be the one shown; acknowledged ones stay.
    /// An answer whose dispatch never started is removed. Once dispatch has
    /// started, T3 may hold a receipt for its command ID: such an answer can
    /// be discarded only after T3 explicitly refused it (`rejected`, read from
    /// disk under the lock, never from the caller), and then stays as a
    /// tombstone: it is never sent again, and no other text can be retained
    /// for that item revision. Returns the tombstone, if kept.
    pub fn discard_topic_answer(&self, record: &Record) -> Result<Option<Record>> {
        ensure!(self.thread.is_none(), "expected a topic answer journal");
        let _lock = self.lock()?;
        let path = self.path(&record.command)?;
        let Some(mut disk) = self
            .records_unlocked()?
            .into_iter()
            .find(|disk| disk.command.command_id == record.command.command_id)
        else {
            return Ok(None);
        };
        ensure!(
            disk.command == record.command
                && disk.topic_answer == record.topic_answer
                && disk.sequence.is_none(),
            "retained answer changed or was acknowledged; it was kept"
        );
        if disk.discarded {
            return Ok(Some(disk));
        }
        ensure!(
            !disk.dispatch_started || disk.rejected,
            "T3 may already have this answer; it was kept. Resend it or answer in T3"
        );
        if disk.dispatch_started {
            disk.discarded = true;
            self.publish(&path, &disk, true)?;
            return Ok(Some(disk));
        }
        std::fs::remove_file(&path)?;
        #[cfg(unix)]
        std::fs::File::open(&self.directory)?.sync_all()?;
        Ok(None)
    }
    /// Explicit retry only. The original complete command is read back from disk
    /// before every call. Acknowledged operations never hit the network again.
    /// Validate the whole journal: an unreadable entry could conceal another
    /// operation for this target, so even an unrelated-looking file blocks send.
    pub fn send(
        &self,
        record: &Record,
        dispatch: impl FnOnce(&Command) -> crate::stream::StreamResult<u64>,
    ) -> Result<Record> {
        self.send_guarded(record, |_| Ok::<(), std::convert::Infallible>(()), dispatch)?
            .map_err(|never| match never {})
    }

    /// [`Self::send`] with a `guard` that runs under the journal lock, after
    /// the disk record is re-read and immediately before the dispatch-started
    /// marker is written. A guard that stops returns `Ok(Err(stop))` and
    /// writes nothing, so an aborted send never looks as if it reached T3.
    /// An acknowledged record returns without calling the guard.
    pub fn send_guarded<E>(
        &self,
        record: &Record,
        guard: impl FnOnce(&Record) -> std::result::Result<(), E>,
        dispatch: impl FnOnce(&Command) -> crate::stream::StreamResult<u64>,
    ) -> Result<std::result::Result<Record, E>> {
        let _lock = self.lock()?;
        let path = self.path(&record.command)?;
        let mut disk = self
            .records_unlocked()?
            .into_iter()
            .find(|disk| disk.command.command_id == record.command.command_id)
            .ok_or_else(|| anyhow::anyhow!("retained command is missing; nothing was sent"))?;
        ensure!(
            disk.command == record.command && disk.topic_answer == record.topic_answer,
            "retained command changed; nothing was sent"
        );
        if disk.sequence.is_some() {
            return Ok(Ok(disk));
        }
        ensure!(
            !disk.discarded,
            "retained answer was discarded; nothing was sent"
        );
        if let Err(stop) = guard(&disk) {
            return Ok(Err(stop));
        }
        if disk.topic_answer.is_some() && !disk.dispatch_started {
            // Durable before the RPC: if the acknowledgement is lost after T3
            // commits, a restart still knows this payload may be on record.
            disk.dispatch_started = true;
            self.publish(&path, &disk, true)?;
        }
        let sequence = match dispatch(&disk.command) {
            Ok(sequence) => sequence,
            Err(error) => {
                // T3 can return a failed exit after committing the command.
                // Only a rejected receipt proves the answer was not delivered.
                if disk.topic_answer.is_some()
                    && error == crate::stream::StreamError::CommandReceiptRejected
                    && !disk.rejected
                {
                    disk.rejected = true;
                    self.publish(&path, &disk, true)?;
                }
                return Err(error.into());
            }
        };
        ensure!(
            sequence <= 9_007_199_254_740_991,
            "command acknowledgement is invalid; delivery remains unconfirmed"
        );
        disk.sequence = Some(sequence);
        disk.rejected = false;
        self.publish(&path, &disk, true)?;
        Ok(Ok(disk))
    }
    fn publish(&self, path: &Path, record: &Record, replace: bool) -> Result<()> {
        let tmp = self
            .directory
            .join(format!(".{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| {
            let mut f = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&tmp)?;
            f.write_all(&serde_json::to_vec(record)?)?;
            f.sync_all()?;
            if replace {
                std::fs::rename(&tmp, path)?;
            } else {
                std::fs::hard_link(&tmp, path)?;
            }
            #[cfg(unix)]
            std::fs::File::open(&self.directory)?.sync_all()?;
            Ok(())
        })();
        let _ = std::fs::remove_file(tmp);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Barrier,
    };
    #[test]
    fn attachment_only_delivery_retains_the_exact_asset_on_reopen_and_lost_ack() {
        use crate::stream::{AttachmentKind, AttachmentMetadata, ChatAttachment, StreamError};
        let directory = Directory::new();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = Journal::new(directory.path(), &environment, "qa-thread");
        let attachment = ChatAttachment {
            id: "uploaded-asset".into(),
            metadata: AttachmentMetadata {
                kind: AttachmentKind::File,
                name: "report.txt".into(),
                mime_type: "text/plain".into(),
                size_bytes: 7,
            },
            source: None,
        };
        let record = journal
            .prepare(Intent::message_with_attachments(
                "".into(),
                DispatchMode::StartImmediately,
                vec![attachment],
            ))
            .unwrap();
        let original = record.command.wire().unwrap();
        assert_eq!(original["text"], "");
        assert_eq!(original["attachments"][0]["id"], "uploaded-asset");
        assert!(journal.send(&record, |_| Err(StreamError::Closed)).is_err());
        let reopened = Journal::new(directory.path(), &environment, "qa-thread");
        let retained = reopened.records().unwrap().pop().unwrap();
        assert_eq!(retained, record);
        let acknowledged = reopened
            .send(&retained, |command| {
                assert_eq!(command.wire().unwrap(), original);
                Ok(7)
            })
            .unwrap();
        assert_eq!(
            reopened
                .send(&acknowledged, |_| panic!(
                    "acknowledged attachment must not send again"
                ))
                .unwrap()
                .sequence,
            Some(7)
        );
        let legacy: Intent = serde_json::from_value(json!({"type":"message.dispatch","text":"old text-only draft","messageId":"legacy","dispatchMode":{"type":"start_immediately"}})).unwrap();
        assert!(
            Command::new("qa-thread", legacy).wire().unwrap()["attachments"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(journal
            .prepare(Intent::message("".into(), DispatchMode::StartImmediately))
            .is_err());
    }

    #[test]
    fn question_attachment_retry_reopens_the_same_answer_and_issued_reference_without_reupload() {
        use crate::stream::{AttachmentKind, AttachmentMetadata, ChatAttachment, StreamError};
        let directory = Directory::new();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = Journal::new(directory.path(), &environment, "question-thread");
        let intent = Intent::Respond {
            request_id: "question-request".into(),
            decision: None,
            answers: Some(BTreeMap::from([
                ("q1".into(), json!(" exact ")),
                ("q2".into(), json!("")),
            ])),
            attachments_by_question_id: BTreeMap::from([(
                "q2".into(),
                vec![ChatAttachment {
                    id: "issued-q2-image".into(),
                    metadata: AttachmentMetadata {
                        kind: AttachmentKind::Image,
                        name: "evidence.png".into(),
                        mime_type: "image/png".into(),
                        size_bytes: 19,
                    },
                    source: None,
                }],
            )]),
        };
        let retained = journal.prepare(intent.clone()).unwrap();
        let original = retained.command.wire().unwrap();
        assert!(journal
            .send(&retained, |_| Err(StreamError::Closed))
            .is_err());
        let reopened = Journal::new(directory.path(), &environment, "question-thread");
        let disk = reopened.records().unwrap().pop().unwrap();
        assert_eq!(disk, retained);
        assert_eq!(reopened.prepare(intent.clone()).unwrap(), retained);
        let mut replacement = intent;
        let Intent::Respond {
            attachments_by_question_id,
            ..
        } = &mut replacement
        else {
            unreachable!()
        };
        attachments_by_question_id.get_mut("q2").unwrap()[0].id =
            "fresh-upload-is-not-retry".into();
        assert!(reopened.prepare(replacement).is_err());
        let accepted = reopened
            .send(&disk, |command| {
                assert_eq!(command.wire().unwrap(), original);
                assert_eq!(original["type"], "runtime-request.respond");
                assert_eq!(
                    original["attachmentsByQuestionId"]["q2"][0]["id"],
                    "issued-q2-image"
                );
                assert!(original["attachmentsByQuestionId"].get("q1").is_none());
                Ok(91)
            })
            .unwrap();
        assert_eq!(accepted.sequence, Some(91));
        assert_eq!(
            reopened
                .send(&disk, |_| panic!(
                    "acknowledged question response must never dispatch again"
                ))
                .unwrap(),
            accepted
        );
    }

    #[test]
    fn legacy_question_journal_without_an_attachment_map_reopens_and_retries_verbatim() {
        let directory = Directory::new();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = Journal::new(directory.path(), &environment, "legacy-thread");
        let legacy = json!({"type":"runtime-request.respond","requestId":"legacy-request",
            "answers":{"q":" exact legacy answer "}});
        let retained = journal
            .prepare(serde_json::from_value(legacy).unwrap())
            .unwrap();
        assert!(serde_json::to_value(&retained).unwrap()["command"]
            .get("attachmentsByQuestionId")
            .is_none());
        let original = retained.command.wire().unwrap();
        let reopened = Journal::new(directory.path(), &environment, "legacy-thread");
        let disk = reopened.records().unwrap().pop().unwrap();
        assert_eq!(disk, retained);
        reopened
            .send(&disk, |command| {
                assert_eq!(command.wire().unwrap(), original);
                assert!(original.get("attachmentsByQuestionId").is_none());
                Ok(19)
            })
            .unwrap();
    }
    const OP1: &str = "6f1c2a3e-1b2c-8d4e-9f00-112233445566";
    const OP2: &str = "6f1c2a3e-1b2c-8d4e-9f00-112233445577";

    fn topic_answer(revision: u64, text: &str) -> TopicAnswer {
        TopicAnswer {
            item_id: "01JEX4Q8T7MZ1W5C0QF4H2N9RA".into(),
            item_revision: revision,
            environment_id: "fixture".into(),
            text: text.into(),
        }
    }

    fn topic_message(op: &str, text: &str) -> Intent {
        Intent::Message {
            text: text.into(),
            attachments: Vec::new(),
            message_id: format!("okilum-{op}"),
            mode: DispatchMode::QueueAfterActive,
        }
    }

    /// #3591 review: T3 commits answer A, the acknowledgement is lost, and
    /// Okilum restarts. A must stay the only payload under its command ID:
    /// no discard-and-replace, and a retry settles it with A's receipt.
    #[test]
    fn topic_answer_committed_without_acknowledgement_survives_restart_unchanged() {
        use std::{cell::RefCell, collections::BTreeMap};
        let dir = Directory::new();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = || Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
        // T3's command receipts: a known command ID returns its first result.
        let receipts = RefCell::new(BTreeMap::<String, (Value, u64)>::new());
        let commit = |command: &Command| {
            let mut receipts = receipts.borrow_mut();
            let sequence = receipts.len() as u64 + 40;
            receipts
                .entry(command.command_id.clone())
                .or_insert((command.wire().unwrap(), sequence))
                .1
        };
        let a = journal()
            .prepare_topic_answer("manager", OP1, topic_answer(1, "A"), |op| {
                topic_message(op, "A")
            })
            .unwrap();
        assert!(!a.dispatch_started);
        assert!(journal()
            .send(&a, |command| {
                // Durable before the RPC, so a crash here is not "never sent".
                // (`send` holds the journal lock: read the file directly.)
                let path = journal().path(command).unwrap();
                let disk: Record = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                assert!(disk.dispatch_started);
                commit(command);
                Err(crate::stream::StreamError::Closed)
            })
            .is_err());

        // Restart: the retained record says dispatch may have started.
        let retained = journal().records().unwrap().pop().unwrap();
        assert!(retained.dispatch_started && retained.sequence.is_none());
        assert_eq!(retained.command, a.command);
        assert!(journal()
            .prepare_topic_answer("manager", OP1, topic_answer(1, "B"), |op| {
                topic_message(op, "B")
            })
            .is_err());

        // Reconcile: a retry of the same payload returns A's receipt.
        let original = a.command.wire().unwrap();
        let sent = journal()
            .send(&retained, |command| {
                assert_eq!(command.wire().unwrap(), original);
                Ok(commit(command))
            })
            .unwrap();
        assert_eq!(sent.sequence, Some(40));
        assert_eq!(receipts.borrow().len(), 1);
        assert_eq!(receipts.borrow()[&a.command.command_id].0, original);
    }

    /// Discarding an answer whose dispatch had started keeps a tombstone: it
    /// is never sent, and no text (not even the same one) is retained again
    /// for that revision, because T3 may hold the first command's receipt or
    /// its rejection. An answer that never reached dispatch is simply removed.
    #[test]
    fn discarding_a_possibly_delivered_topic_answer_reserves_its_command_id() {
        let dir = Directory::new();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = || Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
        let prepare = |op: &str, revision, text: &str| {
            journal().prepare_topic_answer("manager", op, topic_answer(revision, text), |op| {
                topic_message(op, text)
            })
        };
        let never_sent = prepare(OP1, 1, "A").unwrap();
        assert_eq!(journal().discard_topic_answer(&never_sent).unwrap(), None);
        assert!(journal().records().unwrap().is_empty());

        let a = prepare(OP1, 1, "A").unwrap();
        for failure in [
            crate::stream::StreamError::Closed,
            crate::stream::StreamError::CommandReceiptRejected,
        ] {
            assert!(journal().send(&a, |_| Err(failure.clone())).is_err());
        }
        let tombstone = journal().discard_topic_answer(&a).unwrap().unwrap();
        assert!(tombstone.discarded && tombstone.dispatch_started);
        assert_eq!(journal().records().unwrap(), vec![tombstone.clone()]);
        assert!(prepare(OP1, 1, "B").is_err());
        assert!(prepare(OP1, 1, "A").is_err());
        assert!(journal()
            .send(&tombstone, |_| panic!("a discarded answer was dispatched"))
            .is_err());
        // The next revision is another operation and may be answered.
        let next = prepare(OP2, 2, "B").unwrap();
        assert_ne!(next.command.command_id, tombstone.command.command_id);
    }

    /// #3591 review 105762, finding 1: an answer whose dispatch started is
    /// discardable only after T3 explicitly refused it, whatever the caller
    /// shows. A lost acknowledgement or a pairing error is not a refusal, and
    /// a later revision of the item cannot be answered until it is settled.
    #[test]
    fn an_unconfirmed_topic_answer_is_discardable_only_after_an_explicit_refusal() {
        use crate::stream::StreamError;
        let dir = Directory::new();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = || Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
        let prepare = |op: &str, revision, text: &str| {
            journal().prepare_topic_answer("manager", op, topic_answer(revision, text), |op| {
                topic_message(op, text)
            })
        };
        let a = prepare(OP1, 1, "A").unwrap();
        let path = journal().path(&a.command).unwrap();
        for failure in [
            StreamError::Closed,
            StreamError::PairingRequired,
            StreamError::Rejected,
            StreamError::CommandUnconfirmed,
        ] {
            assert!(journal().send(&a, |_| Err(failure.clone())).is_err());
            let bytes = std::fs::read(&path).unwrap();
            let disk = journal().records().unwrap().pop().unwrap();
            assert!(disk.dispatch_started && !disk.rejected);
            assert!(journal().discard_topic_answer(&disk).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "kept unchanged");
            // A new revision of the same item derives another command ID.
            assert!(prepare(OP2, 2, "B").is_err());
        }
        assert!(journal()
            .send(&a, |_| Err(StreamError::CommandReceiptRejected))
            .is_err());
        let refused = journal().records().unwrap().pop().unwrap();
        assert!(refused.rejected && refused.sequence.is_none());
        let tombstone = journal().discard_topic_answer(&refused).unwrap().unwrap();
        assert!(tombstone.discarded);
        assert!(prepare(OP2, 2, "B").is_ok());
    }

    /// An older journal could call a committed answer rejected after any
    /// failed exit. Reopen it as unconfirmed and settle it with its receipt.
    #[test]
    fn legacy_rejected_answer_can_settle_with_its_original_receipt() {
        let dir = Directory::new();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
        let a = journal
            .prepare_topic_answer("manager", OP1, topic_answer(1, "A"), |op| {
                topic_message(op, "A")
            })
            .unwrap();
        let mut legacy = serde_json::to_value(&a).unwrap();
        legacy["dispatch_started"] = Value::Bool(true);
        legacy["rejected"] = Value::Bool(true);
        std::fs::write(journal.path(&a.command).unwrap(), legacy.to_string()).unwrap();
        let retained = journal.records().unwrap().pop().unwrap();
        assert!(retained.dispatch_started && !retained.rejected);
        assert!(journal.discard_topic_answer(&retained).is_err());
        let sent = journal
            .send(&retained, |command| {
                assert_eq!(*command, a.command);
                Ok(5)
            })
            .unwrap();
        assert_eq!(sent.sequence, Some(5));
        assert!(!sent.rejected);
        assert_eq!(journal.records().unwrap(), vec![sent]);
    }

    /// #3591 review 105762, finding 2: the guard runs under the lock right
    /// before the marker. A guard that stops writes nothing and dispatches
    /// nothing, so the answer stays discardable; a passing guard dispatches.
    #[test]
    fn a_stopping_guard_writes_no_marker_and_dispatches_nothing() {
        let dir = Directory::new();
        let environment = Environment::new("fixture", "http://localhost:9999").unwrap();
        let journal = Journal::topic_answers(dir.path(), &environment, Path::new("vault"));
        let a = journal
            .prepare_topic_answer("manager", OP1, topic_answer(1, "A"), |op| {
                topic_message(op, "A")
            })
            .unwrap();
        let path = journal.path(&a.command).unwrap();
        let before = std::fs::read(&path).unwrap();
        let stopped = journal
            .send_guarded(
                &a,
                |disk| {
                    assert_eq!(disk, &a);
                    Err("revision 2")
                },
                |_| panic!("a stopped send was dispatched"),
            )
            .unwrap();
        assert_eq!(stopped, Err("revision 2"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!journal.records().unwrap()[0].dispatch_started);
        let sent = journal
            .send_guarded(&a, |_| Ok::<(), &str>(()), |_| Ok(3))
            .unwrap()
            .unwrap();
        assert_eq!(sent.sequence, Some(3));
        // Acknowledged: the guard is not consulted again.
        assert_eq!(
            journal
                .send_guarded(
                    &a,
                    |_| -> Result<(), &str> { panic!("guard") },
                    |_| { panic!("resent") }
                )
                .unwrap(),
            Ok(sent)
        );
    }

    struct Directory(PathBuf);
    impl Directory {
        fn new() -> Self {
            Self(
                std::env::temp_dir()
                    .join(format!("okilum-native-actions-{}", uuid::Uuid::new_v4())),
            )
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn journal(dir: &Directory) -> Journal {
        Journal::new(
            dir.path(),
            &Environment::new("fixture", "http://127.0.0.1:8080").unwrap(),
            "thread",
        )
    }
    fn response(decision: &str) -> Intent {
        Intent::Respond {
            attachments_by_question_id: Default::default(),
            request_id: "request-1".into(),
            decision: Some(decision.into()),
            answers: None,
        }
    }

    #[test]
    fn concurrent_singleton_prepares_retain_one_command_and_conflicting_decisions_fail() {
        let dir = Directory::new();
        for intent in [
            response("accept"),
            Intent::Interrupt {
                run_id: "run-1".into(),
            },
        ] {
            let barrier = Arc::new(Barrier::new(3));
            let workers: Vec<_> = (0..2)
                .map(|_| {
                    let journal = journal(&dir);
                    let barrier = barrier.clone();
                    let intent = intent.clone();
                    std::thread::spawn(move || {
                        barrier.wait();
                        journal.prepare(intent).unwrap()
                    })
                })
                .collect();
            barrier.wait();
            let records: Vec<_> = workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect();
            assert_eq!(records[0], records[1]);
        }
        let journal = journal(&dir);
        assert_eq!(journal.records().unwrap().len(), 2);
        assert!(journal.prepare(response("decline")).is_err());
        assert!(journal
            .prepare(Intent::Dismiss {
                request_id: "request-1".into()
            })
            .is_err());
        let accepted = journal.prepare(response("accept")).unwrap();
        let acknowledged = journal.send(&accepted, |_| Ok(7)).unwrap();
        assert_eq!(journal.prepare(response("accept")).unwrap(), acknowledged);
        assert!(journal.prepare(response("decline")).is_err());
    }

    #[test]
    fn concurrent_sends_dispatch_once_and_return_the_same_persisted_receipt() {
        let dir = Directory::new();
        let record = journal(&dir).prepare(response("accept")).unwrap();
        let barrier = Arc::new(Barrier::new(3));
        let calls = Arc::new(AtomicUsize::new(0));
        let workers: Vec<_> = (0..2)
            .map(|_| {
                let journal = journal(&dir);
                let barrier = barrier.clone();
                let calls = calls.clone();
                let record = record.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    journal
                        .send(&record, |command| {
                            assert_eq!(command, &record.command);
                            calls.fetch_add(1, Ordering::SeqCst);
                            Ok(11)
                        })
                        .unwrap()
                })
            })
            .collect();
        barrier.wait();
        let records: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        assert_eq!(records[0], records[1]);
        assert_eq!(records[0].sequence, Some(11));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn lost_acknowledgement_reopens_singleton_ids_and_blocks_fresh_messages() {
        let dir = Directory::new();
        for intent in [
            response("accept"),
            Intent::Interrupt {
                run_id: "run-1".into(),
            },
            Intent::Dismiss {
                request_id: "request-2".into(),
            },
        ] {
            let original = journal(&dir).prepare(intent.clone()).unwrap();
            assert!(journal(&dir)
                .send(&original, |_| Err(crate::stream::StreamError::Closed))
                .is_err());
            let reopened = journal(&dir).prepare(intent).unwrap();
            assert_eq!(original, reopened);
            assert_eq!(
                original.command.wire().unwrap(),
                reopened.command.wire().unwrap()
            );
        }
        let original = journal(&dir)
            .prepare(Intent::message(
                "same".into(),
                DispatchMode::QueueAfterActive,
            ))
            .unwrap();
        assert!(journal(&dir)
            .send(&original, |_| Err(crate::stream::StreamError::Closed))
            .is_err());
        assert!(journal(&dir)
            .prepare(Intent::message(
                "same".into(),
                DispatchMode::QueueAfterActive
            ))
            .is_err());
        assert!(journal(&dir)
            .prepare(Intent::message(
                "different".into(),
                DispatchMode::QueueAfterActive
            ))
            .is_err());
        let retained = journal(&dir)
            .records()
            .unwrap()
            .into_iter()
            .find(|record| record.command == original.command)
            .unwrap();
        assert_eq!(retained, original);
        journal(&dir).send(&retained, |_| Ok(12)).unwrap();
        let next = journal(&dir)
            .prepare(Intent::message(
                "same".into(),
                DispatchMode::QueueAfterActive,
            ))
            .unwrap();
        assert_ne!(next.command.command_id, original.command.command_id);
        if let (
            Intent::Message {
                message_id: before, ..
            },
            Intent::Message {
                message_id: after, ..
            },
        ) = (&original.command.intent, &next.command.intent)
        {
            assert_ne!(before, after);
        } else {
            panic!("expected messages");
        }
    }

    #[test]
    fn concurrent_fresh_messages_allow_one_pending_intent_without_text_deduplication() {
        let dir = Directory::new();
        let barrier = Arc::new(Barrier::new(3));
        let workers: Vec<_> = (0..2)
            .map(|_| {
                let journal = journal(&dir);
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    journal.prepare(Intent::message(
                        "identical".into(),
                        DispatchMode::QueueAfterActive,
                    ))
                })
            })
            .collect();
        barrier.wait();
        let results: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(journal(&dir).records().unwrap().len(), 1);
    }

    #[test]
    fn damaged_other_record_blocks_pending_approval_without_overwriting_either() {
        let dir = Directory::new();
        let journal = journal(&dir);
        let stopped = journal
            .prepare(Intent::Interrupt {
                run_id: "finished-run".into(),
            })
            .unwrap();
        journal.send(&stopped, |_| Ok(7)).unwrap();
        let approval = journal.prepare(response("accept")).unwrap();
        let stop_path = journal.path(&stopped.command).unwrap();
        let approval_path = journal.path(&approval.command).unwrap();
        let stop_bytes = std::fs::read(&stop_path).unwrap();
        let approval_bytes = std::fs::read(&approval_path).unwrap();
        let damaged = b"unreadable old receipt";
        std::fs::write(&stop_path, damaged).unwrap();
        assert!(journal
            .send(&approval, |_| panic!(
                "unknown journal identity must block dispatch"
            ))
            .is_err());
        assert!(journal
            .prepare(Intent::Dismiss {
                request_id: "different-request".into()
            })
            .is_err());
        assert_eq!(std::fs::read(&stop_path).unwrap(), damaged);
        assert_eq!(std::fs::read(&approval_path).unwrap(), approval_bytes);
        // Positive control: restoring the same validated receipt permits the
        // original pending command, with no replacement identity.
        std::fs::write(stop_path, stop_bytes).unwrap();
        let acknowledged = journal
            .send(&approval, |command| {
                assert_eq!(command, &approval.command);
                Ok(8)
            })
            .unwrap();
        assert_eq!(acknowledged.sequence, Some(8));
    }

    #[test]
    fn corrupt_or_missing_receipts_are_preserved_and_never_dispatched() {
        let dir = Directory::new();
        let journal = journal(&dir);
        let record = journal.prepare(response("accept")).unwrap();
        let path = journal.path(&record.command).unwrap();
        let valid = std::fs::read(&path).unwrap();
        let mut missing: Value = serde_json::from_slice(&valid).unwrap();
        missing.as_object_mut().unwrap().remove("sequence");
        let mut unsafe_receipt: Value = serde_json::from_slice(&valid).unwrap();
        unsafe_receipt["sequence"] = json!(9_007_199_254_740_992u64);
        for bytes in [
            b"broken JSON".to_vec(),
            serde_json::to_vec(&missing).unwrap(),
            serde_json::to_vec(&unsafe_receipt).unwrap(),
        ] {
            std::fs::write(&path, &bytes).unwrap();
            assert!(journal.records().is_err());
            assert!(journal.prepare(response("accept")).is_err());
            assert!(journal
                .send(&record, |_| panic!("damaged receipt dispatched"))
                .is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        std::fs::write(&path, &valid).unwrap();
        assert!(journal
            .send(&record, |_| Ok(9_007_199_254_740_992))
            .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), valid);
        let acknowledged = journal
            .send(&record, |_| Ok(9_007_199_254_740_991))
            .unwrap();
        assert_eq!(
            acknowledged.sequence,
            Some(9_007_199_254_740_991),
            "positive control: valid receipt is retained"
        );
    }

    #[test]
    fn mismatched_retained_run_request_and_thread_cannot_dispatch() {
        let dir = Directory::new();
        let journal = journal(&dir);
        for intent in [
            response("accept"),
            Intent::Interrupt {
                run_id: "run-1".into(),
            },
        ] {
            let original = journal.prepare(intent).unwrap();
            let mut changed = original.clone();
            match &mut changed.command.intent {
                Intent::Respond { request_id, .. } => *request_id = "another-request".into(),
                Intent::Interrupt { run_id } => *run_id = "another-run".into(),
                _ => unreachable!(),
            }
            assert!(journal
                .send(&changed, |_| panic!("changed target dispatched"))
                .is_err());
            changed = original;
            changed.command.thread_id = "another-thread".into();
            assert!(journal
                .send(&changed, |_| panic!("wrong thread dispatched"))
                .is_err());
        }
    }
    #[test]
    fn uncertain_delivery_reopens_the_same_intent_and_acknowledgement_prevents_resend() {
        let dir = Directory::new();
        let env = Environment::new("fixture", "http://127.0.0.1:8080").unwrap();
        let journal = Journal::new(dir.path(), &env, "thread");
        let record = journal
            .prepare(Intent::message(
                "hello 🧠".into(),
                DispatchMode::SteerActive {
                    target_run_id: "original-run".into(),
                },
            ))
            .unwrap();
        let wire = record.command.wire().unwrap();
        assert!(journal
            .send(&record, |c| {
                assert_eq!(c.wire().unwrap(), wire);
                Err(crate::stream::StreamError::Closed)
            })
            .is_err());
        let reopened = Journal::new(dir.path(), &env, "thread");
        let retained = reopened.records().unwrap().pop().unwrap();
        assert_eq!(retained, record);
        let acknowledged = reopened
            .send(&retained, |c| {
                assert_eq!(c.wire().unwrap(), wire);
                Ok(17)
            })
            .unwrap();
        assert_eq!(acknowledged.sequence, Some(17));
        assert_eq!(
            reopened
                .send(&retained, |_| panic!(
                    "acknowledged command dispatched twice"
                ))
                .unwrap(),
            acknowledged
        );
        let mut changed = retained;
        changed.command.intent = Intent::message(
            "same identity, changed content".into(),
            DispatchMode::QueueAfterActive,
        );
        assert!(reopened
            .send(&changed, |_| panic!("changed identity dispatched"))
            .is_err());
        let wrong = Journal::new(dir.path(), &env, "other-thread");
        assert!(wrong
            .send(&record, |_| panic!("cross-thread dispatch"))
            .is_err());
        let other_env = Environment::new("other", "http://127.0.0.1:8081").unwrap();
        assert!(Journal::new(dir.path(), &other_env, "thread")
            .records()
            .unwrap()
            .is_empty());
    }
    #[test]
    fn damaged_state_and_failed_prepare_never_dispatch_or_mask_an_older_intent() {
        let dir = Directory::new();
        let env = Environment::new("fixture", "http://127.0.0.1:8080").unwrap();
        let journal = Journal::new(dir.path(), &env, "thread");
        let record = journal
            .prepare(Intent::Interrupt {
                run_id: "run".into(),
            })
            .unwrap();
        std::fs::write(journal.path(&record.command).unwrap(), b"broken").unwrap();
        assert!(journal
            .prepare(Intent::message(
                "new".into(),
                DispatchMode::QueueAfterActive
            ))
            .is_err());
        assert!(journal
            .send(&record, |_| panic!("damaged intent dispatched"))
            .is_err());
    }
}
