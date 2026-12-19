//! Fixed-context graph/text queries and frozen-page delivery; no maintenance commands.
use super::{BoundCommand, paging, presentation, resource_error, timings};
use crate::ports::repositories::QueryRepository;
use crate::query_reader::{CancelableReader, FilesReader};
use anyhow::{Context, Result, bail, ensure};
use codeana_config::Capture;
use codeana_model::{
    BudgetedSource, DomainError, ErrorCode, Evidence, MAX_FRAME, Output, ReadBasis, Record,
    ResourceBudget, Revision, SourceContext, SourceMode, SourceUnit, TaskCommand, TaskInput,
    TaskResult, VerifiedSource, WorktreeSource, digest, key, now, source_metrics,
};
use codeana_query::{CompiledQuery, SourceLocation, SourceReader};
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
#[derive(Clone)]
pub(super) struct QueryService {
    store: Arc<dyn QueryRepository>,
    paging: paging::PagingService,
}
impl QueryService {
    pub(super) fn new(
        store: impl QueryRepository + 'static,
        paging: paging::PagingService,
    ) -> Self {
        Self {
            store: Arc::new(store),
            paging,
        }
    }
    pub(super) fn execute(
        &self,
        route: &Route,
        req: &TaskInput,
        cancel: &CancellationToken,
    ) -> Result<TaskResult> {
        ensure!(
            !cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        let root = Path::new(&req.project);
        let (project, checkout) = self.store.project_path(&req.project)?;
        let query = match route {
            Route::FrozenPage => return self.paging.continue_page(req, &project),
            Route::GraphQuery(plan) => plan,
            _ => bail!(DomainError::new(ErrorCode::CaptureRequired, "")),
        };
        let budget = ResourceBudget::new(codeana_config::query_limits(root, self.store.home())?);
        let binding = timings::query_phase("pin_revision", || {
            self.store
                .pin_query_revision(&project, &checkout, &req.revision, &budget)
        });
        let lease = match binding {
            Ok(lease) => lease,
            Err(error) if resource_error(&error) => {
                return self.paging.resource_page(req, &project, None, &budget);
            }
            Err(error) => return Err(error),
        };
        let id = lease.revision().id.to_string();
        let stale = lease.stale();
        let trace = codeana_contracts::diagnostics::current()
            .revision(&id)
            .world(&req.command.world);
        trace.sync(|| {
            let token = cancel.clone();
            let reader = match timings::query_phase("open_reader", || {
                self.store.read_query_lease(
                    lease,
                    budget.clone(),
                    Arc::new(move || token.is_cancelled()),
                )
            }) {
                Ok(reader) => reader,
                Err(e) if resource_error(&e) => {
                    return self
                        .paging
                        .resource_page(req, &project, Some((&id, stale)), &budget);
                }
                Err(e) => return Err(e),
            };
            self.read_graph(query, req, root, &project, stale, &reader, cancel)
                .or_else(|error| {
                    if resource_error(&error) {
                        return self.paging.resource_page(
                            req,
                            &project,
                            Some((&id, stale)),
                            &budget,
                        );
                    }
                    if !cancel.is_cancelled() {
                        reader.discard_query_connection();
                    }
                    Err(error)
                })
        })
    }
    #[allow(clippy::too_many_arguments)]
    fn read_graph(
        &self,
        query: &CompiledQuery,
        req: &TaskInput,
        root: &Path,
        project: &str,
        stale: bool,
        reader: &codeana_storage::ReadContext,
        cancel: &CancellationToken,
    ) -> Result<TaskResult> {
        let guarded = CancelableReader {
            inner: reader,
            cancel,
        };
        if query.is_name_search() {
            return self
                .paging
                .search_page(req, query, project, &guarded, cancel, stale);
        }
        let source = SourceReader {
            locate: &|mode, unit| locate_source(root, reader.revision(), cancel, mode, unit),
            read: &|unit, location| read_source(self.store.as_ref(), unit, location, cancel),
        };
        if let Some(selection) = query.text() {
            let mode = selection.source_mode();
            return self.paging.text_page(
                req,
                selection,
                &guarded,
                &|unit| source.bytes(mode, unit),
                cancel,
                (
                    read_basis(req, mode, String::new()),
                    Some(reader.revision().id.to_string()),
                    stale,
                ),
            );
        }
        let mut out =
            timings::query_phase("query_execute", || query.run_verified(&guarded, source))?;
        let source_mode = query.output_source_mode();
        if out
            .records
            .iter()
            .any(|record| matches!(record, Record::Source(_)))
            && let Some(mode) = source_mode
        {
            out.evidence.basis = Some(read_basis(req, mode, String::new()));
        }
        ensure!(
            !cancel.is_cancelled(),
            codeana_model::DomainError::new(codeana_model::ErrorCode::Cancelled, "")
        );
        out.delivery.context.stale = stale;
        self.paging.page(req, project, out)
    }
}

pub(super) fn read_basis(req: &TaskInput, mode: SourceMode, capture: String) -> ReadBasis {
    ReadBasis {
        source_mode: mode,
        capture,
        world: req.command.world.clone(),
        scope: req.command.scope.clone(),
        module: req.command.module.clone(),
    }
}

#[derive(Clone)]
pub(super) enum Route {
    FrozenPage,
    WorktreeSource,
    WorktreeText(Arc<CompiledQuery>),
    GraphQuery(Arc<CompiledQuery>),
}

#[cfg(test)]
thread_local! { pub(super) static REQUEST_COMPILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

pub(super) fn compile_query(req: &TaskInput) -> Result<Arc<CompiledQuery>> {
    #[cfg(test)]
    REQUEST_COMPILES.with(|count| count.set(count.get() + 1));
    Ok(Arc::new(CompiledQuery::compile(req.into())?))
}

impl Route {
    pub(super) fn compile(req: &TaskInput) -> Result<Self> {
        if !req.cursor.is_empty() {
            return Ok(Self::FrozenPage);
        }
        let plan = compile_query(req)?;
        if req.worktree_source.is_some() {
            return Ok(Self::WorktreeSource);
        }
        if plan
            .text()
            .is_some_and(|text| text.source_mode() == SourceMode::Worktree)
        {
            return Ok(Self::WorktreeText(plan));
        }
        Ok(Self::GraphQuery(plan))
    }
}

pub(super) fn live_text(command: &BoundCommand) -> Option<&Arc<CompiledQuery>> {
    match command {
        TaskCommand::Query(Route::WorktreeText(plan)) => Some(plan),
        _ => None,
    }
}

/// Owned evidence from the guard and eager capture. Queued text jobs keep frozen bytes
/// without holding the active graph reader while they wait for execution.
pub(super) struct PreparedLiveText {
    plan: Arc<CompiledQuery>,
    budget: ResourceBudget,
    binding: Option<(String, bool)>,
    capture: Option<Capture>,
}

impl PreparedLiveText {
    pub(super) fn capture(
        store: &dyn QueryRepository,
        root: &Path,
        req: &TaskInput,
        plan: Arc<CompiledQuery>,
        budget: ResourceBudget,
        cancelled: codeana_config::CaptureCancellation,
    ) -> Result<Self> {
        let mut prepared = Self {
            plan,
            budget,
            binding: None,
            capture: None,
        };
        let lease = if req.revision.is_empty() {
            None
        } else {
            let (project, checkout) = store.project_path(&req.project)?;
            match store.pin_query_revision(&project, &checkout, &req.revision, &prepared.budget) {
                Ok(lease) => Some(lease),
                Err(error) if resource_error(&error) => return Ok(prepared),
                Err(error) => return Err(error),
            }
        };
        prepared.binding = lease
            .as_ref()
            .map(|bound| (bound.revision().id.to_string(), bound.stale()));
        codeana_storage::test_fault(store.home(), "before_capture")?;
        match codeana_config::capture_controlled(
            root,
            &codeana_config::CaptureOptions {
                purpose: codeana_config::CapturePurpose::WorktreeText,
                deadline_seconds: req.deadline_seconds,
                ..Default::default()
            },
            Some(&prepared.budget),
            cancelled,
        ) {
            Ok(capture) => prepared.capture = Some(capture),
            Err(error) if resource_error(&error) => (),
            Err(error) => return Err(error),
        }
        Ok(prepared)
    }

    pub(super) fn execute(
        self,
        paging: &paging::PagingService,
        req: &TaskInput,
        project: &str,
        cancel: &CancellationToken,
    ) -> Result<TaskResult> {
        ensure!(
            !cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        match self.capture {
            Some(capture) => execute_live_text(
                paging,
                req,
                &self.plan,
                capture,
                &self.budget,
                cancel,
                self.binding,
            ),
            None => paging.resource_page(
                req,
                project,
                self.binding
                    .as_ref()
                    .map(|(id, stale)| (id.as_str(), *stale)),
                &self.budget,
            ),
        }
    }
}

pub(super) fn execute_worktree_source(
    paging: &paging::PagingService,
    req: &TaskInput,
    project: &str,
    selection: &WorktreeSource,
    (bytes, hash): (Vec<u8>, String),
    budget: &ResourceBudget,
    cancel: &CancellationToken,
) -> Result<TaskResult> {
    let capture = key("worktree_file", &[&selection.path, &hash]);
    let records = match codeana_query::worktree_snippets(
        selection,
        &bytes,
        hash,
        req.command.max_output_bytes,
        &|work, payload| {
            if cancel.is_cancelled() {
                return Err(DomainError::new(ErrorCode::Cancelled, ""));
            }
            budget.charge(work, payload)
        },
    ) {
        Ok(records) => records,
        Err(error) if resource_error(&error) => Vec::new(),
        Err(error) => return Err(error),
    };
    ensure!(
        !cancel.is_cancelled(),
        DomainError::new(ErrorCode::Cancelled, "")
    );
    let mut evidence = Evidence::complete();
    evidence.basis = Some(read_basis(req, SourceMode::Worktree, capture));
    budget.apply(&mut evidence);
    paging.page(
        req,
        project,
        Output {
            records,
            evidence,
            ..Default::default()
        },
    )
}

fn execute_live_text(
    paging: &paging::PagingService,
    req: &TaskInput,
    plan: &CompiledQuery,
    c: Capture,
    budget: &ResourceBudget,
    cancel: &CancellationToken,
    binding: Option<(String, bool)>,
) -> Result<TaskResult> {
    let profile = digest(&(
        c.effective.capture_digest.clone(),
        &c.effective.config.search.text.include,
    ));
    let capture = key("worktree_text", &[&c.manifest.id(), &profile]);
    let reader = FilesReader(Revision {
        archive: Default::default(),
        unit_ownership: None,
        id: capture.clone(),
        target: c.target,
        project: c.project.clone(),
        checkout: c.checkout,
        manifest: c.manifest,
        profile,
        producer: "rust-text-v1".into(),
        created: now(),
    });
    let reader = BudgetedSource {
        inner: &reader,
        budget,
    };
    let selection = plan.text().expect("compiled worktree text");
    paging.text_page(
        req,
        selection,
        &reader,
        &|s| {
            ensure!(
                !cancel.is_cancelled(),
                DomainError::new(ErrorCode::Cancelled, "")
            );
            if let Some(bytes) = c.text_bytes.get(&s.hash) {
                return Ok(bytes.to_vec());
            }
            c.blobs
                .get(&s.hash)
                .context(DomainError::new(ErrorCode::CaptureBlobMissing, ""))?
                .read(MAX_FRAME)
        },
        cancel,
        (
            read_basis(req, SourceMode::Worktree, capture),
            binding.as_ref().map(|(id, _)| id.clone()),
            binding.is_some_and(|(_, stale)| stale),
        ),
    )
}

pub(super) fn frozen_source(cancel: &CancellationToken) -> Result<SourceLocation> {
    ensure!(
        !cancel.is_cancelled(),
        DomainError::new(ErrorCode::Cancelled, "")
    );
    Ok(SourceLocation::Frozen)
}

pub(super) fn archived_source(
    revision: &Revision,
    unit: &SourceUnit,
    cancel: &CancellationToken,
) -> Result<SourceLocation> {
    let location = frozen_source(cancel)?;
    ensure!(
        revision.archive.contains(unit),
        DomainError::new(ErrorCode::SourceUnavailable, "body not archived")
    );
    Ok(location)
}

pub(super) fn locate_source(
    root: &Path,
    revision: &Revision,
    cancel: &CancellationToken,
    mode: SourceMode,
    unit: &SourceUnit,
) -> Result<SourceLocation> {
    match mode {
        SourceMode::Worktree => source_location(root, cancel, unit),
        SourceMode::Archive => archived_source(revision, unit, cancel),
    }
}

fn source_location(
    root: &Path,
    cancel: &CancellationToken,
    unit: &SourceUnit,
) -> Result<SourceLocation> {
    ensure!(
        !cancel.is_cancelled(),
        DomainError::new(ErrorCode::Cancelled, "")
    );
    let real = root.join(&unit.path).canonicalize()?;
    ensure!(
        real.starts_with(root),
        DomainError::new(ErrorCode::SourceEscape, "")
    );
    Ok(SourceLocation::Worktree(real))
}

pub(super) fn read_source(
    store: &dyn QueryRepository,
    unit: &SourceUnit,
    location: &SourceLocation,
    cancel: &CancellationToken,
) -> Result<VerifiedSource> {
    ensure!(
        !cancel.is_cancelled(),
        DomainError::new(ErrorCode::Cancelled, "")
    );
    timings::query_phase("source_read_verify", || match location {
        SourceLocation::Frozen => store
            .verified_blob_bounded(&unit.hash, unit.size)
            .map_err(|e| {
                if matches!(
                    e.downcast_ref::<DomainError>().map(|e| &e.code),
                    Some(ErrorCode::CorruptBlob | ErrorCode::SourceHashMismatch)
                ) {
                    return e.context(presentation::recovery::archive_error(
                        &unit.path, &unit.hash,
                    ));
                }
                e
            }),
        SourceLocation::Worktree(path) => {
            ensure!(
                path.metadata()?.len() == unit.size,
                DomainError::new(
                    ErrorCode::SourceHashMismatch,
                    "re-index or select --source-mode archive"
                )
            );
            let bytes = codeana_config::bounded_read(
                path,
                usize::try_from(unit.size)
                    .unwrap_or(usize::MAX)
                    .min(MAX_FRAME),
            )?;
            source_metrics::read(bytes.len());
            Ok(VerifiedSource::verify(
                bytes,
                &unit.hash,
                DomainError::new(
                    ErrorCode::SourceHashMismatch,
                    "re-index or select --source-mode archive",
                ),
            )?)
        }
    })
}
