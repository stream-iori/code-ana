mod diagnostic_log;
mod worker_diagnostics;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use codeana_application::{Endpoint, Engine, Event, default_home, private_home};
use codeana_contracts::{
    diagnostics::{self, Clock, Trace},
    map, query_delivery, terminal,
    v1::{
        CancelTaskReply, GraphIssue, HandshakeReply, HandshakeRequest, HelloReply, HelloRequest,
        ManageReply, ManageRequest, QueryEnd, QueryFrame, QueryInput, TaskAccepted, TaskEvent,
        TaskId, TaskRequest, TaskStatus, WatchRequest, cancel_task_reply, hello_service_server,
        query_frame, query_input, task_service_server,
    },
};
use diagnostic_log::LogWriter;
use serde_json::json;
use std::{path::PathBuf, sync::Arc};
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::{Request, Response, Status, transport::Server};
#[derive(Parser)]
struct Args {
    #[arg(long)]
    home: Option<PathBuf>,
    #[arg(long)]
    dev_mock_fixtures: Option<PathBuf>,
}
struct Hello;
#[tonic::async_trait]
impl hello_service_server::HelloService for Hello {
    async fn say_hello(&self, r: Request<HelloRequest>) -> Result<Response<HelloReply>, Status> {
        let name = r.into_inner().name;
        Ok(Response::new(HelloReply {
            message: format!("Hello, {}!", if name.is_empty() { "world" } else { &name }),
        }))
    }
}
#[derive(Clone)]
struct Service(Arc<Engine>);
fn request_trace<T>(request: &Request<T>, operation: &str, request_id: &str) -> Trace {
    Trace::incoming(
        request
            .metadata()
            .get(diagnostics::TRACE_HEADER)
            .and_then(|h| h.to_str().ok()),
        operation,
        request_id,
    )
}

// A single producer leaves one channel slot available for a resumable error,
// including when a peer stops consuming progress or records.
async fn send_watch(
    tx: &tokio::sync::mpsc::Sender<Result<TaskEvent, Status>>,
    shutdown: &tokio_util::sync::CancellationToken,
    event: TaskEvent,
    timeout: std::time::Duration,
) -> bool {
    tokio::select! {
        biased;
        _=shutdown.cancelled()=>false,
        result=tokio::time::timeout(timeout,tx.reserve_many(2))=>{
            let Ok(Ok(mut slots))=result else {return false;};
            slots.next().expect("two permits reserved").send(Ok(event));
            true
        }
    }
}

struct Observation {
    trace: Trace,
    clock: Clock,
    delivered: bool,
}
impl Drop for Observation {
    fn drop(&mut self) {
        if diagnostics::detailed() {
            self.trace.event(
                "observation_end",
                None,
                self.clock,
                json!({"delivered": self.delivered}),
            );
        }
    }
}

