//! A bounded set of independent graph reads with one revision lease.
mod text;

use super::{
    DirectQuery, input_contract, output, presentation, project_path, query_service, resource_error,
    scheduler, task_runner, timings,
};
use crate::ports::repositories::QueryRepository;
use crate::query_reader::CancelableReader;
use anyhow::{Context, Result, ensure};
use codeana_contracts::diagnostics::{self, Clock, Trace};
use codeana_model::{
    BatchInput, DeliveryOptions, DeliveryState, DomainError, ErrorCode, Evidence, ExecutionState,
    FactKind, MAX_FRAME, MAX_TASK_DEADLINE_SECONDS, Operation, Output, OutputFormat,
    PublicationState, QueryAction, Record, ResourceBudget, ResourceLimits, Revision, SourceContext,
    TaskInput, TaskResult, new_id, publication_language,
};
use codeana_storage::RevisionLease;
use scheduler::QueryClass;
use serde::Serialize;
use serde_json::value::RawValue;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{collections::BTreeSet, io::Write};
use tokio_util::sync::CancellationToken;

const MAX_BRANCHES: usize = 8;
const MAX_PARALLEL: usize = 2;
const MAX_RESPONSE: u64 = MAX_FRAME as u64 - 512;
const DEFAULT_RESPONSE: u64 = 32768;

struct Plan {
    branches: Vec<Branch>,
    join: Option<(usize, usize)>,
    byte_limit: usize,
}

struct Branch {
    plan: Arc<codeana_query::CompiledQuery>,
    name: String,
    request: TaskInput,
}

fn invalid(detail: &str) -> DomainError {
    DomainError::new(ErrorCode::BatchInvalidPlan, detail)
}

pub fn preflight(input: &BatchInput) -> Result<()> {
    Plan::parse(input).map(|_| ())
}

impl Plan {
    fn parse(input: &BatchInput) -> Result<Self> {
        ensure!(
            (1..=MAX_BRANCHES).contains(&input.branches.len()),
            invalid("expected 1 to 8 branches")
        );
        ensure!(
            input.deadline_seconds <= MAX_TASK_DEADLINE_SECONDS,
            invalid("deadline")
        );
        ensure!(
            input.max_records <= 100,
            invalid("maximum 100 records per branch")
        );
        let byte_limit = if input.max_output_bytes == 0 {
            DEFAULT_RESPONSE
        } else {
            input.max_output_bytes
        };
        ensure!(
            (2048..=MAX_RESPONSE).contains(&byte_limit),
            invalid("output byte budget")
        );
        ensure!(
            input.request_id.len() <= 128
                && input.project.len() <= 4096
                && input.revision.len() <= 512
                && input.scope.len() <= 64
                && input.world.len() <= 512
                && input.module.len() <= 512,
            invalid("context field too long")
        );
        let mut branches = Vec::with_capacity(input.branches.len());
        let mut names = BTreeSet::new();
        for entry in &input.branches {
            ensure!(
                !entry.name.is_empty()
                    && entry.name.len() <= 64
                    && entry
                        .name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    && names.insert(entry.name.as_str()),
                invalid("branch names must be unique identifiers")
            );
            let operation = entry.operation;
            ensure!(
                matches!(
                    operation,
                    Operation::Resolve
                        | Operation::Calls
                        | Operation::CallSites
                        | Operation::References
                        | Operation::Dispatch
                        | Operation::Source
                ),
                invalid("branch operation")
            );
            ensure!(
                !entry.selector.is_empty() && entry.selector.len() <= 8192,
                invalid("selector")
            );
            ensure!(
                entry.relation.is_empty() || operation == Operation::References,
                invalid("relation requires references")
            );
            ensure!(
                entry.direction.is_empty()
                    || matches!(
                        operation,
                        Operation::References | Operation::Calls | Operation::CallSites
                    ),
                invalid("direction requires a directional branch")
            );
            let req = TaskInput {
                delivery: DeliveryOptions {
                    format: Some(OutputFormat::Json),
                    ..Default::default()
                },
                command: codeana_model::OperationArgs {
                    operation,
                    selector: entry.selector.clone(),
                    scope: if input.scope.is_empty() {
                        "ALL".into()
                    } else {
                        input.scope.clone()
                    },
                    world: input.world.clone(),
                    module: input.module.clone(),
                    direction: entry.direction,
                    before: entry.before,
                    after: entry.after,
                    owner: entry.owner,
                    algorithm: entry.algorithm,
                    analysis_world: entry.analysis_world,
                    relation: entry.relation.clone(),
                    source_mode: entry.source_mode,
                    unique: entry.unique,
                    depth: u32::from(operation == Operation::Calls),
                    max_records: if input.max_records == 0 {
                        100
                    } else {
                        input.max_records
                    },
                    max_output_bytes: byte_limit,
                    ..Default::default()
                },
                ..Default::default()
            };
            input_contract::validate(&req)?;
            let plan = query_service::compile_query(&req)?;
            branches.push(Branch {
                plan,
                name: entry.name.clone(),
                request: req,
            });
        }
        let join = input
            .join
            .as_ref()
            .map(|join| -> Result<_> {
                let select = |name: &str, operation| {
                    branches
                        .iter()
                        .position(|b| b.name == name && b.request.command.operation == operation)
                        .with_context(|| {
                            invalid("join requires named calls and call-sites branches")
                        })
                };
                Ok((
                    select(&join.calls, Operation::Calls)?,
                    select(&join.call_sites, Operation::CallSites)?,
                ))
            })
            .transpose()?;
        Ok(Self {
            branches,
            join,
            byte_limit: byte_limit as usize,
        })
    }
}

