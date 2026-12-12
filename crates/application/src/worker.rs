use anyhow::{Context, Result, bail, ensure};
use codeana_graph_io::archive::{Builder as GraphArchiveBuilder, GraphArchive};
pub struct SpooledAnalysis {
    pub header: AnalysisHeader,
    pub records: GraphArchive,
}
#[derive(Clone, Copy)]
pub enum Language<'a> {
    Java(Option<&'a super::java::PreparedJava>),
    Rust(&'a w::RustConfig),
    Python(&'a w::PythonConfig),
    TypeScript(&'a crate::typescript_inputs::TypeScriptInput),
}

pub(super) struct BackendSpec {
    producer: &'static str,
    pub executable: &'static str,
    pub incremental: bool,
}

pub(super) fn backend_spec(backend: AnalysisBackend) -> BackendSpec {
    match backend {
        AnalysisBackend::Java => BackendSpec {
            producer: "javac-v3",
            executable: "codeana-java-worker",
            incremental: true,
        },
        AnalysisBackend::Rust => BackendSpec {
            producer: codeana_model::rust::PRODUCER,
            executable: "codeana-rust-worker",
            incremental: true,
        },
        AnalysisBackend::Python => BackendSpec {
            producer: codeana_model::python::PRODUCER,
            executable: "codeana-python-worker",
            incremental: false,
        },
        AnalysisBackend::TypeScript => BackendSpec {
            producer: codeana_model::typescript::PRODUCER,
            executable: "codeana-typescript-worker",
            incremental: false,
        },
    }
}
pub(super) struct LaunchSpec<'a> {
    pub fixtures: Option<&'a Path>,
    pub language: Language<'a>,
    pub checkout: &'a Path,
    pub manifest: &'a Manifest,
    pub inputs: crate::supervisor::InputLease,
    pub publication: Publication<'a>,
    pub diagnostics: Option<&'a crate::worker_diagnostics::Incoming>,
}
pub(super) struct Publication<'a> {
    pub previous: &'a [SourceUnit],
    pub modules: Vec<String>,
}
use codeana_contracts::{envelope, map, worker as w, worker::envelope::Body};
use codeana_model::*;
use codeana_worker_runtime::write_frame;
use std::{
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::Path,
    time::Duration,
};
use tokio::{net::UnixStream, process::Command};
use tokio_util::sync::CancellationToken;
// A Java Ack also releases the native task and atomically persists bounded derived
// artifacts. The cache lock alone may wait five seconds; the old two-second IPC
// deadline killed healthy workers after a successful publication.
const JAVA_ACK_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, serde::Serialize)]
pub(super) struct WorkerProgress {
    stage: String,
    phase_ms: std::collections::BTreeMap<String, u64>,
    stream: Option<codeana_graph_io::stream::StreamSummary>,
}
impl WorkerProgress {
    fn observe_phase(&mut self, log: &[u8]) {
        for line in String::from_utf8_lossy(log).lines() {
            if let Some(timing) = line
                .strip_prefix("codeana-rust-timing ")
                .or_else(|| line.strip_prefix("codeana-python-timing "))
                && let Some((name, value)) = timing.split_once('=')
                && let Ok(value) = value.parse::<u64>()
            {
                self.phase_ms.insert(name.into(), value);
            }
            if let Some(summary) = line.strip_prefix("codeana-rust-stream ")
                && let Ok(value) = serde_json::from_str(summary)
            {
                self.stream = Some(value);
            }
            if let Some(phase) = line
                .strip_prefix("codeana-rust-phase=")
                .or_else(|| line.strip_prefix("codeana-python-phase="))
                .or_else(|| line.strip_prefix("codeana-typescript-phase="))
                && matches!(
                    phase,
                    "backend_run"
                        | "backend_facts"
                        | "analyze"
                        | "inputs"
                        | "database_load"
                        | "declarations"
                        | "bindings"
                        | "archive"
                        | "transport"
                        | "incremental"
                        | "records"
                )
            {
                self.stage = phase.to_owned();
            }
        }
    }
}

async fn receive_ack(
    ipc: &mut UnixStream,
    attempt: &str,
    revision: &str,
    timeout: Duration,
) -> Result<()> {
    let mut reader = codeana_worker_runtime::FrameReader::default();
    let frame = tokio::time::timeout(timeout, reader.next_control(ipc)).await??;
    ensure!(
        frame.attempt == attempt,
        codeana_model::DomainError::new(codeana_model::ErrorCode::AckAttemptMismatch, "")
    );
    match frame.body {
        Some(Body::Acked(acked)) => {
            ensure!(
                acked.revision == revision,
                codeana_model::DomainError::new(codeana_model::ErrorCode::AckRevisionMismatch, "")
            );
        }
        Some(Body::Failure(failure)) => bail!(DomainError::adapter(failure.code, failure.message)),
        _ => bail!(codeana_model::DomainError::new(
            codeana_model::ErrorCode::ExpectedAcked,
            ""
        )),
    }
    Ok(())
}
struct AttemptLog {
    trace: codeana_contracts::diagnostics::Trace,
    clock: codeana_contracts::diagnostics::Clock,
    process_group: u32,
    backend: AnalysisBackend,
    unit: Option<String>,
    attempt: String,
    outcome: &'static str,
}

impl Drop for AttemptLog {
    fn drop(&mut self) {
        self.trace.event(
            "worker_attempt",
            Some("analyze"),
            self.clock,
            serde_json::json!({
                "backend": self.backend.as_str(), "unit": self.unit, "attempt": self.attempt,
                "process_group": self.process_group, "outcome": self.outcome,
                "physical_io_bytes": null, "os_schedule_wait_ns": null,
            }),
        );
    }
}

