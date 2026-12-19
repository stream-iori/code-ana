//! Connection startup and capability checks for the authenticated daemon generation.
use anyhow::{Context, Result, bail, ensure};
use codeana_application::Endpoint;
use codeana_contracts::{
    diagnostics::{self, Clock},
    v1 as p,
};
use codeana_model::{DomainError, ErrorCode, Operation, SearchIn, TaskInput};
use p::task_service_client::TaskServiceClient;
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    net::SocketAddrV4,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::Path,
    time::Duration,
};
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

    pub(super) fn check_capabilities(
        &self,
        req: &TaskInput,
        reference_options: bool,
    ) -> Result<()> {
        if req.worktree_source.is_some() {
            self.require(
                codeana_contracts::WORKTREE_SOURCE_CAPABILITY,
                ErrorCode::DaemonQueryCapabilityUnsupported,
                codeana_contracts::WORKTREE_SOURCE_CAPABILITY,
            )?;
        }
        if req.delivery.format() == codeana_model::OutputFormat::CompactText {
            self.require_compact_output()?;
        }
        let budgeted_query = codeana_query_operation(req.command.operation);
        let runtime_candidates = req.command.operation == Operation::RuntimeImplementations
            || req
                .command
                .stages
                .iter()
                .any(|stage| stage.operation == Operation::RuntimeImplementations);
        let transitive_relations =
            req.command.transitive || req.command.stages.iter().any(|stage| stage.transitive);
        let dispatch_options = req.command.operation == Operation::Dispatch
            || req
                .command
                .stages
                .iter()
                .any(|s| s.operation == Operation::Dispatch);
        let analysis_world = !req.command.analysis_world.is_empty()
            || req
                .command
                .stages
                .iter()
                .any(|s| !s.analysis_world.is_empty());
        if budgeted_query
            || runtime_candidates
            || transitive_relations
            || dispatch_options
            || analysis_world
        {
            for (required, capability) in [
                (budgeted_query, "query-resources-v1"),
                (
                    codeana_model::VisibilityFilter::parse(&req.command.visibility)?
                        .is_some_and(codeana_model::VisibilityFilter::requires_extended_visibility),
                    codeana_contracts::EXTENDED_VISIBILITY_CAPABILITY,
                ),
                (
                    matches!(
                        req.command.operation,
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
                req.command.meta || req.command.stages.iter().any(|stage| stage.meta),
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
                !req.command.overview_section.is_empty() || req.command.overview_depth > 0,
                "overview-sections-v1",
                ErrorCode::DaemonOverviewSectionsUnsupported,
                "",
            ),
            (
                req.command.operation == Operation::SearchComments
                    || req.command.search_in != SearchIn::Names
                    || req
                        .command
                        .stages
                        .iter()
                        .any(|stage| stage.operation == Operation::SearchComments),
                "comment-search-v2",
                ErrorCode::UnsupportedCapability,
                "daemon comment-search-v2",
            ),
            (
                req.command.text_regex
                    || req.command.text_ignore_case
                    || req.command.text_context > 0,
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

fn open_runtime_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    // SAFETY: geteuid takes no pointers or arguments and has no caller preconditions.
    if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "invalid runtime file",
        ));
    }
    Ok(file)
}

fn read_endpoint(home: &Path) -> Result<Option<Endpoint>> {
    let started = diagnostics::client().map(|_| Clock::sync());
    let endpoint = (|| -> Result<Option<Endpoint>> {
        const LIMIT: u64 = 64 * 1024;
        let file = match open_runtime_file(&home.join("endpoint.json")) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).context(DomainError::new(
                    ErrorCode::InvalidLocalEndpoint,
                    "endpoint.json",
                ));
            }
        };
        let mut bytes = Vec::new();
        file.take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .context(DomainError::new(
                ErrorCode::InvalidLocalEndpoint,
                "read endpoint.json",
            ))?;
        ensure!(
            bytes.len() as u64 <= LIMIT,
            DomainError::new(
                ErrorCode::InvalidLocalEndpoint,
                "endpoint.json exceeds size limit"
            )
        );
        let endpoint = serde_json::from_slice(&bytes).map_err(|_| {
            DomainError::new(ErrorCode::InvalidLocalEndpoint, "malformed endpoint.json")
        })?;
        Ok(Some(endpoint))
    })();
    if let Some(clock) = started {
        diagnostics::client_event(
            "phase",
            Some("cli_discovery"),
            clock,
            serde_json::json!({"found": matches!(endpoint, Ok(Some(_)))}),
        );
    }
    endpoint
}