pub(super) async fn run(
    runtime: Arc<task_runner::TaskService>,
    store: Arc<dyn QueryRepository>,
    mut input: BatchInput,
    token: CancellationToken,
) -> Result<DirectQuery> {
    if input.request_id.is_empty() {
        input.request_id = new_id("query");
    }
    let current = diagnostics::current();
    let trace = if current.trace_id.is_none() {
        Trace::incoming(None, "query-batch", &input.request_id)
    } else {
        current.request(&input.request_id)
    };
    let started = Clock::start();
    let plan = Plan::parse(&input)?;
    let admission = runtime.begin_batch()?;
    trace.phase("admission", started);
    if diagnostics::detailed() {
        trace.event("request_start", None, started, serde_json::Value::Null);
    }
    let deadline = Instant::now()
        + Duration::from_secs(if input.deadline_seconds == 0 {
            120
        } else {
            input.deadline_seconds
        });
    // The owned task keeps its admission and joins its blocking readers even
    // when a gRPC caller drops the request future.
    tokio::spawn(async move {
        let _admission = admission;
        let expiry = token.clone();
        let timer = tokio::spawn(async move {
            tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
            expiry.cancel();
        });
        let request_id = input.request_id.clone();
        let compact_text = input.compact_text;
        let strict = input.strict;
        let byte_limit = plan.byte_limit;
        let result = trace
            .clone()
            .scope(execute(
                runtime, store, plan, input, token, deadline, started,
            ))
            .await;
        timer.abort();
        match result {
            Ok((bytes, partial)) => {
                let result = batch_status(partial, strict);
                Ok(batch_reply(compact_text, bytes, byte_limit, result))
            }
            Err(error) => {
                let code = diagnostics::error_code(&error);
                trace.terminal(started, trace_outcome(code), code, serde_json::Value::Null);
                if matches!(code, "REVISION_CHANGED" | "NO_INDEX" | "INDEX_UPDATING") {
                    return binding_failure(
                        &request_id,
                        task_runner::task_failure(error),
                        byte_limit,
                        compact_text,
                    );
                }
                Err(error)
            }
        }
    })
    .await?
}

fn batch_reply(
    compact_text: bool,
    bytes: Vec<u8>,
    limit: usize,
    mut result: TaskResult,
) -> DirectQuery {
    let request = TaskInput {
        delivery: DeliveryOptions {
            format: Some(if compact_text {
                OutputFormat::Text
            } else {
                OutputFormat::Json
            }),
            ..Default::default()
        },
        command: codeana_model::OperationArgs {
            max_output_bytes: limit as u64,
            ..Default::default()
        },
        ..Default::default()
    };
    output::prepare(&request, &mut result);
    DirectQuery {
        bytes,
        result,
        _lease: None,
    }
}

struct Bound {
    lease: RevisionLease,
    world: String,
    work: u64,
    bytes: u64,
}

