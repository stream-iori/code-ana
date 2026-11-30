//! Connection startup and capability checks for the authenticated daemon generation.
use anyhow::{Context, Result, bail, ensure};
use codeana_application::Endpoint;
use codeana_contracts::{
    diagnostics::{self, Clock},
    v1 as p,
};
use codeana_model::{DomainError, ErrorCode, Operation, Request, SearchIn};
use p::task_service_client::TaskServiceClient;
use std::{os::unix::process::CommandExt, path::Path, time::Duration};
use tonic::{metadata::MetadataValue, transport::Channel};

pub(super) struct Connection {
    pub(super) client: TaskServiceClient<Channel>,
    pub(super) endpoint: Endpoint,
    capabilities: Vec<String>,
}

impl Connection {
    pub(super) fn require_compact_output(&self) -> Result<()> {
        self.require(
            codeana_contracts::COMPACT_OUTPUT_CAPABILITY,
            ErrorCode::DaemonQueryCapabilityUnsupported,
            codeana_contracts::COMPACT_OUTPUT_CAPABILITY,
        )
    }

    pub(super) fn check_capabilities(&self, req: &Request, reference_options: bool) -> Result<()> {
        if req.delivery.format() == codeana_model::OutputFormat::CompactText {
            self.require_compact_output()?;
        }
        let budgeted_query = codeana_query_operation(req.operation);
        let runtime_candidates = req.operation == Operation::RuntimeImplementations
            || req
                .stages
                .iter()
                .any(|stage| stage.operation == Operation::RuntimeImplementations);
        let transitive_relations =
            req.transitive || req.stages.iter().any(|stage| stage.transitive);
        let dispatch_options = req.operation == Operation::Dispatch
            || req
                .stages
                .iter()
                .any(|s| s.operation == Operation::Dispatch);
        let analysis_world = !req.analysis_world.is_empty()
            || req.stages.iter().any(|s| !s.analysis_world.is_empty());
        if budgeted_query
            || runtime_candidates
            || transitive_relations
            || dispatch_options
            || analysis_world
        {
            for (required, capability) in [
                (budgeted_query, "query-resources-v1"),
                (
                    matches!(
                        req.operation,
                        Operation::Calls | Operation::Pipeline | Operation::Trace
                    ),
                    "call-recursion-v1",
                ),
                (runtime_candidates, "runtime-implementations-v1"),
                (transitive_relations, "relation-transitive-v1"),
                (dispatch_options, "java-dispatch-v1"),
                (analysis_world, "java-analysis-world-v1"),
            ] {
                if required {
                    self.require(
                        capability,
                        ErrorCode::DaemonQueryCapabilityUnsupported,
                        capability,
                    )?;
                }
            }
        }
        for (required, capability, code, detail) in [
            (
                req.meta || req.stages.iter().any(|stage| stage.meta),
                "annotations-meta-v1",
                ErrorCode::DaemonAnnotationsMetaUnsupported,
                "",
            ),
            (
                reference_options,
                "reference-options-v1",
                ErrorCode::DaemonReferenceOptionsUnsupported,
                "",
            ),
            (
                !req.overview_section.is_empty() || req.overview_depth > 0,
                "overview-sections-v1",
                ErrorCode::DaemonOverviewSectionsUnsupported,
                "",
            ),
            (
                req.operation == Operation::SearchComments
                    || req.search_in != SearchIn::Names
                    || req
                        .stages
                        .iter()
                        .any(|stage| stage.operation == Operation::SearchComments),
                "comment-search-v2",
                ErrorCode::UnsupportedCapability,
                "daemon comment-search-v2",
            ),
            (
                req.text_regex || req.text_ignore_case || req.text_context > 0,
                "text-search-options-v1",
                ErrorCode::DaemonTextOptionsUnsupported,
                "",
            ),
        ] {
            if required {
                self.require(capability, code, detail)?;
            }
        }
        Ok(())
    }

    pub(super) fn require(&self, capability: &str, code: ErrorCode, detail: &str) -> Result<()> {
        ensure!(
            self.capabilities.iter().any(|item| item == capability),
            DomainError::new(code, detail)
        );
        Ok(())
    }
}

pub(super) fn authenticated<T>(value: T, e: &Endpoint) -> Result<tonic::Request<T>> {
    let mut r = tonic::Request::new(value);
    r.metadata_mut()
        .insert("authorization", MetadataValue::try_from(&e.token)?);
    if let Some(trace_id) = diagnostics::client().and_then(|trace| trace.trace_id.as_deref()) {
        r.metadata_mut().insert(
            diagnostics::TRACE_HEADER,
            MetadataValue::try_from(trace_id)?,
        );
    }
    Ok(r)
}