async fn try_connect(home: &Path) -> Result<Connection> {
    let endpoint =
        read_endpoint(home)?.context(DomainError::new(ErrorCode::DaemonUnavailable, ""))?;
    connect_endpoint(endpoint).await
}

async fn connect_endpoint(endpoint: Endpoint) -> Result<Connection> {
    ensure!(
        endpoint
            .address
            .strip_prefix("http://")
            .and_then(|address| address.parse::<SocketAddrV4>().ok())
            .is_some_and(
                |address| *address.ip() == std::net::Ipv4Addr::LOCALHOST && address.port() != 0
            ),
        DomainError::new(
            ErrorCode::InvalidLocalEndpoint,
            "expected a loopback endpoint"
        )
    );
    let transport = tonic::transport::Endpoint::from_shared(endpoint.address.clone())?
        .connect_timeout(Duration::from_secs(2));
    let mut client = client_phase("cli_connect", TaskServiceClient::connect(transport))
        .await?
        .max_decoding_message_size(codeana_model::MAX_FRAME);
    let mut request = authenticated(
        p::HandshakeRequest {
            protocol: codeana_model::DAEMON_PROTOCOL_VERSION,
        },
        &endpoint,
    )
    .map_err(|_| {
        DomainError::new(
            ErrorCode::InvalidLocalEndpoint,
            "invalid authentication metadata",
        )
    })?;
    request.set_timeout(Duration::from_secs(2));
    let hello = client_phase("cli_handshake", client.handshake(request))
        .await?
        .into_inner();
    ensure!(
        hello.protocol == codeana_model::DAEMON_PROTOCOL_VERSION,
        DomainError::new(ErrorCode::UnsupportedProtocol, "daemon handshake")
    );
    ensure!(
        hello.generation == endpoint.generation && hello.mock == endpoint.mock,
        codeana_model::DomainError::new(codeana_model::ErrorCode::StaleEndpoint, "")
    );
    Ok(Connection {
        client,
        endpoint,
        capabilities: hello.capabilities,
    })
}

pub(super) enum DaemonProbe {
    Stopped,
    Starting,
    Ready(Box<Connection>),
}

fn daemon_lock_held(home: &Path) -> Result<bool> {
    let lock = match open_runtime_file(&home.join("daemon.lock")) {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error).context("inspect daemon.lock"),
    };
    // The file owns the descriptor and dropping it releases the shared probe lock.
    match lock.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(error)) => Err(error).context("probe daemon.lock"),
    }
}

pub(super) fn verified_process(endpoint: &Endpoint) -> Result<Option<bool>> {
    if endpoint.pid == 0 || endpoint.process_started.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        codeana_application::process_identity(endpoint.pid)?
            .is_some_and(|(started, zombie)| !zombie && started == endpoint.process_started),
    ))
}

pub(super) async fn wait_for_exit(endpoint: &Endpoint, seconds: u64) -> Result<bool> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    loop {
        if verified_process(endpoint)? == Some(false) {
            return Ok(true);
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep_until(
            (tokio::time::Instant::now() + Duration::from_millis(100)).min(deadline),
        )
        .await;
    }
}

pub(super) async fn probe(home: &Path) -> Result<DaemonProbe> {
    probe_for_shutdown(home, 0).await
}

