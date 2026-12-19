//! Application orchestration. CLI and Java adapters contain no product policy.
mod analysis_unit;
mod compare;
mod doctor;
pub use doctor::{DoctorRuntime, doctor};
mod foreground_query;
mod index_plan;
mod indexing;
mod input_process;
pub mod inputs;
mod java;
pub mod maven_inputs;
mod output;
mod paging;
pub mod presentation;
mod supervisor;
mod unit_ownership;
pub use compare::source_only as compare_source;
pub use output::{render as render_response, render_named as render_named_response};
pub mod ports;
mod publication;
mod python_inputs;
mod query_batch;
mod reports;
mod typescript_inputs;
pub use codeana_query::input_contract::{
    QUERY_SCOPES, REFERENCE_RELATIONS, depth_requires_transitive, hierarchy_relations,
    input_fields as query_input_fields, overview_sections_for, stage_consumes_input,
};
pub use codeana_query::{PipelineStageIndex, stage_handoff};
pub use reports::report_markdown;
mod input_contract;
mod operation_router;
pub use input_contract::input_fields as command_input_fields;
pub use query_batch::preflight as preflight_query_batch;
mod go_inputs;
mod query_service;
mod rust_inputs;
mod scheduler;
mod task_execution;
mod task_runner;
type BoundCommand = TaskCommand<query_service::Route>;
use ports::IndexService;
use ports::TaskRepository;
pub use task_runner::ShutdownReason;
mod maintenance;
mod timings;
mod worker;
mod worker_budget;
mod worker_capacity;
pub mod worker_diagnostics;
mod worker_service;
use anyhow::{Context, Result, bail, ensure};
use codeana_config::Capture;
use codeana_contracts::{terminal, v1 as p};
use codeana_model::*;
use codeana_storage::Store;
use indexing::IndexTask;
use ports::repositories::*;
use serde::{Deserialize, Serialize};

fn resource_error(e: &anyhow::Error) -> bool {
    e.downcast_ref::<DomainError>()
        .is_some_and(|e| e.code == ErrorCode::ComputationLimit)
}

#[cfg(test)]
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
#[derive(Clone, Serialize, Deserialize)]
pub struct Endpoint {
    pub address: String,
    pub token: String,
    pub generation: String,
    pub mock: bool,
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub process_started: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<DaemonBuild>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DaemonBuild {
    pub executable: PathBuf,
    pub commit: String,
    pub profile: String,
}

/// Private local-process identity used only for confirming management effects.
/// A zombie has exited even when another parent has not reaped it yet.
pub fn process_identity(pid: u32) -> Result<Option<(String, bool)>> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "lstart=", "-o", "stat="])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()?;
    if !output.status.success() {
        ensure!(
            output.stderr.is_empty(),
            "PROCESS_STATE_UNAVAILABLE: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(None);
    }
    let text = std::str::from_utf8(&output.stdout)?;
    let fields: Vec<_> = text.split_whitespace().collect();
    ensure!(
        fields.len() >= 6,
        "PROCESS_STATE_UNAVAILABLE: invalid ps response"
    );
    Ok(Some((fields[..5].join(" "), fields[5].starts_with('Z'))))
}
pub fn default_home() -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var_os("HOME").context(codeana_model::DomainError::new(
            codeana_model::ErrorCode::HomeRequired,
            "",
        ))?,
    )
    .join(".code-ana"))
}
pub fn inspect_home(path: &Path) -> Result<Option<PathBuf>> {
    use std::os::unix::fs::MetadataExt;
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_dir(),
        DomainError::new(ErrorCode::HomeMustBeDirectory, "")
    );
    ensure!(
        metadata.uid() == unsafe { libc::geteuid() },
        DomainError::new(ErrorCode::HomeOwnerMismatch, "")
    );
    Ok(Some(path.canonicalize()?))
}

