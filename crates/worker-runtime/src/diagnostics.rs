//! Optional worker telemetry on a private connection owned by the daemon.
use codeana_contracts::{
    performance::monotonic_ns,
    worker::Envelope,
    worker::envelope::Body,
    worker_diagnostics::{self, WorkerDiagnosticEvent, WorkerDiagnosticStage as Stage},
};
use std::{
    os::fd::{FromRawFd, RawFd},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::mpsc;

struct Reporter {
    send: Mutex<Option<mpsc::Sender<WorkerDiagnosticEvent>>>,
    detailed: AtomicBool,
    dropped: AtomicU64,
    analysis: Mutex<Option<(String, u64)>>,
}
static REPORTER: OnceLock<Reporter> = OnceLock::new();

pub struct Session(std::sync::mpsc::Receiver<()>);

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(reporter) = REPORTER.get()
            && let Some(tx) = reporter.send.lock().unwrap().take()
        {
            let dropped = reporter.dropped.swap(0, Ordering::Relaxed);
            if dropped != 0 {
                let _ = tx.try_send(WorkerDiagnosticEvent {
                    stage: Stage::Loss as i32,
                    dropped,
                    ..Default::default()
                });
            }
        }
        let _ = self.0.recv_timeout(Duration::from_millis(50));
    }
}

/// The supervisor transfers the diagnostic endpoint exclusively to this process.
///
/// # Safety
/// If fd is 4 and distinct from ipc, the caller must transfer an owned Unix socket.
pub unsafe fn start(fd: Option<RawFd>, ipc: Option<RawFd>) -> Option<Session> {
    let fd = fd.filter(|fd| *fd == 4 && Some(*fd) != ipc)?;
    // Set close-on-exec before the language runtime launches any child process.
    // SAFETY: the caller transfers sole ownership of the distinct diagnostic endpoint.
    let socket = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
    // SAFETY: socket owns fd and F_SETFD takes a single integer flag word.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return None;
    }
    socket.set_nonblocking(true).ok()?;
    let (send, receive) = mpsc::channel(128);
    let (done, finished) = std::sync::mpsc::channel();
    REPORTER
        .set(Reporter {
            send: Mutex::new(Some(send)),
            detailed: AtomicBool::new(codeana_contracts::diagnostics::detailed()),
            dropped: AtomicU64::new(0),
            analysis: Mutex::default(),
        })
        .ok()?;
    std::thread::Builder::new()
        .name("worker-diagnostics".into())
        .spawn(move || {
            let run = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(anyhow::Error::from)
                .and_then(|runtime| runtime.block_on(report(socket, receive)));
            if run.is_err() {
                eprintln!("CODEANA_WORKER_DIAGNOSTIC_UNAVAILABLE");
            }
            let _ = done.send(());
        })
        .ok()?;
    Some(Session(finished))
}

async fn report(
    socket: std::os::unix::net::UnixStream,
    receive: mpsc::Receiver<WorkerDiagnosticEvent>,
) -> anyhow::Result<()> {
    let mut socket = Some(tokio::net::UnixStream::from_std(socket)?);
    let channel = tonic::transport::Endpoint::from_static("http://localhost")
        .connect_timeout(Duration::from_secs(1))
        .connect_with_connector(tower::service_fn(move |_| {
            std::future::ready(
                socket
                    .take()
                    .map(hyper_util::rt::TokioIo::new)
                    .ok_or_else(|| std::io::Error::other("diagnostic socket already connected")),
            )
        }))
        .await?;
    let mut client =
        worker_diagnostics::worker_diagnostics_client::WorkerDiagnosticsClient::new(channel);
    let mut control = client
        .report(tokio_stream::wrappers::ReceiverStream::new(receive))
        .await?
        .into_inner();
    while let Some(control) = control.message().await? {
        REPORTER
            .get()
            .unwrap()
            .detailed
            .store(control.detailed, Ordering::Relaxed);
    }
    Ok(())
}

pub(crate) fn received(frame: &Envelope) {
    let Some(reporter) = REPORTER.get() else {
        return;
    };
    let stage = match &frame.body {
        Some(Body::Hello(_)) => Stage::Hello,
        Some(Body::Discover(_)) => Stage::Discover,
        Some(Body::Analyze(_)) => Stage::Analyze,
        Some(Body::Cancel(_)) => Stage::Cancel,
        Some(Body::Ack(_)) => Stage::Ack,
        Some(Body::Reuse(_)) => Stage::Reuse,
        _ => return,
    };
    let stamp = monotonic_ns().unwrap_or_default();
    if stage == Stage::Analyze {
        *reporter.analysis.lock().unwrap() = Some((frame.attempt.clone(), stamp));
    }
    if reporter.detailed.load(Ordering::Relaxed) {
        enqueue(reporter, frame, stage, stamp, stamp, 0, "");
    }
}

pub(crate) fn sent(frame: &Envelope) {
    let Some(reporter) = REPORTER.get() else {
        return;
    };
    let (stage, rows, code) = match &frame.body {
        Some(Body::End(end)) => (Stage::Result, end.count, ""),
        Some(Body::Failure(failure)) => (Stage::Failure, 0, failure.code.as_str()),
        Some(Body::Replan(_)) => (Stage::Replan, 0, ""),
        _ => return,
    };
    let end = monotonic_ns().unwrap_or_default();
    let start = reporter
        .analysis
        .lock()
        .unwrap()
        .take()
        .filter(|(attempt, _)| *attempt == frame.attempt)
        .map_or(end, |(_, start)| start);
    enqueue(reporter, frame, stage, start, end, rows, code);
}

fn enqueue(
    reporter: &Reporter,
    frame: &Envelope,
    stage: Stage,
    start: u64,
    end: u64,
    rows: u64,
    code: &str,
) {
    let Some(attempt) = codeana_contracts::diagnostics::safe_id(&frame.attempt) else {
        return;
    };
    let dropped = reporter.dropped.swap(0, Ordering::Relaxed);
    let event = WorkerDiagnosticEvent {
        attempt,
        stage: stage as i32,
        start_ns: start,
        end_ns: end,
        rows,
        code: codeana_contracts::diagnostics::safe_id(code).unwrap_or_default(),
        dropped,
    };
    if reporter
        .send
        .lock()
        .unwrap()
        .as_ref()
        .is_none_or(|sender| sender.try_send(event).is_err())
    {
        reporter
            .dropped
            .fetch_add(dropped.saturating_add(1), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn business_socket_cannot_also_be_a_diagnostics_socket() {
        // SAFETY: both inputs designate the same slot, so no ownership is transferred.
        assert!(unsafe { start(Some(4), Some(4)) }.is_none());
    }

    #[test]
    fn a_full_queue_reports_the_loss_on_the_next_event() {
        let (tx, mut rx) = mpsc::channel(1);
        let reporter = Reporter {
            send: Mutex::new(Some(tx)),
            detailed: AtomicBool::new(true),
            dropped: AtomicU64::new(0),
            analysis: Mutex::default(),
        };
        let frame = Envelope {
            attempt: "attempt_a".into(),
            body: None,
        };
        enqueue(&reporter, &frame, Stage::Analyze, 1, 2, 0, "");
        enqueue(&reporter, &frame, Stage::Analyze, 2, 3, 0, "");
        assert_eq!(rx.try_recv().unwrap().dropped, 0);
        enqueue(&reporter, &frame, Stage::Result, 3, 4, 1, "");
        let event = rx.try_recv().unwrap();
        assert_eq!((event.dropped, event.rows), (1, 1));
    }
}
