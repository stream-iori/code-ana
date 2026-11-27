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
            self.read_graph(req, root, &project, stale, &reader, cancel)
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
    fn read_graph(
        &self,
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
        if req.operation == codeana_model::Operation::SearchCode && req.search_in == SearchIn::Names
        {
            return self
                .paging
                .search_page(req, project, &guarded, cancel, stale);
        }
        let source = SourceReader {
            locate: &|unit| {
                if req.revision.is_empty() {
                    source_location(root, cancel, unit)
                } else {
                    archived_source(reader.revision(), unit, cancel)
                }
            },
            read: &|unit, location| read_source(&self.store, unit, location, cancel),
        };
        if req.operation == codeana_model::Operation::SearchText {
            return self
                .paging
                .text_page(req, &guarded, &|unit| source.bytes(unit), cancel, stale);
        }
        let mut out = timings::query_phase("query_execute", || {
            codeana_query::run_verified(&guarded, req, source)
        })?;
        ensure!(
            !cancel.is_cancelled(),
            codeana_model::DomainError::new(codeana_model::ErrorCode::Cancelled, "")
        );
        out.delivery.context.stale = stale;
        self.paging.page(req, project, out)
    }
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
