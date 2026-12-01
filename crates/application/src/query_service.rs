//! Fixed-context graph/text queries and frozen-page delivery; no maintenance commands.
use super::*;
use codeana_query::{SourceLocation, SourceReader};
#[derive(Clone)]
pub(super) struct QueryService {
    store: Store,
    paging: paging::PagingService,
}
impl QueryService {
    pub(super) fn new(store: Store, paging: paging::PagingService) -> Self {
        Self { store, paging }
    }
    pub(super) fn execute(
        &self,
        query: &QueryRequest,
        req: &Request,
        cancel: &CancellationToken,
    ) -> Result<TaskResult> {
        ensure!(
            !cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        ensure!(
            codeana_query::OPERATIONS.contains(&query.operation.as_str()),
            DomainError::new(ErrorCode::UnsupportedOperation, query.operation.to_string())
        );
        let root = Path::new(&req.project);
        let (project, checkout) = self.store.project_path(&req.project)?;

        if !req.cursor.is_empty() {
            return self.paging.continue_page(req, &project);
        }
        let budget = ResourceBudget::new(codeana_config::query_limits(root, &self.store.home)?);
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
            .world(&req.world);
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
        query: &QueryRequest,
        req: &Request,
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
        if query.operation == Operation::SearchCode && query.search_in == SearchIn::Names {
            return self
                .paging
                .search_page(req, project, &guarded, cancel, stale);
        }
        let source = SourceReader {
            locate: &|mode, unit| locate_source(root, reader.revision(), cancel, mode, unit),
            read: &|unit, location| read_source(&self.store, unit, location, cancel),
        };
        if let Some(selection) = text_selection(req) {
            let mode = selection.source_mode.unwrap_or_default();
            return self.paging.text_page(
                req,
                selection.as_ref(),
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
        let mut out = timings::query_phase("query_execute", || {
            codeana_query::run_verified(&guarded, query, source)
        })?;
        let source_mode = if query.operation == Operation::Source {
            Some(query.source_mode.unwrap_or_default())
        } else {
            query
                .stages
                .last()
                .filter(|stage| stage.operation == Operation::Source)
                .map(|stage| stage.source_mode.unwrap_or_default())
        };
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

pub(super) fn read_basis(req: &Request, mode: SourceMode, capture: String) -> ReadBasis {
    ReadBasis {
        source_mode: mode,
        capture,
        world: req.world.clone(),
        scope: req.scope.clone(),
        module: req.module.clone(),
    }
}

pub(super) fn text_selection(req: &Request) -> Option<std::borrow::Cow<'_, Request>> {
    if req.operation == Operation::SearchText {
        return Some(std::borrow::Cow::Borrowed(req));
    }
    if req.operation == Operation::Pipeline
        && let [stage] = req.stages.as_slice()
        && stage.operation == Operation::SearchText
    {
        let mut query = req.clone();
        query.operation = stage.operation;
        query.selector.clone_from(&stage.selector);
        query.source_mode = stage.source_mode;
        query.stages.clear();
        return Some(std::borrow::Cow::Owned(query));
    }
    None
}

pub(super) fn uses_live_text(_command: &TaskCommand, request: &Request) -> bool {
    request.cursor.is_empty()
        && text_selection(request)
            .is_some_and(|q| q.source_mode.unwrap_or_default() == SourceMode::Worktree)
}

pub(super) fn live_text_binding(
    store: &Store,
    req: &Request,
    budget: &ResourceBudget,
) -> Result<Option<codeana_storage::RevisionLease>> {
    if req.revision.is_empty() {
        return Ok(None);
    }
    let (project, checkout) = store.project_path(&req.project)?;
    Ok(Some(store.pin_query_revision(
        &project,
        &checkout,
        &req.revision,
        budget,
    )?))
}

pub(super) fn execute_worktree_source(
    paging: &paging::PagingService,
    req: &Request,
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
        req.max_output_bytes,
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

pub(super) fn execute_live_text(
    paging: &paging::PagingService,
    req: &Request,
    c: Capture,
    budget: &ResourceBudget,
    cancel: &CancellationToken,
    binding: Option<&codeana_storage::RevisionLease>,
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
    let selection = text_selection(req).expect("text request");
    paging.text_page(
        req,
        selection.as_ref(),
        &reader,
        &|s| {
            ensure!(
                !cancel.is_cancelled(),
                DomainError::new(ErrorCode::Cancelled, "")
            );
            c.blobs
                .get(&s.hash)
                .context(DomainError::new(ErrorCode::CaptureBlobMissing, ""))?
                .read(MAX_FRAME)
        },
        cancel,
        (
            read_basis(req, SourceMode::Worktree, capture),
            binding.map(|bound| bound.revision().id.to_string()),
            binding.is_some_and(|bound| bound.stale()),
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
    store: &Store,
    unit: &SourceUnit,
    location: &SourceLocation,
    cancel: &CancellationToken,
) -> Result<VerifiedSource> {
    ensure!(
        !cancel.is_cancelled(),
        DomainError::new(ErrorCode::Cancelled, "")
    );
    timings::query_phase("source_read_verify", || match location {
        SourceLocation::Frozen => store.verified_blob_bounded(&unit.hash, unit.size),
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