fn failure(e: impl std::fmt::Display) -> Status {
    Status::failed_precondition(e.to_string())
}
impl Service {
    async fn status(&self, id: &str) -> Result<TaskStatus, Status> {
        let snapshot = self.0.task(id).await.map_err(failure)?;
        Ok(TaskStatus {
            task_id: id.into(),
            state: snapshot.state.as_str().into(),
            terminal: snapshot.result.as_ref().map(terminal),
            last_seq: snapshot.last_seq,
            operation: snapshot.operation.to_string(),
        })
    }
}
#[tonic::async_trait]
impl task_service_server::TaskService for Service {
    async fn handshake(
        &self,
        r: Request<HandshakeRequest>,
    ) -> Result<Response<HandshakeReply>, Status> {
        if r.into_inner().protocol != codeana_model::DAEMON_PROTOCOL_VERSION {
            return Err(Status::failed_precondition("UNSUPPORTED_PROTOCOL"));
        }
        Ok(Response::new(HandshakeReply {
            protocol: codeana_model::DAEMON_PROTOCOL_VERSION,
            capabilities: vec![
                "task-v3".into(),
                "typed-output-v3".into(),
                "command-input-v2".into(),
                "cursor-request-v3".into(),
                "query-resources-v1".into(),
                codeana_contracts::QUERY_BATCH_CAPABILITY.into(),
                codeana_contracts::COMPACT_OUTPUT_CAPABILITY.into(),
                codeana_contracts::WORKTREE_SOURCE_CAPABILITY.into(),
                codeana_contracts::EXTENDED_VISIBILITY_CAPABILITY.into(),
                "call-recursion-v1".into(),
                "text-search-options-v1".into(),
                "comment-search-v2".into(),
                "overview-sections-v1".into(),
                "reference-options-v1".into(),
                "annotations-meta-v1".into(),
                "runtime-implementations-v1".into(),
                "relation-transitive-v1".into(),
                "java-dispatch-v1".into(),
                "java-analysis-world-v1".into(),
                "immutable-revisions".into(),
                if self.0.is_mock() {
                    "mock-fixture-v1".into()
                } else if self.0.java_available() {
                    "javac-v3".into()
                } else {
                    "java-unavailable".into()
                },
            ],
            generation: self.0.generation().into(),
            mock: self.0.is_mock(),
        }))
    }
    async fn submit_task(&self, r: Request<TaskRequest>) -> Result<Response<TaskAccepted>, Status> {
        let clock = Clock::start();
        let trace = request_trace(&r, "submit", &r.get_ref().request_id);
        let result = trace
            .clone()
            .scope(async {
                let request: codeana_model::TaskInput = map(&r.into_inner())?;
                ensure!(
                    request.background
                        || !codeana_application::is_query_operation(request.command.operation),
                    "FOREGROUND_QUERY_REQUIRED"
                );
                self.0.submit(request).await
            })
            .await;
        match result {
            Ok(task_id) => {
                trace.task(&task_id).phase("rpc_submit", clock);
                Ok(Response::new(TaskAccepted { task_id }))
            }
            Err(error) => {
                trace.event(
                    "rpc_rejected",
                    Some("submit"),
                    clock,
                    json!({"code": diagnostics::safe_id(diagnostics::error_code(&error))}),
                );
                Err(failure(error))
            }
        }
    }
    type QueryStream = ReceiverStream<Result<QueryFrame, Status>>;
    async fn query(
        &self,
        request: Request<QueryInput>,
    ) -> Result<Response<Self::QueryStream>, Status> {
        use codeana_model::QueryPlan;
        let req = match request.get_ref().plan.as_ref() {
            Some(query_input::Plan::Query(req)) => {
                QueryPlan::Single(Box::new(map(req).map_err(failure)?))
            }
            Some(query_input::Plan::Batch(req)) => {
                QueryPlan::Batch(Box::new(map(req).map_err(failure)?))
            }
            None => return Err(Status::invalid_argument("query plan required")),
        };
        let (operation, id) = match &req {
            QueryPlan::Single(req) => (req.command.operation.as_str(), req.request_id.as_str()),
            QueryPlan::Batch(req) => ("query-batch", req.request_id.as_str()),
        };
        let trace = request_trace(&request, operation, id);
        let engine = self.0.clone();
        let cancel = engine.query_token();
        let shutdown = engine.shutdown_token();
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        tokio::spawn(async move {
            let _cancel = cancel.clone().drop_guard();
            let work = trace.clone().scope(engine.query(req, cancel.clone()));
            tokio::pin!(work);
            let result = tokio::select! {
                result = &mut work => result,
                _ = tx.closed() => {
                    cancel.cancel();
                    let _ = work.await;
                    return;
                }
            };
            let delivery =
                async {
                    match result {
                        Ok(query) => {
                            for (index, bytes) in
                                query.bytes.chunks(query_delivery::CHUNK_BYTES).enumerate()
                            {
                                let chunk = query_delivery::encode(
                                    index * query_delivery::CHUNK_BYTES,
                                    bytes,
                                );
                                if tx
                                    .send(Ok(QueryFrame {
                                        body: Some(query_frame::Body::Chunk(chunk)),
                                    }))
                                    .await
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            let _ = tx
                                .send(Ok(QueryFrame {
                                    body: Some(query_frame::Body::End(QueryEnd {
                                        terminal: Some(terminal(&query.result)),
                                        decoded_len: query.bytes.len() as u64,
                                    })),
                                }))
                                .await;
                        }
                        Err(error) => {
                            trace.event("rpc_rejected", Some("query"), Clock::start(),
                            json!({"code": diagnostics::safe_id(diagnostics::error_code(&error))}));
                            let _ = tx.send(Err(failure(error))).await;
                        }
                    }
                };
            tokio::select! {
                _ = tokio::time::timeout(std::time::Duration::from_secs(10), delivery) => {},
                _ = shutdown.cancelled() => {},
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
    type WatchTaskStream = ReceiverStream<Result<TaskEvent, Status>>;
    async fn watch_task(
        &self,
        r: Request<WatchRequest>,
    ) -> Result<Response<Self::WatchTaskStream>, Status> {
        let trace = request_trace(&r, "watch", "").task(&r.get_ref().task_id);
        let observation = Observation {
            trace,
            clock: Clock::start(),
            delivered: false,
        };
        let r = r.into_inner();
        // Subscribe before checking durable state. Any intervening commit is
        // represented either in the first replay or in the watch generation.
        let engine = self.0.clone();
        let mut watch = engine.watch_task(&r.task_id);
        let initial = engine.clone();
        let id = r.task_id.clone();
        let replay = tokio::task::spawn_blocking(move || initial.pin_task_replay(&id))
            .await
            .map_err(failure)?
            .map_err(failure)?;
        if r.after_seq > replay.last_seq() {
            return Err(Status::invalid_argument("EVENT_CURSOR_AHEAD"));
        }
        let (tx, rx) = tokio::sync::mpsc::channel(9);
        tokio::spawn(async move {
            let shutdown = engine.shutdown_token();
            let mut observation = observation;
            let mut seq = r.after_seq;
            let unavailable = |seq| {
                Status::failed_precondition(format!(
                    "TASK_TERMINAL_UNAVAILABLE task={} last_seq={seq}",
                    r.task_id
                ))
            };
            loop {
                if tx.is_closed() {
                    break;
                }
                let finished = watch.as_mut().is_none_or(|watch| watch.finished());
                let reader = engine.clone();
                let id = r.task_id.clone();
                let events =
                    match tokio::task::spawn_blocking(move || reader.task_events(&id, seq)).await {
                        Ok(Ok(events)) => events,
                        Ok(Err(error)) => {
                            let _ = tx.try_send(Err(failure(error)));
                            break;
                        }
                        Err(error) => {
                            let _ = tx.try_send(Err(failure(error)));
                            break;
                        }
                    };
                let had_events = !events.is_empty();
                for (number, event) in events {
                    seq = number;
                    let terminal = matches!(event, Event::Result(_));
                    if !send_watch(
                        &tx,
                        &shutdown,
                        event.wire(r.task_id.clone(), number),
                        std::time::Duration::from_secs(10),
                    )
                    .await
                    {
                        let _ = tx.try_send(Err(unavailable(number.saturating_sub(1))));
                        return;
                    }
                    if terminal {
                        observation.delivered = true;
                        return;
                    }
                }
                // Continue replay immediately until the existing backlog is exhausted.
                if had_events {
                    continue;
                }
                if finished {
                    if !replay.was_terminal() || seq != replay.last_seq() {
                        let _ = tx.try_send(Err(unavailable(seq)));
                    }
                    break;
                }
                if let Some(watch) = &mut watch {
                    tokio::select! {
                        _ = tx.closed() => break,
                        _ = watch.changed() => {},
                        _ = shutdown.cancelled() => { let _ = tx.try_send(Err(unavailable(seq))); break; }
                    }
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
    async fn get_task(&self, r: Request<TaskId>) -> Result<Response<TaskStatus>, Status> {
        self.0.touch();
        Ok(Response::new(self.status(&r.into_inner().task_id).await?))
    }
    async fn cancel_task(&self, r: Request<TaskId>) -> Result<Response<CancelTaskReply>, Status> {
        use cancel_task_reply::Disposition;
        let task_id = r.into_inner().task_id;
        self.0.touch();
        let (disposition, status) = if self.0.signal_cancel(&task_id) {
            (Disposition::SignalSent, None)
        } else {
            (Disposition::NotActive, Some(self.status(&task_id).await?))
        };
        Ok(Response::new(CancelTaskReply {
            task_id,
            disposition: disposition.into(),
            status,
        }))
    }
    async fn manage(&self, r: Request<ManageRequest>) -> Result<Response<ManageReply>, Status> {
        match r.into_inner().action.as_str() {
            "status" => {}
            "drain" => {
                self.0.drain();
            }
            "stop" => {
                self.0.cancel_all();
            }
            _ => return Err(Status::invalid_argument("INVALID_MANAGEMENT_ACTION")),
        };
        Ok(Response::new(ManageReply {
            state: if self.0.is_draining() {
                "draining"
            } else {
                "running"
            }
            .into(),
            active_tasks: self.0.active() as u32,
            graph_issues: self
                .0
                .graph_issues()
                .into_iter()
                .map(|i| GraphIssue {
                    target: i.target,
                    state: i.state,
                    reason: i.reason,
                    action: i.action,
                })
                .collect(),
        }))
    }
}
#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let default = default_home()?;
    if args.dev_mock_fixtures.is_some() {
        ensure!(
            args.home.is_some(),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::MockRequiresExplicitIsolatedHome,
                ""
            )
        );
    }
    let home = private_home(args.home.as_deref().unwrap_or(&default))?;
    if args.dev_mock_fixtures.is_some() {
        ensure!(
            home != default.canonicalize().unwrap_or(default),
            codeana_model::DomainError::new(codeana_model::ErrorCode::MockCannotUseDefaultHome, "")
        );
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(home.join("daemon.lock"))?;
    ensure!(
        lock.try_lock().is_ok(),
        codeana_model::DomainError::new(codeana_model::ErrorCode::DaemonAlreadyRunning, "")
    );
    let fixture = args
        .dev_mock_fixtures
        .map(|p| p.canonicalize())
        .transpose()?;
    let mode_path = home.join("mode");
    let mode = if fixture.is_some() {
        "mock-v1"
    } else {
        "production-v1"
    };
    if mode_path.exists() {
        ensure!(
            std::fs::read_to_string(&mode_path)? == mode,
            codeana_model::DomainError::new(codeana_model::ErrorCode::HomeModeMismatch, "")
        );
    } else {
        codeana_storage::durable_write(&mode_path, mode.as_bytes())?;
    }
    let generation = codeana_model::new_id("generation");
    let logger = LogWriter::start(&home, &generation);
    let daemon = Trace::default();
    let startup = Clock::start();
    daemon.event(
        "daemon_start",
        None,
        startup,
        json!({"detailed": diagnostics::detailed(), "mode": mode}),
    );
    let (worker_logs, worker_connections) = tokio::sync::mpsc::channel(64);
    let engine = Engine::with_worker_diagnostics(&home, fixture, generation, Some(worker_logs))
        .inspect_err(|error| {
            daemon.event(
                "daemon_start_failed",
                None,
                startup,
                json!({"code": diagnostics::safe_id(diagnostics::error_code(error))}),
            );
        })?;
    engine.maintenance();
    let port = std::env::var("CODEANA_PORT")
        .ok()
        .map(|s| s.parse::<u16>())
        .transpose()?
        .unwrap_or(0);
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
    let endpoint = Endpoint {
        address: format!("http://{}", listener.local_addr()?),
        token: format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        ),
        generation: engine.generation().into(),
        mock: engine.is_mock(),
        pid: std::process::id(),
        process_started: codeana_application::process_identity(std::process::id())?
            .context("PROCESS_STATE_UNAVAILABLE")?
            .0,
        build: std::env::current_exe()
            .ok()
            .map(|executable| codeana_application::DaemonBuild {
                executable,
                commit: env!("CODEANA_BUILD_COMMIT").into(),
                profile: env!("CODEANA_BUILD_PROFILE").into(),
            }),
    };
    codeana_storage::durable_write(&home.join("endpoint.json"), &serde_json::to_vec(&endpoint)?)?;
    let token = endpoint.token;
    let service = tonic::service::interceptor::InterceptedService::new(
        task_service_server::TaskServiceServer::new(Service(engine.clone()))
            .max_decoding_message_size(codeana_model::MAX_FRAME)
            .max_encoding_message_size(codeana_model::MAX_FRAME),
        move |request: Request<()>| {
            if request
                .metadata()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                != Some(token.as_str())
            {
                return Err(Status::unauthenticated("AUTH_REQUIRED"));
            }
            Ok(request)
        },
    );
    daemon.event("daemon_ready", None, startup, json!({"mode": mode}));
    eprintln!("codeana daemon ready: {} mode={mode}", endpoint.address);
    let shutdown = engine.shutdown_token();
    let worker_shutdown = shutdown.clone();
    let diagnostic_home = home.clone();
    let worker_receiver = tokio::spawn(async move {
        let started = async {
            codeana_storage::test_fault(&diagnostic_home, "worker_diagnostic_receiver")?;
            worker_diagnostics::serve(worker_connections, worker_shutdown).await
        };
        if let Err(error) = started.await {
            Trace::default().event(
                "worker_diagnostic_unavailable",
                None,
                Clock::start(),
                json!({"reason":"server", "code": diagnostics::error_code(&error)}),
            );
        }
    });
    let stop = engine.clone();
    tokio::spawn(async move {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("signal handler");
        tokio::select! {_=tokio::signal::ctrl_c()=>{},_=terminate.recv()=>{}}
        stop.stop_on_signal();
    });
    let served = Server::builder()
        .add_service(service)
        .add_service(hello_service_server::HelloServiceServer::new(Hello))
        .serve_with_incoming_shutdown(TcpListenerStream::new(listener), shutdown.cancelled());
    tokio::pin!(served);
    // Shutdown is signalled only after active work, including COMMIT, has drained.
    let served = tokio::select! {
        result = &mut served => result,
        _ = shutdown.cancelled() => tokio::time::timeout(std::time::Duration::from_secs(2),served).await.unwrap_or(Ok(())),
    };
    if !shutdown.is_cancelled() {
        engine.cancel_all();
        shutdown.cancelled().await;
    }
    engine.close_resident_resources().await;
    let _ = worker_receiver.await;
    daemon.event(
        "daemon_exit",
        None,
        startup,
        json!({"server_error": served.is_err(), "reason": engine.shutdown_reason()}),
    );
    drop(logger);
    if let Ok(bytes) = std::fs::read(home.join("endpoint.json"))
        && serde_json::from_slice::<Endpoint>(&bytes)
            .is_ok_and(|e| e.generation == engine.generation())
    {
        let _ = std::fs::remove_file(home.join("endpoint.json"));
    }
    served.context(codeana_model::DomainError::new(
        codeana_model::ErrorCode::GrpcServer,
        "",
    ))?;
    drop(lock);
    Ok(())
}

#[cfg(test)]
mod watch_tests {
    use super::*;
    use std::time::Duration;
    #[tokio::test]
    async fn slow_watcher_leaves_room_for_terminal_error() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        let shutdown = tokio_util::sync::CancellationToken::new();
        let send = || {
            send_watch(
                &tx,
                &shutdown,
                TaskEvent::default(),
                Duration::from_millis(5),
            )
        };
        assert!(send().await);
        assert!(!send().await);
        tx.try_send(Err(Status::failed_precondition(
            "TASK_TERMINAL_UNAVAILABLE",
        )))
        .unwrap();
        assert!(rx.recv().await.unwrap().is_ok());
        assert!(rx.recv().await.unwrap().is_err());
        shutdown.cancel();
        assert!(!send().await);
    }
}