fn bind(
    store: &dyn QueryRepository,
    input: &BatchInput,
    cancel: &CancellationToken,
) -> Result<Bound> {
    ensure!(
        !cancel.is_cancelled(),
        DomainError::new(ErrorCode::Cancelled, "")
    );
    ensure!(!input.project.is_empty(), invalid("project is required"));
    let root = project_path(Path::new(&input.project))?;
    let path = root
        .to_str()
        .context(DomainError::new(ErrorCode::NonUtf8Project, ""))?;
    let (project, checkout) = store.known_project_path(path)?.with_context(|| {
        if root.is_dir() {
            DomainError::new(ErrorCode::NoIndex, "")
        } else {
            DomainError::new(ErrorCode::ProjectNotRegistered, "")
        }
    })?;
    let budget = ResourceBudget::new(codeana_config::query_limits(&root, store.home())?);
    let lease = timings::query_phase("pin_revision", || {
        store.pin_query_revision(&project, &checkout, &input.revision, &budget)
    })?;
    let world = select_world(lease.revision(), input, &budget, cancel)?;
    let usage = budget.usage();
    Ok(Bound {
        lease,
        world,
        work: usage.limits.max_work - usage.work,
        bytes: usage.limits.max_payload_bytes - usage.payload_bytes,
    })
}