pub struct Worker {
    previous_sources: Vec<SourceUnit>,
    publication_modules: Vec<String>,
    fixture: bool,
    deadline: Option<std::time::Instant>,
    child: crate::supervisor::Process,
    stopped: bool,
    process_group: u32,
    command: String,
    ipc: UnixStream,
    diagnostic_peer: Option<std::sync::Arc<crate::worker_diagnostics::Peer>>,
    frame_reader: codeana_worker_runtime::FrameReader,
    logs: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    log_task: tokio::task::JoinHandle<()>,
    pub attempt: String,
    pub context: BuildContext,
}
#[cfg(test)]
async fn terminate_group(
    child: &mut tokio::process::Child,
    process_group: u32,
) -> std::io::Result<std::process::ExitStatus> {
    // SAFETY: this group is the group assigned to the supervised child at launch.
    let result = unsafe { libc::kill(-(process_group as i32), libc::SIGKILL) };
    if result != 0 {
        let error = std::io::Error::last_os_error();
        // Darwin may report EPERM when the group consists only of its zombie leader.
        // Ignore that case only after a non-reaping observation of our owned child's exit;
        // permission errors for a live leader remain cleanup failures.
        let exited = error.raw_os_error() == Some(libc::EPERM)
            && child
                .id()
                .is_some_and(|pid| exited_without_reaping(pid).unwrap_or(false));
        if error.raw_os_error() != Some(libc::ESRCH) && !exited {
            return Err(error);
        }
    }
    child.wait().await
}

/// Observe an owned child's exit without releasing the PID before descendant cleanup.
pub(super) fn exited_without_reaping(pid: u32) -> std::io::Result<bool> {
    // SAFETY: waitid initializes siginfo; WNOHANG makes this a nonblocking observation,
    // WNOWAIT leaves the owned child waitable by Tokio after its group is terminated.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    loop {
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            return Ok(unsafe { info.si_pid() } != 0);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(peer) = &self.diagnostic_peer {
            peer.closed.cancel();
        }

        self.log_task.abort();
    }
}
impl Worker {
    pub(super) fn supports_batches(&self) -> bool {
        self.context
            .capabilities
            .iter()
            .any(|cap| cap == codeana_worker_runtime::checkpoint::CAPABILITY)
    }
    pub fn record_origin(&self) -> Result<codeana_graph_io::records::Origin> {
        if self.fixture {
            Ok(codeana_graph_io::records::Origin::Fixture)
        } else {
            Ok(codeana_graph_io::records::Origin::Unit(
                std::sync::Arc::new(self.context.unit.clone()),
            ))
        }
    }
    fn observed_exit(&mut self) {
        // Once reaped, the old PID/PGID can be reused. Never signal or monitor it again.
        self.stopped = true;

        self.child.release_inputs();

        self.log_task.abort();
    }

    /// Hold task input guards until the owned process has actually been reaped.
    pub(super) async fn shutdown(&mut self) -> Result<()> {
        if self.stopped {
            return Ok(());
        }
        self.log_task.abort();
        self.child.shutdown().await?;
        self.observed_exit();
        Ok(())
    }