pub fn private_home(path: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let home = if let Some(home) = inspect_home(path)? {
        home
    } else {
        std::fs::create_dir_all(path)?;
        inspect_home(path)?.context("application home disappeared")?
    };
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))?;
    Ok(home)
}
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
struct Job {
    refresh_target: Option<String>,
    query_budget: Option<ResourceBudget>,
    trace: codeana_contracts::diagnostics::Trace,
    started: codeana_contracts::diagnostics::Clock,
    events: tokio::sync::watch::Sender<bool>,
    pub control: Arc<task_runner::TaskControl>,
    accepting_cancel: AtomicBool,
    pub submitting: AtomicBool,
    pub watchers: AtomicUsize,
    pub detached: bool,
    pub disconnected: Mutex<Instant>,
}
pub struct TaskWatch {
    job: Arc<Job>,
    events: tokio::sync::watch::Receiver<bool>,
}
pub struct TaskReplay {
    lease: codeana_storage::ReplayLease,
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
pub struct DirectQuery {
    pub result: TaskResult,
    pub bytes: Vec<u8>,
    _lease: Option<(task_runner::Activity, scheduler::Admission)>,
}
pub struct Engine {
    index_refresh: Vec<codeana_config::IndexRefresh>,
    runtime: Arc<task_runner::TaskService>,
    execution: task_execution::TaskExecution,
    generation: String,
}
impl Engine {
    pub fn new(home: &Path, mock: Option<PathBuf>, generation: String) -> Result<Arc<Self>> {
        Self::with_worker_diagnostics(home, mock, generation, None)
    }
    pub fn with_worker_diagnostics(
        home: &Path,
        mock: Option<PathBuf>,
        generation: String,
        diagnostics: Option<worker_diagnostics::Incoming>,
    ) -> Result<Arc<Self>> {
        let user = codeana_config::load_user(home)?;
        let user_query_limits = codeana_config::user_query_limits(&user)?;
        let store = Store::open(home)?
            .with_query_readers(user.limits.max_query_tasks.unwrap_or(2))
            .with_blob_compression(
                user.storage.blob_compression == codeana_config::BlobCompression::Auto,
            );
        let index_refresh = user.daemon.index_refresh.clone();
        let runtime = task_runner::TaskService::new(store.clone(), &user)?;
        let mut worker_service = worker_service::WorkerService::new(home.to_path_buf(), mock, user);
        worker_service.diagnostics = diagnostics;
        let workers = Arc::new(worker_service);
        let paging = paging::PagingService::new(store.clone());
        let reports = reports::ReportService::new(store.clone());
        let maintenance = maintenance::MaintenanceService::new(store.clone(), runtime.reconciler());
        let doctor = doctor::DoctorService::new(generation.clone(), workers.clone());
        let query = query_service::QueryService::new(store.clone(), paging.clone());
        let operations = operation_router::OperationRouter::new(
            query,
            reports.clone(),
            doctor,
            maintenance.clone(),
        );
        let index = ports::storage::IndexAdapter(store.clone());
        let execution = task_execution::TaskExecution {
            queries: Arc::new(store.clone()),
            comparisons: Arc::new(store),
            user_query_limits,
            index: IndexService::new(index.clone()),
            index_worktree: Arc::new(index),
            workers,
            paging,
            reports,
            operations,
        };
        runtime.recover_unfinished()?;
        Ok(Arc::new(Self {
            index_refresh,
            runtime,
            execution,
            generation,
        }))
    }
    pub fn generation(&self) -> &str {
        &self.generation
    }
    pub fn graph_issues(&self) -> Vec<GraphIssue> {
        presentation::recovery::issues(self.runtime.graph_issues())
    }
    pub fn is_mock(&self) -> bool {
        self.execution.workers.is_mock()
    }
    pub fn java_available(&self) -> bool {
        self.execution.workers.java_available()
    }
    pub fn is_draining(&self) -> bool {
        self.runtime.is_draining()
    }
    pub fn drain(&self) {
        self.runtime.drain();
    }
    pub fn cancel_all(&self) {
        self.runtime.cancel_all(ShutdownReason::Stop);
    }
    pub fn stop_on_signal(&self) {
        self.runtime.cancel_all(ShutdownReason::Signal);
    }
    pub fn shutdown_reason(&self) -> Option<ShutdownReason> {
        self.runtime.shutdown_reason()
    }
    pub async fn close_resident_resources(&self) {
        self.runtime.close_query_readers();
        self.execution.workers.close_idle().await;
    }
    pub fn shutdown_token(&self) -> CancellationToken {
        self.runtime.shutdown_token()
    }
    pub async fn task(&self, id: &str) -> Result<ports::TaskSnapshot> {
        self.runtime.task(id).await
    }
    pub fn task_events(&self, id: &str, after: u64) -> Result<Vec<(u64, Event)>> {
        self.runtime.task_events(id, after)
    }
    pub fn watch_task(&self, id: &str) -> Option<TaskWatch> {
        self.runtime.watch_task(id)
    }
    pub fn pin_task_replay(&self, id: &str) -> Result<TaskReplay> {
        Ok(TaskReplay {
            lease: self.runtime.pin_task_replay(id)?,
        })
    }
    pub fn touch(&self) {
        self.runtime.touch();
    }
    pub fn active(&self) -> usize {
        self.runtime.active()
    }
    pub async fn submit(&self, req: TaskInput) -> Result<String> {
        // Once registered, a write belongs to the runtime even if SubmitTask disconnects.
        let trace = codeana_contracts::diagnostics::current();
        tokio::spawn(trace.scope(task_runner::TaskRunner::submit(
            self.runtime.clone(),
            self.execution.clone(),
            req,
            false,
        )))
        .await??
        .context("manual task must be accepted or return an error")
    }
    pub fn query_token(&self) -> CancellationToken {
        self.runtime.batch_token()
    }
    pub async fn query(&self, plan: QueryPlan, cancel: CancellationToken) -> Result<DirectQuery> {
        match plan {
            QueryPlan::Single(req) => {
                foreground_query::direct_query(&self.runtime, &self.execution, *req, cancel).await
            }
            QueryPlan::Batch(batch) => query_batch::run(self, *batch, cancel).await,
        }
    }
    /// True only if the signal was sent to a live control handle.
    pub fn signal_cancel(&self, id: &str) -> bool {
        self.runtime.signal_cancel(id)
    }
    pub fn maintenance(self: &Arc<Self>) {
        self.runtime.maintenance();
        for entry in self.index_refresh.clone() {
            let engine = Arc::clone(self);
            tokio::spawn(async move {
                let shutdown = engine.shutdown_token();
                let Some(mut timer) = refresh_interval(Duration::from_secs(entry.interval_seconds))
                else {
                    return;
                };
                loop {
                    tokio::select! {
                        _ = shutdown.cancelled() => break,
                        _ = timer.tick() => {}
                    }
                    if engine.is_draining() {
                        break;
                    }
                    let request = TaskInput {
                        project: entry.project.clone(),
                        request_id: new_id("periodic-index").into(),
                        background: true,
                        command: codeana_model::OperationArgs {
                            operation: Operation::Index,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    let trace = codeana_contracts::diagnostics::Trace::incoming(
                        None,
                        "index",
                        request.request_id.as_str(),
                    );
                    if let Err(error) = trace
                        .clone()
                        .scope(task_runner::TaskRunner::submit(
                            engine.runtime.clone(),
                            engine.execution.clone(),
                            request,
                            true,
                        ))
                        .await
                    {
                        trace.event("index_refresh_failed", None,
                            codeana_contracts::diagnostics::Clock::start(), serde_json::json!({
                                "worktree": key("worktree_path", &[&entry.project]),
                                "code": codeana_contracts::diagnostics::safe_id(codeana_contracts::diagnostics::error_code(&error))
                            }));
                    }
                }
            });
        }
    }
}

fn refresh_interval(period: Duration) -> Option<tokio::time::Interval> {
    let first = tokio::time::Instant::now().checked_add(period)?;
    let mut timer = tokio::time::interval_at(first, period);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    Some(timer)
}

#[cfg(test)]
mod refresh_tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn timer_waits_one_interval_and_skips_missed_checks() {
        let start = tokio::time::Instant::now();
        let mut ticks = refresh_interval(Duration::from_secs(10)).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(9), ticks.tick())
                .await
                .is_err()
        );
        assert_eq!(ticks.tick().await, start + Duration::from_secs(10));
        tokio::time::advance(Duration::from_secs(25)).await;
        ticks.tick().await;
        assert!(
            tokio::time::timeout(Duration::from_secs(4), ticks.tick())
                .await
                .is_err()
        );
        assert_eq!(ticks.tick().await, start + Duration::from_secs(40));
    }
}