fn select_world(
    revision: &Revision,
    input: &BatchInput,
    budget: &ResourceBudget,
    cancel: &CancellationToken,
) -> Result<String> {
    let mut selected = None;
    for source in &revision.manifest.files {
        ensure!(
            !cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        budget.charge(1, 0)?;
        if publication_language(source).is_none()
            || (!input.module.is_empty() && input.module != source.module)
            || (!input.scope.is_empty() && input.scope != "ALL" && input.scope != source.scope)
            || (!input.world.is_empty() && input.world != source.world)
        {
            continue;
        }
        if let Some(previous) = selected {
            ensure!(
                previous == source.world,
                DomainError::new(ErrorCode::BatchWorldRequired, "choose one analysis world")
            );
        }
        selected = Some(source.world.as_str());
    }
    ensure!(
        input.world.is_empty() || selected.is_some(),
        invalid("world is absent from the selected scope")
    );
    Ok(selected.unwrap_or("").into())
}

async fn execute(
    runtime: Arc<task_runner::TaskService>,
    store: Arc<dyn QueryRepository>,
    plan: Plan,
    input: BatchInput,
    cancel: CancellationToken,
    deadline: Instant,
    started: Clock,
) -> Result<(Vec<u8>, bool)> {
    let trace = diagnostics::current();
    let lookup = store.clone();
    let pin_cancel = cancel.clone();
    let timing_pin = trace.clone();
    let input = Arc::new(input);
    let request = input.clone();
    let bound = Arc::new(
        tokio::task::spawn_blocking(move || {
            let bound = timing_pin.sync(|| bind(lookup.as_ref(), &request, &pin_cancel))?;
            codeana_storage::test_fault(lookup.home(), "query_batch_bound")?;
            Ok::<_, anyhow::Error>(bound)
        })
        .await??,
    );
    let trace = trace
        .revision(&bound.lease.revision().id)
        .world(&bound.world)
        .project(&bound.lease.revision().project);
    let count = plan.branches.len();
    let results = run_bounded(plan.branches, &cancel, |ordinal, mut branch| {
        branch.request.project.clone_from(&input.project);
        branch.request.revision = bound.lease.revision().id.clone();
        branch.request.command.world = bound.world.clone();
        let branch_trace = trace
            .clone()
            .branch(&branch.name)
            .operation(branch.request.command.operation.as_str());
        if cancel.is_cancelled() {
            let error = interrupted(deadline);
            let result = Finished::failure(branch, &bound, error.into());
            observe_branch(&branch_trace, Clock::start(), &result);
            return BranchJob::Complete(result);
        }
        let runtime = runtime.clone();
        let store = store.clone();
        let bound = bound.clone();
        let cancel = cancel.clone();
        BranchJob::Run(async move {
            let limits = ResourceLimits {
                max_work: share(bound.work, ordinal, count),
                max_payload_bytes: share(bound.bytes, ordinal, count),
            };
            run_branch(
                &runtime,
                store,
                bound,
                branch,
                limits,
                cancel,
                deadline,
                branch_trace,
            )
            .await
        })
    })
    .await?;
    let id = bound.lease.revision().id.clone();
    let world = bound.world.clone();
    let stale = bound.lease.stale();
    let join = plan.join;
    let request_id = input.request_id.clone();
    let byte_limit = plan.byte_limit;
    let compact_text = input.compact_text;
    let failures = results.iter().filter(|b| b.result.exit_code != 0).count();
    let interruption = [ErrorCode::Timeout, ErrorCode::Cancelled]
        .into_iter()
        .find(|code| results.iter().any(|b| b.result.code == code.as_str()));
    let (outcome, code) = interruption.as_ref().map_or(("ok", "OK"), |code| {
        (trace_outcome(code.as_str()), code.as_str())
    });
    let encoding = Clock::start();
    let (bytes, partial) = tokio::task::spawn_blocking(move || {
        render(
            results,
            join,
            RenderContext {
                strict: input.strict,
                revision: &id,
                world: &world,
                request_id: &request_id,
                limit: byte_limit,
                stale,
                compact_text,
            },
        )
    })
    .await??;
    trace.phase("delivery_encode", encoding);
    trace.terminal(
        started,
        outcome,
        code,
        serde_json::json!({
            "partial": partial, "branches": count, "failed_branches": failures,
        }),
    );
    Ok((bytes, partial))
}

enum BranchJob<T, F> {
    Complete(T),
    Run(F),
}

async fn run_bounded<I, T, F>(
    inputs: Vec<I>,
    cancel: &CancellationToken,
    mut launch: impl FnMut(usize, I) -> BranchJob<T, F>,
) -> Result<Vec<T>>
where
    T: Send + 'static,
    F: std::future::Future<Output = T> + Send + 'static,
{
    let mut results = std::iter::repeat_with(|| None)
        .take(inputs.len())
        .collect::<Vec<_>>();
    let mut pending = inputs.into_iter().enumerate();
    let mut active = tokio::task::JoinSet::new();
    loop {
        while active.len() < MAX_PARALLEL {
            let Some((ordinal, input)) = pending.next() else {
                break;
            };
            match launch(ordinal, input) {
                BranchJob::Complete(value) => results[ordinal] = Some(value),
                BranchJob::Run(job) => {
                    active.spawn(async move { (ordinal, job.await) });
                }
            }
        }
        match active.join_next().await {
            Some(Ok((ordinal, finished))) => results[ordinal] = Some(finished),
            Some(Err(error)) => {
                cancel.cancel();
                while active.join_next().await.is_some() {}
                return Err(error.into());
            }
            None => break,
        }
    }
    results
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .context("BATCH_RESULT_INCOMPLETE")
}

fn share(total: u64, ordinal: usize, count: usize) -> u64 {
    total / count as u64 + u64::from((ordinal as u64) < total % count as u64)
}

fn interrupted(deadline: Instant) -> DomainError {
    let code = if Instant::now() >= deadline {
        ErrorCode::Timeout
    } else {
        ErrorCode::Cancelled
    };
    DomainError::new(code, "")
}

struct Finished {
    branch: Branch,
    result: TaskResult,
}
impl Finished {
    fn failure(branch: Branch, bound: &Bound, error: anyhow::Error) -> Self {
        let revision = bound.lease.revision();
        let code = error
            .downcast_ref::<DomainError>()
            .map_or("FAILED", |err| err.code.as_str());
        let mut result = TaskResult::failure(
            code,
            presentation::recovery::describe(&error, error.to_string()),
            match code {
                "CANCELLED" => 130,
                "TIMEOUT" => 124,
                _ => 1,
            },
        );
        result.revision = revision.id.clone();
        result.producer = revision.producer.clone();
        result.publication = PublicationState::NotRequested;
        Self { branch, result }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_branch(
    runtime: &task_runner::TaskService,
    store: Arc<dyn QueryRepository>,
    bound: Arc<Bound>,
    branch: Branch,
    limits: ResourceLimits,
    cancel: CancellationToken,
    deadline: Instant,
    trace: Trace,
) -> Finished {
    let started = Clock::start();
    let permit = match runtime.scheduler.query(QueryClass::Heavy, &cancel).await {
        Ok(permit) => permit,
        Err(_) => {
            trace.phase("branch_queue", started);
            let result = Finished::failure(branch, &bound, interrupted(deadline).into());
            observe_branch(&trace, started, &result);
            return result;
        }
    };
    trace.phase("branch_queue", started);
    let budget = ResourceBudget::new(limits);
    let req = branch.request.clone();
    let plan = branch.plan.clone();
    let lease = bound.lease.clone();
    let token = cancel.clone();
    let worker_trace = trace.clone();
    let blocking = Clock::start();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        worker_trace.phase("blocking_wait", blocking);
        timings::source_scope(worker_trace, || {
            query_branch(store.as_ref(), lease, &req, &plan, budget, &token)
        })
    })
    .await;
    let finished = match result {
        Ok(Ok(output)) => Finished {
            branch,
            result: TaskResult::success(output),
        },
        result => {
            let error = if cancel.is_cancelled() {
                interrupted(deadline).into()
            } else {
                result
                    .map_err(anyhow::Error::from)
                    .and_then(|r| r)
                    .unwrap_err()
            };
            Finished::failure(branch, &bound, error)
        }
    };
    observe_branch(&trace, started, &finished);
    finished
}

fn trace_outcome(code: &str) -> &'static str {
    match code {
        "OK" => "ok",
        "CANCELLED" => "cancelled",
        "TIMEOUT" => "timeout",
        _ => "failed",
    }
}

