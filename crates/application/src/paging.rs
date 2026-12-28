use super::{project_path, timings};
use crate::ports::repositories::PageRepository;
use anyhow::{Context, Result, ensure};
use codeana_model::{
    BudgetedSource, DeliveryState, DeliveryStatus, DomainError, ErrorCode, Evidence, GraphReader,
    MAX_RESULT, Operation, Output, OutputFormat, PUBLIC_PROJECTION_VERSION, QueryOrderPolicy,
    QueryPageLimits, ReadBasis, Record, ResourceBudget, SourceContext, SourceUnit, TaskInput,
    TaskResult, digest, new_id, now, retained_size,
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Page<T = Output> {
    projection_version: u32,
    request: TaskInput,
    order_policy: QueryOrderPolicy,
    output: T,
    options: String,
    created: u64,
    total: usize,
}
/// Bounded in-memory prefix for streams. Spill when the record or memory cap is reached.
#[derive(Default)]
struct PageRecords {
    records: Vec<Record>,
    bytes: u64,
    spool: Option<codeana_storage::PageSpool>,
}
impl PageRecords {
    fn append(
        &mut self,
        store: &dyn PageRepository,
        limit: usize,
        batch: Vec<Record>,
    ) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        if let Some(spool) = &mut self.spool {
            return timings::query_phase("spool", || spool.append(&batch));
        }
        if self.records.len() + batch.len() <= limit {
            for record in &batch {
                self.bytes = self.bytes.saturating_add(retained_size(record)?);
            }
            if self.bytes <= MAX_RESULT as u64 {
                self.records.extend(batch);
                return Ok(());
            }
        }
        timings::query_phase("spool", || {
            let mut spool = store.page_spool()?;
            for accumulated in self.records.chunks(1024) {
                spool.append(accumulated)?;
            }
            spool.append(&batch)?;
            self.records.clear();
            self.spool = Some(spool);
            Ok(())
        })
    }
}

fn identities(records: &mut [Record], json: bool) -> Result<()> {
    for row in records {
        let Record::Fact(f) = row else {
            anyhow::bail!(DomainError::new(
                ErrorCode::InvalidArgument,
                "result has no navigable ID"
            ))
        };
        let id = f.fact.id.as_str();
        let reference = if json
            || !matches!(
                f.fact.kind,
                codeana_model::FactKind::Declaration
                    | codeana_model::FactKind::CallSite
                    | codeana_model::FactKind::ExternalSymbol
            ) {
            id.to_owned()
        } else {
            crate::presentation::reference(id, f.reference_width)
        };
        *row = Record::display(&serde_json::json!({"id":reference}))?;
    }
    Ok(())
}

fn count_record(output: &mut Output, n: usize) -> Result<()> {
    let exact = output.evidence.meets_strict_quality() && output.evidence.limits.is_empty();
    output.records = vec![Record::display(
        &serde_json::json!({"count":n,"exact":exact}),
    )?];
    Ok(())
}

fn option_request(req: &TaskInput) -> TaskInput {
    let mut r = req.clone();
    r.request_id.clear();
    r.delivery.normalize_identity();
    r.cursor.clear();
    r.command.max_records = 0;
    r.command.max_output_bytes = 0;
    r.background = false;
    r.deadline_seconds = 0;
    r
}
fn options(req: &TaskInput) -> String {
    digest(&option_request(req))
}

#[derive(Clone)]
pub(super) struct PagingService {
    store: Arc<dyn PageRepository>,
}
impl PagingService {
    pub(super) fn new(store: impl PageRepository + 'static) -> Self {
        Self {
            store: Arc::new(store),
        }
    }

