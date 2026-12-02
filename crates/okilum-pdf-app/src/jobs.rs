//! Sequential background job queue with progress updates and cancellation (#3378).

use crate::tools::{run_tool, ToolError, ToolId, ToolInput, ToolOutcome};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct JobId(pub u64);

#[derive(Debug)]
pub enum JobEvent {
    Started {
        id: JobId,
        tool: ToolId,
    },
    Progress {
        id: JobId,
        done: usize,
        total: usize,
        message: String,
    },
    Finished {
        id: JobId,
        result: Result<ToolOutcome, ToolError>,
    },
}

struct QueuedJob {
    id: JobId,
    input: ToolInput,
    cancel: Arc<AtomicBool>,
}

pub struct JobQueue {
    tx: mpsc::Sender<QueuedJob>,
    cancels: Arc<Mutex<HashMap<JobId, Arc<AtomicBool>>>>,
    next_id: AtomicU64,
}

impl JobQueue {
    pub fn start() -> (Self, async_channel::Receiver<JobEvent>) {
        let (event_tx, event_rx) = async_channel::unbounded();
        let (job_tx, job_rx) = mpsc::channel::<QueuedJob>();
        let cancels: Arc<Mutex<HashMap<JobId, Arc<AtomicBool>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let worker_cancels = Arc::clone(&cancels);
        let _ = std::thread::Builder::new()
            .name("okilum-pdf-jobs".into())
            .spawn(move || {
                while let Ok(job) = job_rx.recv() {
                    let id = job.id;
                    let tool = job.input.tool;
                    let _ = event_tx.send_blocking(JobEvent::Started { id, tool });
                    let progress_tx = event_tx.clone();
                    let result = run_tool(
                        job.input,
                        &move |done, total, message| {
                            let _ = progress_tx.send_blocking(JobEvent::Progress {
                                id,
                                done,
                                total,
                                message,
                            });
                        },
                        &job.cancel,
                    );
                    if let Ok(mut map) = worker_cancels.lock() {
                        map.remove(&id);
                    }
                    let _ = event_tx.send_blocking(JobEvent::Finished { id, result });
                }
            });
        (
            Self {
                tx: job_tx,
                cancels,
                next_id: AtomicU64::new(1),
            },
            event_rx,
        )
    }

    pub fn submit(&self, input: ToolInput) -> JobId {
        let id = JobId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut map) = self.cancels.lock() {
            map.insert(id, Arc::clone(&cancel));
        }
        let _ = self.tx.send(QueuedJob { id, input, cancel });
        id
    }

    pub fn cancel(&self, id: JobId) {
        if let Ok(map) = self.cancels.lock() {
            if let Some(flag) = map.get(&id) {
                flag.store(true, Ordering::Release);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::OutputMode;

    #[test]
    fn queued_job_reports_started_and_finished_and_supports_cancel() {
        let (queue, rx) = JobQueue::start();
        let id = queue.submit(ToolInput {
            tool: ToolId::RemovePassword,
            source_path: None,
            all_paths: vec![],
            password: None,
            output_mode: OutputMode::NextToOriginal,
            write_images_to_folder: false,
        });
        let started = rx.recv_blocking().unwrap();
        assert!(matches!(started, JobEvent::Started { id: got, .. } if got == id));
        let finished = rx.recv_blocking().unwrap();
        assert!(matches!(
            finished,
            JobEvent::Finished {
                id: got,
                result: Err(ToolError::PendingCore { slice: "S4", issue: 3374 }),
                ..
            } if got == id
        ));

        // Cancel a job immediately after queuing (or before completion).
        let id2 = queue.submit(ToolInput {
            tool: ToolId::ExtractImages,
            source_path: None,
            all_paths: vec![],
            password: None,
            output_mode: OutputMode::NextToOriginal,
            write_images_to_folder: true,
        });
        queue.cancel(id2);
        let mut saw_finish = false;
        while let Ok(ev) = rx.recv_blocking() {
            if let JobEvent::Finished {
                id: got, result, ..
            } = ev
            {
                if got == id2 {
                    assert!(matches!(
                        result,
                        Err(ToolError::Cancelled) | Err(ToolError::NoDocument)
                    ));
                    saw_finish = true;
                    break;
                }
            }
        }
        assert!(saw_finish);
    }
}
