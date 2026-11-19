//! Fixed-context graph/text queries and frozen-page delivery; no maintenance commands.
use super::*;
use codeana_query::{SourceLocation, SourceReader};
#[derive(Clone)]
pub(super) struct QueryService {
    store: Store,
    history: history::HistoryService,
}
impl QueryService {
    pub(super) fn new(store: Store, history: history::HistoryService) -> Self {
        Self { store, history }
    }
    pub(super) fn execute(&self, req: &Request, cancel: &CancellationToken) -> Result<TaskResult> {
        ensure!(
            !cancel.is_cancelled(),
            DomainError::new(ErrorCode::Cancelled, "")
        );
        ensure!(
            codeana_query::OPERATIONS.contains(&req.operation.as_str()),
            DomainError::new(ErrorCode::UnsupportedOperation, req.operation.to_string())
        );
        let root = Path::new(&req.project);
        let (project, checkout) = self.store.project_path(&req.project)?;

        if !req.cursor.is_empty() {
            return self.history.continue_page(req, &project);
        }
        let budget = ResourceBudget::new(codeana_config::query_limits(root, &self.store.home)?);
        if let Some(sid) = req.revision.strip_prefix("snapshot:") {
            let snapshot: history::Snapshot = match self
                .store
                .object_budgeted("snapshot", sid, &project, &budget)
            {
                Ok(snapshot) => snapshot,
                Err(e) if resource_error(&e) => {
                    return self.history.resource_page(
                        req,
                        &project,
                        &req.revision,
                        &budget,
                        vec![],
                    );
                }
                Err(e) => return Err(e),
            };
            if snapshot.revision.is_empty() {
                ensure!(
                    matches!(req.operation, Operation::Source | Operation::SearchText),
                    codeana_model::DomainError::new(
                        codeana_model::ErrorCode::AnalysisSnapshotRequired,
                        ""
                    )
                );
                let raw_reader = FilesReader(Revision {
                    unit_ownership: None,
                    id: format!("snapshot:{sid}"),
                    target: String::new(),
                    project: project.clone(),
                    checkout: checkout.clone(),
                    manifest: snapshot.manifest,
                    profile: snapshot.profile,
                    producer: "files-capture-v1".into(),
                    created: snapshot.created,
                });
                let reader = BudgetedSource {
                    inner: &raw_reader,
                    budget: &budget,
                };
                let source = SourceReader {
                    locate: &|_| frozen_source(cancel),
                    read: &|unit, location| read_source(&self.store, unit, location, cancel),
                };
                if req.operation == Operation::SearchText {
                    return self.history.text_page(
                        req,
                        &reader,
                        &|unit| source.bytes(unit),
                        vec![],
                        cancel,
                    );
                }
                let out = codeana_query::run_files_verified(&reader, req, source)?;
                ensure!(
                    !cancel.is_cancelled(),
                    codeana_model::DomainError::new(codeana_model::ErrorCode::Cancelled, "")
                );
                return self.history.page(req, &project, out, vec![]);
            }
        }
        let requested = if let Some(id) = req.revision.strip_prefix("snapshot:") {
            let s: history::Snapshot = match self
                .store
                .object_budgeted("snapshot", id, &project, &budget)
            {
                Ok(snapshot) => snapshot,
                Err(e) if resource_error(&e) => {
                    return self.history.resource_page(
                        req,
                        &project,
                        &req.revision,
                        &budget,
                        vec![],
                    );
                }
                Err(e) => return Err(e),
            };
            ensure!(
                !s.revision.is_empty(),
                codeana_model::DomainError::new(
                    codeana_model::ErrorCode::AnalysisSnapshotRequired,
                    ""
                )
            );
            s.revision
        } else {
            req.revision.clone()
        };
        let lease = match timings::query_phase("pin_revision", || {
            self.store
                .pin_query_revision(&project, &checkout, &requested, &budget)
        }) {
            Ok(lease) => lease,
            Err(e) if resource_error(&e) => {
                let refs = (!requested.is_empty())
                    .then(|| requested.clone())
                    .into_iter()
                    .collect();
                return self
                    .history
                    .resource_page(req, &project, &requested, &budget, refs);
            }
            Err(e) => return Err(e),
        };
        let id = lease.revision().id.to_string();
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
                    return self.history.resource_page(
                        req,
                        &project,
                        &id,
                        &budget,
                        vec![id.clone()],
                    );
                }
                Err(e) => return Err(e),
            };
            self.read_graph(req, root, &project, id, &reader, cancel)
                .inspect_err(|error| {
                    if !cancel.is_cancelled() && !resource_error(error) {
                        reader.discard_query_connection();
                    }
                })
        })
    }
    fn read_graph(
        &self,
        req: &Request,
        root: &Path,
        project: &str,
        id: String,
        reader: &codeana_storage::ReadContext,
        cancel: &CancellationToken,
    ) -> Result<TaskResult> {
        let guarded = CancelableReader {
            inner: reader,
            cancel,
        };
        if req.operation == codeana_model::Operation::SearchCode && req.search_in == SearchIn::Names
        {
            return self
                .history
                .search_page(req, project, &guarded, vec![id], cancel);
        }
        let source = SourceReader {
            locate: &|unit| source_location(req.revision.is_empty().then_some(root), cancel, unit),
            read: &|unit, location| read_source(&self.store, unit, location, cancel),
        };
        if req.operation == codeana_model::Operation::SearchText {
            return self.history.text_page(
                req,
                &guarded,
                &|unit| source.bytes(unit),
                vec![id],
                cancel,
            );
        }
        let out = timings::query_phase("query_execute", || {
            codeana_query::run_verified(&guarded, req, source)
        })?;
        ensure!(
            !cancel.is_cancelled(),
            codeana_model::DomainError::new(codeana_model::ErrorCode::Cancelled, "")
        );
        self.history.page(req, project, out, vec![id])
    }
}

pub(super) fn frozen_source(cancel: &CancellationToken) -> Result<SourceLocation> {
    ensure!(
        !cancel.is_cancelled(),
        DomainError::new(ErrorCode::Cancelled, "")
    );
    Ok(SourceLocation::Frozen)
}

fn source_location(
    root: Option<&Path>,
    cancel: &CancellationToken,
    unit: &SourceUnit,
) -> Result<SourceLocation> {
    let Some(root) = root else {
        return frozen_source(cancel);
    };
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
                    "re-index or select --revision",
                ),
            )?)
        }
    })
}