    pub(crate) fn resource_page(
        &self,
        req: &TaskInput,
        project: &str,
        binding: Option<(&str, bool)>,
        budget: &ResourceBudget,
    ) -> Result<TaskResult> {
        let (revision, stale) = binding.unwrap_or_default();
        let mut evidence = Evidence::complete();
        budget.apply(&mut evidence);
        let mut output = Output {
            revision: revision.into(),
            producer: "rust-query-v1".into(),
            evidence,
            ..Default::default()
        };
        output.delivery.context.stale = stale;
        self.page(req, project, output)
    }
    pub(crate) fn page(
        &self,
        req: &TaskInput,
        project: &str,
        mut output: Output,
    ) -> Result<TaskResult> {
        if req.command.operation != Operation::SearchCode {
            match req.delivery.view {
                codeana_model::QueryView::Count => {
                    let n = output.records.len();
                    count_record(&mut output, n)?;
                }
                codeana_model::QueryView::Ids => identities(
                    &mut output.records,
                    req.delivery.format() == OutputFormat::Json,
                )?,
                _ => {}
            }
        }
        let limit = QueryPageLimits::from(req).records()?;
        let bytes_limit = QueryPageLimits::from(req).bytes()?;
        let mut result = TaskResult::success(output);
        crate::task_runner::enforce_strict(req, &mut result);
        let count = result.output.records.len();
        if count <= limit {
            set_delivery_page(&mut result, "", 0, count);
            crate::output::prepare(req, &mut result);
            if timings::query_phase("encode", || crate::presentation::encode(req, &result))?.len()
                <= bytes_limit
            {
                return Ok(result);
            }
            ensure!(
                count > 0,
                DomainError::new(ErrorCode::TerminalOutputBudget, "")
            );
        }
        let spool = timings::query_phase("spool", || -> Result<_> {
            let mut spool = self.store.page_spool()?;
            for batch in result.output.records.chunks(1024) {
                spool.append(batch)?;
            }
            Ok(spool)
        })?;
        result.output.records.clear();
        self.freeze_page(req, project, result.output, spool)
    }
    fn stream_page(
        &self,
        req: &TaskInput,
        project: &str,
        mut output: Output,
        records: PageRecords,
    ) -> Result<TaskResult> {
        if let Some(spool) = records.spool {
            self.freeze_page(req, project, output, spool)
        } else {
            output.records = records.records;
            self.page(req, project, output)
        }
    }
    pub(crate) fn search_page(
        &self,
        req: &TaskInput,
        query: &codeana_query::CompiledQuery,
        project: &str,
        reader: &dyn GraphReader,
        cancel: &CancellationToken,
        stale: bool,
    ) -> Result<TaskResult> {
        let mut records = PageRecords::default();
        let limit = QueryPageLimits::from(req).records()?;
        let mut count = 0;
        let mut output = if matches!(
            req.delivery.view,
            codeana_model::QueryView::Count | codeana_model::QueryView::Ids
        ) {
            let width = reader.reference_width()?;
            query.stream_identities(reader, &mut |ids| {
                ensure!(
                    !cancel.is_cancelled(),
                    DomainError::new(ErrorCode::Cancelled, "")
                );
                if req.delivery.view == codeana_model::QueryView::Count {
                    count += ids.len();
                    return Ok(());
                }
                let batch = ids
                    .into_iter()
                    .map(|id| {
                        let id = if req.delivery.format() == OutputFormat::Json {
                            id
                        } else {
                            crate::presentation::reference(&id, width)
                        };
                        Record::display(&serde_json::json!({"id":id}))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                records.append(self.store.as_ref(), limit, batch)
            })?
        } else {
            query.stream_search(reader, &mut |batch| {
                ensure!(
                    !cancel.is_cancelled(),
                    DomainError::new(ErrorCode::Cancelled, "")
                );
                records.append(self.store.as_ref(), limit, batch)
            })?
        };
        ensure!(
            !cancel.is_cancelled(),
            codeana_model::DomainError::new(codeana_model::ErrorCode::Cancelled, "")
        );
        output.delivery.context.stale = stale;
        if req.delivery.view == codeana_model::QueryView::Count {
            count_record(&mut output, count)?;
            return self.page(req, project, output);
        }
        self.stream_page(req, project, output, records)
    }
    pub(crate) fn text_page(
        &self,
        req: &TaskInput,
        selection: &codeana_query::CompiledQuery,
        reader: &dyn SourceContext,
        source: &dyn Fn(&SourceUnit) -> Result<Vec<u8>>,
        cancel: &CancellationToken,
        binding: (ReadBasis, Option<String>, bool),
    ) -> Result<TaskResult> {
        let (basis, revision, stale) = binding;
        let owned_budget;
        let budget = match reader.resource_budget() {
            Some(b) => b,
            None => {
                owned_budget = ResourceBudget::new(codeana_config::query_limits(
                    Path::new(&req.project),
                    self.store.home(),
                )?);
                &owned_budget
            }
        };
        let reader = &BudgetedSource {
            inner: reader,
            budget,
        };
        let candidates = if let Some(pattern) = selection.literal_pattern() {
            match self.store.text_candidates_budgeted(
                reader.manifest(),
                &reader.revision().archive,
                pattern,
                &|s| {
                    budget.charge(1, s.size)?;
                    source(s)
                },
                &|| {
                    budget.charge(1, 0)?;
                    ensure!(
                        !cancel.is_cancelled(),
                        codeana_model::DomainError::new(codeana_model::ErrorCode::Cancelled, "")
                    );
                    Ok(())
                },
                Some(budget),
            ) {
                Ok(candidates) => candidates,
                Err(error)
                    if error.downcast_ref::<DomainError>().is_some_and(|error| {
                        matches!(
                            error.code,
                            ErrorCode::Cancelled
                                | ErrorCode::SourceHashMismatch
                                | ErrorCode::ComputationLimit
                        )
                    }) =>
                {
                    if error
                        .downcast_ref::<DomainError>()
                        .is_some_and(|e| e.code == ErrorCode::ComputationLimit)
                    {
                        let mut output = Output {
                            evidence: Evidence::complete(),
                            revision: revision.clone().unwrap_or_default(),
                            producer: reader.revision().producer.clone(),
                            ..Default::default()
                        };
                        budget.apply(&mut output.evidence);
                        output.evidence.basis = Some(basis);
                        output.delivery.context.stale = stale;
                        return self.page(req, &reader.revision().project, output);
                    }
                    return Err(error);
                }
                // A derived index is optional. Fall back to scanning verified bytes.
                Err(_) => None,
            }
        } else {
            None
        };
        let mut records = PageRecords::default();
        let limit = QueryPageLimits::from(req).records()?;
        let mut output = selection.stream_text_candidates(
            reader,
            source,
            candidates.as_ref(),
            &mut |batch| {
                ensure!(
                    !cancel.is_cancelled(),
                    codeana_model::DomainError::new(codeana_model::ErrorCode::Cancelled, "")
                );
                records.append(self.store.as_ref(), limit, batch)
            },
        )?;
        ensure!(
            !cancel.is_cancelled(),
            codeana_model::DomainError::new(codeana_model::ErrorCode::Cancelled, "")
        );
        output.revision = revision.unwrap_or_default();
        output.evidence.basis = Some(basis);
        output.delivery.context.stale = stale;
        self.stream_page(req, &reader.revision().project, output, records)
    }
    fn freeze_page(
        &self,
        req: &TaskInput,
        project: &str,
        output: Output,
        spool: codeana_storage::PageSpool,
    ) -> Result<TaskResult> {
        ensure!(
            output.records.is_empty(),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::PageMetadataContainsRecords,
                ""
            )
        );
        let id = new_id("page");
        let page = Page {
            projection_version: PUBLIC_PROJECTION_VERSION,
            request: req.clone(),
            order_policy: QueryOrderPolicy::for_operation(req.command.operation),
            output,
            options: options(req),
            created: now(),
            total: spool.count(),
        };
        let records = spool.first_records(QueryPageLimits::from(req).records()?)?;
        let result = slice_page(req, &id, page.output.clone(), page.total, 0, records)?;
        if !result.output.cursor.is_empty() {
            timings::query_phase("freeze_page", || {
                self.store.freeze_page(&id, project, &page, spool)
            })?;
        }
        Ok(result)
    }
    pub(crate) fn restore_request(&self, incoming: &TaskInput) -> Result<TaskInput> {
        if incoming.cursor.is_empty() {
            return Ok(incoming.clone());
        }
        let (id, _) = incoming
            .cursor
            .rsplit_once(':')
            .ok_or_else(|| DomainError::new(ErrorCode::InvalidCursor, "missing page offset"))?;
        let project = self.store.page_project(id)?;
        let stored: Page<Box<serde_json::value::RawValue>> = self
            .store
            .load_page(id, &project)
            .context(DomainError::new(
                ErrorCode::InvalidCursor,
                "invalid frozen result",
            ))?;
        ensure!(
            stored.projection_version == PUBLIC_PROJECTION_VERSION,
            DomainError::new(
                ErrorCode::InvalidCursor,
                "projection changed; issue a new query explicitly"
            )
        );
        ensure!(
            now().saturating_sub(stored.created) < 86400,
            DomainError::new(ErrorCode::CursorExpired, "")
        );
        let mut original = stored.request;
        ensure!(
            incoming.command.operation == original.command.operation,
            DomainError::new(
                ErrorCode::CursorOptionsMismatch,
                "operation differs from frozen request"
            )
        );
        ensure!(
            incoming.command.selector.is_empty() && incoming.worktree_source.is_none(),
            DomainError::new(
                ErrorCode::CursorOptionsMismatch,
                "omit selector and file range when resuming"
            )
        );
        ensure!(
            incoming.delivery.view == codeana_model::QueryView::Ordinary,
            DomainError::new(
                ErrorCode::CursorOptionsMismatch,
                "omit the delivery view when resuming"
            )
        );
        for supplied in &incoming.delivery.supplied {
            ensure!(
                [
                    "cursor",
                    "max_records",
                    "max_output_bytes",
                    "format",
                    "detail",
                    "export",
                    "deadline_seconds",
                    "request_id",
                    "project",
                    "home"
                ]
                .contains(&supplied.as_str()),
                DomainError::new(
                    ErrorCode::CursorOptionsMismatch,
                    format!("omit {supplied} when resuming")
                )
            );
        }
        if incoming.delivery.project_explicit {
            ensure!(
                project_path(Path::new(&incoming.project))? == Path::new(&original.project),
                DomainError::new(ErrorCode::ProjectMismatch, "cursor project differs")
            );
        }
        if let Some(format) = incoming.delivery.format {
            let stored_format = original.delivery.format();
            ensure!(
                format == stored_format
                    || (incoming.command.operation == Operation::CallSites
                        && format == OutputFormat::Text
                        && stored_format == OutputFormat::CompactText),
                DomainError::new(ErrorCode::CursorOptionsMismatch, "format differs")
            );
        }
        if let Some(detail) = incoming.delivery.detail {
            ensure!(
                detail == original.delivery.detail(),
                DomainError::new(ErrorCode::CursorOptionsMismatch, "detail differs")
            );
        }
        original.request_id = incoming.request_id.clone();
        original.cursor = incoming.cursor.clone();
        original.background = false;
        if incoming.command.max_records != 0
            || incoming
                .delivery
                .supplied
                .iter()
                .any(|s| s == "max_records")
        {
            original.command.max_records = incoming.command.max_records;
        }
        if incoming.command.max_output_bytes != 0
            || incoming
                .delivery
                .supplied
                .iter()
                .any(|s| s == "max_output_bytes")
        {
            original.command.max_output_bytes = incoming.command.max_output_bytes;
        }
        original.deadline_seconds = incoming.deadline_seconds;
        original.delivery.clear_presence();
        Ok(original)
    }

    pub(crate) fn continue_page(&self, req: &TaskInput, project: &str) -> Result<TaskResult> {
        let (id, offset) = req
            .cursor
            .rsplit_once(':')
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::InvalidCursor,
                "",
            ))?;
        let stored: Page<Box<serde_json::value::RawValue>> = self.store.load_page(id, project)?;
        let page = Page {
            projection_version: stored.projection_version,
            request: stored.request,
            order_policy: stored.order_policy,
            output: serde_json::from_str(stored.output.get())?,
            options: stored.options,
            created: stored.created,
            total: stored.total,
        };
        ensure!(
            page.options == options(req),
            codeana_model::DomainError::new(codeana_model::ErrorCode::CursorOptionsMismatch, "")
        );
        ensure!(
            now().saturating_sub(page.created) < 86400,
            codeana_model::DomainError::new(codeana_model::ErrorCode::CursorExpired, "")
        );
        let offset = offset.parse()?;
        let records =
            self.store
                .page_records(id, project, offset, QueryPageLimits::from(req).records()?)?;
        slice_page(req, id, page.output, page.total, offset, records)
    }
}