pub(super) async fn client_phase<F: Future>(name: &'static str, future: F) -> F::Output {
    let started = diagnostics::client().map(|_| Clock::start());
    let value = future.await;
    if let Some(clock) = started {
        diagnostics::client_event("phase", Some(name), clock, serde_json::Value::Null);
    }
    value
}

async fn try_connect(home: &Path) -> Result<Connection> {
    let started = diagnostics::client().map(|_| Clock::sync());
    let endpoint = std::fs::read(home.join("endpoint.json"))
        .map_err(anyhow::Error::from)
        .and_then(|bytes| Ok(serde_json::from_slice::<Endpoint>(&bytes)?));
    if let Some(clock) = started {
        diagnostics::client_event(
            "phase",
            Some("cli_discovery"),
            clock,
            serde_json::json!({"found": endpoint.is_ok()}),
        );
    }
    let endpoint = endpoint?;
    ensure!(
        endpoint.address.starts_with("http://127.0.0.1:"),
        codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidLocalEndpoint, "")
    );
    let mut client = client_phase(
        "cli_connect",
        TaskServiceClient::connect(endpoint.address.clone()),
    )
    .await?
    .max_decoding_message_size(codeana_model::MAX_FRAME);
    let hello = client_phase(
        "cli_handshake",
        client.handshake(authenticated(
            p::HandshakeRequest {
                protocol: codeana_model::DAEMON_PROTOCOL_VERSION,
            },
            &endpoint,
        )?),
    )
    .await?
    .into_inner();
    ensure!(
        hello.protocol == codeana_model::DAEMON_PROTOCOL_VERSION
            && hello.generation == endpoint.generation
            && hello.mock == endpoint.mock,
        codeana_model::DomainError::new(codeana_model::ErrorCode::StaleEndpoint, "")
    );
    Ok(Connection {
        client,
        endpoint,
        capabilities: hello.capabilities,
    })
}
pub(super) async fn connect(home: &Path, start: bool) -> Result<Connection> {
    match try_connect(home).await {
        Ok(connection) => return Ok(connection),
        Err(error)
            if error.downcast_ref::<tonic::Status>().is_some_and(|status| {
                matches!(
                    status.code(),
                    tonic::Code::FailedPrecondition
                        | tonic::Code::Unauthenticated
                        | tonic::Code::PermissionDenied
                )
            }) =>
        {
            return Err(error);
        }
        Err(error)
            if error
                .downcast_ref::<codeana_model::DomainError>()
                .is_some_and(|error| {
                    matches!(
                        error.code,
                        codeana_model::ErrorCode::StaleEndpoint
                            | codeana_model::ErrorCode::InvalidLocalEndpoint
                    )
                }) =>
        {
            return Err(error);
        }
        Err(_) => {}
    }
    ensure!(
        start,
        codeana_model::DomainError::new(codeana_model::ErrorCode::DaemonUnavailable, "")
    );
    ensure!(
        !std::fs::read_to_string(home.join("mode")).is_ok_and(|s| s == "mock-v1"),
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::MockDaemonStopped,
            "restart explicitly with --dev-mock-fixtures".to_string()
        )
    );
    let binary = std::env::current_exe()?.with_file_name("codeana-daemon");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("daemon.log"))?;
    let mut child = std::process::Command::new(binary)
        .arg("--home")
        .arg(home)
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .spawn()
        .context(codeana_model::DomainError::new(
            codeana_model::ErrorCode::DaemonNotInstalled,
            "",
        ))?;
    for _ in 0..100 {
        if let Ok(c) = try_connect(home).await {
            return Ok(c);
        }
        if let Some(status) = child.try_wait()?
            && !status.success()
        {
            // A concurrent CLI may have won the singleton lock.
            tokio::time::sleep(Duration::from_millis(100)).await;
            if let Ok(c) = try_connect(home).await {
                return Ok(c);
            }
            bail!(codeana_model::DomainError::new(
                codeana_model::ErrorCode::DaemonStartFailed,
                format!("exit={status}; see {}/daemon.log", home.display())
            ));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!(codeana_model::DomainError::new(
        codeana_model::ErrorCode::DaemonStartTimeout,
        ""
    ))
}
fn codeana_query_operation(operation: Operation) -> bool {
    matches!(
        operation,
        Operation::Resolve
            | Operation::SearchCode
            | Operation::SearchComments
            | Operation::Structure
            | Operation::Calls
            | Operation::CallSites
            | Operation::References
            | Operation::Source
            | Operation::Annotations
            | Operation::TypeRelations
            | Operation::CallableRelations
            | Operation::RuntimeImplementations
            | Operation::Dispatch
            | Operation::Trace
            | Operation::Overview
            | Operation::SearchText
            | Operation::Pipeline
    )
}
