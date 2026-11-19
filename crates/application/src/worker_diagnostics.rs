//! Supervisor-side ownership of the endpoints offered to the daemon receiver.
use codeana_contracts::diagnostics::Trace;
use std::{
    os::unix::net::UnixStream,
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub type Incoming = mpsc::Sender<Connection>;

pub struct Connection {
    pub socket: UnixStream,
    pub peer: Arc<Peer>,
}

pub struct Peer {
    pub pid: u32,
    pub backend: &'static str,
    pub unit: Option<String>,
    pub closed: CancellationToken,
    attempt: Mutex<Option<(String, Trace)>>,
}

impl Peer {
    pub(super) fn new(pid: u32, backend: &'static str, unit: Option<String>) -> Self {
        Self {
            pid,
            backend,
            unit,
            closed: CancellationToken::new(),
            attempt: Mutex::default(),
        }
    }

    pub(super) fn bind(&self, attempt: &str, trace: Trace) {
        *self.attempt.lock().unwrap() = Some((attempt.to_owned(), trace));
    }

    pub fn trace(&self, attempt: &str) -> Option<Trace> {
        self.attempt
            .lock()
            .unwrap()
            .as_ref()
            .filter(|(current, _)| current == attempt)
            .map(|(_, trace)| trace.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_attempt_cannot_attach_to_reused_worker_task() {
        let peer = Peer::new(42, "java", None);
        peer.bind("old", Trace::default().task("task_old"));
        assert_eq!(
            peer.trace("old").unwrap().task_id.as_deref(),
            Some("task_old")
        );
        peer.bind("new", Trace::default().task("task_new"));
        assert!(peer.trace("old").is_none());
        assert_eq!(
            peer.trace("new").unwrap().task_id.as_deref(),
            Some("task_new")
        );
    }
}