fn slice_page(
    req: &TaskInput,
    id: &str,
    mut output: Output,
    total: usize,
    offset: usize,
    records: Vec<Record>,
) -> Result<TaskResult> {
    ensure!(
        offset <= total,
        codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidCursorOffset, "")
    );
    let limit = QueryPageLimits::from(req).records()?;
    output.records = records;
    ensure!(
        output.records.len() == (total - offset).min(limit),
        DomainError::new(ErrorCode::IncompleteFrozenPage, "")
    );
    let bytes_limit = QueryPageLimits::from(req).bytes()?;
    let count = output.records.len();
    let mut result = TaskResult::success(output);
    crate::task_runner::enforce_strict(req, &mut result);
    set_delivery_page(&mut result, id, offset, total);
    crate::output::prepare(req, &mut result);
    let fits_all = crate::presentation::encode(req, &result)?.len() <= bytes_limit;
    let mut low = if fits_all { count } else { 0 };
    let mut high = count;
    while low < high {
        let middle = low + (high - low).div_ceil(2);
        let tail = result.output.records.split_off(middle);
        set_delivery_page(&mut result, id, offset, total);
        crate::output::prepare(req, &mut result);
        let size = crate::presentation::encode(req, &result)?.len();
        result.output.records.extend(tail);
        if size <= bytes_limit {
            low = middle;
        } else {
            high = middle - 1;
        }
    }
    ensure!(
        low > 0 || offset == total,
        DomainError::new(
            ErrorCode::RecordExceedsOutputBudget,
            if matches!(result.output.records.first(), Some(Record::Call(_))) {
                "a complete call relation and required status do not fit. Use call-sites to read its occurrences."
            } else {
                "a complete public record and required status do not fit"
            }
        )
    );
    result.output.records.truncate(low);
    set_delivery_page(&mut result, id, offset, total);
    crate::output::prepare(req, &mut result);
    ensure!(
        crate::presentation::encode(req, &result)?.len() <= bytes_limit,
        DomainError::new(ErrorCode::TerminalOutputBudget, "")
    );
    Ok(result)
}