fn observe_branch(trace: &Trace, started: Clock, finished: &Finished) {
    if diagnostics::detailed() {
        let code = finished.result.code.as_str();
        trace.event(
            "branch_end",
            None,
            started,
            serde_json::json!({
                "code": diagnostics::safe_id(code), "outcome": trace_outcome(code),
                "enumeration": finished.result.output.evidence.enumeration,
                "semantic": finished.result.output.evidence.semantic,
            }),
        );
    }
}

fn query_branch(
    store: &dyn QueryRepository,
    lease: RevisionLease,
    req: &TaskInput,
    plan: &codeana_query::CompiledQuery,
    budget: ResourceBudget,
    cancel: &CancellationToken,
) -> Result<Output> {
    let revision = lease.revision();
    let token = cancel.clone();
    codeana_storage::test_fault(store.home(), "query_batch_branch")?;
    match timings::query_phase("open_reader", || {
        store.read_query_lease(
            lease.clone(),
            budget.clone(),
            Arc::new(move || token.is_cancelled()),
        )
    }) {
        Ok(reader) => {
            let guarded = CancelableReader {
                inner: &reader,
                cancel,
            };
            let mut output = timings::query_phase("query_execute", || {
                let source = codeana_query::SourceReader {
                    locate: &|mode, source| {
                        let location = crate::query_service::locate_source(
                            Path::new(&req.project),
                            reader.revision(),
                            cancel,
                            mode,
                            source,
                        )?;
                        if req.command.operation == Operation::Source
                            && req.command.selector == source.path
                        {
                            ensure!(
                                (req.command.world.is_empty() || req.command.world == source.world)
                                    && (req.command.module.is_empty()
                                        || req.command.module == source.module)
                                    && (req.command.scope == "ALL"
                                        || req.command.scope == source.scope),
                                DomainError::new(ErrorCode::SourceUnavailable, "")
                            );
                        }
                        Ok(location)
                    },
                    read: &|unit, location| {
                        crate::query_service::read_source(store, unit, location, cancel)
                    },
                };
                plan.run_verified(&guarded, source)
            })
            .inspect_err(|error| {
                if !cancel.is_cancelled() && !resource_error(error) {
                    reader.discard_query_connection();
                }
            })?;
            ensure!(
                !cancel.is_cancelled(),
                DomainError::new(ErrorCode::Cancelled, "")
            );
            if output
                .records
                .iter()
                .any(|record| matches!(record, Record::Source(_)))
            {
                output.evidence.basis = Some(crate::query_service::read_basis(
                    req,
                    req.command.source_mode.unwrap_or_default(),
                    String::new(),
                ));
            }
            Ok(output)
        }
        Err(error) if resource_error(&error) => {
            let mut evidence = Evidence::complete();
            budget.apply(&mut evidence);
            Ok(Output {
                revision: revision.id.clone(),
                producer: revision.producer.clone(),
                evidence,
                ..Default::default()
            })
        }
        Err(error) => Err(error),
    }
}

