use codeana_application::Endpoint;
use codeana_contracts::v1::{
    CancelTaskReply, HandshakeReply, HandshakeRequest, ManageReply, ManageRequest, QueryEnd,
    QueryFrame, QueryInput, TaskAccepted, TaskEvent, TaskId, TaskRequest, TaskStatus, WatchRequest,
    query_frame, query_input, task_service_server,
};
use codeana_model::DAEMON_PROTOCOL_VERSION;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::{Request, Response, Status};

#[derive(Clone)]
struct Daemon {
    handshakes: Arc<AtomicUsize>,
    submissions: Arc<AtomicUsize>,
    capabilities: Vec<String>,
    reject_protocol: bool,
    query_frames: Option<Vec<Result<QueryFrame, Status>>>,
}

#[tonic::async_trait]
impl task_service_server::TaskService for Daemon {
    async fn handshake(
        &self,
        request: Request<HandshakeRequest>,
    ) -> Result<Response<HandshakeReply>, Status> {
        assert_eq!(request.into_inner().protocol, DAEMON_PROTOCOL_VERSION);
        self.handshakes.fetch_add(1, Ordering::Relaxed);
        if self.reject_protocol {
            return Err(Status::failed_precondition("UNSUPPORTED_PROTOCOL"));
        }
        Ok(Response::new(HandshakeReply {
            protocol: DAEMON_PROTOCOL_VERSION,
            generation: "test-generation".into(),
            mock: false,
            capabilities: self.capabilities.clone(),
        }))
    }

    async fn submit_task(&self, _: Request<TaskRequest>) -> Result<Response<TaskAccepted>, Status> {
        Err(Status::unimplemented("unexpected durable submission"))
    }

    type QueryStream = ReceiverStream<Result<QueryFrame, Status>>;

    async fn query(
        &self,
        request: Request<QueryInput>,
    ) -> Result<Response<Self::QueryStream>, Status> {
        self.submissions.fetch_add(1, Ordering::Relaxed);
        if matches!(request.into_inner().plan, Some(query_input::Plan::Batch(_))) {
            return Err(Status::failed_precondition("TEST_BATCH_REACHED"));
        }
        let Some(frames) = &self.query_frames else {
            return Err(Status::failed_precondition("TEST_QUERY_REACHED"));
        };
        let (sender, receiver) = tokio::sync::mpsc::channel(frames.len().max(1));
        for frame in frames {
            let _ = sender.send(frame.clone()).await;
        }
        Ok(Response::new(ReceiverStream::new(receiver)))
    }

    type WatchTaskStream = ReceiverStream<Result<TaskEvent, Status>>;

    async fn watch_task(
        &self,
        _: Request<WatchRequest>,
    ) -> Result<Response<Self::WatchTaskStream>, Status> {
        Err(Status::unimplemented("unexpected watch"))
    }

    async fn get_task(&self, _: Request<TaskId>) -> Result<Response<TaskStatus>, Status> {
        Err(Status::unimplemented("unexpected get"))
    }
    async fn cancel_task(&self, _: Request<TaskId>) -> Result<Response<CancelTaskReply>, Status> {
        Err(Status::unimplemented("unexpected cancel"))
    }

    async fn manage(&self, _: Request<ManageRequest>) -> Result<Response<ManageReply>, Status> {
        Err(Status::unimplemented("unexpected manage"))
    }
}

#[tokio::test]
async fn checks_all_command_capabilities_with_one_handshake() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let spec = temp.path().join("queries.txt");
    std::fs::write(&spec, "search-comments method\nreferences --from entity\n")?;
    let pipeline = ["query", "pipeline", spec.to_str().unwrap()];
    let comments = ["search", "comments", "method"];
    let extended_filter = ["search", "code", "--visibility", "crate"];
    let package_alias = ["search", "code", "--visibility", "package-private"];
    let worktree_source = ["source", "--path", "README.md", "--lines", "1:3"];
    let batch = temp.path().join("batch.json");
    std::fs::write(
        &batch,
        r#"{"branches":[{"name":"method","operation":"resolve","selector":"method"}]}"#,
    )?;
    let batch = ["query", "batch", batch.to_str().unwrap()];
    let batch_json = [batch[0], batch[1], batch[2], "--json"];
    let complete = [
        "query-resources-v1",
        "call-recursion-v1",
        "reference-options-v1",
        "comment-search-v2",
    ];
    let without_references = [
        "query-resources-v1",
        "call-recursion-v1",
        "comment-search-v2",
    ];
    for (arguments, capabilities, expected, expected_submissions) in [
        (
            comments.as_slice(),
            complete.as_slice(),
            "TEST_QUERY_REACHED",
            1,
        ),
        (
            extended_filter.as_slice(),
            complete.as_slice(),
            codeana_contracts::EXTENDED_VISIBILITY_CAPABILITY,
            0,
        ),
        (
            extended_filter.as_slice(),
            &[
                "query-resources-v1",
                codeana_contracts::EXTENDED_VISIBILITY_CAPABILITY,
            ],
            "TEST_QUERY_REACHED",
            1,
        ),
        (
            package_alias.as_slice(),
            complete.as_slice(),
            "TEST_QUERY_REACHED",
            1,
        ),
        (
            pipeline.as_slice(),
            complete.as_slice(),
            "TEST_QUERY_REACHED",
            1,
        ),
        (
            pipeline.as_slice(),
            without_references.as_slice(),
            "DAEMON_REFERENCE_OPTIONS_UNSUPPORTED",
            0,
        ),
        (
            worktree_source.as_slice(),
            &[
                "query-resources-v1",
                codeana_contracts::WORKTREE_SOURCE_CAPABILITY,
            ],
            "TEST_QUERY_REACHED",
            1,
        ),
        (
            worktree_source.as_slice(),
            &["query-resources-v1"],
            codeana_contracts::WORKTREE_SOURCE_CAPABILITY,
            0,
        ),
        (
            batch.as_slice(),
            &[
                codeana_contracts::QUERY_BATCH_CAPABILITY,
                codeana_contracts::COMPACT_OUTPUT_CAPABILITY,
            ],
            "TEST_BATCH_REACHED",
            1,
        ),
        (
            batch.as_slice(),
            &[codeana_contracts::QUERY_BATCH_CAPABILITY],
            "compact-output-v1",
            0,
        ),
        (
            batch_json.as_slice(),
            &[codeana_contracts::QUERY_BATCH_CAPABILITY],
            "TEST_BATCH_REACHED",
            1,
        ),
        (batch.as_slice(), &[], "query-batch-v3", 0),
    ] {
        let daemon = Daemon {
            handshakes: Arc::new(AtomicUsize::new(0)),
            submissions: Arc::new(AtomicUsize::new(0)),
            capabilities: capabilities
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
            reject_protocol: false,
            query_frames: None,
        };
        let output = run_cli(&daemon, temp.path(), arguments).await?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && stderr.contains(expected),
            "{arguments:?}: status={}, stderr={stderr}",
            output.status
        );
        assert_eq!(
            daemon.handshakes.load(Ordering::Relaxed),
            1,
            "{arguments:?}"
        );
        assert_eq!(
            daemon.submissions.load(Ordering::Relaxed),
            expected_submissions,
            "{arguments:?}"
        );
    }
    Ok(())
}