struct FilesReader(Revision);
struct CancelableReader<'a> {
    inner: &'a dyn GraphReader,
    cancel: &'a CancellationToken,
}
impl CancelableReader<'_> {
    fn checked<T>(
        &self,
        read: impl FnOnce() -> std::result::Result<T, DomainError>,
    ) -> std::result::Result<T, DomainError> {
        if self.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled.as_str().into());
        }
        let facts = read()?;
        if self.cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled.as_str().into());
        }
        Ok(facts)
    }
}
impl SourceContext for CancelableReader<'_> {
    fn source_positions(
        &self,
        source: &SourceUnit,
        text: &str,
    ) -> std::result::Result<Option<SourcePositions>, DomainError> {
        self.checked(|| self.inner.source_positions(source, text))
    }
    fn charge(&self, work: u64, bytes: u64) -> std::result::Result<(), DomainError> {
        self.checked(|| self.inner.charge(work, bytes))
    }
    fn resource_budget(&self) -> Option<&ResourceBudget> {
        self.inner.resource_budget()
    }
    fn manifest(&self) -> &Manifest {
        self.inner.manifest()
    }
    fn revision(&self) -> &Revision {
        self.inner.revision()
    }
}
impl GraphAccess for CancelableReader<'_> {
    fn comment_reader(&self) -> Option<&dyn CommentReader> {
        self.inner
            .comment_reader()
            .map(|_| self as &dyn CommentReader)
    }
    fn scan(
        &self,
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        self.checked(|| self.inner.scan(filter, after, limit))
    }
    fn visit_symbols(
        &self,
        text: &str,
        filter: &FactFilter,
        emit: &mut dyn FnMut(Vec<Fact>) -> bool,
    ) -> std::result::Result<(), DomainError> {
        self.checked(|| {
            self.inner.visit_symbols(text, filter, &mut |batch| {
                !self.cancel.is_cancelled() && emit(batch)
            })
        })
    }
    fn scan_symbols(
        &self,
        text: &str,
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        self.checked(|| self.inner.scan_symbols(text, filter, after, limit))
    }
    fn select(&self, filter: &FactFilter) -> std::result::Result<Vec<Fact>, DomainError> {
        self.checked(|| self.inner.select(filter))
    }
    fn search_symbols(&self, text: &str) -> std::result::Result<Vec<Fact>, DomainError> {
        self.checked(|| self.inner.search_symbols(text))
    }
    fn search_symbols_filtered(
        &self,
        text: &str,
        filter: &FactFilter,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        self.checked(|| self.inner.search_symbols_filtered(text, filter))
    }
}
impl AnnotationReader for CancelableReader<'_> {
    fn annotation_context(
        &self,
        direct: &Fact,
    ) -> std::result::Result<AnnotationContext, DomainError> {
        self.checked(|| self.inner.annotation_context(direct))
    }
    fn annotation_meta_edges(
        &self,
        names: &[String],
        direct: &Fact,
    ) -> std::result::Result<Vec<AnnotationMetaEdge>, DomainError> {
        self.checked(|| self.inner.annotation_meta_edges(names, direct))
    }
}
impl OverviewReader for CancelableReader<'_> {
    fn overview_groups(
        &self,
        filter: &FactFilter,
        section: &str,
        direction: &str,
        relations: &[String],
    ) -> std::result::Result<Vec<OverviewGroup>, DomainError> {
        self.checked(|| {
            self.inner
                .overview_groups(filter, section, direction, relations)
        })
    }
    fn count_by_kind(
        &self,
        filter: &FactFilter,
    ) -> std::result::Result<BTreeMap<String, u64>, DomainError> {
        self.checked(|| self.inner.count_by_kind(filter))
    }
}
impl DependencyReader for CancelableReader<'_> {
    fn reverse_file_dependencies(
        &self,
        targets: &[FileKey],
        source_world: Option<&str>,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<FileDependency>, DomainError> {
        self.checked(|| {
            self.inner
                .reverse_file_dependencies(targets, source_world, after, limit)
        })
    }
    fn reverse_dependencies(
        &self,
        targets: &[String],
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        self.checked(|| {
            self.inner
                .reverse_dependencies(targets, filter, after, limit)
        })
    }
    fn unresolved_consumers(
        &self,
        targets: &[String],
        filter: &FactFilter,
        after: &str,
        limit: usize,
    ) -> std::result::Result<Vec<Fact>, DomainError> {
        self.checked(|| {
            self.inner
                .unresolved_consumers(targets, filter, after, limit)
        })
    }
}