#[derive(Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct Link {
    from: String,
    to: String,
    kind: String,
    site_id: String,
    #[serde(skip)]
    relation_index: usize,
    #[serde(skip)]
    site_index: usize,
}

fn join_rows(calls: &[Record], sites: &[Record]) -> Vec<Link> {
    let sites: BTreeMap<_, _> = sites
        .iter()
        .enumerate()
        .filter_map(|(index, record)| match record {
            Record::Fact(site) if site.fact.kind == FactKind::CallSite => {
                Some((site.fact.id.as_str(), index))
            }
            _ => None,
        })
        .collect();
    let mut links = Vec::new();
    for (index, record) in calls.iter().enumerate() {
        if let Record::Call(relation) = record {
            for site in &relation.sites {
                if let Some(site_index) = sites.get(site.as_str()) {
                    links.push(Link {
                        from: relation.from.clone(),
                        to: relation.to.clone(),
                        kind: relation.kind.clone(),
                        site_id: site.clone(),
                        relation_index: index,
                        site_index: *site_index,
                    });
                }
            }
        }
    }
    links.sort_unstable();
    links.dedup_by(|a, b| {
        (&a.from, &a.to, &a.kind, &a.site_id) == (&b.from, &b.to, &b.kind, &b.site_id)
    });
    links
}

struct Projected {
    branch: Branch,
    result: TaskResult,
    rows: Rows,
    computed: usize,
}

enum Rows {
    Json(Vec<Box<RawValue>>),
    Text(Vec<Record>),
}

impl Rows {
    fn len(&self) -> usize {
        match self {
            Self::Json(rows) => rows.len(),
            Self::Text(rows) => rows.len(),
        }
    }
}

fn binding_failure(
    request_id: &str,
    result: TaskResult,
    limit: usize,
    compact_text: bool,
) -> Result<DirectQuery> {
    if compact_text {
        let bytes = text::binding_failure(request_id, &result)?;
        ensure!(
            bytes.len() <= limit,
            DomainError::new(
                ErrorCode::BatchOutputBudget,
                "batch binding failure exceeds the byte budget"
            )
        );
        return Ok(batch_reply(true, bytes, limit, result));
    }
    let data = BatchData::<(), ()> {
        partial: false,
        branches: vec![],
        links: vec![],
    };
    let receipt =
        presentation::JsonReceipt::new("query-batch", &result, data).batch_context(request_id, "");
    let json = bounded_json(&receipt, limit)?.context(DomainError::new(
        ErrorCode::BatchOutputBudget,
        "batch binding failure exceeds the byte budget",
    ))?;
    Ok(batch_reply(false, json, limit, result))
}

#[derive(Serialize)]
struct BatchData<B, L> {
    partial: bool,
    branches: Vec<B>,
    links: Vec<L>,
}

fn batch_status(partial: bool, strict: bool) -> TaskResult {
    let mut result = TaskResult::success(Output::default());
    if partial {
        result.output.delivery.state = DeliveryState::Partial;
        if strict {
            result.reject_quality();
            result.output.delivery.strict_rejected = true;
        }
    }
    result
}

struct RenderContext<'a> {
    strict: bool,
    revision: &'a str,
    world: &'a str,
    request_id: &'a str,
    limit: usize,
    stale: bool,
    compact_text: bool,
}

impl Projected {
    fn next(&self, count: usize) -> Option<QueryAction> {
        let evidence = &self.result.output.evidence;
        (self.delivery_limit(count).is_some()
            || !evidence.enumeration && !evidence.limits.is_empty())
        .then_some(QueryAction::RefineBranch)
    }

    fn delivery_limit(&self, count: usize) -> Option<&'static str> {
        match (self.rows.len() < self.computed, count < self.rows.len()) {
            (true, true) => Some("records_and_bytes"),
            (true, false) => Some("records"),
            (false, true) => Some("bytes"),
            (false, false) => None,
        }
    }
}

