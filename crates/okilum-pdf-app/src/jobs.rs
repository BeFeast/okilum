//! Sequential background job queue with progress updates and cancellation (#3378).

use crate::tools::{run_tool, Progress, ToolError, ToolId, ToolInput, ToolOutcome};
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
    tx: Option<mpsc::Sender<QueuedJob>>,
    worker: Option<std::thread::JoinHandle<()>>,
    stopping: Arc<AtomicBool>,
    cancels: Arc<Mutex<HashMap<JobId, Arc<AtomicBool>>>>,
    next_id: AtomicU64,
}

impl JobQueue {
    pub fn start() -> (Self, async_channel::Receiver<JobEvent>) {
        Self::start_with(run_tool)
    }

    fn start_with(
        run: impl Fn(ToolInput, &Progress<'_>, &AtomicBool) -> Result<ToolOutcome, ToolError>
            + Send
            + 'static,
    ) -> (Self, async_channel::Receiver<JobEvent>) {
        let (event_tx, event_rx) = async_channel::unbounded();
        let (job_tx, job_rx) = mpsc::channel::<QueuedJob>();
        let cancels: Arc<Mutex<HashMap<JobId, Arc<AtomicBool>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let worker_cancels = Arc::clone(&cancels);
        let stopping = Arc::new(AtomicBool::new(false));
        let worker_stopping = Arc::clone(&stopping);
        let worker = std::thread::Builder::new()
            .name("okilum-pdf-jobs".into())
            .spawn(move || {
                while let Ok(job) = job_rx.recv() {
                    if worker_stopping.load(Ordering::Acquire) {
                        break;
                    }
                    let id = job.id;
                    let tool = job.input.tool;
                    let _ = event_tx.send_blocking(JobEvent::Started { id, tool });
                    let progress_tx = event_tx.clone();
                    let result = run(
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
            })
            .expect("spawn PDF job worker");
        (
            Self {
                tx: Some(job_tx),
                worker: Some(worker),
                stopping,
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
        if let Some(tx) = &self.tx {
            let _ = tx.send(QueuedJob { id, input, cancel });
        }
        id
    }

    pub fn cancel(&self, id: JobId) {
        if let Ok(map) = self.cancels.lock() {
            if let Some(flag) = map.get(&id) {
                flag.store(true, Ordering::Release);
            }
        }
    }

    pub fn shutdown(&mut self) {
        self.stopping.store(true, Ordering::Release);
        {
            let cancels = self.cancels.lock().unwrap_or_else(|err| err.into_inner());
            for flag in cancels.values() {
                flag.store(true, Ordering::Release);
            }
        }
        self.tx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for JobQueue {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_queue_cancels_and_joins_running_work() {
        use std::time::{Duration, Instant};

        let (entered_tx, entered_rx) = mpsc::channel();
        let (queue, rx) = JobQueue::start_with(move |_, _, cancel| {
            entered_tx.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while !cancel.load(Ordering::Acquire) && Instant::now() < deadline {
                std::thread::park_timeout(Duration::from_millis(1));
            }
            if cancel.load(Ordering::Acquire) {
                Err(ToolError::Cancelled)
            } else {
                Err(ToolError::NoDocument)
            }
        });
        let submit = || {
            queue.submit(ToolInput {
                tool: ToolId::ExtractImages,
                source_path: None,
                all_paths: vec![],
                page_options: Default::default(),
                password: None,
                form: Default::default(),
                create: Default::default(),
                write_images_to_folder: true,
            })
        };
        let running = submit();
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let pending = submit();
        drop(queue);

        let events: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(
            rx.is_closed(),
            "the queue returned before its worker stopped"
        );
        assert!(
            matches!(events.as_slice(), [
            JobEvent::Started { id: first, .. },
            JobEvent::Finished { id: second, result: Err(ToolError::Cancelled) },
        ] if *first == running && *second == running),
            "pending {pending:?}: {events:?}"
        );
    }

    #[test]
    fn queued_job_reports_started_and_finished_and_supports_cancel() {
        let (queue, rx) = JobQueue::start();
        let id = queue.submit(ToolInput {
            tool: ToolId::CreateFromImages,
            source_path: None,
            all_paths: vec![],
            page_options: Default::default(),
            password: None,
            form: Default::default(),
            create: Default::default(),
            write_images_to_folder: false,
        });
        let started = rx.recv_blocking().unwrap();
        assert!(matches!(started, JobEvent::Started { id: got, .. } if got == id));
        let finished = rx.recv_blocking().unwrap();
        assert!(matches!(
            finished,
            JobEvent::Finished {
                id: got,
                result: Err(ToolError::Create(okilum_pdf::ops::create::CreateError::Empty)),
                ..
            } if got == id
        ));

        // Cancel a job immediately after queuing (or before completion).
        let id2 = queue.submit(ToolInput {
            tool: ToolId::ExtractImages,
            source_path: None,
            all_paths: vec![],
            page_options: Default::default(),
            password: None,
            form: Default::default(),
            create: Default::default(),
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
