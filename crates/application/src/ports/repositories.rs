//! Capability boundaries for a single daemon storage instance.
use crate::{paging::Page, reports::ReportDocument};
use anyhow::Result;
use codeana_model::{
    GcResult, GraphFault, IndexSource, Manifest, Record, RecoveryResult, ResourceBudget,
    SourceArchive, SourceUnit, VerifiedSource,
};
use codeana_storage::{CancellationCheck, PageSpool, ReadContext, RevisionLease, TextCandidates};
use serde_json::value::RawValue;
use std::{path::Path, sync::Arc};
pub(crate) trait Home: Send + Sync {
    fn home(&self) -> &Path;
}
pub(crate) trait ProjectCatalog: Send + Sync {
    fn project_path(&self, path: &str) -> Result<(String, String)>;
    fn known_project_path(&self, path: &str) -> Result<Option<(String, String)>>;
}
pub(crate) trait GraphLeaseReader: Home {
    fn read_query_lease(
        &self,
        lease: RevisionLease,
        budget: ResourceBudget,
        check: Arc<CancellationCheck>,
    ) -> Result<ReadContext>;
}
pub(crate) trait QueryRepository: GraphLeaseReader + ProjectCatalog {
    fn verification_source(&self, id: &str) -> Result<IndexSource>;
    fn pin_query_revision(
        &self,
        project: &str,
        checkout: &str,
        requested: &str,
        budget: &ResourceBudget,
    ) -> Result<RevisionLease>;
    fn verified_blob_bounded(&self, h: &str, limit: u64) -> Result<VerifiedSource>;
}
pub(crate) trait ComparisonRepository: GraphLeaseReader {
    fn pin_comparison_revision(
        &self,
        project: &str,
        endpoints: [&str; 2],
        expected: Option<&str>,
        budget: &ResourceBudget,
    ) -> Result<(String, RevisionLease)>;
    fn verification(
        &self,
        id: &str,
        project: &str,
    ) -> Result<codeana_model::compare::SavedVerification>;
    fn put_verifications(
        &self,
        project: &str,
        values: &[(String, codeana_model::compare::SavedVerification)],
    ) -> Result<()>;
}
pub(crate) trait ReportRepository: Send + Sync {
    fn save_report(&self, id: &str, project: &str, report: &ReportDocument) -> Result<()>;
    fn load_report(&self, id: &str, project: &str) -> Result<ReportDocument>;
}
pub(crate) trait MaintenanceRepository: Send + Sync {
    fn gc_project(&self, execute: bool, project: Option<&str>) -> Result<GcResult<GraphFault>>;
    fn graph_issues(&self) -> Vec<GraphFault>;
    fn recover(&self, execute: bool) -> Result<RecoveryResult<GraphFault>>;
}
pub(crate) trait PageRepository: Home {
    fn page_project(&self, id: &str) -> Result<String>;
    fn page_spool(&self) -> Result<PageSpool>;
    fn page_records(
        &self,
        id: &str,
        project: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<Record>>;
    fn text_candidates_budgeted(
        &self,
        manifest: &Manifest,
        archive: &SourceArchive,
        pattern: &str,
        read_source: &dyn Fn(&SourceUnit) -> Result<Vec<u8>>,
        check: &dyn Fn() -> Result<()>,
        budget: Option<&ResourceBudget>,
    ) -> Result<Option<TextCandidates>>;
    fn freeze_page(&self, id: &str, project: &str, metadata: &Page, spool: PageSpool)
    -> Result<()>;
    fn load_page(&self, id: &str, project: &str) -> Result<Page<Box<RawValue>>>;
}
pub(crate) trait LifecycleRepository: Home {
    fn reclaim_abandoned_index_scratch(&self) -> Result<()>;
    fn close_query_readers(&self);
    fn reclaim_ready(&self) -> Result<()>;
    fn maintain_retention(&self) -> Result<()>;
    fn sweep_blobs(&self) -> Result<()>;
    fn finish_periodic_unchanged(
        &self,
        id: &str,
        target: &str,
        revision: &str,
        manifest: &str,
    ) -> Result<()>;
}
pub(crate) trait WorktreeRepository: ProjectCatalog + Home {
    fn register_project(&self, path: &str, project: &str, checkout: &str) -> Result<()>;
    fn active_checkout(&self, target: &str) -> Option<String>;
    fn head(&self, target: &str) -> Result<String>;
    fn set_stale(&self, target: &str, revision: &str, stale: bool) -> Result<()>;
    fn index_source(&self, id: &str) -> Result<IndexSource>;
}
pub(crate) trait RuntimeRepository:
    LifecycleRepository + WorktreeRepository + MaintenanceRepository
{
}
mod storage {
    use super::{
        Arc, CancellationCheck, ComparisonRepository, GcResult, GraphFault, GraphLeaseReader, Home,
        IndexSource, LifecycleRepository, MaintenanceRepository, Manifest, Page, PageRepository,
        PageSpool, Path, ProjectCatalog, QueryRepository, RawValue, ReadContext, Record,
        RecoveryResult, ReportDocument, ReportRepository, ResourceBudget, Result, RevisionLease,
        RuntimeRepository, SourceArchive, SourceUnit, TextCandidates, VerifiedSource,
        WorktreeRepository,
    };
    use codeana_storage::Store;
    impl Home for Store {
        fn home(&self) -> &Path {
            &self.home
        }
    }
    impl ProjectCatalog for Store {
        fn project_path(&self, path: &str) -> Result<(String, String)> {
            Store::project_path(self, path)
        }
        fn known_project_path(&self, path: &str) -> Result<Option<(String, String)>> {
            Store::known_project_path(self, path)
        }
    }
    impl GraphLeaseReader for Store {
        fn read_query_lease(
            &self,
            lease: RevisionLease,
            budget: ResourceBudget,
            check: Arc<CancellationCheck>,
        ) -> Result<ReadContext> {
            Store::read_query_lease(self, lease, budget, check)
        }
    }
    impl QueryRepository for Store {
        fn verification_source(&self, id: &str) -> Result<IndexSource> {
            Store::index_source(self, id)
        }
        fn pin_query_revision(
            &self,
            project: &str,
            checkout: &str,
            requested: &str,
            budget: &ResourceBudget,
        ) -> Result<RevisionLease> {
            Store::pin_query_revision(self, project, checkout, requested, budget)
        }
        fn verified_blob_bounded(&self, h: &str, limit: u64) -> Result<VerifiedSource> {
            Store::verified_blob_bounded(self, h, limit)
        }
    }
    impl ComparisonRepository for Store {
        fn pin_comparison_revision(
            &self,
            project: &str,
            endpoints: [&str; 2],
            expected: Option<&str>,
            budget: &ResourceBudget,
        ) -> Result<(String, RevisionLease)> {
            Store::pin_comparison_revision(self, project, endpoints, expected, budget)
        }
        fn verification(
            &self,
            id: &str,
            project: &str,
        ) -> Result<codeana_model::compare::SavedVerification> {
            Store::verification(self, id, project)
        }
        fn put_verifications(
            &self,
            project: &str,
            values: &[(String, codeana_model::compare::SavedVerification)],
        ) -> Result<()> {
            Store::put_verifications(self, project, values)
        }
    }
    impl ReportRepository for Store {
        fn save_report(&self, id: &str, project: &str, report: &ReportDocument) -> Result<()> {
            codeana_storage::test_fault(self.home(), "report_write")?;
            self.put_object("report", id, project, report)
        }
        fn load_report(&self, id: &str, project: &str) -> Result<ReportDocument> {
            self.object("report", id, project)
        }
    }
    impl MaintenanceRepository for Store {
        fn gc_project(&self, execute: bool, project: Option<&str>) -> Result<GcResult<GraphFault>> {
            Store::gc_project(self, execute, project)
        }
        fn graph_issues(&self) -> Vec<GraphFault> {
            Store::graph_issues(self)
        }
        fn recover(&self, execute: bool) -> Result<RecoveryResult<GraphFault>> {
            Store::recover(self, execute)
        }
    }
    impl PageRepository for Store {
        fn page_project(&self, id: &str) -> Result<String> {
            Store::page_project(self, id)
        }
        fn page_spool(&self) -> Result<PageSpool> {
            Store::page_spool(self)
        }
        fn page_records(
            &self,
            id: &str,
            project: &str,
            offset: usize,
            limit: usize,
        ) -> Result<Vec<Record>> {
            Store::page_records(self, id, project, offset, limit)
        }
        fn text_candidates_budgeted(
            &self,
            manifest: &Manifest,
            archive: &SourceArchive,
            pattern: &str,
            read_source: &dyn Fn(&SourceUnit) -> Result<Vec<u8>>,
            check: &dyn Fn() -> Result<()>,
            budget: Option<&ResourceBudget>,
        ) -> Result<Option<TextCandidates>> {
            Store::text_candidates_budgeted(
                self,
                manifest,
                archive,
                pattern,
                read_source,
                check,
                budget,
            )
        }
        fn freeze_page(
            &self,
            id: &str,
            project: &str,
            metadata: &Page,
            spool: PageSpool,
        ) -> Result<()> {
            Store::freeze_page(self, id, project, metadata, spool)
        }
        fn load_page(&self, id: &str, project: &str) -> Result<Page<Box<RawValue>>> {
            self.object("page", id, project)
        }
    }
    impl LifecycleRepository for Store {
        fn reclaim_abandoned_index_scratch(&self) -> Result<()> {
            Store::reclaim_abandoned_index_scratch(self)
        }
        fn close_query_readers(&self) {
            Store::close_query_readers(self)
        }
        fn reclaim_ready(&self) -> Result<()> {
            Store::reclaim_ready(self)
        }
        fn maintain_retention(&self) -> Result<()> {
            Store::maintain_retention(self)
        }
        fn sweep_blobs(&self) -> Result<()> {
            Store::sweep_blobs(self)
        }
        fn finish_periodic_unchanged(
            &self,
            id: &str,
            target: &str,
            revision: &str,
            manifest: &str,
        ) -> Result<()> {
            Store::finish_periodic_unchanged(self, id, target, revision, manifest)
        }
    }
    impl WorktreeRepository for Store {
        fn register_project(&self, path: &str, project: &str, checkout: &str) -> Result<()> {
            Store::register_project(self, path, project, checkout)
        }
        fn active_checkout(&self, target: &str) -> Option<String> {
            Store::active_checkout(self, target)
        }
        fn head(&self, target: &str) -> Result<String> {
            Store::head(self, target)
        }
        fn set_stale(&self, target: &str, revision: &str, stale: bool) -> Result<()> {
            Store::set_stale(self, target, revision, stale)
        }
        fn index_source(&self, id: &str) -> Result<IndexSource> {
            Store::index_source(self, id)
        }
    }
    impl RuntimeRepository for Store {}
}