fn render(
    mut finished: Vec<Finished>,
    join: Option<(usize, usize)>,
    context: RenderContext<'_>,
) -> Result<(Vec<u8>, bool)> {
    let mut projected = Vec::new();
    for entry in &mut finished {
        let computed = entry.result.output.records.len();
        entry
            .result
            .output
            .records
            .truncate(entry.branch.request.command.max_records as usize);
        projected.push(computed);
    }
    let links = join
        .map(|(a, b)| {
            join_rows(
                &finished[a].result.output.records,
                &finished[b].result.output.records,
            )
        })
        .unwrap_or_default();
    let mut branches = finished
        .into_iter()
        .zip(projected)
        .map(|(mut entry, computed)| -> Result<_> {
            let records = std::mem::take(&mut entry.result.output.records);
            let rows = if context.compact_text {
                entry.branch.request.delivery.format = Some(OutputFormat::CompactText);
                Rows::Text(records)
            } else {
                Rows::Json(
                    records
                        .iter()
                        .map(|record| {
                            RawValue::from_string(serde_json::to_string(
                                &presentation::public_record(record, false)?,
                            )?)
                            .map_err(Into::into)
                        })
                        .collect::<Result<Vec<_>>>()?,
                )
            };
            output::prepare(&entry.branch.request, &mut entry.result);
            Ok(Projected {
                branch: entry.branch,
                result: entry.result,
                rows,
                computed,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let total: usize = branches.iter().map(|b| b.rows.len()).sum();
    let mut encode = |count| -> Result<Option<(Vec<u8>, bool)>> {
        #[derive(Serialize)]
        struct Named<'a> {
            name: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            delivery_limit: Option<&'static str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            next: Option<QueryAction>,
            #[serde(flatten)]
            response: presentation::JsonReceipt<'a, presentation::Records<&'a [Box<RawValue>]>>,
        }
        let mut remaining: usize = count;
        let mut counts = Vec::new();
        let mut partial = false;
        for branch in &mut branches {
            let take = remaining.min(branch.rows.len());
            remaining -= take;
            counts.push(take);
            let result = &mut branch.result;
            let evidence = &result.output.evidence;
            let delivery = &mut result.output.delivery;
            delivery.returned = take;
            delivery.range_known = result.execution == ExecutionState::Completed;
            delivery.total = evidence.enumeration.then_some(branch.computed);
            delivery.state = if result.execution != ExecutionState::Completed {
                DeliveryState::Failed
            } else if take < branch.computed {
                DeliveryState::Partial
            } else {
                DeliveryState::Complete
            };
            partial |= delivery.state != DeliveryState::Complete
                || !evidence.enumeration
                || !evidence.semantic;
        }
        let visible_links = match join {
            Some((a, b)) => links
                .iter()
                .filter(|link| link.relation_index < counts[a] && link.site_index < counts[b])
                .collect(),
            None => Vec::new(),
        };
        if context.compact_text {
            return text::render(&context, &branches, &counts, join, &visible_links, partial)
                .map(|bytes| bytes.map(|bytes| (bytes, partial)));
        }
        let mut result = batch_status(partial, context.strict);
        result.revision = context.revision.to_owned();
        result.output.delivery.context.stale = context.stale;
        result.output.delivery.returned = counts.iter().sum();
        let data = BatchData {
            partial,
            branches: branches
                .iter()
                .zip(&counts)
                .map(|(branch, &count)| {
                    let Rows::Json(rows) = &branch.rows else {
                        unreachable!("batch format")
                    };
                    Named {
                        name: &branch.branch.name,
                        delivery_limit: branch.delivery_limit(count),
                        next: branch.next(count),
                        response: presentation::json_receipt(
                            branch.branch.request.command.operation,
                            &branch.result,
                            &rows[..count],
                        ),
                    }
                })
                .collect(),
            links: visible_links,
        };
        let receipt = presentation::JsonReceipt::new("query-batch", &result, data)
            .batch_context(context.request_id, context.world);
        bounded_json(&receipt, context.limit).map(|bytes| bytes.map(|bytes| (bytes, partial)))
    };
    if let Some(full) = encode(total)? {
        return Ok(full);
    }
    let mut fit = encode(0)?.context(DomainError::new(
        ErrorCode::BatchOutputBudget,
        "branch receipts exceed the byte budget",
    ))?;
    let (mut low, mut high) = (0usize, total.saturating_sub(1));
    while low < high {
        let middle = low + (high - low).div_ceil(2);
        if let Some(candidate) = encode(middle)? {
            low = middle;
            fit = candidate;
        } else {
            high = middle - 1;
        }
    }
    Ok(fit)
}

fn bounded_json(value: &impl Serialize, limit: usize) -> Result<Option<Vec<u8>>> {
    struct Writer {
        bytes: Vec<u8>,
        limit: usize,
        exceeded: bool,
    }
    impl Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit - self.bytes.len() {
                self.exceeded = true;
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut writer = Writer {
        bytes: Vec::new(),
        limit: limit - 1,
        exceeded: false,
    };
    match serde_json::to_writer(&mut writer, value) {
        Ok(()) => {
            writer.bytes.push(b'\n');
            Ok(Some(writer.bytes))
        }
        Err(_) if writer.exceeded => Ok(None),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod scheduling_tests {
    use super::*;
    use codeana_model::BatchBranch;
    use tokio::sync::{mpsc, oneshot};
    use tokio::time::timeout;

    #[test]
    fn each_branch_compiles_once_and_cursors_do_not_compile() -> Result<()> {
        use crate::query_service::{REQUEST_COMPILES, Route};
        REQUEST_COMPILES.with(|n| n.set(0));
        let mut request = TaskInput {
            command: codeana_model::OperationArgs {
                operation: Operation::SearchCode,
                selector: "run".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(matches!(Route::compile(&request)?, Route::GraphQuery(_)));
        assert_eq!(REQUEST_COMPILES.with(|n| n.get()), 1);
        request.cursor = "frozen:1".into();
        assert!(matches!(Route::compile(&request)?, Route::FrozenPage));
        assert_eq!(REQUEST_COMPILES.with(|n| n.get()), 1);
        let plan = Plan::parse(&BatchInput {
            branches: [
                Operation::Resolve,
                Operation::Calls,
                Operation::CallSites,
                Operation::Source,
            ]
            .into_iter()
            .map(|operation| BatchBranch {
                name: operation.to_string(),
                operation,
                selector: "run".into(),
                ..Default::default()
            })
            .collect(),
            ..Default::default()
        })?;
        assert_eq!(REQUEST_COMPILES.with(|n| n.get()), 1 + plan.branches.len());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn two_branches_run_in_parallel_and_results_keep_request_order() {
        let (first, wait_first) = oneshot::channel();
        let (second, wait_second) = oneshot::channel();
        let (third, wait_third) = oneshot::channel();
        let (entered, mut starts) = mpsc::unbounded_channel();
        let limit = Duration::from_secs(1);
        let task = tokio::spawn(async move {
            run_bounded(
                vec![wait_first, wait_second, wait_third],
                &CancellationToken::new(),
                |ordinal, done| {
                    let entered = entered.clone();
                    BranchJob::Run(async move {
                        entered.send(ordinal).unwrap();
                        done.await.unwrap()
                    })
                },
            )
            .await
            .unwrap()
        });
        let first_pair = [
            timeout(limit, starts.recv()).await.unwrap().unwrap(),
            timeout(limit, starts.recv()).await.unwrap().unwrap(),
        ];
        assert_eq!(BTreeSet::from(first_pair), BTreeSet::from([0, 1]));
        assert!(timeout(limit, starts.recv()).await.is_err());
        second.send("second").unwrap();
        assert_eq!(timeout(limit, starts.recv()).await.unwrap(), Some(2));
        third.send("third").unwrap();
        assert!(!task.is_finished());
        first.send("first").unwrap();
        assert_eq!(
            timeout(limit, task).await.unwrap().unwrap(),
            ["first", "second", "third"]
        );
    }

    #[tokio::test]
    async fn panicking_branch_cancels_and_joins_its_peer() {
        let cancel = CancellationToken::new();
        let (peer_started, peer_ready) = oneshot::channel();
        let result = run_bounded(vec![Some(peer_ready), None], &cancel, {
            let mut peer_started = Some(peer_started);
            let peer_cancel = cancel.clone();
            move |_, ready| {
                let peer_started = ready.is_none().then(|| peer_started.take().unwrap());
                let cancel = peer_cancel.clone();
                BranchJob::Run(async move {
                    if let Some(ready) = ready {
                        ready.await.unwrap();
                        panic!("fixture branch failure");
                    }
                    peer_started.unwrap().send(()).unwrap();
                    cancel.cancelled().await;
                })
            }
        })
        .await;
        assert!(result.is_err());
        assert!(cancel.is_cancelled());
    }
}