pub(super) async fn probe_for_shutdown(home: &Path, seconds: u64) -> Result<DaemonProbe> {
    let Some(home) = codeana_application::inspect_home(home)? else {
        return Ok(DaemonProbe::Stopped);
    };
    let Some(endpoint) = read_endpoint(&home)? else {
        return Ok(if daemon_lock_held(&home)? {
            DaemonProbe::Starting
        } else {
            DaemonProbe::Stopped
        });
    };
    match connect_endpoint(endpoint.clone()).await {
        Ok(connection) => Ok(DaemonProbe::Ready(Box::new(connection))),
        Err(error) if refuses_start(&error) => Err(error),
        Err(error) => {
            // During drain the transport closes before resources and the lock are released.
            // Only wait for the captured generation. Never send stop to its replacement.
            if seconds > 0
                && verified_process(&endpoint)? == Some(true)
                && daemon_lock_held(&home)?
                && wait_for_exit(&endpoint, seconds).await?
            {
                return Ok(DaemonProbe::Stopped);
            }
            if verified_process(&endpoint)? == Some(false) {
                // A graceful shutdown removes its endpoint before releasing the lock.
                if read_endpoint(&home)?.is_none() && !daemon_lock_held(&home)? {
                    return Ok(DaemonProbe::Stopped);
                }
                bail!(DomainError::new(
                    ErrorCode::StaleEndpoint,
                    "recorded daemon process exited"
                ));
            }
            Err(error).context(DomainError::new(
                ErrorCode::DaemonUnavailable,
                "daemon endpoint is unreachable",
            ))
        }
    }
}

fn refuses_start(error: &anyhow::Error) -> bool {
    error.downcast_ref::<tonic::Status>().is_some_and(|status| {
        matches!(
            status.code(),
            tonic::Code::FailedPrecondition
                | tonic::Code::Unauthenticated
                | tonic::Code::PermissionDenied
        )
    }) || error.downcast_ref::<DomainError>().is_some_and(|error| {
        matches!(
            error.code,
            ErrorCode::StaleEndpoint
                | ErrorCode::InvalidLocalEndpoint
                | ErrorCode::UnsupportedProtocol
        )
    })
}

pub(super) async fn connect(home: &Path, start: bool) -> Result<Connection> {
    match try_connect(home).await {
        Ok(connection) => return Ok(connection),
        Err(error) if refuses_start(&error) => return Err(error),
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
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        match try_connect(home).await {
            Ok(connection) => return Ok(connection),
            Err(error) if refuses_start(&error) => return Err(error),
            Err(_) => {}
        }
        if let Some(status) = child.try_wait()?
            && !status.success()
            && !daemon_lock_held(home)?
        {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_lock_probe_distinguishes_an_idle_home_and_the_daemon_owner() -> Result<()> {
        let home = tempfile::tempdir()?;
        assert!(!daemon_lock_held(home.path())?);
        let lock = File::create(home.path().join("daemon.lock"))?;
        lock.try_lock()?;
        assert!(daemon_lock_held(home.path())?);
        drop(lock);
        assert!(!daemon_lock_held(home.path())?);
        Ok(())
    }

    #[tokio::test]
    async fn legacy_daemon_needs_upgrade_only_for_extended_visibility() -> Result<()> {
        let mut conn = Connection {
            client: TaskServiceClient::new(
                Channel::from_static("http://127.0.0.1:1").connect_lazy(),
            ),
            endpoint: Endpoint {
                address: String::new(),
                token: String::new(),
                generation: String::new(),
                mock: false,
                pid: 0,
                process_started: String::new(),
                build: None,
            },
            capabilities: vec!["query-resources-v1".into(), "call-recursion-v1".into()],
        };
        for operation in [Operation::SearchCode, Operation::Pipeline] {
            for value in [
                "",
                "public",
                "protected",
                "private",
                "package",
                "package-private",
            ] {
                conn.check_capabilities(
                    &TaskInput {
                        command: codeana_model::OperationArgs {
                            operation,
                            visibility: value.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                    false,
                )?;
            }
            for value in ["crate", "restricted", "module", "namespace", "local"] {
                let req = TaskInput {
                    command: codeana_model::OperationArgs {
                        operation,
                        visibility: value.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let err = conn.check_capabilities(&req, false).unwrap_err();
                assert_eq!(
                    err.downcast_ref::<DomainError>().unwrap().code,
                    ErrorCode::DaemonQueryCapabilityUnsupported
                );
                conn.capabilities
                    .push(codeana_contracts::EXTENDED_VISIBILITY_CAPABILITY.into());
                conn.check_capabilities(&req, false)?;
                conn.capabilities.pop();
            }
        }
        Ok(())
    }
}
