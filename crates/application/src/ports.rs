//! Narrow task and index capabilities. Concrete storage is confined to the adapter module.
use crate::Event;
use anyhow::{Result, ensure};
use codeana_config::CapturedBlob;
use codeana_graph_io::records::Record as GraphRecord;
use codeana_model::*;
use std::{collections::BTreeMap, path::Path};
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub struct TaskSnapshot {
    pub operation: Operation,
    pub state: TaskPhase,
    pub result: Option<TaskResult>,
    pub last_seq: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskPhase {
    Queued,
    Running,
    Terminal,
    Expired,
}
impl TaskPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Terminal => "terminal",
            Self::Expired => "expired",
        }
    }
    fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "terminal" => Self::Terminal,
            "expired" => Self::Expired,
            _ => return Err(DomainError::new(ErrorCode::InvalidTaskState, value).into()),
        })
    }
}
pub trait TaskRepository: Send + Sync {
    fn find(&self, request: &Request) -> Result<Option<TaskId>>;
    fn register(&self, id: &TaskId, request: &Request) -> Result<(TaskId, bool)>;
    fn running(&self, id: &TaskId, event: &Event) -> Result<()>;
    fn event(&self, id: &TaskId, event: &Event) -> Result<u64>;
    fn finish(
        &self,
        id: &TaskId,
        result: &TaskResult,
        records: &[Event],
        event: &Event,
    ) -> Result<()>;
    fn committed(&self, id: &TaskId) -> Result<Option<RevisionId>>;
    fn unfinished(&self) -> Result<Vec<(TaskId, Option<RevisionId>)>>;
    fn get(&self, id: &TaskId) -> Result<TaskSnapshot>;
    fn events(&self, id: &TaskId, after: u64) -> Result<Vec<(u64, Event)>>;
}
pub trait IndexBaselineReader: SourceContext {
    fn baseline_summary_for(
        &self,
        next: &Manifest,
        unit: &AnalysisUnitId,
    ) -> Result<BaselineSummary>;
}
/// Rust's dependency and source-state baseline is not a generic index capability.
pub trait RustBaselineReader: SourceContext {
    fn rust_baseline_summary_for(&self, unit: &AnalysisUnitId) -> Result<BaselineSummary>;
}
pub struct IndexPublication {
    pub source: IndexSource,
    pub snapshot: Option<crate::history::Snapshot>,
}