impl SourceContext for FilesReader {
    fn manifest(&self) -> &Manifest {
        &self.0.manifest
    }
    fn revision(&self) -> &Revision {
        &self.0
    }
}

/// Canonicalize the existing ancestor so deleted checkouts retain their registered identity.
pub fn project_path(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    if absolute.exists() {
        return Ok(absolute.canonicalize()?);
    }
    let mut ancestor = absolute.as_path();
    let mut tail = Vec::new();
    while !ancestor.exists() {
        tail.push(
            ancestor
                .file_name()
                .context(codeana_model::DomainError::new(
                    codeana_model::ErrorCode::InvalidProjectPath,
                    "",
                ))?
                .to_owned(),
        );
        ancestor = ancestor.parent().context(codeana_model::DomainError::new(
            codeana_model::ErrorCode::InvalidProjectPath,
            "",
        ))?;
    }
    let mut resolved = ancestor.canonicalize()?;
    for part in tail.into_iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

impl CommentReader for CancelableReader<'_> {
    fn unavailable_comment_inputs(
        &self,
    ) -> std::result::Result<Vec<UnavailableCommentInput>, DomainError> {
        self.checked(|| {
            self.inner
                .comment_reader()
                .ok_or_else(|| DomainError::new(ErrorCode::UnsupportedCapability, "comments"))?
                .unavailable_comment_inputs()
        })
    }
    fn scan_comments(
        &self,
        terms: &[String],
        filter: &CommentFilter,
        after: Option<&CommentOrderKey>,
        limit: usize,
    ) -> std::result::Result<BoundedRead<CommentFact>, DomainError> {
        self.checked(|| {
            self.inner
                .comment_reader()
                .ok_or_else(|| DomainError::new(ErrorCode::UnsupportedCapability, "comments"))?
                .scan_comments(terms, filter, after, limit)
        })
    }
    fn comment_links(
        &self,
        ids: &[CommentId],
    ) -> std::result::Result<Vec<CommentLink>, DomainError> {
        self.checked(|| {
            self.inner
                .comment_reader()
                .ok_or_else(|| DomainError::new(ErrorCode::UnsupportedCapability, "comments"))?
                .comment_links(ids)
        })
    }
}