fn set_delivery_page(result: &mut TaskResult, id: &str, offset: usize, total: usize) {
    let returned = result.output.records.len();
    let end = offset + returned;
    result.output.cursor = if end < total {
        format!("{id}:{end}")
    } else {
        String::new()
    };
    result.output.delivery = DeliveryStatus {
        state: if end < total {
            DeliveryState::Page
        } else {
            DeliveryState::Complete
        },
        projection_version: PUBLIC_PROJECTION_VERSION,
        returned,
        offset,
        range_known: true,
        total: result.output.evidence.enumeration.then_some(total),
        strict_rejected: false,
        context: std::mem::take(&mut result.output.delivery.context),
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::{CallRelation, CallSiteLocation, ResourceLimits};
    use codeana_storage::Store;
    use serde_json::{Value, json};

    #[test]
    fn grouped_calls_fit_encoded_byte_limits_at_complete_relation_boundaries() {
        let path = format!("src/{}.java", "中".repeat(160));
        let call = |to: &str, size: usize| {
            let id = format!("site-{to}-{}", "a".repeat(size));
            Record::Call(CallRelation {
                from_name: None,
                to_name: None,
                reference_width: 0,
                from: "caller".into(),
                to: to.into(),
                sites: vec![id.clone()],
                kind: "resolved_call".into(),
                target_kind: None,
                target_origin: None,
                depth: Some(1),
                recursion: None,
                locations: vec![CallSiteLocation {
                    id,
                    path: path.clone(),
                    range: None,
                }],
            })
        };
        let mut request = TaskInput {
            command: codeana_model::OperationArgs {
                operation: Operation::Calls,
                max_output_bytes: 2048,
                ..Default::default()
            },
            ..Default::default()
        };
        let output = Output {
            revision: "rev_test".into(),
            evidence: Evidence::complete(),
            ..Default::default()
        };
        let records = vec![call("one", 640), call("two", 640), call("three", 640)];
        let page = slice_page(
            &request,
            "page",
            output.clone(),
            records.len(),
            0,
            records.clone(),
        )
        .unwrap();
        let text =
            String::from_utf8(crate::presentation::encode(&request, &page).unwrap()).unwrap();
        assert!(text.len() <= 2048);
        assert_eq!(text.matches(&path).count(), 1);
        assert!(text.contains("resolved_call one") && text.contains("resolved_call two"));
        assert!(text.ends_with("end\n"));
        assert_eq!(page.output.records.len(), 2);
        assert_eq!(page.output.cursor, "page:2");
        assert!(page.output.evidence.enumeration);
        assert_eq!(page.output.delivery.total, Some(3));
        let next = slice_page(
            &request,
            "page",
            output.clone(),
            3,
            2,
            records[2..].to_vec(),
        )
        .unwrap();
        let text =
            String::from_utf8(crate::presentation::encode(&request, &next).unwrap()).unwrap();
        assert!(text.starts_with(&format!("revision: rev_test\ncaller\n  file: {path}\n")));
        assert!(text.contains("resolved_call three"));
        assert!(next.output.cursor.is_empty());

        for format in [OutputFormat::Text, OutputFormat::Json] {
            request.delivery.format = Some(format);
            let error = slice_page(
                &request,
                "page",
                output.clone(),
                1,
                0,
                vec![call("oversized", 4096)],
            )
            .unwrap_err();
            let domain = error.downcast_ref::<DomainError>().unwrap();
            assert_eq!(domain.code, ErrorCode::RecordExceedsOutputBudget);
            assert!(domain.context.contains("call-sites"));
        }
        let error = slice_page(
            &request,
            "page",
            output,
            1,
            0,
            vec![Record::display(&json!({"name": "a".repeat(4096)})).unwrap()],
        )
        .unwrap_err();
        assert!(!error.to_string().contains("call-sites"));
    }

    #[test]
    fn restoring_a_frozen_query_validates_identity_and_accepts_new_byte_limit() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let project = std::fs::canonicalize(directory.path())?;
        let engine = PagingService::new(Store::open(&project)?);
        let request = TaskInput {
            project: project.to_string_lossy().into_owned(),
            command: codeana_model::OperationArgs {
                operation: Operation::SearchCode,
                selector: "same".into(),
                max_records: 1,
                ..Default::default()
            },
            ..Default::default()
        };
        let first = engine.page(
            &request,
            "project",
            Output {
                records: vec![
                    Record::display(&json!({"id": "first"}))?,
                    Record::display(&json!({"id": "second"}))?,
                ],
                evidence: Evidence::complete(),
                ..Default::default()
            },
        )?;
        let resume = TaskInput {
            cursor: first.output.cursor,
            command: codeana_model::OperationArgs {
                operation: request.command.operation,
                ..Default::default()
            },
            ..Default::default()
        };
        let conflict = |candidate: &TaskInput, expected| {
            let error = engine.restore_request(candidate).unwrap_err();
            assert_eq!(error.downcast_ref::<DomainError>().unwrap().code, expected);
        };
        let mut mismatch = resume.clone();
        mismatch.command.operation = Operation::SearchText;
        conflict(&mismatch, ErrorCode::CursorOptionsMismatch);
        let mut mismatch = resume.clone();
        mismatch.command.selector = "different".into();
        conflict(&mismatch, ErrorCode::CursorOptionsMismatch);
        let mut mismatch = resume.clone();
        mismatch.delivery.supplied.push("revision".into());
        conflict(&mismatch, ErrorCode::CursorOptionsMismatch);
        let mut mismatch = resume.clone();
        mismatch.project = project.parent().unwrap().to_string_lossy().into_owned();
        mismatch.delivery.project_explicit = true;
        conflict(&mismatch, ErrorCode::ProjectMismatch);
        let mut mismatch = resume.clone();
        mismatch.delivery.detail = Some(true);
        conflict(&mismatch, ErrorCode::CursorOptionsMismatch);

        let mut resume = resume;
        resume.command.max_output_bytes = 4096;
        let restored = engine.restore_request(&resume)?;
        assert_eq!(restored.command.selector, request.command.selector);
        assert_eq!(restored.command.max_output_bytes, 4096);
        let next = engine.continue_page(&restored, "project")?;
        assert_eq!(next.output.records[0].wire()?, json!({"id": "second"}));
        assert!(next.output.cursor.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn limited_pages_replay_identical_usage_without_refilling() {
        let dir = tempfile::tempdir().unwrap();
        let engine = PagingService::new(Store::open(dir.path()).unwrap());
        let budget = ResourceBudget::new(ResourceLimits {
            max_work: 1,
            max_payload_bytes: 100,
        });
        budget.charge(1, 0).unwrap();
        assert!(budget.charge(1, 0).is_err());
        let mut evidence = Evidence::complete();
        budget.apply(&mut evidence);
        let usage = evidence.resource_usage.clone();
        let mut request = TaskInput {
            strict: true,
            command: codeana_model::OperationArgs {
                operation: Operation::SearchCode,
                selector: "x".into(),
                max_records: 1,
                max_output_bytes: 32768,
                ..Default::default()
            },
            ..Default::default()
        };
        let first = engine
            .page(
                &request,
                "p",
                Output {
                    records: (0..3)
                        .map(|n| Record::display(&json!({"id":n})).unwrap())
                        .collect(),
                    evidence,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(!first.output.evidence.enumeration);
        assert_eq!(first.output.evidence.resource_usage, usage);
        request.cursor = first.output.cursor;
        while !request.cursor.is_empty() {
            let next = engine.continue_page(&request, "p").unwrap();
            assert_eq!(next.output.evidence.resource_usage, usage);
            assert!(!next.output.evidence.enumeration);
            request.cursor = next.output.cursor;
        }
    }
    #[tokio::test]
    async fn frozen_pages_store_only_metadata_and_allow_different_page_sizes() {
        let directory = tempfile::tempdir().unwrap();
        let engine = PagingService::new(Store::open(directory.path()).unwrap());
        let mut request = TaskInput {
            command: codeana_model::OperationArgs {
                operation: codeana_model::Operation::SearchCode,
                selector: "same".into(),
                max_records: 7,
                max_output_bytes: 32768,
                ..Default::default()
            },
            ..Default::default()
        };
        let records: Vec<_> = (0..15003)
            .map(|id| json!({"id":format!("id-{id:05}"),"name":"same"}))
            .collect();
        let first = engine
            .page(
                &request,
                "project",
                Output {
                    records: records
                        .iter()
                        .map(|r| Record::display(r).unwrap())
                        .collect(),
                    evidence: Evidence::complete(),
                    ..Default::default()
                },
            )
            .unwrap();
        let id = first.output.cursor.rsplit_once(':').unwrap().0.to_owned();
        let metadata: Value =
            serde_json::to_value(engine.store.load_page(&id, "project").unwrap()).unwrap();
        assert!(metadata["output"]["records"].as_array().unwrap().is_empty());
        let mut actual = first.output.records;
        request.cursor = first.output.cursor;
        request.command.max_records = 83;
        while !request.cursor.is_empty() {
            let next = engine.continue_page(&request, "project").unwrap();
            actual.extend(next.output.records);
            request.cursor = next.output.cursor;
        }
        assert_eq!(
            actual.iter().map(|r| r.wire().unwrap()).collect::<Vec<_>>(),
            records
        );
        request.cursor = format!("{id}:0");
        request.command.selector = "different".into();
        assert!(
            engine
                .continue_page(&request, "project")
                .unwrap_err()
                .to_string()
                .contains("CURSOR_OPTIONS_MISMATCH")
        );
    }
}
