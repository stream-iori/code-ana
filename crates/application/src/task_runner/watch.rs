//! Persisted task events and live observation leases.
use super::{Job, p, terminal};
use codeana_model::{PUBLIC_PROJECTION_VERSION, Record, TaskResult};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

#[derive(Serialize, Deserialize, Clone)]
pub enum Event {
    Progress(String),
    Record(Box<Record>),
    Result(Box<TaskResult>),
}
impl Event {
    pub fn result(result: &TaskResult) -> Self {
        let mut metadata = result.clone();
        metadata.output.records.clear();
        Self::Result(Box::new(metadata))
    }
    pub fn wire(self, task: String, seq: u64) -> p::TaskEvent {
        let body = match self {
            Self::Record(record) => p::task_event::Event::Record(p::OutputRecord {
                projection_version: PUBLIC_PROJECTION_VERSION,
                record: serde_json::to_vec(&record).expect("typed record serialization"),
            }),
            Self::Progress(phase) => p::task_event::Event::Progress(p::Progress { phase }),
            Self::Result(t) => p::task_event::Event::Terminal(terminal(&t)),
        };
        p::TaskEvent {
            task_id: task,
            seq,
            event: Some(body),
        }
    }
}

pub struct TaskWatch {
    pub(super) job: Arc<Job>,
    pub(super) events: tokio::sync::watch::Receiver<bool>,
}
pub struct TaskReplay {
    pub(crate) lease: codeana_storage::ReplayLease,
}
impl TaskReplay {
    pub fn was_terminal(&self) -> bool {
        self.lease.was_terminal
    }
    pub fn last_seq(&self) -> u64 {
        self.lease.last_seq
    }
}
impl TaskWatch {
    /// Take the version before reading persisted events so a commit between
    /// the read and the await is still observed.
    pub fn finished(&mut self) -> bool {
        *self.events.borrow_and_update()
    }
    pub async fn changed(&mut self) {
        let _ = self.events.changed().await;
    }
}
impl Drop for TaskWatch {
    fn drop(&mut self) {
        *self.job.disconnected.lock().unwrap() = Instant::now();
        self.job.watchers.fetch_sub(1, Ordering::SeqCst);
    }
}