/// Context-free validation used before local preparation/daemon discovery.
pub fn is_query_operation(operation: Operation) -> bool {
    codeana_query::OPERATIONS.contains(&operation.as_str())
}

pub fn preflight_request(request: &TaskInput) -> Result<()> {
    input_contract::validate(request)?;
    codeana_query::preflight(request)
}

#[cfg(test)]
mod reader_tests {
    use super::*;
    struct IndexedReader;
    impl SourceContext for IndexedReader {
        fn manifest(&self) -> &Manifest {
            panic!("not needed for aggregate transport")
        }
        fn revision(&self) -> &Revision {
            panic!("not needed for aggregate transport")
        }
    }
    impl GraphAccess for IndexedReader {
        fn scan(
            &self,
            filter: &FactFilter,
            after: &str,
            limit: usize,
        ) -> std::result::Result<Vec<Fact>, DomainError> {
            let _ = (filter, after, limit);
            Err(ErrorCode::UnsupportedCapability.as_str().into())
        }

        fn scan_symbols(
            &self,
            _: &str,
            _: &FactFilter,
            after: &str,
            limit: usize,
        ) -> std::result::Result<Vec<Fact>, DomainError> {
            if after != "last" || limit != 512 {
                return Err("SCAN_ARGUMENTS_LOST".into());
            }
            Ok(Vec::new())
        }
        fn select(&self, _: &FactFilter) -> std::result::Result<Vec<Fact>, DomainError> {
            Err("BODY_SCAN_NOT_ALLOWED".into())
        }
        fn search_symbols_filtered(
            &self,
            _: &str,
            _: &FactFilter,
        ) -> std::result::Result<Vec<Fact>, DomainError> {
            Ok(Vec::new())
        }
    }
    impl AnnotationReader for IndexedReader {}
    impl OverviewReader for IndexedReader {
        fn count_by_kind(
            &self,
            _: &FactFilter,
        ) -> std::result::Result<BTreeMap<String, u64>, DomainError> {
            Ok(BTreeMap::from([("declaration".into(), 100001)]))
        }
    }
    impl DependencyReader for IndexedReader {
        fn reverse_file_dependencies(
            &self,
            targets: &[FileKey],
            source_world: Option<&str>,
            after: &str,
            limit: usize,
        ) -> std::result::Result<Vec<FileDependency>, DomainError> {
            if targets
                != [FileKey {
                    world: "main".into(),
                    path: "Target.java".into(),
                }]
                || source_world != Some("test")
                || after != "last"
                || limit != 512
            {
                return Err("FILE_DEPENDENCY_ARGUMENTS_LOST".into());
            }
            Ok(Vec::new())
        }
        fn reverse_dependencies(
            &self,
            targets: &[String],
            _: &FactFilter,
            after: &str,
            limit: usize,
        ) -> std::result::Result<Vec<Fact>, DomainError> {
            if targets != ["target"] || after != "last" || limit != 512 {
                return Err("DEPENDENCY_ARGUMENTS_LOST".into());
            }
            Ok(Vec::new())
        }
        fn unresolved_consumers(
            &self,
            targets: &[String],
            _: &FactFilter,
            after: &str,
            limit: usize,
        ) -> std::result::Result<Vec<Fact>, DomainError> {
            if targets != ["missing()"] || after != "last" || limit != 512 {
                return Err("DEPENDENCY_ARGUMENTS_LOST".into());
            }
            Ok(Vec::new())
        }
    }
    #[test]
    fn cancellation_wrapper_preserves_sql_aggregate_and_filtered_search() {
        let cancel = CancellationToken::new();
        let reader = CancelableReader {
            inner: &IndexedReader,
            cancel: &cancel,
        };
        let files = [FileKey {
            world: "main".into(),
            path: "Target.java".into(),
        }];
        assert!(
            reader
                .reverse_file_dependencies(&files, Some("test"), "last", 512)
                .unwrap()
                .is_empty()
        );
        assert!(
            reader
                .reverse_dependencies(&["target".into()], &FactFilter::default(), "last", 512)
                .unwrap()
                .is_empty()
        );
        assert!(
            reader
                .unresolved_consumers(&["missing()".into()], &FactFilter::default(), "last", 512)
                .unwrap()
                .is_empty()
        );
        assert!(
            reader
                .scan_symbols("same", &FactFilter::default(), "last", 512)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            reader.count_by_kind(&FactFilter::default()).unwrap()["declaration"],
            100001
        );
        assert!(
            reader
                .search_symbols_filtered("Api", &FactFilter::default())
                .unwrap()
                .is_empty()
        );
        cancel.cancel();
        assert_eq!(
            reader
                .reverse_file_dependencies(&files, Some("test"), "last", 512)
                .unwrap_err(),
            "CANCELLED"
        );
        assert_eq!(
            reader
                .reverse_dependencies(&["target".into()], &FactFilter::default(), "last", 512)
                .unwrap_err(),
            "CANCELLED"
        );
        assert_eq!(
            reader
                .unresolved_consumers(&["missing()".into()], &FactFilter::default(), "last", 512)
                .unwrap_err(),
            "CANCELLED"
        );
        assert_eq!(
            reader
                .scan_symbols("same", &FactFilter::default(), "last", 512)
                .unwrap_err(),
            "CANCELLED"
        );
        assert_eq!(
            reader.count_by_kind(&FactFilter::default()).unwrap_err(),
            "CANCELLED"
        );
        assert_eq!(
            reader
                .search_symbols_filtered("Api", &FactFilter::default())
                .unwrap_err(),
            "CANCELLED"
        );
    }
}
