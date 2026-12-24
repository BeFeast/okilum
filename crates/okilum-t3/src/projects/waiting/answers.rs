//! Inline answers to pending manager questions (#2344). T3's
//! `t3_pending_request` `respond` takes no caller-chosen command ID, so a
//! repeated call is a new command, never a safe retry. Every dispatch is
//! therefore recorded on disk before it starts. The record outlives a lost
//! response and a restart, and the same question is never answered twice
//! from here; the manager thread stays the place to check it.
use super::{Read, Row, Source};
use crate::{GatewayError, ManagerGateway, NetworkAccess, PendingQuestion};
use anyhow::{Context as _, Result};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Dispatch records of one Okilum state directory. They hold identities only,
/// never answer text, and belong outside the rebuildable index.
#[derive(Clone, Debug)]
pub struct Answers {
    directory: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendError {
    /// Nothing reached T3; the same answer may be submitted again.
    NotSent(String),
    /// T3 no longer asks exactly this question. Nothing was sent.
    NotCurrent,
    /// An answer to this question may already be in T3. It is not sent again.
    Unconfirmed(String),
}

impl SendError {
    pub fn retryable(&self) -> bool {
        matches!(self, Self::NotSent(_))
    }
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSent(detail) => write!(f, "nothing was sent: {detail}"),
            Self::NotCurrent => write!(f, "the manager question is no longer current"),
            Self::Unconfirmed(detail) => write!(
                f,
                "the answer may already be in T3 and is not sent again; \
                 check the manager thread ({detail})"
            ),
        }
    }
}

impl std::error::Error for SendError {}

impl Answers {
    /// Without a state directory nothing can be recorded, so nothing is sent.
    pub fn new(state: Option<PathBuf>) -> Self {
        Self {
            directory: state.map(|state| state.join("t3-question-answers")),
        }
    }

    /// Note which of the questions just read already had an answer dispatched.
    pub fn mark(&self, reads: &mut BTreeMap<PathBuf, Read>) {
        for read in reads.values_mut() {
            let Some(source) = &read.source else {
                continue;
            };
            read.unconfirmed = read
                .questions
                .iter()
                .filter(|(id, questions)| self.dispatched(source, id, questions))
                .map(|(id, _)| id.clone())
                .collect();
        }
    }

    /// Answer exactly the question shown in `row`, at most once. T3 is read
    /// again first: a request that was answered, withdrawn or reworded gets
    /// nothing.
    pub fn send(
        &self,
        gateway: &dyn ManagerGateway,
        permit: &NetworkAccess,
        row: &Row,
        answers: &serde_json::Value,
    ) -> Result<(), SendError> {
        let not_sent = |error: GatewayError| SendError::NotSent(error.to_string());
        let (source, id) = (&row.source, row.request_id.as_str());
        if self.dispatched(source, id, &row.questions) {
            return Err(SendError::Unconfirmed("answered earlier".into()));
        }
        let Some(questions) = row.inline_questions() else {
            return Err(SendError::NotCurrent);
        };
        let keyed = answers.as_object().is_some_and(|answers| {
            answers.len() == questions.len()
                && questions.iter().all(|(id, _)| answers.contains_key(*id))
        });
        if !keyed {
            return Err(SendError::NotSent("answer every question".into()));
        }
        if !permit.allowed() {
            return Err(SendError::NotCurrent);
        }
        let _scope = permit.enter();
        let pending = gateway
            .pending_requests(&source.thread_id)
            .map_err(not_sent)?;
        if !pending.iter().any(|pending| pending == id) {
            return Err(SendError::NotCurrent);
        }
        let current = gateway
            .pending_request_questions(&source.thread_id, id)
            .map_err(not_sent)?;
        if current != row.questions || !permit.allowed() {
            return Err(SendError::NotCurrent);
        }
        let record = self.record(row)?;
        match gateway.respond_pending_request(&source.thread_id, id, answers) {
            Ok(()) => Ok(()),
            Err(error) if refused_before_dispatch(&error) => {
                // A record that cannot be removed only keeps the row locked.
                let _ = std::fs::remove_file(record);
                Err(not_sent(error))
            }
            Err(error) => Err(SendError::Unconfirmed(error.to_string())),
        }
    }

    /// Unreadable state counts as dispatched: unknown is never "not sent".
    fn dispatched(&self, source: &Source, id: &str, questions: &[PendingQuestion]) -> bool {
        self.directory.as_ref().is_some_and(|directory| {
            directory
                .join(record_name(source, id, questions))
                .try_exists()
                .unwrap_or(true)
        })
    }

    /// Durably claim the one dispatch of this question. `create_new` also
    /// keeps a second window or process from sending at the same time.
    fn record(&self, row: &Row) -> Result<PathBuf, SendError> {
        let not_sent = |error: anyhow::Error| SendError::NotSent(format!("{error:#}"));
        let directory = self
            .directory
            .as_ref()
            .context("no state directory to record the answer in")
            .map_err(not_sent)?;
        let path = directory.join(record_name(&row.source, &row.request_id, &row.questions));
        std::fs::create_dir_all(directory)
            .context("cannot record the answer")
            .map_err(not_sent)?;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path);
        let file = match file {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(SendError::Unconfirmed("answered earlier".into()));
            }
            Err(error) => return Err(not_sent(anyhow::Error::new(error))),
        };
        if let Err(error) = persist(file, directory, row) {
            let _ = std::fs::remove_file(&path);
            return Err(not_sent(error.context("cannot record the answer")));
        }
        Ok(path)
    }
}

/// The record's existence is the state; its content only helps a reader.
fn persist(mut file: std::fs::File, directory: &Path, row: &Row) -> Result<()> {
    let body = serde_json::json!({
        "environment": row.source.environment,
        "projectId": row.source.project_id,
        "threadId": row.source.thread_id,
        "requestId": row.request_id,
    });
    file.write_all(body.to_string().as_bytes())?;
    file.sync_all()?;
    #[cfg(unix)]
    std::fs::File::open(directory)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}

/// One name per exact question: T3 environment, project, thread, request and
/// the full question payload. The vault folder is not part of it: two folders
/// bound to one thread show the same question. The fields are listed here
/// because a changed encoding would orphan the records already on disk.
fn record_name(source: &Source, id: &str, questions: &[PendingQuestion]) -> String {
    let questions: Vec<_> = questions
        .iter()
        .map(|question| {
            let options: Vec<_> = question
                .options
                .iter()
                .map(|option| (&option.label, &option.value, &option.description))
                .collect();
            (
                &question.id,
                &question.header,
                &question.question,
                options,
                question.allow_custom_answer,
                question.multi_select,
            )
        })
        .collect();
    let identity = serde_json::json!([
        "okilum/question-answer/v1",
        source.environment,
        source.project_id,
        source.thread_id,
        id,
        questions,
    ]);
    format!("{:x}.json", Sha256::digest(identity.to_string()))
}

/// Failures that prove T3 did not run the command. A transport error, an
/// unreadable reply or any other T3 failure code proves nothing.
fn refused_before_dispatch(error: &GatewayError) -> bool {
    match error {
        GatewayError::NotConnected
        | GatewayError::NotPaired { .. }
        | GatewayError::Expired
        | GatewayError::Revoked
        | GatewayError::InvalidCredential
        | GatewayError::Compatibility { .. }
        | GatewayError::Unsupported { .. } => true,
        GatewayError::Tool { code, .. } => {
            matches!(code.as_str(), "capability_denied" | "forbidden")
        }
        GatewayError::Unreachable(_) | GatewayError::Protocol(_) => false,
    }
}
