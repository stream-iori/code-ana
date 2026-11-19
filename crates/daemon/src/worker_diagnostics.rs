//! gRPC collection on the supervisor's private, per-worker sockets.
use codeana_application::worker_diagnostics::{Connection, Peer};
use codeana_contracts::{
    diagnostics::{self, Clock, Trace},
    worker_diagnostics::{
        self, WorkerDiagnosticControl, WorkerDiagnosticEvent, WorkerDiagnosticStage as Stage,
        worker_diagnostics_server::{WorkerDiagnostics, WorkerDiagnosticsServer},
    },
};
use std::{
    io,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::UnixStream,
    sync::mpsc,
};
use tokio_stream::{StreamExt, wrappers::ReceiverStream};
use tokio_util::sync::CancellationToken;
use tonic::{
    Request, Response, Status, Streaming,
    transport::{Server, server::Connected},
};

#[derive(Clone)]
struct Identity {
    peer: Arc<Peer>,
    opened: Arc<AtomicBool>,
}
struct Socket(UnixStream, Identity);

impl Connected for Socket {
    type ConnectInfo = Identity;
    fn connect_info(&self) -> Self::ConnectInfo {
        self.1.clone()
    }
}
impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}
impl AsyncWrite for Socket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

struct Collector(CancellationToken);

#[tonic::async_trait]
impl WorkerDiagnostics for Collector {
    type ReportStream = ReceiverStream<Result<WorkerDiagnosticControl, Status>>;
    async fn report(
        &self,
        request: Request<Streaming<WorkerDiagnosticEvent>>,
    ) -> Result<Response<Self::ReportStream>, Status> {
        let identity = request
            .extensions()
            .get::<Identity>()
            .cloned()
            .ok_or_else(|| Status::unauthenticated("private worker socket required"))?;
        if identity.opened.swap(true, Ordering::AcqRel) || identity.peer.closed.is_cancelled() {
            return Err(Status::failed_precondition(
                "diagnostic stream already opened or retired",
            ));
        }
        let peer = identity.peer;
        Trace::default().event(
            "worker_diagnostic_connected",
            None,
            Clock::start(),
            serde_json::json!({
                "backend": peer.backend, "unit": peer.unit, "worker_pid": peer.pid,
            }),
        );
        let shutdown = self.0.clone();
        let mut input = request.into_inner();
        let (output, receiver) = mpsc::channel(1);
        let _ = output.try_send(Ok(WorkerDiagnosticControl {
            detailed: diagnostics::detailed(),
        }));
        tokio::spawn(async move {
            loop {
                let result = tokio::select! {
                    result = input.message() => result,
                    _ = shutdown.cancelled() => break,
                    _ = output.closed() => { loss(&peer, "stream_closed", None); break; },
                    _ = peer.closed.cancelled() => {
                        // Give the socket a bounded chance to deliver the final worker reports.
                        let _ = tokio::time::timeout(std::time::Duration::from_millis(50), async {
                            while let Ok(Some(event)) = input.message().await {
                                if shutdown.is_cancelled() { break; }
                                record(&peer, event);
                            }
                        }).await;
                        break;
                    }
                };
                match result {
                    Ok(Some(event)) => record(&peer, event),
                    Ok(None) => break,
                    Err(_) => {
                        loss(&peer, "stream_failed", None);
                        break;
                    }
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(receiver)))
    }
}

fn loss(peer: &Peer, reason: &str, dropped: Option<u64>) {
    Trace::default().event("worker_diagnostic_loss", None, Clock::start(), serde_json::json!({
        "backend":peer.backend, "unit":peer.unit, "worker_pid":peer.pid, "reason":reason, "dropped":dropped,
    }));
}

fn record(peer: &Peer, event: WorkerDiagnosticEvent) {
    if event.dropped != 0 {
        loss(peer, "worker_queue", Some(event.dropped));
    }
    let stage = Stage::try_from(event.stage).unwrap_or(Stage::StageUnspecified);
    if stage == Stage::Loss {
        return;
    }
    if stage == Stage::StageUnspecified || event.start_ns > event.end_ns {
        loss(peer, "invalid_event", Some(1));
        return;
    }
    let Some(trace) = peer.trace(&event.attempt) else {
        loss(peer, "stale_attempt", Some(1));
        return;
    };
    trace.event("worker_report", None, Clock::reported(event.start_ns, event.end_ns), serde_json::json!({
        "backend":peer.backend, "unit":peer.unit, "worker_pid":peer.pid, "attempt":event.attempt,
        "stage":stage.as_str_name(), "rows":event.rows, "code":diagnostics::safe_id(&event.code),
    }));
}

pub async fn serve(
    receiver: mpsc::Receiver<Connection>,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    let sockets = ReceiverStream::new(receiver).map(|connection| {
        Ok::<_, io::Error>(Socket(
            UnixStream::from_std(connection.socket)?,
            Identity {
                peer: connection.peer,
                opened: Arc::default(),
            },
        ))
    });
    Server::builder()
        .max_concurrent_streams(1)
        .add_service(
            WorkerDiagnosticsServer::new(Collector(shutdown.clone()))
                .max_decoding_message_size(worker_diagnostics::MAX_FRAME),
        )
        .serve_with_incoming_shutdown(sockets, shutdown.cancelled())
        .await?;
    Ok(())
}