pub trait IndexRepository: Clone + Send + Sync + 'static {
    type Candidate: Send + 'static;
    type InstalledBlobs: Send + 'static;
    type Baseline: IndexBaselineReader;
    type BaselineLease: Send;
    fn home(&self) -> &Path;
    fn head(&self, target: &IndexTarget) -> Result<RevisionId>;
    fn write_baseline(&self, path: &Path, bytes: &[u8]) -> Result<()>;
    fn read(&self, id: &str) -> Result<Self::Baseline>;
    fn with_baseline<T>(
        &self,
        request: BaselineRequest<'_>,
        read: impl FnOnce(&Self::Baseline) -> Result<T>,
    ) -> Result<T>;
    fn pin_baseline(
        &self,
        id: &str,
        budget: Option<&AnalysisContext>,
    ) -> Result<(Revision, Self::BaselineLease)>;
    fn summary(candidate: &Self::Candidate) -> &IndexSummary;
    fn stage(
        &self,
        request: StageRequest<'_>,
        records: impl Iterator<Item = Result<GraphRecord>>,
    ) -> Result<Self::Candidate>;
    fn install_blobs(
        &self,
        blobs: BTreeMap<String, CapturedBlob>,
        check: &(dyn Fn() -> Result<()> + Sync),
    ) -> Result<Self::InstalledBlobs>;
    fn publish(
        &self,
        candidate: Self::Candidate,
        task: &TaskId,
        blobs: Self::InstalledBlobs,
        publication: IndexPublication,
        cancel: &CancellationToken,
        fence: &PublicationFence,
    ) -> Result<Revision>;
}
pub struct BaselineRequest<'a> {
    pub id: &'a str,
    pub cancellation: &'a dyn Fn() -> Result<()>,
}
pub enum StageInput<'a> {
    Analysis(&'a AnalysisHeader),
    Units(Vec<UnitUpdate>),
}
pub struct StageRequest<'a> {
    pub context: Option<&'a GraphStagingContext>,
    pub revision: Revision,
    pub input: StageInput<'a>,
    pub expected: &'a str,
    pub cancellation: &'a dyn Fn() -> Result<()>,
}
#[derive(Clone)]
pub(super) struct IndexService<R: IndexRepository> {
    repository: R,
    context: Option<GraphStagingContext>,
}
impl<R: IndexRepository> IndexService<R> {
    pub fn stage_unit_records(
        &self,
        revision: Revision,
        updates: Vec<UnitUpdate>,
        records: impl Iterator<Item = Result<GraphRecord>>,
        expected: &str,
        cancellation: impl Fn() -> Result<()>,
    ) -> Result<R::Candidate> {
        self.repository.stage(
            StageRequest {
                context: self.context.as_ref(),
                revision,
                input: StageInput::Units(updates),
                expected,
                cancellation: &cancellation,
            },
            records,
        )
    }
    pub fn new(repository: R) -> Self {
        Self {
            repository,
            context: None,
        }
    }
    pub fn with_context(mut self, context: Option<GraphStagingContext>) -> Self {
        self.context = context;
        self
    }
    pub fn home(&self) -> &Path {
        self.repository.home()
    }
    pub fn head(&self, target: &IndexTarget) -> Result<RevisionId> {
        self.repository.head(target)
    }
    pub fn write_baseline(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.repository.write_baseline(path, bytes)
    }
    pub fn read(&self, id: &str) -> Result<R::Baseline> {
        self.repository.read(id)
    }
    pub fn with_baseline<T>(
        &self,
        request: BaselineRequest<'_>,
        read: impl FnOnce(&R::Baseline) -> Result<T>,
    ) -> Result<T> {
        self.repository.with_baseline(request, read)
    }
    pub fn pin_baseline(
        &self,
        id: &str,
        budget: Option<&AnalysisContext>,
    ) -> Result<(Revision, R::BaselineLease)> {
        self.repository.pin_baseline(id, budget)
    }
    pub fn summary<'a>(&self, candidate: &'a R::Candidate) -> &'a IndexSummary {
        R::summary(candidate)
    }
    pub fn stage_graph_records(
        &self,
        revision: Revision,
        header: &AnalysisHeader,
        records: impl Iterator<Item = Result<GraphRecord>>,
        expected: &str,
        cancellation: impl Fn() -> Result<()>,
    ) -> Result<R::Candidate> {
        self.repository.stage(
            StageRequest {
                context: self.context.as_ref(),
                revision,
                input: StageInput::Analysis(header),
                expected,
                cancellation: &cancellation,
            },
            records,
        )
    }
    pub async fn install_blobs(
        &self,
        blobs: BTreeMap<String, CapturedBlob>,
        cancel: CancellationToken,
        fence: std::sync::Arc<PublicationFence>,
    ) -> Result<R::InstalledBlobs> {
        crate::publication::PublicationCoordinator::install_blobs(
            self.repository.clone(),
            blobs,
            cancel,
            fence,
        )
        .await
    }
    pub async fn stage_with_blobs<T>(
        &self,
        stage: impl std::future::Future<Output = Result<T>>,
        blobs: BTreeMap<String, CapturedBlob>,
        cancel: &CancellationToken,
        fence: std::sync::Arc<PublicationFence>,
    ) -> Result<(T, R::InstalledBlobs)> {
        use codeana_contracts::diagnostics::{self, Clock};
        let install = self.install_blobs(blobs, cancel.clone(), fence);
        tokio::pin!(stage, install);
        // A failed branch cancels its peer and waits for worker or storage cleanup.
        let (candidate, installed, ready) = tokio::select! {
            result = &mut stage => match result {
                Ok(candidate) => {
                    let ready = Clock::start();
                    (candidate, install.await?, ready)
                }
                Err(error) => {
                    cancel.cancel();
                    let _ = install.await;
                    return Err(error);
                }
            },
            result = &mut install => match result {
                Ok(installed) => (stage.await?, installed, Clock::start()),
                Err(error) => {
                    cancel.cancel();
                    let _ = stage.await;
                    return Err(error);
                }
            },
        };
        diagnostics::current().event("index_blob_wait", None, ready, serde_json::Value::Null);
        Ok((candidate, installed))
    }
    pub async fn publish(
        &self,
        candidate: R::Candidate,
        task: TaskId,
        blobs: R::InstalledBlobs,
        publication: IndexPublication,
        cancel: CancellationToken,
        fence: std::sync::Arc<PublicationFence>,
    ) -> Result<Revision> {
        crate::publication::PublicationCoordinator::publish(
            self.repository.clone(),
            candidate,
            task,
            blobs,
            publication,
            cancel,
            fence,
        )
        .await
    }
}

