//! Pending proposals follow the note when another one of the same revision is accepted (#4261).
//!
//! A proposal moves only on proof: both proposals carry byte ranges of the same base bytes, the
//! accepted operation retained those bytes, no two ranges meet, and the bytes each range replaces
//! are the same in the new note. Anything else stays on its old revision, where Accept reports the
//! ordinary conflict. Nothing here writes a note.

use super::*;

/// Whether accepting one edit leaves the place of the other in doubt. Ranges are `[start, end)`,
/// so touching ranges are separate. Two insertions at one point have no order of their own.
fn meet(a: [usize; 2], b: [usize; 2]) -> bool {
    (a[0] < b[1] && b[0] < a[1]) || (a == b && a[0] == a[1])
}

/// `edits` of `base` as edits of `next`, which is `base` after `accepted`.
///
/// They are put in the order of their places first. A deletion can bring two insertion points
/// together, and edits at one point apply in list order: without this the order of the request
/// would decide there, and the text would depend on which proposal was accepted first.
fn rebase_edits(
    edits: &[ByteRangeEdit],
    accepted: &[ByteRangeEdit],
    base: &[u8],
    next: &[u8],
) -> Option<Vec<ByteRangeEdit>> {
    let mut edits: Vec<_> = edits.iter().collect();
    edits.sort_by_key(|edit| edit.byte_range);
    let mut moved = Vec::with_capacity(edits.len());
    for edit in edits {
        let [start, end] = edit.byte_range;
        let (mut added, mut removed) = (0usize, 0usize);
        for other in accepted {
            if meet(edit.byte_range, other.byte_range) {
                return None;
            }
            if other.byte_range[1] <= start {
                added += replacement_bytes(other).ok()?.len();
                removed += other.byte_range[1] - other.byte_range[0];
            }
        }
        let range = [
            (start + added).checked_sub(removed)?,
            (end + added).checked_sub(removed)?,
        ];
        if next.get(range[0]..range[1])? != base.get(start..end)? {
            return None;
        }
        moved.push(ByteRangeEdit {
            byte_range: range,
            ..edit.clone()
        });
    }
    Some(moved)
}

/// The note before and after an accepted proposal, proven to differ by exactly its edits.
struct AcceptedStep {
    edits: Vec<ByteRangeEdit>,
    base: Vec<u8>,
    next: Vec<u8>,
    base_revision: String,
    next_revision: String,
}

impl AcceptedStep {
    fn new(proposal: &AgentProposal, record: &OperationRecord) -> Option<Self> {
        let edits = proposal.edits.clone()?;
        let base = STANDARD.decode(record.preimage_base64.as_ref()?).ok()?;
        let next = STANDARD.decode(record.proposed_base64.as_ref()?).ok()?;
        let receipt = record.receipt.as_ref()?;
        let base_revision = bytes_revision(&base);
        let next_revision = bytes_revision(&next);
        let proven = base_revision != next_revision
            && proposal.expected_revision.as_deref() == Some(base_revision.as_str())
            && receipt.previous_revision.as_deref() == Some(base_revision.as_str())
            && receipt.revision == next_revision
            && resolve_proposed_bytes(Some(&base), None, Some(&edits)).ok()? == next;
        proven.then_some(Self {
            edits,
            base,
            next,
            base_revision,
            next_revision,
        })
    }

    /// `pending` for the new note, or `None` when it has to keep its old revision.
    fn rebase(&self, pending: &AgentProposal) -> Option<AgentProposal> {
        let edits = pending.edits.as_deref()?;
        if pending.expected_revision.as_deref() != Some(self.base_revision.as_str()) {
            return None;
        }
        // The ranges must describe the content the user is shown.
        let stored = resolve_proposed_bytes(Some(&self.base), None, Some(edits)).ok()?;
        if STANDARD.encode(&stored) != pending.proposed_base64 {
            return None;
        }
        let edits = rebase_edits(edits, &self.edits, &self.base, &self.next)?;
        let proposed = resolve_proposed_bytes(Some(&self.next), None, Some(&edits)).ok()?;
        Some(AgentProposal {
            expected_revision: Some(self.next_revision.clone()),
            proposed_base64: STANDARD.encode(&proposed),
            proposed_revision: bytes_revision(&proposed),
            edits: Some(edits),
            ..pending.clone()
        })
    }
}

fn accepts(record: &OperationRecord, proposal: &AgentProposal) -> bool {
    record.request.path == proposal.path
        && record.request.expected_revision == proposal.expected_revision
        && record.request.content_base64.as_deref() == Some(proposal.proposed_base64.as_str())
}