    pub(super) async fn start_language(
        spec: LaunchSpec<'_>,
        cancel: &CancellationToken,
        unit: &AnalysisUnitId,
        deadline: Option<std::time::Instant>,
    ) -> Result<Self> {
        let LaunchSpec {
            fixtures,
            language,
            checkout,
            manifest,
            inputs,
            publication,
            diagnostics,
        } = spec;
        crate::supervisor::admit_launch()?;
        let java = match language {
            Language::Java(j) => j,
            _ => None,
        };
        let backend = match language {
            Language::Java(_) => AnalysisBackend::Java,
            Language::Rust(_) => AnalysisBackend::Rust,
            Language::Python(_) => AnalysisBackend::Python,
            Language::TypeScript(_) => AnalysisBackend::TypeScript,
        };
        let backend_spec = backend_spec(backend);
        let expected_producer = if fixtures.is_some() {
            "mock-fixture-v1"
        } else {
            backend_spec.producer
        };
        let source_languages = match language {
            Language::TypeScript(input) => input.languages.clone(),
            _ => vec![SourceLanguage::lookup(backend.as_str()).expect("registered source")],
        };
        let (a, b) = std::os::unix::net::UnixStream::pair()?;
        a.set_nonblocking(true)?;
        let fd = b.as_raw_fd();
        let binary = std::env::current_exe()?.with_file_name(if fixtures.is_some() {
            "codeana-mock-worker"
        } else {
            backend_spec.executable
        });
        let mut cmd = Command::new(&binary);
        let diagnostic_pair = diagnostics.and_then(|_| {
            let result = (|| -> std::io::Result<_> {
                let (parent, child) = std::os::unix::net::UnixStream::pair()?;
                parent.set_nonblocking(true)?;
                // Keep the source clear of both destination slots during exec setup.
                let duplicate = unsafe { libc::fcntl(child.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 5) };
                if duplicate < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok((parent, unsafe { OwnedFd::from_raw_fd(duplicate) }))
            })();
            result
                .inspect_err(|_| {
                    codeana_contracts::diagnostics::current().event(
                        "worker_diagnostic_unavailable",
                        None,
                        codeana_contracts::diagnostics::Clock::start(),
                        serde_json::json!({"reason":"socket"}),
                    );
                })
                .ok()
        });
        let diagnostic_fd = diagnostic_pair.as_ref().map(|(_, fd)| fd.as_raw_fd());
        if diagnostic_fd.is_some() {
            cmd.args(["--diagnostics-fd", "4"]);
        }
        if let Some(fixtures) = fixtures {
            cmd.arg("--fixtures").arg(fixtures);
        }
        if let Some(java) = java {
            cmd.arg(&java.library).arg("--backend").arg(java.backend);
        }
        if let Language::TypeScript(input) = language {
            cmd.arg("--sdk").arg(&input.sdk);
        }
        cmd.arg("--fd")
            .arg("3")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);
        // SAFETY: only async-signal-safe descriptor operations execute after fork. dup2 transfers the owned IPC endpoint, never project text.
        unsafe {
            cmd.pre_exec(move || {
                if fd != 3 && libc::dup2(fd, 3) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if let Some(diagnostic_fd) = diagnostic_fd
                    && libc::dup2(diagnostic_fd, 4) < 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let command = serde_json::to_string(
            &std::iter::once(cmd.as_std().get_program())
                .chain(cmd.as_std().get_args())
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
        )?;
        let ipc = UnixStream::from_std(a)?;
        let mut child = cmd.spawn().context(codeana_model::DomainError::new(
            codeana_model::ErrorCode::WorkerNotInstalled,
            "",
        ))?;
        let pid = child.id().context("WORKER_PID_REQUIRED")?;
        let diagnostic_peer = diagnostic_pair.and_then(|(socket, _)| {
            let peer = std::sync::Arc::new(crate::worker_diagnostics::Peer::new(
                pid,
                backend.as_str(),
                codeana_contracts::diagnostics::safe_id(unit),
            ));
            let offered = diagnostics.expect("configured endpoint").try_send(
                crate::worker_diagnostics::Connection {
                    socket,
                    peer: peer.clone(),
                },
            );
            if offered.is_err() {
                codeana_contracts::diagnostics::current().event(
                    "worker_diagnostic_unavailable",
                    None,
                    codeana_contracts::diagnostics::Clock::start(),
                    serde_json::json!({"reason":"admission", "pid":pid}),
                );
                return None;
            }
            Some(peer)
        });
        let inputs = std::sync::Arc::new(inputs);
        let stderr = child.stderr.take();
        let child = crate::supervisor::Process::new(child, pid, inputs.clone());
        let memory = std::sync::Arc::new(std::sync::Mutex::new(WorkerProgress {
            stage: "starting".into(),
            phase_ms: Default::default(),
            stream: None,
        }));
        let mut stderr = stderr.context(codeana_model::DomainError::new(
            codeana_model::ErrorCode::WorkerStderr,
            "",
        ))?;
        let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = logs.clone();
        let phase_memory = memory.clone();
        let diagnostic_trace = codeana_contracts::diagnostics::current();
        let log_task = tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut buf = [0u8; 1024];
            let mut reported_unavailable = false;
            while let Ok(n) = stderr.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let mut tail = captured.lock().unwrap();
                tail.extend_from_slice(&buf[..n]);
                let excess = tail.len().saturating_sub(4096);
                tail.drain(..excess);
                phase_memory.lock().unwrap().observe_phase(&tail);
                if !reported_unavailable
                    && tail
                        .windows(b"CODEANA_WORKER_DIAGNOSTIC_UNAVAILABLE".len())
                        .any(|line| line == b"CODEANA_WORKER_DIAGNOSTIC_UNAVAILABLE")
                {
                    reported_unavailable = true;
                    diagnostic_trace.event("worker_diagnostic_unavailable", None,
                        codeana_contracts::diagnostics::Clock::start(),
                        serde_json::json!({"backend":backend.as_str(), "worker_pid":pid, "reason":"client"}));
                }
            }
        });
        drop(b);
        let mut worker = Self {
            previous_sources: publication.previous.to_vec(),
            publication_modules: publication.modules,
            fixture: fixtures.is_some(),
            deadline,

            child,
            stopped: false,
            process_group: pid,
            command,
            logs,
            log_task,
            ipc,
            diagnostic_peer,
            frame_reader: codeana_worker_runtime::FrameReader::default(),
            attempt: new_id("attempt"),
            context: BuildContext::new(
                unit,
                BackendContext::Java {
                    source_version: String::new(),
                    classpath: vec![],
                    toolchain: Default::default(),
                },
            ),
        };
        let initialized: Result<()> = async {
            worker
                .send(Body::Hello(w::Hello {
                    protocol: WORKER_PROTOCOL_VERSION,
                    fact_ir: VERSION,
                    producer: "daemon".into(),

                    deadline_ms: worker.remaining_ms(),
                }))
                .await?;
            match worker.receive(cancel).await? {
                Body::Hello(h) => {
                    ensure!(
                        h.protocol == WORKER_PROTOCOL_VERSION
                            && h.fact_ir == VERSION
                            && h.producer == expected_producer,
                        codeana_model::DomainError::new(
                            codeana_model::ErrorCode::WorkerVersionMismatch,
                            ""
                        )
                    );
                }
                _ => bail!(codeana_model::DomainError::new(
                    codeana_model::ErrorCode::ExpectedHello,
                    ""
                )),
            };
            worker
                .send(Body::Discover(w::Discover {
                    unit: unit.to_string(),
                    source_languages: source_languages
                        .iter()
                        .map(|l| l.as_str().to_owned())
                        .collect(),
                    deadline_ms: worker.remaining_ms(),

                    config: Some(match language {
                        Language::Java(Some(j)) => {
                            w::discover::Config::Java(Box::new(j.config.clone()))
                        }
                        Language::Java(None) if fixtures.is_some() => {
                            w::discover::Config::Java(Box::default())
                        }
                        Language::Java(None) => bail!("DISCOVER_CONFIG_REQUIRED"),
                        Language::Rust(r) => w::discover::Config::Rust(Box::new(r.clone())),
                        Language::Python(p) => w::discover::Config::Python(Box::new(p.clone())),
                        Language::TypeScript(t) => {
                            w::discover::Config::Typescript(Box::new(t.descriptor.clone()))
                        }
                    }),
                    manifest: Some(map(manifest)?),
                }))
                .await?;
            worker.context = match worker.receive(cancel).await? {
                Body::Context(c) => map(&c)?,
                Body::Advice(a) => {
                    let mut advice: BuildAdvice = map(&a)?;
                    ensure!(
                        !advice.missing.is_empty(),
                        codeana_model::DomainError::new(
                            codeana_model::ErrorCode::EmptyBuildAdvice,
                            ""
                        )
                    );
                    advice.capture = manifest.id();
                    advice.cwd = if advice.cwd == "." {
                        checkout.to_string_lossy().into_owned()
                    } else if Path::new(&advice.cwd).is_absolute() {
                        advice.cwd
                    } else {
                        ensure!(
                            safe_path(&advice.cwd),
                            codeana_model::DomainError::new(
                                codeana_model::ErrorCode::InvalidBuildAdviceCwd,
                                ""
                            )
                        );
                        checkout.join(&advice.cwd).to_string_lossy().into_owned()
                    };
                    let relative = Path::new(&advice.cwd).strip_prefix(checkout).context(
                        codeana_model::DomainError::new(
                            codeana_model::ErrorCode::BuildAdviceOutsideCheckout,
                            "",
                        ),
                    )?;
                    ensure!(
                        relative.as_os_str().is_empty()
                            || relative
                                .components()
                                .all(|c| matches!(c, std::path::Component::Normal(_))),
                        codeana_model::DomainError::new(
                            codeana_model::ErrorCode::InvalidBuildAdviceCwd,
                            ""
                        )
                    );
                    bail!(codeana_model::DomainError::new(
                        codeana_model::ErrorCode::BuildInputRequired,
                        serde_json::to_string(&advice)?.to_string()
                    ));
                }
                _ => bail!(codeana_model::DomainError::new(
                    codeana_model::ErrorCode::ExpectedBuildContext,
                    ""
                )),
            };
            codeana_contracts::build_context::accept(
                &worker.context,
                unit,
                backend,
                &source_languages,
                expected_producer,
                manifest,
            )?;
            ensure!(
                fixtures.is_none() || worker.context.producer.starts_with("mock-"),
                codeana_model::DomainError::new(
                    codeana_model::ErrorCode::MockProvenanceRequired,
                    ""
                )
            );
            if matches!(language, Language::Python(_)) {
                validate_python_context(&worker.context)?;
            }
            if let Language::TypeScript(input) = language {
                ensure!(
                    matches!(&worker.context.details,
                    BackendContext::TypeScript { compiler_version, upstream_commit, adapter }
                    if compiler_version == &input.compiler.compiler_version
                        && upstream_commit == &input.compiler.upstream_commit
                        && adapter == &input.compiler.semantic_adapter()),
                    "TYPESCRIPT_CONTEXT_IDENTITY"
                );
            }
            Ok(())
        }
        .await;
        if let Err(error) = initialized {
            if let Err(cleanup) = worker.shutdown().await {
                eprintln!("worker_start_cleanup_warning: {cleanup:#}");
            }
            return Err(error);
        }
        Ok(worker)
    }
    async fn send(&mut self, body: Body) -> Result<()> {
        if matches!(body, Body::Hello(_) | Body::Analyze(_))
            && let Some(peer) = &self.diagnostic_peer
        {
            peer.bind(&self.attempt, codeana_contracts::diagnostics::current());
        }
        tokio::time::timeout(
            Duration::from_secs(5),
            write_frame(&mut self.ipc, &envelope(&self.attempt, body)),
        )
        .await??;
        Ok(())
    }
    async fn receive(&mut self, cancel: &CancellationToken) -> Result<Body> {
        let frame = tokio::select! {
            result=self.frame_reader.next(&mut self.ipc)=>match result {
                Ok(frame)=>frame,
                Err(error)=>{
                    // Give the crashed process the existing diagnostic grace period, without
                    // reaping its leader before the descendant group can be terminated.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    tokio::task::yield_now().await;
                    let logs=String::from_utf8_lossy(&self.logs.lock().unwrap()).into_owned();

                    let status=tokio::time::timeout(Duration::from_millis(100),self.child.shutdown()).await;
                    if matches!(&status,Ok(Ok(_))) { self.observed_exit(); }
                    let status=match status {Ok(Ok(s))=>s.to_string(),Ok(Err(e))=>e.to_string(),Err(_)=>"still running".into()};
                    bail!(codeana_model::DomainError::new(codeana_model::ErrorCode::WorkerProtocol, format!("{error}; pid={}; command={}; exit={status}; stderr={logs}", self.process_group,self.command)));
                }
            },
            _=cancel.cancelled()=>{
                let deadline=tokio::time::Instant::now()+Duration::from_secs(2);
                let _=tokio::time::timeout_at(deadline,self.send(Body::Cancel(w::Cancel{}))).await;
                while let Ok(Ok(frame))=tokio::time::timeout_at(deadline,self.frame_reader.next_terminal(&mut self.ipc)).await {
                    if frame.body.is_none() {continue;}
                    if frame.attempt!=self.attempt {break;}
                    match frame.body {
                        Some(Body::Begin(_) | Body::Chunk(_) | Body::Replan(_))=>{},
                        _=>break,
                    }
                }
                let _=tokio::time::timeout_at(deadline,self.shutdown()).await;
                bail!(codeana_model::DomainError::new(codeana_model::ErrorCode::Cancelled, ""))
            }
        };
        ensure!(
            frame.attempt == self.attempt,
            codeana_model::DomainError::new(codeana_model::ErrorCode::AttemptMismatch, "")
        );
        match frame.body.context(codeana_model::DomainError::new(
            codeana_model::ErrorCode::EmptyFrame,
            "",
        ))? {
            Body::Failure(f) => {
                bail!(DomainError::adapter(f.code, f.message))
            }
            b => Ok(b),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn analyze(
        &mut self,
        manifest: &Manifest,
        profile: &str,
        baseline: &str,
        old: Option<&BaselineInput>,
        full: bool,
        checkpoint_spool: Option<&Path>,
        cancel: &CancellationToken,
    ) -> Result<SpooledAnalysis> {
        let limits = codeana_contracts::graph_delivery::OutputLimits::UNBOUNDED;
        let mut archive_task = None;
        let header = self
            .analyze_into(
                manifest,
                profile,
                baseline,
                old,
                full,
                checkpoint_spool,
                cancel,
                |_| {
                    let (sender, records) = codeana_graph_io::stream::GraphStream::channel();
                    archive_task = Some(tokio::task::spawn_blocking(move || -> Result<_> {
                        let mut archive =
                            GraphArchiveBuilder::new(None, limits.bytes, limits.facts)?;
                        for row in records {
                            archive.push(&row?)?;
                        }
                        archive.seal()
                    }));
                    Ok(sender)
                },
            )
            .await;
        let archive = match archive_task {
            Some(task) => Some(task.await?),
            None => None,
        };
        let header = header?;
        Ok(SpooledAnalysis {
            header,
            records: archive.context("RESULT_BEGIN_MISSING")??,
        })
    }
    #[allow(clippy::too_many_arguments)]
    pub async fn analyze_into(
        &mut self,
        manifest: &Manifest,
        profile: &str,
        baseline: &str,
        old: Option<&BaselineInput>,
        full: bool,
        checkpoint_spool: Option<&Path>,
        cancel: &CancellationToken,
        mut begin_sink: impl FnMut(&AnalysisHeader) -> Result<codeana_graph_io::stream::SinkSender>,
    ) -> Result<AnalysisHeader> {
        let diagnostics = codeana_contracts::performance::Report::new("transport");
        diagnostics
            .capture
            .scope(async {
                let mut full = full;
                for retry in 0..2 {
                    self.attempt = new_id("attempt");
                    let mut attempt_log = codeana_contracts::diagnostics::detailed().then(|| AttemptLog {
                        trace: codeana_contracts::diagnostics::current(),
                        clock: codeana_contracts::diagnostics::Clock::start(),
                        process_group: self.process_group,
                        backend: self.context.backend(),
                        unit: codeana_contracts::diagnostics::safe_id(&self.context.unit),
                        attempt: self.attempt.clone(),
                        outcome: "interrupted",
                    });
                    let baseline_summary_json=if full { Vec::new() } else { old.map(serde_json::to_vec).transpose()?.unwrap_or_default() };
                    self.send(Body::Analyze(w::Analyze {
                        deadline_ms: self.remaining_ms(),

                        baseline_summary_json,
                        manifest: Some(map(manifest)?),
                        profile: profile.into(),
                        baseline: baseline.into(),
                        full,
                        checkpoint_spool: checkpoint_spool.map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_default(),
                    }))
                    .await?;
                    let begin = match self.receive(cancel).await? {
                        Body::Begin(b) => b,
                        Body::Replan(_) if retry == 0 && !full => {
                            full = true;
                            if let Some(attempt) = &mut attempt_log {
                                attempt.outcome = "replan";
                            }
                            continue;
                        }
                        _ => bail!(codeana_model::DomainError::new(codeana_model::ErrorCode::ExpectedResultBegin, "")),
                    };
                    let scope=codeana_graph_io::scope::Scope::new(&self.context.unit,manifest,&self.previous_sources,&self.publication_modules,&self.context.source_languages,if self.fixture {codeana_graph_io::scope::Mode::Fixture} else {codeana_graph_io::scope::Mode::Compiler},None)?;
                    let mut delivery=codeana_worker_runtime::delivery::Receiver::new(codeana_worker_runtime::delivery::RequestBinding {manifest,profile,baseline,producer:self.context.producer.clone(),full,scope},codeana_contracts::graph_delivery::OutputLimits::UNBOUNDED,None);
                    let r=delivery.begin(begin)?;
                    let sink=begin_sink(&r)?;
                    loop {
                        match self.receive(cancel).await? {
                            Body::Chunk(chunk) => {
                                let batch=delivery.chunk(chunk)?;
                                if !batch.is_empty() {
                                    tokio::select! {
                                        _ = cancel.cancelled() => bail!(codeana_model::DomainError::new(codeana_model::ErrorCode::Cancelled, "")),
                                        sent = sink.send(codeana_graph_io::stream::GraphStreamEvent::Batch(batch)) => sent.map_err(|_| anyhow::anyhow!(codeana_model::DomainError::new(codeana_model::ErrorCode::CandidateStreamClosed, "")))?,
                                    }
                                }
                            }
                            Body::End(end) => {
                                let verified=delivery.end(&end)?;
                                tokio::select! {
                                    biased;
                                    _=cancel.cancelled()=>bail!(codeana_model::DomainError::new(codeana_model::ErrorCode::Cancelled,"")),
                                    sent=sink.send(codeana_graph_io::stream::GraphStreamEvent::VerifiedEnd(verified))=>sent.map_err(|_| anyhow::anyhow!(codeana_model::DomainError::new(codeana_model::ErrorCode::CandidateStreamClosed,"")))?,
                                }
                                if let Some(attempt) = &mut attempt_log {
                                    attempt.outcome = "ok";
                                    attempt.trace.event("stream_metrics", None, attempt.clock,
                                        serde_json::to_value(sink.metrics.summary())?);
                                }
                                return Ok(r);
                            }
                            _ => bail!(codeana_model::DomainError::new(codeana_model::ErrorCode::UnexpectedResultMessage, "")),
                        }
                    };
                }
                bail!(codeana_model::DomainError::new(codeana_model::ErrorCode::ReplanBudget, ""))
            })
            .await
    }
    fn remaining_ms(&self) -> Option<u64> {
        self.deadline.map(|deadline| {
            deadline
                .saturating_duration_since(std::time::Instant::now())
                .as_millis()
                .max(1) as u64
        })
    }

    /// An explicit Reused receipt allows Java to return to its healthy process pool.
    pub async fn reuse_java(&mut self) -> Result<()> {
        self.send(Body::Reuse(w::Reuse {})).await?;
        let frame = tokio::time::timeout(
            Duration::from_secs(2),
            self.frame_reader.next_terminal(&mut self.ipc),
        )
        .await??;
        ensure!(frame.attempt == self.attempt, "ANALYSIS_REUSE_ATTEMPT");
        match frame.body {
            Some(Body::Reused(_)) => self.child.release_inputs(),
            Some(Body::Failure(failure)) => {
                bail!(DomainError::adapter(failure.code, failure.message))
            }
            _ => bail!("ANALYSIS_REUSE_RECEIPT_REQUIRED"),
        }
        Ok(())
    }

    pub async fn retire_unused(&mut self) -> Result<()> {
        self.send(Body::Cancel(w::Cancel {})).await?;
        let status =
            tokio::time::timeout(Duration::from_secs(2), self.child.wait_closed()).await??;
        self.observed_exit();
        ensure!(
            status.success(),
            DomainError::new(ErrorCode::WorkerExitAfterUnusedCancel, "")
        );
        Ok(())
    }

    pub async fn ack(&mut self, revision: &str) -> Result<()> {
        self.send(Body::Ack(w::Ack {
            revision: revision.into(),
        }))
        .await?;
        if self.context.producer.starts_with("mock-") {
            let status =
                tokio::time::timeout(Duration::from_secs(2), self.child.wait_closed()).await??;
            self.observed_exit();
            ensure!(
                status.success(),
                codeana_model::DomainError::new(codeana_model::ErrorCode::WorkerExitAfterAck, "")
            );
        } else {
            receive_ack(&mut self.ipc, &self.attempt, revision, JAVA_ACK_TIMEOUT).await?;

            self.child.release_inputs();
        }
        Ok(())
    }

    /// Only an idle worker with released task inputs can return to the pool.
    pub(super) fn reusable(&self) -> bool {
        !self.child.has_inputs() && !self.stopped
    }

    pub fn alive(&mut self) -> Result<bool> {
        if self.stopped {
            return Ok(false);
        }
        let Some(pid) = self.child.id() else {
            self.observed_exit();
            return Ok(false);
        };
        Ok(!exited_without_reaping(pid)?)
    }

    pub async fn rediscover(
        &mut self,
        spec: LaunchSpec<'_>,
        cancel: &CancellationToken,
        unit: &AnalysisUnitId,
        deadline: Option<std::time::Instant>,
    ) -> Result<()> {
        let LaunchSpec {
            language: Language::Java(Some(java)),
            manifest,
            inputs,
            publication,
            ..
        } = spec
        else {
            bail!("WARM_WORKER_REQUIRES_JAVA");
        };
        ensure!(
            self.alive()?,
            codeana_model::DomainError::new(codeana_model::ErrorCode::WarmWorkerExited, "")
        );
        let source_languages = vec![SourceLanguage::Java];
        let producer = backend_spec(AnalysisBackend::Java).producer;
        let inputs = std::sync::Arc::new(inputs);
        self.child.replace_inputs(inputs)?;
        self.attempt = new_id("attempt");
        self.previous_sources = publication.previous.to_vec();
        self.publication_modules = publication.modules;
        self.deadline = deadline;
        self.send(Body::Hello(w::Hello {
            protocol: WORKER_PROTOCOL_VERSION,
            fact_ir: VERSION,
            producer: "daemon".into(),

            deadline_ms: self.remaining_ms(),
        }))
        .await?;
        match self.receive(cancel).await? {
            Body::Hello(h) => {
                ensure!(
                    h.protocol == WORKER_PROTOCOL_VERSION
                        && h.fact_ir == VERSION
                        && h.producer == producer,
                    "WORKER_VERSION_MISMATCH"
                );
            }
            _ => bail!("EXPECTED_HELLO"),
        }
        self.send(Body::Discover(w::Discover {
            unit: unit.to_string(),
            source_languages: vec!["java".into()],
            deadline_ms: self.remaining_ms(),

            manifest: Some(map(manifest)?),
            config: Some(w::discover::Config::Java(Box::new(java.config.clone()))),
        }))
        .await?;
        self.context = match self.receive(cancel).await? {
            Body::Context(context) => map(&context)?,
            _ => bail!(codeana_model::DomainError::new(
                codeana_model::ErrorCode::ExpectedBuildContext,
                ""
            )),
        };
        codeana_contracts::build_context::accept(
            &self.context,
            unit,
            AnalysisBackend::Java,
            &source_languages,
            producer,
            manifest,
        )?;
        ensure!(
            self.context.backend() == AnalysisBackend::Java,
            codeana_model::DomainError::new(codeana_model::ErrorCode::WorkerLanguageMismatch, "")
        );
        Ok(())
    }
}

fn validate_python_context(context: &BuildContext) -> Result<()> {
    ensure!(
        context.producer == backend_spec(AnalysisBackend::Python).producer
            && matches!(&context.details,
        BackendContext::Python {python_version,platform,adapter,backend_commit}
        if python_version == "3.12" && platform == "darwin" && adapter == codeana_model::python::ADAPTER_VERSION && backend_commit == codeana_model::python::BACKEND_COMMIT),
        "PYTHON_WORKER_VERSION_MISMATCH"
    );
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use codeana_worker_runtime::write_frame;
    #[tokio::test]
    async fn only_a_valid_ack_releases_live_worker_inputs() -> Result<()> {
        for valid in [false, true] {
            let directory = std::sync::Arc::new(tempfile::tempdir()?);
            let path = directory.path().to_owned();
            let inputs =
                std::sync::Arc::new(crate::supervisor::InputLease::directory(directory.clone()));
            let child = Command::new("/bin/sleep")
                .arg("60")
                .process_group(0)
                .kill_on_drop(true)
                .spawn()?;
            let group = child.id().unwrap();
            let (mut worker, mut peer) = test_worker(child, group, inputs.clone());
            drop(inputs);
            drop(directory);
            let server = tokio::spawn(async move {
                let mut reader = codeana_worker_runtime::FrameReader::default();
                let frame = reader.next_control(&mut peer).await?;
                ensure!(matches!(frame.body, Some(Body::Ack(_))), "expected ack");
                write_frame(
                    &mut peer,
                    &envelope(
                        "test",
                        Body::Acked(w::Acked {
                            revision: if valid { "revision" } else { "wrong" }.into(),
                        }),
                    ),
                )
                .await
            });
            let result = worker.ack("revision").await;
            server.await??;
            assert_eq!(result.is_ok(), valid);
            assert_eq!(path.exists(), !valid);

            assert_eq!(worker.reusable(), valid);
            assert!(worker.alive()?);
            worker.shutdown().await?;
            assert!(!path.exists());
        }
        Ok(())
    }
    #[tokio::test]
    async fn only_a_verified_reuse_releases_inputs_and_keeps_java_alive() -> Result<()> {
        for fault in ["none", "attempt"] {
            let directory = std::sync::Arc::new(tempfile::tempdir()?);
            let path = directory.path().to_owned();
            let inputs =
                std::sync::Arc::new(crate::supervisor::InputLease::directory(directory.clone()));
            let child = Command::new("/bin/sleep")
                .arg("60")
                .process_group(0)
                .kill_on_drop(true)
                .spawn()?;
            let group = child.id().unwrap();
            let (mut worker, mut peer) = test_worker(child, group, inputs.clone());
            drop(inputs);
            drop(directory);
            let server = tokio::spawn(async move {
                let mut reader = codeana_worker_runtime::FrameReader::default();
                let frame = reader.next_control(&mut peer).await?;
                ensure!(matches!(frame.body, Some(Body::Reuse(_))), "expected reuse");
                write_frame(
                    &mut peer,
                    &envelope(
                        if fault == "attempt" { "wrong" } else { "test" },
                        Body::Reused(w::Reused {}),
                    ),
                )
                .await
            });
            let result = worker.reuse_java().await;
            server.await??;
            let valid = fault == "none";
            assert_eq!(result.is_ok(), valid, "{fault}: {result:?}");
            assert_eq!(path.exists(), !valid, "{fault}");

            assert_eq!(worker.reusable(), valid);
            assert!(worker.alive()?);
            worker.shutdown().await?;
            assert!(!path.exists());
        }
        Ok(())
    }

    pub(crate) fn test_worker(
        child: tokio::process::Child,
        group: u32,
        inputs: std::sync::Arc<crate::supervisor::InputLease>,
    ) -> (Worker, UnixStream) {
        let (ipc, peer) = UnixStream::pair().unwrap();
        let worker = Worker {
            previous_sources: vec![],
            publication_modules: vec![],
            fixture: true,
            deadline: None,
            child: crate::supervisor::Process::new(child, group, inputs),
            stopped: false,
            process_group: group,
            command: "test".into(),
            ipc,
            diagnostic_peer: None,
            frame_reader: Default::default(),
            logs: Default::default(),
            log_task: tokio::spawn(std::future::pending::<()>()),
            attempt: "test".into(),
            context: BuildContext {
                unit: "java".into(),
                source_languages: vec![SourceLanguage::Java],
                worlds: vec![],
                semantic_digest: String::new(),
                producer: "javac-v3".into(),
                modules: vec![],
                details: BackendContext::Java {
                    source_version: "8".into(),
                    classpath: vec![],
                    toolchain: Default::default(),
                },
                capabilities: vec![],
            },
        };
        (worker, peer)
    }
    #[tokio::test]
    async fn liveness_observation_leaves_exit_status_for_group_cleanup() {
        let mut child = Command::new("/usr/bin/true")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !exited_without_reaping(pid).unwrap() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        // A second observation still succeeds: neither probe released the PID or status.
        assert!(exited_without_reaping(pid).unwrap());
        assert_eq!(child.id(), Some(pid));
        assert!(terminate_group(&mut child, pid).await.unwrap().success());
        assert!(child.id().is_none());
    }
    #[tokio::test]
    async fn group_termination_reaps_the_owned_process_before_returning() {
        let mut child = Command::new("/bin/sleep")
            .arg("60")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let group = child.id().unwrap();
        tokio::time::timeout(Duration::from_secs(3), terminate_group(&mut child, group))
            .await
            .unwrap()
            .unwrap();
        assert!(child.id().is_none(), "termination must await reaping");
        assert!(child.try_wait().unwrap().is_some());
    }

    #[tokio::test]
    async fn reaped_worker_never_signals_a_reused_group_on_shutdown_or_drop() {
        let mut child = Command::new("/usr/bin/true")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        child.wait().await.unwrap();
        // A second owned process stands in for a group that has reused the old numeric ID.
        let mut sentinel = Command::new("/bin/sleep")
            .arg("60")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let group = sentinel.id().unwrap();
        let (mut worker, _peer) = test_worker(child, group, std::sync::Arc::default());
        assert!(!worker.alive().unwrap());
        worker.shutdown().await.unwrap();
        worker.shutdown().await.unwrap();
        drop(worker);
        assert!(
            sentinel.try_wait().unwrap().is_none(),
            "a reaped worker must never signal a reused ID"
        );
        terminate_group(&mut sentinel, group).await.unwrap();
    }

    #[test]
    fn python_worker_requires_current_adapter_and_pinned_backend() {
        let mut context = BuildContext {
            unit: "python".into(),
            source_languages: vec![SourceLanguage::Python],
            worlds: vec![],
            semantic_digest: String::new(),
            producer: codeana_model::python::PRODUCER.into(),
            modules: vec![],
            details: BackendContext::Python {
                python_version: "3.12".into(),
                platform: "darwin".into(),
                adapter: "old-adapter".into(),
                backend_commit: codeana_model::python::BACKEND_COMMIT.into(),
            },
            capabilities: vec!["pyrefly-1.4.0-codeana-v1".into()],
        };
        assert!(validate_python_context(&context).is_err());
        if let BackendContext::Python { adapter, .. } = &mut context.details {
            *adapter = codeana_model::python::ADAPTER_VERSION.into();
        }
        validate_python_context(&context).unwrap();
        if let BackendContext::Python { backend_commit, .. } = &mut context.details {
            *backend_commit = "wrong-commit".into();
        }
        assert!(validate_python_context(&context).is_err());
    }

    #[test]
    fn tracks_last_complete_phase() {
        let mut usage = WorkerProgress {
            stage: "starting".into(),
            phase_ms: Default::default(),
            stream: None,
        };
        usage.observe_phase(b"codeana-rust-phase=database_load\ncodeana-rust-phase=decla");
        assert_eq!(usage.stage, "database_load");
        usage.observe_phase(b"codeana-rust-phase=bindings\n");
        assert_eq!(usage.stage, "bindings");
    }

    #[tokio::test]
    async fn delayed_java_ack_preserves_identity_and_exceeds_old_deadline() {
        let (mut receiver, mut sender) = UnixStream::pair().unwrap();
        let reply = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(2100)).await;
            write_frame(
                &mut sender,
                &envelope(
                    "attempt",
                    Body::Acked(w::Acked {
                        revision: "revision".into(),
                    }),
                ),
            )
            .await
            .unwrap();
        });
        receive_ack(&mut receiver, "attempt", "revision", JAVA_ACK_TIMEOUT)
            .await
            .unwrap();
        reply.await.unwrap();
    }

    #[tokio::test]
    async fn java_ack_rejects_wrong_attempt_revision_and_unexpected_message() {
        for (attempt, body, expected) in [
            (
                "wrong",
                Body::Acked(w::Acked {
                    revision: "revision".into(),
                }),
                "ACK_ATTEMPT_MISMATCH",
            ),
            (
                "attempt",
                Body::Acked(w::Acked {
                    revision: "wrong".into(),
                }),
                "ACK_REVISION_MISMATCH",
            ),
            ("attempt", Body::Cancel(w::Cancel {}), "EXPECTED_ACKED"),
        ] {
            let (mut receiver, mut sender) = UnixStream::pair().unwrap();
            write_frame(&mut sender, &envelope(attempt, body))
                .await
                .unwrap();
            let error = receive_ack(&mut receiver, "attempt", "revision", JAVA_ACK_TIMEOUT)
                .await
                .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[tokio::test]
    async fn stalled_java_ack_still_has_a_deadline() {
        let (mut receiver, _sender) = UnixStream::pair().unwrap();
        let error = receive_ack(
            &mut receiver,
            "attempt",
            "revision",
            Duration::from_millis(20),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("deadline has elapsed"));
    }
}