// Only composition and this adapter know the physical candidate and Store layout.
impl IndexService<storage::IndexAdapter> {
    pub fn set_stale(&self, target: &str, revision: &str, stale: bool) -> Result<()> {
        self.repository.0.set_stale(target, revision, stale)
    }

    pub fn worktree_evidence(&self, target: &str, revision: &str) -> Result<Evidence> {
        self.repository.0.worktree_evidence(target, revision)
    }
}

pub(super) mod storage {
    use super::*;
    use codeana_storage::{InstalledBlobs, ReadContext, StagedCandidate, Store};
    #[derive(Clone)]
    pub struct IndexAdapter(pub Store);
    impl IndexRepository for IndexAdapter {
        type Candidate = StagedCandidate;
        type InstalledBlobs = InstalledBlobs;
        type Baseline = ReadContext;
        type BaselineLease = codeana_storage::RevisionPin;
        fn home(&self) -> &Path {
            &self.0.home
        }
        fn write_baseline(&self, path: &Path, bytes: &[u8]) -> Result<()> {
            codeana_storage::durable_write(path, bytes)
        }
        fn head(&self, target: &IndexTarget) -> Result<RevisionId> {
            Ok(self.0.head(target)?.into())
        }
        fn read(&self, id: &str) -> Result<ReadContext> {
            self.0.read(id)
        }
        fn with_baseline<T>(
            &self,
            request: BaselineRequest<'_>,
            read: impl FnOnce(&ReadContext) -> Result<T>,
        ) -> Result<T> {
            self.0.with_analysis_reader(
                request.id,
                codeana_storage::AnalysisRead {
                    cancellation: request.cancellation,
                },
                read,
            )
        }
        fn pin_baseline(
            &self,
            id: &str,
            budget: Option<&AnalysisContext>,
        ) -> Result<(Revision, Self::BaselineLease)> {
            self.0.pin_revision(id, budget)
        }
        fn summary(candidate: &StagedCandidate) -> &IndexSummary {
            &candidate.summary
        }
        fn stage(
            &self,
            request: StageRequest<'_>,
            records: impl Iterator<Item = Result<GraphRecord>>,
        ) -> Result<StagedCandidate> {
            match request.input {
                StageInput::Units(updates) => self.0.stage_mixed_graph_records_with_context(
                    request.revision,
                    updates,
                    records,
                    request.expected,
                    request.cancellation,
                    request.context,
                ),
                StageInput::Analysis(header) => self.0.stage_owned_graph_records_with_context(
                    request.revision,
                    header,
                    records,
                    request.expected,
                    request.cancellation,
                    request.context,
                ),
            }
        }
        fn install_blobs(
            &self,
            blobs: BTreeMap<String, CapturedBlob>,
            check: &(dyn Fn() -> Result<()> + Sync),
        ) -> Result<InstalledBlobs> {
            self.0.install_captured_blobs(&blobs, check)
        }
        fn publish(
            &self,
            candidate: StagedCandidate,
            task: &TaskId,
            blobs: InstalledBlobs,
            publication: IndexPublication,
            cancel: &CancellationToken,
            fence: &PublicationFence,
        ) -> Result<Revision> {
            ensure!(
                !cancel.is_cancelled(),
                DomainError::new(ErrorCode::Cancelled, "")
            );
            codeana_storage::test_fault(&self.0.home, "before_publish")?;
            ensure!(
                !cancel.is_cancelled(),
                DomainError::new(ErrorCode::Cancelled, "")
            );
            let snapshot = publication
                .snapshot
                .map(|snapshot| -> Result<_> {
                    Ok(codeana_storage::NamedSnapshot {
                        name: snapshot.id.clone(),
                        body: serde_json::to_value(snapshot)?,
                    })
                })
                .transpose()?;
            self.0.publish_staged_named(
                candidate,
                task,
                fence,
                snapshot,
                Some(publication.source),
                Some(&blobs),
            )
        }
    }
    impl IndexBaselineReader for ReadContext {
        fn baseline_summary_for(
            &self,
            next: &Manifest,
            unit: &AnalysisUnitId,
        ) -> Result<BaselineSummary> {
            ReadContext::baseline_summary_for(self, next, unit)
        }
    }
    impl RustBaselineReader for ReadContext {
        fn rust_baseline_summary_for(&self, unit: &AnalysisUnitId) -> Result<BaselineSummary> {
            ReadContext::rust_baseline_summary_for(self, unit)
        }
    }
    impl TaskRepository for Store {
        fn find(&self, request: &Request) -> Result<Option<TaskId>> {
            Ok(self.find_task(request)?.map(Into::into))
        }
        fn get(&self, id: &TaskId) -> Result<TaskSnapshot> {
            let (state, result, last_seq) = Store::task(self, id)?;
            Ok(TaskSnapshot {
                operation: self.task_operation(id)?,
                state: TaskPhase::parse(&state)?,
                result,
                last_seq,
            })
        }
        fn events(&self, id: &TaskId, after: u64) -> Result<Vec<(u64, Event)>> {
            Store::events(self, id, after)
        }
        fn register(&self, id: &TaskId, request: &Request) -> Result<(TaskId, bool)> {
            let (id, new) = self.register_task(id, request)?;
            Ok((id.into(), new))
        }
        fn running(&self, id: &TaskId, event: &Event) -> Result<()> {
            Store::running(self, id, event)
        }
        fn event(&self, id: &TaskId, event: &Event) -> Result<u64> {
            Store::event(self, id, event)
        }
        fn finish(
            &self,
            id: &TaskId,
            result: &TaskResult,
            records: &[Event],
            event: &Event,
        ) -> Result<()> {
            Store::finish_with_events(self, id, result, records, event)
        }
        fn committed(&self, id: &TaskId) -> Result<Option<RevisionId>> {
            Ok(Store::committed(self, id)?.map(Into::into))
        }
        fn unfinished(&self) -> Result<Vec<(TaskId, Option<RevisionId>)>> {
            Ok(Store::unfinished(self)?
                .into_iter()
                .map(|(id, rev)| (id.into(), rev.map(Into::into)))
                .collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct Candidate {
        summary: IndexSummary,
        drops: Arc<AtomicUsize>,
    }
    impl Drop for Candidate {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }
    struct Baseline {
        revision: Revision,
    }
    impl SourceContext for Baseline {
        fn manifest(&self) -> &Manifest {
            &self.revision.manifest
        }
        fn revision(&self) -> &Revision {
            &self.revision
        }
    }
    impl IndexBaselineReader for Baseline {
        fn baseline_summary_for(
            &self,
            _: &Manifest,
            _: &AnalysisUnitId,
        ) -> Result<BaselineSummary> {
            Ok(BaselineSummary::default())
        }
    }
    #[derive(Clone)]
    struct Repository {
        publications: Arc<AtomicUsize>,
        conflict: bool,
        install_gate: Option<Arc<InstallGate>>,
    }
    struct InstallGate {
        started: tokio::sync::Notify,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl IndexRepository for Repository {
        type Candidate = Candidate;
        type InstalledBlobs = ();
        type Baseline = Baseline;
        type BaselineLease = ();
        fn pin_baseline(&self, _: &str, _: Option<&AnalysisContext>) -> Result<(Revision, ())> {
            anyhow::bail!("fixture has no baseline")
        }
        fn write_baseline(&self, path: &Path, bytes: &[u8]) -> Result<()> {
            Ok(std::fs::write(path, bytes)?)
        }
        fn home(&self) -> &Path {
            Path::new(".")
        }
        fn head(&self, _: &IndexTarget) -> Result<RevisionId> {
            Ok("old".into())
        }
        fn read(&self, _: &str) -> Result<Baseline> {
            Err(DomainError::new(ErrorCode::TaskNotFound, "fixture has no baseline").into())
        }
        fn with_baseline<T>(
            &self,
            request: BaselineRequest<'_>,
            read: impl FnOnce(&Baseline) -> Result<T>,
        ) -> Result<T> {
            read(&self.read(request.id)?)
        }
        fn summary(candidate: &Candidate) -> &IndexSummary {
            &candidate.summary
        }
        fn stage(
            &self,
            _: StageRequest<'_>,
            _: impl Iterator<Item = Result<GraphRecord>>,
        ) -> Result<Candidate> {
            Err(DomainError::new(ErrorCode::InvalidMode, "fixture has no rows").into())
        }
        fn install_blobs(
            &self,
            _: BTreeMap<String, CapturedBlob>,
            check: &(dyn Fn() -> Result<()> + Sync),
        ) -> Result<()> {
            if let Some(gate) = &self.install_gate {
                gate.started.notify_one();
                gate.release
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(5))?;
            }
            check()
        }
        fn publish(
            &self,
            _candidate: Candidate,
            _: &TaskId,
            _: (),
            _: IndexPublication,
            _: &CancellationToken,
            _: &PublicationFence,
        ) -> Result<Revision> {
            ensure!(
                !self.conflict,
                DomainError::new(ErrorCode::HeadConflict, "")
            );
            self.publications.fetch_add(1, Ordering::SeqCst);
            Ok(Revision {
                unit_ownership: None,
                id: "new".into(),
                target: "t".into(),
                project: "p".into(),
                checkout: "c".into(),
                manifest: Manifest::default(),
                profile: "profile".into(),
                producer: "producer".into(),
                created: 0,
            })
        }
    }
    #[tokio::test]
    async fn injected_candidates_drop_on_cancel_and_conflict_and_publish_once() {
        for (cancelled, conflict) in [(true, false), (false, true), (false, false)] {
            let publications = Arc::new(AtomicUsize::new(0));
            let drops = Arc::new(AtomicUsize::new(0));
            let service = IndexService::new(Repository {
                publications: publications.clone(),
                conflict,
                install_gate: None,
            });
            let candidate = Candidate {
                summary: IndexSummary::default(),
                drops: drops.clone(),
            };
            let cancel = CancellationToken::new();
            if cancelled {
                cancel.cancel();
            }
            let result = service
                .publish(
                    candidate,
                    "task".into(),
                    (),
                    IndexPublication {
                        source: IndexSource::default(),
                        snapshot: None,
                    },
                    cancel,
                    std::sync::Arc::new(PublicationFence::default()),
                )
                .await;
            assert_eq!(result.is_ok(), !cancelled && !conflict);
            assert_eq!(
                publications.load(Ordering::SeqCst),
                usize::from(!cancelled && !conflict)
            );
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn candidate_progresses_while_blob_installation_is_blocked() -> Result<()> {
        let (release, receiver) = std::sync::mpsc::channel();
        let gate = Arc::new(InstallGate {
            started: tokio::sync::Notify::new(),
            release: std::sync::Mutex::new(receiver),
        });
        let publications = Arc::new(AtomicUsize::new(0));
        let service = IndexService::new(Repository {
            publications: publications.clone(),
            conflict: false,
            install_gate: Some(gate.clone()),
        });
        let cancel = CancellationToken::new();
        let fence = Arc::new(PublicationFence::default());
        let stage = async {
            gate.started.notified().await;
            assert_eq!(publications.load(Ordering::SeqCst), 0);
            release.send(())?;
            Ok(Candidate {
                summary: IndexSummary::default(),
                drops: Arc::new(AtomicUsize::new(0)),
            })
        };
        let (candidate, ()) = service
            .stage_with_blobs(stage, BTreeMap::new(), &cancel, fence.clone())
            .await?;
        service
            .publish(
                candidate,
                "task".into(),
                (),
                IndexPublication {
                    source: IndexSource::default(),
                    snapshot: None,
                },
                cancel,
                fence,
            )
            .await?;
        assert_eq!(publications.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[tokio::test]
    async fn failed_blob_installation_joins_cancelled_staging() {
        let (release, receiver) = std::sync::mpsc::channel();
        drop(release);
        let service = IndexService::new(Repository {
            publications: Arc::new(AtomicUsize::new(0)),
            conflict: false,
            install_gate: Some(Arc::new(InstallGate {
                started: tokio::sync::Notify::new(),
                release: std::sync::Mutex::new(receiver),
            })),
        });
        let task = CancellationToken::new();
        let branches = task.child_token();
        let mut cleaned = false;
        let stage = async {
            branches.cancelled().await;
            tokio::task::yield_now().await;
            cleaned = true;
            Ok(())
        };
        let error = service
            .stage_with_blobs(
                stage,
                BTreeMap::new(),
                &branches,
                Arc::new(PublicationFence::default()),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::sync::mpsc::RecvTimeoutError>(),
            Some(&std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
        assert!(cleaned);
        assert!(!task.is_cancelled());
    }
}
