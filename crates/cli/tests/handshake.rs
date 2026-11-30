use codeana_application::Endpoint;
use codeana_contracts::v1::*;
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
}

#[tonic::async_trait]
impl task_service_server::TaskService for Daemon {
    async fn handshake(
        &self,
        request: Request<HandshakeRequest>,
    ) -> Result<Response<HandshakeReply>, Status> {
        assert_eq!(request.into_inner().protocol, DAEMON_PROTOCOL_VERSION);
        self.handshakes.fetch_add(1, Ordering::Relaxed);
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

    async fn query(&self, _: Request<TaskRequest>) -> Result<Response<Self::QueryStream>, Status> {
        self.submissions.fetch_add(1, Ordering::Relaxed);
        Err(Status::failed_precondition("TEST_QUERY_REACHED"))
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
    async fn query_batch(
        &self,
        _: Request<QueryBatchRequest>,
    ) -> Result<Response<QueryBatchReply>, Status> {
        self.submissions.fetch_add(1, Ordering::Relaxed);
        Err(Status::failed_precondition("TEST_BATCH_REACHED"))
    }

    async fn cancel_task(&self, _: Request<TaskId>) -> Result<Response<TaskStatus>, Status> {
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
    let pipeline = ["pipeline", spec.to_str().unwrap()];
    let comments = ["search-comments", "method"];
    let batch = temp.path().join("batch.json");
    std::fs::write(
        &batch,
        r#"{"branches":[{"name":"method","operation":"resolve","selector":"method"}]}"#,
    )?;
    let batch = ["query-batch", batch.to_str().unwrap()];
    let batch_json = [batch[0], batch[1], "--format", "json"];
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
        (batch.as_slice(), &[], "query-batch-v2", 0),
    ] {
        let daemon = Daemon {
            handshakes: Arc::new(AtomicUsize::new(0)),
            submissions: Arc::new(AtomicUsize::new(0)),
            capabilities: capabilities
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
        };
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let endpoint = Endpoint {
            address: format!("http://{}", listener.local_addr()?),
            token: "test-token".into(),
            generation: "test-generation".into(),
            mock: false,
            pid: std::process::id(),
            process_started: String::new(),
        };
        std::fs::write(
            temp.path().join("endpoint.json"),
            serde_json::to_vec(&endpoint)?,
        )?;
        let server = tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(task_service_server::TaskServiceServer::new(daemon.clone()))
                .serve_with_incoming(TcpListenerStream::new(listener)),
        );
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            tokio::process::Command::new(env!("CARGO_BIN_EXE_codeana-cli"))
                .kill_on_drop(true)
                .arg("--home")
                .arg(temp.path())
                .arg("--project")
                .arg(temp.path())
                .args(arguments)
                .output(),
        )
        .await;
        server.abort();
        let output = output??;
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