async fn run_cli(
    daemon: &Daemon,
    home: &std::path::Path,
    arguments: &[&str],
) -> anyhow::Result<std::process::Output> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
    let endpoint = Endpoint {
        address: format!("http://{}", listener.local_addr()?),
        token: "test-token".into(),
        generation: "test-generation".into(),
        mock: false,
        pid: std::process::id(),
        process_started: String::new(),
        build: None,
    };
    std::fs::write(home.join("endpoint.json"), serde_json::to_vec(&endpoint)?)?;
    let server = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(task_service_server::TaskServiceServer::new(daemon.clone()))
            .serve_with_incoming(TcpListenerStream::new(listener)),
    );
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_codeana-cli"));
    command.kill_on_drop(true).arg("--home").arg(home);
    if arguments.first() != Some(&"daemon") {
        command.arg("--project").arg(home);
    }
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        command.args(arguments).output(),
    )
    .await;
    server.abort();
    Ok(output??)
}

#[tokio::test]
async fn daemon_probe_preserves_an_authenticated_protocol_error() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let daemon = Daemon {
        handshakes: Arc::new(AtomicUsize::new(0)),
        submissions: Arc::new(AtomicUsize::new(0)),
        capabilities: vec![],
        reject_protocol: true,
        query_frames: None,
    };
    let output = run_cli(&daemon, home.path(), &["daemon", "status"]).await?;
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("UNSUPPORTED_PROTOCOL"));
    assert!(output.stdout.is_empty());
    assert!(!home.path().join("catalog.db").exists());
    Ok(())
}

#[tokio::test]
async fn foreground_waits_for_valid_terminal_and_closed_transport() -> anyhow::Result<()> {
    use codeana_contracts::{query_delivery, terminal};
    use codeana_model::{Output, PUBLIC_PROJECTION_VERSION, TaskResult};

    let temp = tempfile::tempdir()?;
    let mut result = TaskResult::success(Output::default());
    result.output.delivery.projection_version = PUBLIC_PROJECTION_VERSION;
    let bytes = b"exact answer\r\nend\n";
    let chunk = QueryFrame {
        body: Some(query_frame::Body::Chunk(query_delivery::encode(0, bytes))),
    };
    let end = QueryFrame {
        body: Some(query_frame::Body::End(QueryEnd {
            terminal: Some(terminal(&result)),
            decoded_len: bytes.len() as u64,
        })),
    };
    let mut frames = vec![
        (vec![Ok(chunk.clone()), Ok(end.clone())], false, ""),
        (vec![Ok(chunk.clone())], false, "EVENT_STREAM_INTERRUPTED"),
        (
            vec![Ok(chunk.clone()), Ok(end.clone()), Ok(chunk.clone())],
            false,
            "EVENT_STREAM_INTERRUPTED",
        ),
        (
            vec![
                Ok(chunk),
                Ok(end),
                Err(Status::unavailable("test aborted transport")),
            ],
            false,
            "test aborted transport",
        ),
    ];
    frames.push((vec![], true, "UNSUPPORTED_PROTOCOL"));
    for (query_frames, reject_protocol, error) in frames {
        let daemon = Daemon {
            handshakes: Arc::new(AtomicUsize::new(0)),
            submissions: Arc::new(AtomicUsize::new(0)),
            capabilities: vec!["query-resources-v1".into()],
            reject_protocol,
            query_frames: Some(query_frames),
        };
        let output = run_cli(&daemon, temp.path(), &["resolve", "main"]).await?;
        if error.is_empty() {
            assert_eq!(output.stdout, bytes);
            assert!(output.status.success());
        } else {
            assert!(output.stdout.is_empty());
            assert!(!output.status.success());
            assert!(
                String::from_utf8_lossy(&output.stderr).contains(error),
                "{output:?}"
            );
        }
        assert_eq!(
            daemon.submissions.load(Ordering::Relaxed),
            usize::from(!reject_protocol)
        );
    }
    Ok(())
}