/// The id of an Accept after the proposal moved: `accept-<id>` may already name an interrupted
/// attempt at the earlier revision, and an operation id never changes its request.
fn moved_operation_id(proposal: &AgentProposal) -> Option<String> {
    let base = proposal.expected_revision.as_deref()?;
    let short = base.strip_prefix("sha256:")?.get(..16)?;
    Some(format!("accept-{}-{short}", proposal.proposal_id))
}

impl AgentWriteStore {
    /// The `SourceWrite` that accepts `proposal` as it is now.
    pub(super) fn accept_request(
        &self,
        proposal: &AgentProposal,
    ) -> Result<AgentWriteRequest, AgentWriteError> {
        let mut operation_id = format!("accept-{}", proposal.proposal_id);
        if let Some(record) = self.load_operation(&operation_id)? {
            if !accepts(&record, proposal) {
                operation_id = moved_operation_id(proposal).unwrap_or(operation_id);
            }
        }
        Ok(AgentWriteRequest {
            path: proposal.path.clone(),
            expected_revision: proposal.expected_revision.clone(),
            content_base64: Some(proposal.proposed_base64.clone()),
            edits: None,
            operation_id,
        })
    }

    /// The note has `proposal`'s edit: move the others, then record it as accepted.
    pub(super) fn finish_accept(
        &self,
        mut proposal: AgentProposal,
        operation_id: &str,
        receipt: &AgentWriteReceipt,
        hook: &mut dyn FnMut(CommitPoint) -> Result<(), AgentWriteError>,
    ) -> Result<AgentProposal, AgentWriteError> {
        let step = self
            .load_operation(operation_id)?
            .and_then(|record| AcceptedStep::new(&proposal, &record));
        if let Some(step) = step {
            for pending in self.load_all_proposals_unlocked()? {
                if pending.status != ProposalStatus::Pending
                    || pending.path != proposal.path
                    || pending.proposal_id == proposal.proposal_id
                {
                    continue;
                }
                if let Some(moved) = step.rebase(&pending) {
                    self.save_proposal_unlocked(&moved)?;
                    hook(CommitPoint::OneRebased)?;
                }
            }
        }
        proposal.status = ProposalStatus::Accepted;
        proposal.resulting_revision = Some(receipt.revision.clone());
        proposal.resolved_at = Some(Utc::now().to_rfc3339());
        self.save_proposal_unlocked(&proposal)?;
        Ok(proposal)
    }

    /// Completes each Accept that stopped after it wrote the note: a pending proposal whose own
    /// operation is committed. An Accept that stopped before the write stays pending.
    pub(super) fn finish_interrupted_accepts(
        &self,
        path: Option<&str>,
    ) -> Result<(), AgentWriteError> {
        for listed in self.load_all_proposals_unlocked()? {
            if listed.status != ProposalStatus::Pending || path.is_some_and(|p| p != listed.path) {
                continue;
            }
            // An earlier round may have moved it.
            let proposal = self.existing_proposal_unlocked(&listed.proposal_id)?;
            let operation_id = self.accept_request(&proposal)?.operation_id;
            let Some(record) = self.load_operation(&operation_id)? else {
                continue;
            };
            if !accepts(&record, &proposal) {
                continue;
            }
            if let Some(receipt) = self.committed_receipt(record)? {
                self.finish_accept(proposal, &operation_id, &receipt, &mut |_| Ok(()))?;
            }
        }
        Ok(())
    }

    /// For reads: a failed recovery leaves every record as it was, and Accept reports it.
    pub(super) fn try_finish_interrupted_accepts(&self, path: Option<&str>) {
        if let Err(err) = self.finish_interrupted_accepts(path) {
            diagnostic_error!("okilum: an interrupted proposal accept is still unfinished: {err}");
        }
    }

    /// The receipt of a committed operation, acknowledging one whose bytes are in the note.
    fn committed_receipt(
        &self,
        mut record: OperationRecord,
    ) -> Result<Option<AgentWriteReceipt>, AgentWriteError> {
        if record.receipt.is_some() || record.conflict.is_some() {
            return Ok(record.receipt);
        }
        let current = read_vault_file_safe(&self.vault_root, &record.request.path)?;
        let Some(revision) = current.as_deref().map(bytes_revision) else {
            return Ok(None);
        };
        if record.wanted_revision.as_ref() != Some(&revision)
            || record.previous_revision.as_ref() == Some(&revision)
        {
            return Ok(None);
        }
        sync_parent_dir(&self.vault_root, &record.request.path)?;
        let receipt = AgentWriteReceipt {
            operation_id: record.request.operation_id.clone(),
            path: record.request.path.clone(),
            previous_revision: record.previous_revision.clone(),
            revision,
            outcome: WriteOutcome::Written,
        };
        record.receipt = Some(receipt.clone());
        self.save_operation(&record)?;
        Ok(Some(receipt))
    }
}

#[cfg(test)]
mod tests;
