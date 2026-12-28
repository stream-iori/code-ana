//! Active SQLite graphs, durable tasks, frozen pages and content-addressed source.
mod annotation_context;
mod blobs;
pub use blobs::InstalledBlobs;
mod comment_reader;
mod graph_calls;
mod graph_comments;
mod graph_compact;
mod graph_query;
mod graph_recovery;
pub mod graph_store;
mod index_checkpoint;
mod navigation;
pub use index_checkpoint::IndexCheckpoint;
mod index_db;
mod live;
mod maintenance;
mod objects;
mod pages;
mod query_readers;
mod retention;
mod source_positions;
mod staged;
mod tasks;
pub use tasks::StoredTask;
mod text_search;
use anyhow::{Context, Result, ensure};
use codeana_contracts::diagnostics::{self, Clock};
use codeana_model::{
    AnalysisContext, AnalysisResult, DomainError, ErrorCode, Evidence, GraphFault, IndexSource,
    ResourceBudget, Revision, new_id, project_target,
};
pub use codeana_model::{CandidateStatistics, IndexSummary as StagedSummary};
pub use pages::PageSpool;
use query_readers::{GraphConnection, QueryReaders, QueryRevision};
pub use retention::ReplayLease;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
pub use staged::{ApplyIndex, StagedCandidate};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, RwLock},
    time::Duration,
};
pub use text_search::TextCandidates;
#[derive(Default)]
struct Coordination {
    faults: BTreeMap<String, GraphFault>,
    heads: BTreeMap<String, live::Head>,
    updating: BTreeSet<String>,
    readers: BTreeMap<String, usize>,
    staged_blobs: BTreeMap<String, u64>,
    active_blobs: BTreeMap<String, usize>,
}
#[derive(Clone)]
pub struct Store {
    pub home: PathBuf,
    coord: Arc<Mutex<Coordination>>,
    readers_drained: Arc<Condvar>,
    candidates: Arc<Mutex<BTreeSet<String>>>,
    // Readers/installers share this gate. Expiration and cleanup require exclusive access.
    objects: Arc<RwLock<()>>,
    // Acquire before coord, never while holding it. GC excludes new roots during unlink.
    blob_gate: Arc<RwLock<()>>,
    blob_io: Arc<blobs::IoLimit>,
    blob_compression: bool,
    reaper: Arc<Mutex<()>>,
    file_reaper: Arc<Mutex<()>>,
    checkpoint_io: Arc<Mutex<BTreeSet<String>>>,
    replay_readers: Arc<Mutex<BTreeMap<String, usize>>>,
    query_readers: Option<Arc<QueryReaders>>,
}
pub type CancellationCheck = dyn Fn() -> bool + Send + Sync;
/// Holds a graph admission until its last reader releases it.
pub struct RevisionPin {
    id: String,
    coord: Arc<Mutex<Coordination>>,
    drained: Arc<Condvar>,
}
impl Drop for RevisionPin {
    fn drop(&mut self) {
        let mut state = self.coord.lock().unwrap();
        let count = state.readers.get_mut(&self.id).expect("admitted revision");
        *count -= 1;
        if *count == 0 {
            state.readers.remove(&self.id);
            self.drained.notify_all();
        }
    }
}
pub struct AnalysisRead<'a> {
    pub cancellation: &'a dyn Fn() -> Result<()>,
}
pub struct ReadContext {
    analysis_budget: Option<AnalysisContext>,
    comment_sort_key_bytes: u64,
    cancellation: Option<Arc<CancellationCheck>>,
    budget: Option<ResourceBudget>,
    connection: GraphConnection,
    sources: Arc<BTreeMap<String, usize>>,
    world_sources: Arc<std::sync::OnceLock<graph_query::WorldSources>>,
    revision: Arc<Revision>,
    _pin: Arc<RevisionPin>,
}
impl ReadContext {
    pub fn discard_query_connection(&self) {
        self.connection.discard();
    }
}

struct QueryAdmission {
    target: String,
    pin: RevisionPin,
    stale: bool,
}

/// One committed generation and the admission shared by its readers.
#[derive(Clone)]
pub struct RevisionLease {
    revision: Arc<Revision>,
    pin: Arc<RevisionPin>,
    query_metadata: Option<Arc<QueryRevision>>,
    stale: bool,
}

impl RevisionLease {
    fn new(revision: Revision, pin: RevisionPin) -> Self {
        Self {
            revision: Arc::new(revision),
            pin: Arc::new(pin),
            query_metadata: None,
            stale: false,
        }
    }
    pub fn revision(&self) -> &Revision {
        &self.revision
    }
    pub fn stale(&self) -> bool {
        self.stale
    }
}
fn json<T: Serialize>(x: &T) -> Result<String> {
    Ok(serde_json::to_string(x)?)
}
pub fn durable_write(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = path.parent().context(codeana_model::DomainError::new(
        codeana_model::ErrorCode::PathParent,
        "",
    ))?;
    std::fs::create_dir_all(parent)?;
    let temp = parent.join(new_id("write"));
    let mut f = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(temp, path)?;
    sync_dir(parent)?;
    Ok(())
}
fn sync_dir(p: &Path) -> Result<()> {
    codeana_contracts::performance::measure(
        codeana_contracts::performance::Metric::DirectorySync,
        0,
        false,
        || std::fs::File::open(p)?.sync_all(),
    )?;
    Ok(())
}
/// Debug-only fault points for isolated test homes.
pub fn test_fault(home: &Path, point: &str) -> Result<()> {
    #[cfg(debug_assertions)]
    if let Ok(spec) = std::env::var("CODEANA_TEST_FAULT") {
        let mock = std::fs::read_to_string(home.join("mode")).ok().as_deref() == Some("mock-v1");
        let checkpoint_fixture = spec.starts_with("pause:")
            && matches!(
                point,
                "checkpoint_before_rename"
                    | "checkpoint_unit_committed"
                    | "checkpoint_batch_before_rename"
                    | "checkpoint_batch_committed"
                    | "graph_committed"
                    | "checkpoint_before_task_receipt"
            )
            && std::fs::read_to_string(home.join("index-checkpoint-test"))
                .ok()
                .as_deref()
                == Some("index-checkpoint-v1");
        if !(mock || checkpoint_fixture) {
            return Ok(());
        }
        if spec == format!("crash:{point}") {
            std::process::exit(75);
        }
        let fail_after_pause = mock && spec == format!("pause_then_error:{point}");
        if fail_after_pause || spec == format!("pause:{point}") {
            wait_for_fault_release(home, point, Duration::from_secs(10))?;
        }
        if fail_after_pause || spec == format!("error:{point}") {
            anyhow::bail!(DomainError::new(ErrorCode::TestFault, point.to_string()));
        }
    }
    let _ = (home, point);
    Ok(())
}

#[cfg(debug_assertions)]
fn wait_for_fault_release(home: &Path, point: &str, timeout: Duration) -> Result<()> {
    durable_write(&home.join("test-fault-reached"), point.as_bytes())?;
    let until = std::time::Instant::now() + timeout;
    while !home.join("test-fault-release").exists() {
        ensure!(
            std::time::Instant::now() < until,
            DomainError::new(ErrorCode::TestFaultTimeout, point.to_string())
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

impl Store {
    pub fn open(home: &Path) -> Result<Self> {
        std::fs::create_dir_all(home)?;
        for p in ["projects", "candidates", "blobs", "reports", "pages"] {
            std::fs::create_dir_all(home.join(p))?;
        }
        let s = Self {
            home: home.to_owned(),
            coord: Arc::default(),
            readers_drained: Arc::default(),
            candidates: Arc::default(),
            objects: Arc::default(),
            blob_gate: Arc::default(),
            blob_io: Arc::default(),
            blob_compression: true,
            reaper: Arc::default(),
            file_reaper: Arc::default(),
            checkpoint_io: Arc::default(),
            replay_readers: Arc::default(),
            query_readers: None,
        };
        let empty = std::fs::read_dir(home.join("projects"))?.next().is_none();
        let incompatible = || {
            DomainError::new(
                ErrorCode::UnsupportedCatalogSchema,
                "preserve this home and rebuild in a new home",
            )
        };
        ensure!(
            empty || home.join("catalog.db").try_exists()?,
            incompatible()
        );
        let c = s.catalog()?;
        let schema: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        ensure!(schema == 13 || (schema == 0 && empty), incompatible());
        if schema == 13 {
            let integrity: String = c.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
            ensure!(integrity == "ok", incompatible());
            c.prepare(
                "SELECT confirmed,confirmed_task,intent,intent_revision FROM project_indexes",
            )?;
            c.prepare("SELECT operation,project_path,request_hash FROM tasks")?;
            let tables:i64=c.query_row("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN
                ('project_paths','project_indexes','objects','tasks','events','cleanup_pending','retention_usage','periodic_refresh')",[],|row|row.get(0))?;
            ensure!(tables == 8, incompatible());
        }
        c.execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE;
 CREATE TABLE IF NOT EXISTS project_paths(path TEXT PRIMARY KEY,project TEXT NOT NULL,checkout TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS project_indexes(target TEXT PRIMARY KEY,stale_revision TEXT NOT NULL DEFAULT '',
    confirmed TEXT NOT NULL DEFAULT '', confirmed_task TEXT NOT NULL DEFAULT '',
    intent TEXT NOT NULL DEFAULT '', intent_revision TEXT NOT NULL DEFAULT '');
 CREATE TABLE IF NOT EXISTS objects(kind TEXT NOT NULL,id TEXT NOT NULL,project TEXT NOT NULL,body TEXT NOT NULL,
   expires INTEGER,retained_bytes INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(kind,project,id));
 CREATE UNIQUE INDEX IF NOT EXISTS page_id ON objects(id) WHERE kind='page';
 CREATE UNIQUE INDEX IF NOT EXISTS verification_id ON objects(id) WHERE kind='verification';
 CREATE INDEX IF NOT EXISTS object_expiration ON objects(expires) WHERE expires IS NOT NULL;
 CREATE TABLE IF NOT EXISTS tasks(id TEXT PRIMARY KEY,request_id TEXT UNIQUE NOT NULL,request_hash TEXT NOT NULL,operation TEXT NOT NULL,project_path TEXT NOT NULL,
   state TEXT NOT NULL,result TEXT,created INTEGER NOT NULL,finished INTEGER,retained_bytes INTEGER NOT NULL,reserved INTEGER NOT NULL,index_target TEXT);
 CREATE INDEX IF NOT EXISTS task_expiration ON tasks(finished) WHERE finished IS NOT NULL;
 CREATE TABLE IF NOT EXISTS events(task TEXT NOT NULL,seq INTEGER NOT NULL,body TEXT NOT NULL,PRIMARY KEY(task,seq));
 CREATE INDEX IF NOT EXISTS pending_index_tasks ON tasks(index_target) WHERE finished IS NULL;
 CREATE TABLE IF NOT EXISTS cleanup_pending(kind TEXT NOT NULL,id TEXT NOT NULL,created INTEGER NOT NULL,
   attempts INTEGER NOT NULL DEFAULT 0,retry_at INTEGER NOT NULL DEFAULT 0,retained_bytes INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(kind,id));
 CREATE INDEX IF NOT EXISTS cleanup_created ON cleanup_pending(created,id);
 CREATE TABLE IF NOT EXISTS retention_usage(kind TEXT PRIMARY KEY,bytes INTEGER NOT NULL CHECK(bytes>=0));
 INSERT OR IGNORE INTO retention_usage VALUES('task',0),('report',0),('page',0);
 CREATE TABLE IF NOT EXISTS periodic_refresh(target TEXT PRIMARY KEY,checked INTEGER NOT NULL,
   revision TEXT NOT NULL,manifest TEXT NOT NULL,unchanged_count INTEGER NOT NULL);
 PRAGMA user_version=13; COMMIT;")?;
        s.recover_heads(&c, false)?;
        Ok(s)
    }
    pub fn with_query_readers(mut self, capacity: usize) -> Self {
        self.query_readers = Some(Arc::new(QueryReaders::new(capacity)));
        self
    }

    pub fn with_blob_compression(mut self, enabled: bool) -> Self {
        self.blob_compression = enabled;
        self
    }

    pub fn close_query_readers(&self) {
        self.evict_query_readers(None);
    }

    fn evict_query_readers(&self, revision: Option<&str>) -> usize {
        self.query_readers
            .as_ref()
            .map_or(0, |pool| pool.evict(revision))
    }

    fn catalog(&self) -> Result<Connection> {
        diagnostics::measure("catalog_open", || {
            let c = Connection::open(self.home.join("catalog.db"))?;
            c.busy_timeout(Duration::from_secs(5))?;
            c.execute_batch("PRAGMA synchronous=FULL;")?;
            Ok(c)
        })
    }

    fn coordinated<T>(
        &self,
        wait_phase: &'static str,
        hold_phase: &'static str,
        operation: impl FnOnce(&mut Coordination) -> T,
    ) -> T {
        if !diagnostics::detailed() {
            return operation(&mut self.coord.lock().unwrap());
        }
        diagnostics::defer_phases(|| {
            let trace = diagnostics::current();
            let waiting = Clock::sync();
            let mut guard = self.coord.lock().unwrap();
            let waited = waiting.stop();
            let held = Clock::sync();
            let value = operation(&mut guard);
            let held = held.stop();
            drop(guard);
            trace.phase(wait_phase, waited);
            trace.phase(hold_phase, held);
            value
        })
    }
    pub fn register_project(&self, path: &str, project: &str, checkout: &str) -> Result<()> {
        self.catalog()?.execute(
            "INSERT INTO project_paths VALUES(?,?,?)
             ON CONFLICT(path) DO UPDATE SET project=excluded.project,checkout=excluded.checkout
             WHERE project_paths.project<>excluded.project OR project_paths.checkout<>excluded.checkout",
            params![path, project, checkout],
        )?;
        Ok(())
    }
    pub fn project_path(&self, path: &str) -> Result<(String, String)> {
        self.known_project_path(path)?
            .context(DomainError::new(ErrorCode::ProjectNotRegistered, ""))
    }
    pub fn known_project_path(&self, path: &str) -> Result<Option<(String, String)>> {
        Ok(self
            .catalog()?
            .query_row(
                "SELECT project,checkout FROM project_paths WHERE path=?",
                [path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn head(&self, target: &str) -> Result<String> {
        let state = self.coord.lock().unwrap();
        Self::check_health(&state, target)?;
        Ok(state
            .heads
            .get(target)
            .map_or_else(String::new, |head| head.revision.clone()))
    }

    pub fn latest(&self, project: &str, checkout: &str) -> Result<String> {
        let target = project_target(project);
        let state = self.coord.lock().unwrap();
        Self::check_read(&state, &target)?;
        let head = state
            .heads
            .get(&target)
            .context(DomainError::new(ErrorCode::NoIndex, ""))?;
        Self::check_checkout(head, checkout)?;
        Ok(head.revision.clone())
    }

    pub fn set_stale(&self, target: &str, revision: &str, stale: bool) -> Result<()> {
        let writer = {
            let state = self.coord.lock().unwrap();
            let Some(head) = state
                .heads
                .get(target)
                .filter(|head| head.revision == revision)
            else {
                return Ok(());
            };
            head.stale_writer.clone()
        };
        // Serialize writes for just this head. Never wait for SQLite with coord held.
        let _writer = writer.lock().unwrap();
        let _pin = {
            let mut state = self.coord.lock().unwrap();
            let current = state.heads.get(target).is_some_and(|head| {
                Arc::ptr_eq(&head.stale_writer, &writer) && head.stale != stale
            });
            if !current {
                return Ok(());
            }
            Self::check_read(&state, target)?;
            self.add_pin(&mut state, revision)
        };
        let updated = self.catalog()?.execute(
            "UPDATE project_indexes SET stale_revision=?1 WHERE target=?2 AND (confirmed=?3 OR intent_revision=?3)",
            params![if stale { revision } else { "" }, target, revision],
        )?;
        ensure!(updated == 1, DomainError::new(ErrorCode::HeadConflict, ""));
        let mut state = self.coord.lock().unwrap();
        if let Some(head) = state.heads.get_mut(target)
            && Arc::ptr_eq(&head.stale_writer, &writer)
        {
            head.stale = stale;
        }
        Ok(())
    }

    fn admit_revision(&self, id: &str) -> Result<(String, RevisionPin)> {
        self.coordinated("coord_wait", "coord_hold", |state| {
            let target = Self::target_for(state, id)?.to_owned();
            Ok((target, self.add_pin(state, id)))
        })
    }

    pub fn index_source(&self, id: &str) -> Result<IndexSource> {
        let (target, _pin) = self.admit_revision(id)?;
        let raw: String = self.open_live(&target)?.query_row(
            "SELECT source FROM live_index WHERE revision=?",
            [id],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn worktree_evidence(&self, target: &str, revision: &str) -> Result<Evidence> {
        let (actual, _pin) = self.admit_revision(revision)?;
        ensure!(
            actual == target,
            DomainError::new(ErrorCode::RevisionNotFound, "")
        );
        let raw: String = self.open_live(target)?.query_row(
            "SELECT evidence FROM live_index WHERE revision=?",
            [revision],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn revision_metadata(&self, id: &str) -> Result<Revision> {
        let (target, _pin) = self.admit_revision(id)?;
        self.revision_metered(&target, id, None)
    }

    fn revision_metered(
        &self,
        target: &str,
        id: &str,
        budget: Option<&ResourceBudget>,
    ) -> Result<Revision> {
        self.revision_with_bytes(target, id, |bytes| {
            if let Some(b) = budget {
                b.charge(1, bytes as u64)?;
            }
            Ok(())
        })
        .map(|(revision, _)| revision)
    }

    pub fn pin_revision(
        &self,
        id: &str,
        budget: Option<&AnalysisContext>,
    ) -> Result<(Revision, RevisionPin)> {
        let (target, pin) = self.admit_revision(id)?;
        let (revision, _) = self.revision_with_bytes(&target, id, |bytes| {
            if let Some(budget) = budget {
                budget
                    .charge(1, 1, (bytes as u64).saturating_mul(8))
                    .map_err(DomainError::analysis)?;
            }
            Ok(())
        })?;
        Ok((revision, pin))
    }

    fn revision_with_bytes(
        &self,
        target: &str,
        id: &str,
        admit: impl FnOnce(usize) -> Result<()>,
    ) -> Result<(Revision, u64)> {
        let reading = diagnostics::detailed().then(Clock::sync);
        let connection = self.open_live(target)?;
        let mut statement = connection.prepare("SELECT body FROM live_index WHERE revision=?")?;
        let mut rows = statement.query([id])?;
        let row = rows
            .next()?
            .context(DomainError::new(ErrorCode::RevisionNotFound, ""))?;
        let body = row.get_ref(0)?.as_str()?;
        if let Some(reading) = reading {
            diagnostics::current().phase("revision_metadata", reading);
        }
        admit(body.len())?;
        diagnostics::measure("revision_decode", || {
            let revision: Revision = serde_json::from_str(body)?;
            ensure!(
                revision.id == id && revision.target == target,
                DomainError::new(ErrorCode::GraphIdentityMismatch, "")
            );
            Ok((revision, body.len() as u64))
        })
    }
    /// The pinned baseline reader borrows the task's cancellation scope.
    pub fn with_analysis_reader<T>(
        &self,
        id: &str,
        request: AnalysisRead<'_>,
        read: impl FnOnce(&ReadContext) -> Result<T>,
    ) -> Result<T> {
        let scope = index_db::Scope::new(request.cancellation);
        scope.with_reader(self, id, read)
    }
    pub fn read(&self, id: &str) -> Result<ReadContext> {
        let (revision, pin) = self.pin_revision(id, None)?;
        self.open_lease(RevisionLease::new(revision, pin), None)
    }
    pub fn pin_query_revision(
        &self,
        project: &str,
        checkout: &str,
        requested: &str,
        budget: &ResourceBudget,
    ) -> Result<RevisionLease> {
        self.admit_query_revision(project, checkout, requested)
        .and_then(|admission| self.query_lease(admission, project, budget))
        .inspect_err(|error| {
            if let Some(change) = error.downcast_ref::<DomainError>()
                .and_then(|error| error.revision_change.as_deref())
            {
                diagnostics::current().project(project).revision(&change.current).event(
                    "revision_changed",
                    Some("select_head"),
                    Clock::start(),
                    serde_json::json!({"expected": diagnostics::safe_id(&change.expected), "current": &change.current}),
                );
            }
        })
    }

    fn admit_query_revision(
        &self,
        project: &str,
        checkout: &str,
        requested: &str,
    ) -> Result<QueryAdmission> {
        let target = project_target(project);
        self.coordinated("coord_wait", "coord_hold", |state| {
            Self::check_read(state, &target)?;
            let head = diagnostics::measure("select_head", || state.heads.get(&target))
                .context(DomainError::new(ErrorCode::NoIndex, ""))?;
            Self::check_checkout(head, checkout)?;
            let id = head.revision.clone();
            let stale = head.stale;
            ensure!(
                requested.is_empty() || requested == id,
                DomainError::revision_changed(requested, &id)
            );
            Ok(QueryAdmission {
                target,
                stale,
                pin: self.add_pin(state, &id),
            })
        })
    }

    pub fn pin_comparison_revision(
        &self,
        project: &str,
        endpoints: [&str; 2],
        expected: Option<&str>,
        budget: &ResourceBudget,
    ) -> Result<(String, RevisionLease)> {
        let target = project_target(project);
        let (commit, admission) =
            self.coordinated("coord_wait", "coord_hold", |state| -> Result<_> {
                Self::check_read(state, &target)?;
                let head = state
                    .heads
                    .get(&target)
                    .context(DomainError::new(ErrorCode::NoIndex, ""))?;
                let id = head.revision.clone();
                if let Some(expected) = expected {
                    ensure!(expected == id, DomainError::revision_changed(expected, &id));
                }
                let commit = head
                    .verified_commit
                    .clone()
                    .context(DomainError::new(ErrorCode::CompareCommitUnverified, ""))?;
                ensure!(
                    endpoints.contains(&commit.as_str()),
                    DomainError::new(ErrorCode::CompareCommitNotIndexed, "")
                );
                let stale = head.stale;
                Ok((
                    commit,
                    QueryAdmission {
                        target,
                        stale,
                        pin: self.add_pin(state, &id),
                    },
                ))
            })?;
        Ok((commit, self.query_lease(admission, project, budget)?))
    }

    /// The pin prevents publication while metadata is read, including on a cold cache.
    fn query_lease(
        &self,
        admission: QueryAdmission,
        project: &str,
        budget: &ResourceBudget,
    ) -> Result<RevisionLease> {
        let QueryAdmission { target, pin, stale } = admission;
        let id = pin.id.as_str();
        let Some(pool) = &self.query_readers else {
            let revision = self.revision_metered(&target, id, Some(budget))?;
            ensure!(
                revision.project == project,
                DomainError::new(ErrorCode::ProjectMismatch, "")
            );
            return Ok(RevisionLease {
                stale,
                ..RevisionLease::new(revision, pin)
            });
        };
        let metadata = if let Some(cached) = pool.metadata(id) {
            budget.charge(1, cached.catalog_bytes)?;
            cached
        } else {
            let (revision, bytes) = self.revision_with_bytes(&target, id, |bytes| {
                budget.charge(1, bytes as u64)?;
                Ok(())
            })?;
            ensure!(
                revision.project == project,
                DomainError::new(ErrorCode::ProjectMismatch, "")
            );
            pool.remember(Arc::new(QueryRevision::new(revision, bytes)))
        };
        ensure!(
            metadata.revision.project == project,
            DomainError::new(ErrorCode::ProjectMismatch, "")
        );
        Ok(RevisionLease {
            revision: metadata.revision.clone(),
            pin: Arc::new(pin),
            query_metadata: Some(metadata),
            stale,
        })
    }

    pub fn read_query_lease(
        &self,
        lease: RevisionLease,
        budget: ResourceBudget,
        check: Arc<CancellationCheck>,
    ) -> Result<ReadContext> {
        ensure!(
            Arc::ptr_eq(&lease.pin.coord, &self.coord),
            DomainError::new(ErrorCode::ProjectMismatch, "")
        );
        let (Some(pool), Some(metadata)) = (&self.query_readers, &lease.query_metadata) else {
            return Ok(self
                .open_lease(lease, Some(budget))?
                .with_cancellation(check));
        };
        let index = diagnostics::measure("reader_metadata", || metadata.index(&budget))?;
        let sources = index.paths.clone();
        let comment_sort_key_bytes = index.sort_key_bytes;
        let connection = pool.checkout(metadata.clone(), &*check, || {
            let connection = self.open_graph_db(&lease.revision)?;
            diagnostics::measure("sqlite_validate", || {
                self.validate_reader(&connection, lease.revision.id.as_str())
            })?;
            connection.execute_batch("PRAGMA main.cache_size=-1024;")?;
            Ok(connection)
        })?;
        let RevisionLease { revision, pin, .. } = lease;
        Ok(ReadContext {
            analysis_budget: None,
            comment_sort_key_bytes,
            cancellation: None,
            budget: Some(budget),
            sources,
            world_sources: index.world_sources.clone(),
            connection,
            revision,
            _pin: pin,
        }
        .with_cancellation(check))
    }

    fn add_pin(&self, lock: &mut Coordination, id: &str) -> RevisionPin {
        *lock.readers.entry(id.into()).or_default() += 1;
        RevisionPin {
            id: id.into(),
            coord: self.coord.clone(),
            drained: self.readers_drained.clone(),
        }
    }

    fn open_lease(
        &self,
        lease: RevisionLease,
        budget: Option<ResourceBudget>,
    ) -> Result<ReadContext> {
        let c = self.open_graph_db(&lease.revision)?;
        self.reader_from_connection(lease, c, budget, None)
    }

    fn open_graph_db(&self, revision: &Revision) -> Result<Connection> {
        diagnostics::measure("sqlite_open", || self.open_live(&revision.target))
    }

    fn reader_from_connection(
        &self,
        lease: RevisionLease,
        c: Connection,
        budget: Option<ResourceBudget>,
        analysis_budget: Option<AnalysisContext>,
    ) -> Result<ReadContext> {
        let RevisionLease {
            revision: r, pin, ..
        } = lease;
        diagnostics::measure("sqlite_validate", || self.validate_reader(&c, &r.id))?;
        let initializing = diagnostics::detailed().then(Clock::sync);
        let mut sources = BTreeMap::new();
        if let Some(b) = &analysis_budget {
            let bytes = r
                .manifest
                .files
                .iter()
                .fold(0u64, |n, s| n.saturating_add(s.path.len() as u64 + 128));
            b.charge(r.manifest.files.len() as u64, 0, bytes)
                .map_err(DomainError::analysis)?;
        }
        let mut comment_sort_key_bytes = 328u64;
        for (index, source) in r.manifest.files.iter().enumerate() {
            if let Some(b) = &budget {
                b.charge(1, source.path.len() as u64)?;
            }
            comment_sort_key_bytes =
                comment_sort_key_bytes.max((source.path.len() + source.world.len()) as u64 + 328);
            sources.insert(source.path.clone(), index);
        }
        if let Some(clock) = initializing {
            diagnostics::current().phase("reader_init", clock);
        }
        Ok(ReadContext {
            analysis_budget,
            comment_sort_key_bytes,
            cancellation: None,
            budget,
            sources: Arc::new(sources),
            world_sources: Default::default(),
            connection: GraphConnection::unpooled(c),
            revision: r,
            _pin: pin,
        })
    }
    fn validate_reader(&self, c: &Connection, revision: &str) -> Result<()> {
        let schema_version: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        ensure!(
            schema_version == graph_store::SCHEMA_VERSION,
            DomainError::new(
                ErrorCode::GraphSchemaRebuildRequired,
                format!(
                    "expected={} actual={schema_version}; rebuild in a new app home",
                    graph_store::SCHEMA_VERSION
                )
            )
        );
        let identity: String = c.query_row(
            "SELECT value FROM project_meta WHERE key='codeana.revision'",
            [],
            |r| r.get(0),
        )?;
        ensure!(
            identity == revision,
            DomainError::new(ErrorCode::GraphIdentityMismatch, "")
        );
        Ok(())
    }

    /// In-memory fixture compatibility. Production already receives a disk archive.
    pub fn publish(
        &self,
        revision: Revision,
        result: &AnalysisResult,
        expected: &str,
        task: &str,
    ) -> Result<Revision> {
        ensure!(
            revision.producer.starts_with("mock"),
            codeana_model::DomainError::new(codeana_model::ErrorCode::MockFixtureRequired, "")
        );
        let rows = codeana_contracts::fixture_graph::rows(&revision.manifest, &result.facts);
        let candidate = self.stage_graph_records(
            revision,
            &result.header(),
            rows.into_iter().map(Ok),
            expected,
            || Ok(()),
        )?;
        self.publish_staged(candidate, task)
    }
}
#[cfg(test)]
mod tests {
    use codeana_model::{
        AnalysisBackend, AnalysisMode, DependencyReader, Fact, FactFilter, FactKind, FileKey,
        GraphAccess, IndexCommit, Manifest, Operation, Owner, Record, RecoveryScope, SourceContext,
        SourceLanguage, SourceUnit, TaskInput, UNIT_OWNERSHIP_VERSION, UnitAvailability,
        UnitOwnershipLedger, hash, now,
    };
    use codeana_model::{AnalysisLimits, ResourceLimits, UnitOwnership};
    #[cfg(debug_assertions)]
    #[test]
    fn fault_pause_distinguishes_release_from_deadline() -> Result<()> {
        let home = tempfile::tempdir()?;
        let pause = || wait_for_fault_release(home.path(), "graph_committed", Duration::ZERO);
        let error = pause().unwrap_err().downcast::<DomainError>()?;
        assert_eq!(error.code, ErrorCode::TestFaultTimeout);
        std::fs::write(home.path().join("test-fault-release"), [])?;
        pause()
    }

    #[test]
    fn stalled_freshness_write_keeps_metadata_readable_and_the_head_pinned() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path())?;
        let first = store.publish(revision(), &result(), "", "first")?;
        let mut catalog = store.catalog()?;
        let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        std::thread::scope(|scope| -> Result<()> {
            let writer = scope.spawn(|| store.set_stale(&first.target, &first.id, true));
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !store
                .coord
                .try_lock()
                .is_ok_and(|state| state.readers.contains_key(&first.id))
            {
                if std::time::Instant::now() >= deadline {
                    tx.rollback()?;
                    anyhow::bail!(
                        "writer did not release the graph lock while waiting for catalog"
                    );
                }
                std::thread::yield_now();
            }
            let metadata = store.revision_metadata(&first.id);
            assert!(store.try_maintenance(&first.target, &first.id).is_none());
            tx.rollback()?;
            writer.join().unwrap()?;
            assert_eq!(metadata?.id, first.id);
            Ok(())
        })?;
        assert!(store.coord.lock().unwrap().heads[&first.target].stale);
        assert!(store.worktree_evidence("another", &first.id).is_err());
        let gate = store.try_maintenance(&first.target, &first.id).unwrap();
        assert!(store.pin_revision(&first.id, None).is_err());
        drop(gate);
        assert!(store.pin_revision(&first.id, None).is_ok());
        Ok(())
    }

    #[test]
    fn worktree_lease_captures_freshness_with_the_fixed_head() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap().with_query_readers(2);
        let mut proposed = revision();
        proposed.target = project_target(&proposed.project);
        let budget = ResourceBudget::new(ResourceLimits::default());
        let pin = |requested| {
            store.pin_query_revision(&proposed.project, &proposed.checkout, requested, &budget)
        };
        assert_eq!(
            pin("")
                .err()
                .unwrap()
                .downcast::<DomainError>()
                .unwrap()
                .code,
            ErrorCode::NoIndex
        );
        let first = store
            .publish(proposed.clone(), &result(), "", "first")
            .unwrap();
        let before = pin(&first.id).unwrap();
        store.set_stale(&proposed.target, &first.id, true).unwrap();
        let stale = pin("").unwrap();
        assert!(!before.stale());
        assert!(stale.stale());
        drop((before, stale));
        let second = store
            .publish(proposed.clone(), &result(), &first.id, "second")
            .unwrap();
        store.set_stale(&proposed.target, &first.id, true).unwrap();
        let changed = pin(&first.id)
            .err()
            .unwrap()
            .downcast::<DomainError>()
            .unwrap();
        assert_eq!(changed.code, ErrorCode::RevisionChanged);
        assert_eq!(
            *changed.revision_change.unwrap(),
            codeana_model::RevisionChange {
                expected: first.id.clone(),
                current: second.id.clone(),
            }
        );
        let active = pin(&second.id).unwrap();
        assert!(!active.stale());
        assert_eq!(active.revision().id, second.id);
        store.set_stale(&proposed.target, &second.id, true).unwrap();
        store.set_stale(&proposed.target, &first.id, false).unwrap();
        assert!(pin("").unwrap().stale());
        assert!(!active.stale());
        assert!(store.read(&first.id).is_err());
        assert!(store.graph_path(&proposed.target).is_file());
    }

    #[test]
    fn blob_file_batches_retry_partial_failure_and_verify_reused_files() {
        use super::*;
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let store = Store::open(&home).unwrap();
        let mut sources = BTreeMap::new();
        for (name, bytes) in [("first", b"one".as_slice()), ("second", b"two".as_slice())] {
            let source = directory.path().join(name);
            std::fs::write(&source, bytes).unwrap();
            sources.insert(hash(bytes), source);
        }
        let (first_hash, _) = sources.first_key_value().unwrap();
        let (last_hash, last_source) = sources.last_key_value().unwrap();
        let last_bytes = std::fs::read(last_source).unwrap();
        std::fs::write(last_source, b"changed before copy").unwrap();
        assert!(store.put_blob_files(&sources).is_err());
        assert!(home.join("blobs").join(first_hash).exists());
        assert!(!home.join("blobs").join(last_hash).exists());
        assert_eq!(std::fs::read_dir(home.join("blobs")).unwrap().count(), 1);
        assert_eq!(store.head("WORKTREE").unwrap(), "");
        // Reopen after failure: a successful retry must make reused renames
        // durable too, then permit publication to reference the whole batch.
        drop(store);
        std::fs::write(last_source, &last_bytes).unwrap();
        let store = Store::open(&home).unwrap();
        store.put_blob_files(&sources).unwrap();
        for (digest, source) in &sources {
            assert_eq!(store.blob(digest).unwrap(), std::fs::read(source).unwrap());
        }
        store.put_blob_files(&sources).unwrap();
        std::fs::write(last_source, b"changed reused source").unwrap();
        assert!(store.put_blob_files(&sources).is_err());
        std::fs::write(last_source, &last_bytes).unwrap();
        std::fs::write(home.join("blobs").join(last_hash), b"corrupt stored blob").unwrap();
        assert!(store.put_blob_files(&sources).is_err());
    }

    #[test]
    fn event_batches_preserve_resume_sequence_and_rollback_failed_serialization() {
        struct Row(bool);
        impl serde::Serialize for Row {
            fn serialize<S: serde::Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                if self.0 {
                    Err(serde::ser::Error::custom(
                        "injected event serialization failure",
                    ))
                } else {
                    serializer.serialize_str("chunk")
                }
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        store.register_task("task", &TaskInput::default()).unwrap();
        assert_eq!(store.event("task", &"queued").unwrap(), 1);
        assert_eq!(store.event_batch("task", ["a", "b", "c"]).unwrap(), Some(4));
        assert!(store.event_batch("task", [Row(false), Row(true)]).is_err());
        assert_eq!(
            store.events::<String>("task", 1).unwrap(),
            vec![(2, "a".into()), (3, "b".into()), (4, "c".into())]
        );
        assert_eq!(store.event("task", &"terminal").unwrap(), 5);
        assert_eq!(
            store
                .event_batch("task", std::iter::empty::<String>())
                .unwrap(),
            None
        );
        assert_eq!(
            store.events::<String>("task", 4).unwrap(),
            vec![(5, "terminal".into())]
        );
    }

    #[test]
    fn concurrent_event_batches_are_contiguous_and_never_interleave() {
        let directory = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(Store::open(directory.path()).unwrap());
        store.register_task("task", &TaskInput::default()).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let jobs: Vec<_> = (0..4)
            .map(|batch| {
                let store = store.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    store
                        .event_batch("task", (0..4).map(|row| format!("{batch}:{row}")))
                        .unwrap();
                })
            })
            .collect();
        for job in jobs {
            job.join().unwrap();
        }
        let events = store.events::<String>("task", 0).unwrap();
        assert_eq!(events.len(), 16);
        for (index, (seq, _)) in events.iter().enumerate() {
            assert_eq!(*seq, index as u64 + 1);
        }
        for rows in events.chunks(4) {
            let batch = rows[0].1.split(':').next().unwrap();
            for (index, (_, value)) in rows.iter().enumerate() {
                assert_eq!(value, &format!("{batch}:{index}"));
            }
        }
    }

    #[test]
    fn published_file_dependencies_page_by_world_after_in_place_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let mut rev = revision();
        let content = b"class Api {}".to_vec();
        let content_hash = hash(&content);
        store
            .put_blobs(&BTreeMap::from([(content_hash.clone(), content)]))
            .unwrap();
        for (path, world, scope) in [
            ("A.java", "main", "MAIN"),
            ("B.java", "main", "MAIN"),
            ("Test.java", "test", "TEST"),
        ] {
            rev.manifest.files.push(SourceUnit {
                path: path.into(),
                hash: content_hash.clone(),
                size: 12,
                module: "app".into(),
                world: world.into(),
                scope: scope.into(),
                language: "java".into(),
                auxiliary: false,
            });
        }
        let make = |id: &str, kind: &str, path: &str, world: &str, target: &str| {
            serde_json::from_value::<Fact>(serde_json::json!({
            "id":id,"kind":kind,"source":path,"target":target,"origin":"mock","status":"complete","evidence_complete":true,
            "owner":{"world":world,"producer":"mock","kind":"source","id":path}
        })).unwrap()
        };
        let mut initial = result();
        initial.manifest = rev.manifest.id();
        initial.facts = vec![
            make("a", "declaration", "A.java", "main", ""),
            make("b", "declaration", "B.java", "main", ""),
            make("ab", "reference", "A.java", "main", "b"),
            make("ab-2", "reference", "A.java", "main", "b"),
            make("tb", "reference", "Test.java", "test", "b"),
        ];
        for source in &rev.manifest.files {
            initial.facts.push(make(
                &format!("coverage-{}", source.path),
                "coverage",
                &source.path,
                &source.world,
                "",
            ));
        }
        let first = store
            .publish(rev.clone(), &initial, "", "file-dependency-initial")
            .unwrap();
        let baseline = store.read(&first.id).unwrap();
        let keys = [FileKey {
            world: "main".into(),
            path: "B.java".into(),
        }];
        let main = baseline
            .reverse_file_dependencies(&keys, Some("main"), "", 1)
            .unwrap();
        assert_eq!(main.len(), 1);
        assert_eq!(main[0].source_file, "A.java");
        let all = baseline
            .reverse_file_dependencies(&keys, None, "", 1024)
            .unwrap();
        assert_eq!(all.len(), 2);
        let next = baseline
            .reverse_file_dependencies(&keys, None, &all[0].id, 1)
            .unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0], all[1]);
        let test_rows = baseline
            .reverse_file_dependencies(&keys, Some("test"), "", 1024)
            .unwrap();
        assert!(
            baseline
                .reverse_file_dependencies(&keys, None, &next[0].id, 1)
                .unwrap()
                .is_empty()
        );
        assert!(
            baseline
                .reverse_file_dependencies(
                    &[FileKey {
                        world: "test".into(),
                        path: "B.java".into()
                    }],
                    None,
                    "",
                    1024
                )
                .unwrap()
                .is_empty()
        );
        let mut delta = result();
        delta.mode = AnalysisMode::Delta;
        delta.baseline = first.id.clone();
        delta.manifest = rev.manifest.id();
        delta.replacements = vec![initial.facts[0].owner.clone()];
        delta.facts = initial
            .facts
            .iter()
            .filter(|f| f.source == "A.java" && f.kind != FactKind::Reference)
            .cloned()
            .collect();
        assert_eq!(
            baseline
                .reverse_file_dependencies(&keys, None, "", 1024)
                .unwrap()
                .len(),
            2
        );
        drop(baseline);
        let second = store
            .publish(rev, &delta, &first.id, "file-dependency-delete")
            .unwrap();
        let current = store.read(&second.id).unwrap();
        assert!(
            current
                .reverse_file_dependencies(&keys, Some("main"), "", 1024)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            current
                .reverse_file_dependencies(&keys, None, "", 1024)
                .unwrap(),
            test_rows
        );
        assert!(store.read(&first.id).is_err());
    }

    #[test]
    fn reverse_dependencies_keep_cycles_scopes_occurrences_and_atomic_source_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let mut rev = revision();
        let content = b"class A {}".to_vec();
        let digest = hash(&content);
        store
            .put_blobs(&BTreeMap::from([(digest.clone(), content)]))
            .unwrap();
        for (path, world, scope) in [
            ("A.java", "main", "MAIN"),
            ("B.java", "main", "MAIN"),
            ("Test.java", "test", "TEST"),
        ] {
            rev.manifest.files.push(SourceUnit {
                path: path.into(),
                hash: digest.clone(),
                size: 10,
                module: "app".into(),
                world: world.into(),
                scope: scope.into(),
                language: "java".into(),
                auxiliary: false,
            });
        }
        let make = |id: &str,
                    kind: &str,
                    path: &str,
                    world: &str,
                    parent: &str,
                    target: &str|
         -> Fact {
            serde_json::from_value(
                    serde_json::json!({"id":id,"signature":id,"kind":kind,"source":path,
                "owner":{"world":world,"producer":"mock","kind":"source","id":path},
                (match kind {"call_site"=>"caller","call_target"=>"call_site","declaration"=>"lexical_parent","facet"=>"subject",_=>"source_id"}):parent,"target":target,"relation":"type_reference","origin":"mock"}),
                )
                .unwrap()
        };
        let a = make("a", "declaration", "A.java", "main", "", "");
        let b = make("b", "declaration", "B.java", "main", "", "");
        let test = make("test", "declaration", "Test.java", "test", "", "");
        let mut initial = result();
        initial.manifest = rev.manifest.id();
        initial.facts = vec![
            a.clone(),
            b.clone(),
            test,
            make("ab1", "reference", "A.java", "main", "a", "b"),
            make("ab2", "reference", "A.java", "main", "a", "b"),
            make("ba", "relation", "B.java", "main", "b", "a"),
            make("test-b", "reference", "Test.java", "test", "test", "b"),
        ];
        let first = store
            .publish(rev.clone(), &initial, "", "dependency-initial")
            .unwrap();
        let baseline = store.read(&first.id).unwrap();
        let scoped = FactFilter {
            world: Some("main".into()),
            ..Default::default()
        };
        let incoming = baseline
            .reverse_dependencies(&["b".into()], &scoped, "", 1024)
            .unwrap();
        assert_eq!(incoming.len(), 2);
        assert_ne!(incoming[0].id, incoming[1].id);
        assert!(
            incoming
                .iter()
                .all(|f| f.source_id == "a" && f.target == "b")
        );
        assert_eq!(
            baseline
                .reverse_dependencies(&["a".into()], &scoped, "", 1024)
                .unwrap()[0]
                .source_id,
            "b"
        );
        let mut missing = make("missing", "call_site", "B.java", "main", "b", "");
        missing.name = "A.read".into();
        missing.status = "unresolved".into();
        let mut delta = result();
        delta.mode = AnalysisMode::Delta;
        delta.baseline = first.id.clone();
        delta.manifest = rev.manifest.id();
        delta.replacements = vec![a.owner, b.owner.clone()];
        delta.facts = vec![b, missing];
        assert_eq!(
            baseline
                .reverse_dependencies(&["b".into()], &scoped, "", 1024)
                .unwrap()
                .len(),
            2
        );
        assert!(
            baseline
                .unresolved_consumers(&["A.read".into()], &scoped, "", 1024)
                .unwrap()
                .is_empty()
        );
        drop(baseline);
        let second = store
            .publish(rev, &delta, &first.id, "dependency-deletion")
            .unwrap();
        let current = store.read(&second.id).unwrap();
        assert!(
            current
                .reverse_dependencies(&["a".into(), "b".into()], &scoped, "", 1024)
                .unwrap()
                .is_empty()
        );
        let unresolved = current
            .unresolved_consumers(&["A.read".into()], &scoped, "", 1024)
            .unwrap();
        assert_eq!(unresolved.len(), 1);
        assert_eq!(unresolved[0].caller, "b");
        assert!(
            current
                .unresolved_consumers(
                    &["A.read".into()],
                    &FactFilter {
                        world: Some("test".into()),
                        ..Default::default()
                    },
                    "",
                    1024
                )
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            current
                .reverse_dependencies(&["b".into()], &FactFilter::default(), "", 1024)
                .unwrap()[0]
                .source,
            "Test.java"
        );
        assert!(store.read(&first.id).is_err());
    }

    #[test]
    fn page_spool_survives_in_place_updates_and_cleans_up_on_expiry() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let first = store.publish(revision(), &result(), "", "first").unwrap();
        let mut spool = store.page_spool().unwrap();
        spool
            .append(&[Record::display(&serde_json::json!({"id":"saved"})).unwrap()])
            .unwrap();
        store.recover(true).unwrap();
        spool
            .append(&[Record::display(&serde_json::json!({"id":"second"})).unwrap()])
            .unwrap();
        let id = "page_saved";
        store
            .freeze_page(
                id,
                "p",
                &serde_json::json!({"created":now(),"total":2}),
                spool,
            )
            .unwrap();
        store
            .publish(revision(), &result(), &first.id, "second")
            .unwrap();
        store.gc(true).unwrap();
        assert!(store.read(&first.id).is_err());
        assert_eq!(
            store.page_records(id, "p", 1, 1).unwrap()[0]
                .wire()
                .unwrap()["id"],
            "second"
        );
        assert!(store.page_records(id, "different-project", 0, 1).is_err());
        store
            .catalog()
            .unwrap()
            .execute(
                "UPDATE objects SET expires=0 WHERE kind='page' AND id=?",
                [id],
            )
            .unwrap();
        store.gc(true).unwrap();
        assert!(!directory.path().join("pages/page_saved.db").exists());
        assert_eq!(
            store
                .catalog()
                .unwrap()
                .query_row(
                    "SELECT bytes FROM retention_usage WHERE kind='page'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            0
        );
        assert!(store.read(&first.id).is_err());
        let count = std::fs::read_dir(directory.path().join("candidates"))
            .unwrap()
            .count();
        {
            let mut abandoned = store.page_spool().unwrap();
            abandoned
                .append(&[Record::display(&serde_json::json!({"id":"cancelled"})).unwrap()])
                .unwrap();
        }
        assert_eq!(
            std::fs::read_dir(directory.path().join("candidates"))
                .unwrap()
                .count(),
            count
        );
        let crashed = directory.path().join("candidates/page-spool-crashed");
        std::fs::write(&crashed, b"unfinished").unwrap();
        store.recover(true).unwrap();
        assert!(!crashed.exists());
        std::fs::write(directory.path().join("pages/page_orphan.db"), b"orphan").unwrap();
        store.gc(true).unwrap();
        assert!(!directory.path().join("pages/page_orphan.db").exists());
    }

    use super::*;

    #[test]
    fn ordered_symbol_stream_stops_after_one_batch_and_keeps_reserved_declaration_ids() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path())?;
        let mut facts = result();
        for n in 0..1003 {
            let id = if n == 0 {
                "edge:custom".into()
            } else {
                format!("n{n:04}")
            };
            facts.facts.push(serde_json::from_value(serde_json::json!({
                "id":id, "kind":"declaration","name":"needle",
                "owner":{"world":"w","producer":"mock","kind":"project","id":"p"}
            }))?);
        }
        let graph = store.publish(revision(), &facts, "", "symbol-stream")?;
        let reader = store.read(&graph.id)?;
        let f = FactFilter::default();
        let mut batches = Vec::new();
        reader.visit_symbols("needle", &f, &mut |rows| {
            batches.push(rows.len());
            false
        })?;
        assert_eq!(batches, [500]);
        let mut all = Vec::new();
        reader.visit_symbols("needle", &f, &mut |rows| {
            batches.push(rows.len());
            all.extend(rows.into_iter().map(|r| r.id));
            true
        })?;
        assert_eq!(batches, [500, 500, 500, 3]);
        assert!(all.windows(2).all(|w| w[0] < w[1]));
        let found = reader.select(&FactFilter {
            ids: vec!["edge:custom".into(), "n1002".into()],
            ..Default::default()
        })?;
        assert_eq!(
            found.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(),
            ["edge:custom", "n1002"]
        );
        Ok(())
    }

    #[test]
    fn query_read_stops_before_decoding_large_payload_and_is_sticky() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let mut facts = result();
        facts.facts = (0..30)
            .map(|n| {
                serde_json::from_value::<Fact>(serde_json::json!({
                    "id":format!("n{n:03}"), "kind":"declaration", "name":"x".repeat(1000),
                    "owner":{"world":"w","producer":"mock","kind":"project","id":"p"}
                }))
                .unwrap()
            })
            .collect();
        let graph = store
            .publish(revision(), &facts, "", "resource-query")
            .unwrap();
        let budget = ResourceBudget::new(ResourceLimits {
            max_work: 12,
            max_payload_bytes: 100000,
        });
        let reader = store.read(&graph.id).unwrap().with_budget(budget.clone());
        let filter = FactFilter {
            kinds: vec![FactKind::Declaration],
            ..Default::default()
        };
        let read = reader.scan_bounded(&filter, "", 500).unwrap();
        assert_eq!(read.records.len(), 3);
        assert!(!read.complete);
        assert!(read.resource_limit.is_some());
        assert!(
            reader
                .scan_bounded(&filter, "", 500)
                .unwrap()
                .records
                .is_empty()
        );
        let payload = ResourceBudget::new(ResourceLimits {
            max_work: 100,
            max_payload_bytes: 10,
        });
        let reader = store.read(&graph.id).unwrap().with_budget(payload.clone());
        assert!(
            reader
                .scan_bounded(&filter, "", 500)
                .unwrap()
                .records
                .is_empty()
        );
        assert_eq!(payload.usage().payload_bytes, 0);
        assert_eq!(payload.usage().exhausted.unwrap().resource, "payload_bytes");
    }
    pub(super) fn revision() -> Revision {
        Revision {
            archive: Default::default(),
            unit_ownership: None,
            id: String::new(),
            target: "t".into(),
            project: "p".into(),
            checkout: "c".into(),
            manifest: Manifest::default(),
            profile: "profile".into(),
            producer: "mock".into(),
            created: 0,
        }
    }
    #[test]
    fn live_archive_reclaims_unreferenced_dependency_bodies() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?;
        let source = "line 😀\r\n".repeat(1500).into_bytes();
        let stub = "external declaration\n".repeat(1500).into_bytes();
        let (source_hash, stub_hash) = (hash(&source), hash(&stub));
        let captured = |path: &str, digest: &str, size: usize, auxiliary: bool| SourceUnit {
            path: path.into(),
            hash: digest.into(),
            size: size as u64,
            auxiliary,
            module: String::new(),
            world: String::new(),
            scope: "RESOURCE".into(),
            language: String::new(),
        };
        let mut revision = revision();
        revision.manifest.files = vec![
            captured("src.py", &source_hash, source.len(), false),
            captured("same.py", &source_hash, source.len(), true),
            captured("dep.pyi", &stub_hash, stub.len(), true),
        ];
        for unit in revision.manifest.files.iter().filter(|unit| unit.auxiliary) {
            revision.archive.omit(unit);
        }
        let mut analysis = result();
        analysis.manifest = revision.manifest.id();
        store.put_blobs(&BTreeMap::from([(source_hash.clone(), source.clone())]))?;
        let live = store.publish(revision, &analysis, "", "selective")?;
        let stats = live.archive.stats(&live.manifest);
        assert_eq!(stats.archived_instances, 1);
        assert_eq!(stats.omitted_instances, 2);
        assert_eq!(stats.omitted_input_bytes, stub.len() as u64);
        assert!(!store.blob_paths(&stub_hash)[1].exists());
        assert_eq!(store.blob(&source_hash)?, source);
        let stub_path = &store.blob_paths(&stub_hash)[1];
        store.put_blobs(&BTreeMap::from([(stub_hash.clone(), stub.clone())]))?;
        store.sweep_blobs()?;
        assert_eq!(store.blob(&stub_hash)?, stub);
        let pin = store.pin_blobs([&stub_hash]);
        let orphan = hash(b"orphan");
        store.put_blobs(&BTreeMap::from([(orphan.clone(), b"orphan".to_vec())]))?;
        store.coord.lock().unwrap().staged_blobs.clear();
        store.sweep_blobs()?;
        assert!(store.blob_paths(&orphan).iter().all(|path| !path.exists()));
        assert_eq!(store.blob(&source_hash)?, source);
        assert_eq!(store.blob(&stub_hash)?, stub);
        drop(pin);
        assert!(store.gc(true)?.blobs.contains(&stub_hash));
        assert!(!stub_path.exists());
        assert_eq!(store.blob(&source_hash)?, source);
        Ok(())
    }
    #[test]
    fn denied_metadata_admission_does_not_leave_a_revision_pin() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let first = store.publish(revision(), &result(), "", "first").unwrap();
        let budget = AnalysisContext::new(
            AnalysisLimits {
                max_payload_bytes: 1,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert!(store.pin_revision(&first.id, Some(&budget)).is_err());
        assert!(budget.checkpoint().is_err());
        assert!(!store.coord.lock().unwrap().readers.contains_key(&first.id));
    }
    #[test]
    fn denied_query_metadata_releases_the_pending_reader() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?.with_query_readers(2);
        let proposed = Revision {
            target: project_target("p"),
            ..revision()
        };
        let first = store.publish(proposed, &result(), "", "first")?;
        let tiny = ResourceLimits {
            max_payload_bytes: 1,
            ..Default::default()
        };
        for cached in [false, true] {
            let _warm_lease = cached
                .then(|| {
                    store.pin_query_revision(
                        "p",
                        "c",
                        "",
                        &ResourceBudget::new(ResourceLimits::default()),
                    )
                })
                .transpose()?;
            let budget = ResourceBudget::new(tiny);
            let error = store
                .pin_query_revision("p", "c", "", &budget)
                .err()
                .unwrap();
            assert_eq!(
                error.downcast_ref::<DomainError>().unwrap().code,
                ErrorCode::ComputationLimit
            );
            let active = store.coord.lock().unwrap().readers.get(&first.id).copied();
            assert_eq!(active, cached.then_some(1));
        }
        Ok(())
    }
    #[test]
    fn ownership_is_published_even_for_zero_output_units_and_invalid_ledgers_retain_head() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let mut candidate = revision();
        candidate.unit_ownership = Some(UnitOwnershipLedger {
            version: UNIT_OWNERSHIP_VERSION,
            units: vec![UnitOwnership {
                inputs: vec![],
                scopes: vec!["MAIN".into()],
                unit: "empty-module".into(),
                backend: AnalysisBackend::Java,
                availability: UnitAvailability::Ready,
                source_languages: vec![SourceLanguage::Java],
                modules: vec!["empty-module".into()],
                worlds: vec![],
                producer: "javac-v3".into(),
                semantic_profile: hash("profile"),
                input_digest: hash("input"),
                sources: vec![],
            }],
        });
        let published = store
            .publish(candidate.clone(), &result(), "", "first")
            .unwrap();
        assert_eq!(
            store
                .revision_metadata(&published.id)
                .unwrap()
                .unit_ownership,
            candidate.unit_ownership
        );
        assert_eq!(
            store.read(&published.id).unwrap().revision.unit_ownership,
            candidate.unit_ownership
        );
        candidate.unit_ownership.as_mut().unwrap().version = 0;
        assert!(
            store
                .publish(candidate, &result(), &published.id, "invalid")
                .is_err()
        );
        assert_eq!(store.head("t").unwrap(), published.id);
    }
    #[test]
    fn recovery_retries_recorded_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let id = "page_pending";
        let folder = store.page_path(id).unwrap();
        std::fs::write(&folder, b"records").unwrap();
        store
            .catalog()
            .unwrap()
            .execute(
                "INSERT INTO cleanup_pending(kind,id,created) VALUES('page',?,0)",
                [id],
            )
            .unwrap();
        assert_eq!(
            serde_json::to_value(store.recover(false).unwrap()).unwrap()["pending"][0],
            id
        );
        assert!(folder.exists());
        store.recover(true).unwrap();
        assert!(!folder.exists());
        assert!(
            serde_json::to_value(store.recover(false).unwrap()).unwrap()["pending"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    pub(super) fn result() -> AnalysisResult {
        AnalysisResult {
            mode: codeana_model::AnalysisMode::Full,
            baseline: String::new(),
            manifest: Manifest::default().id(),
            profile: "profile".into(),
            producer: "mock".into(),
            replacements: vec![],
            facts: vec![],
        }
    }
    #[test]
    fn removed_binding_capability_is_explicitly_rejected_by_graph_reader() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let graph = store.publish(revision(), &result(), "", "initial").unwrap();
        let reader = store.read(&graph.id).unwrap();
        let error = reader
            .select(&FactFilter {
                kinds: vec![FactKind::Facet],
                relation: Some("java.binding".into()),
                ..Default::default()
            })
            .unwrap_err();
        assert!(error.to_string().contains("UNSUPPORTED_CAPABILITY"));
        assert_eq!(store.head("t").unwrap(), graph.id);
    }
    #[test]
    fn publish_closes_old_admission_and_drains_active_readers() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?.with_query_readers(2);
        let mut first_revision = revision();
        first_revision.target = project_target("p");
        store.register_task(
            "first",
            &TaskInput {
                request_id: "first".into(),
                command: codeana_model::OperationArgs {
                    operation: Operation::Index,
                    ..Default::default()
                },
                ..Default::default()
            },
        )?;
        let first = store.publish(first_revision.clone(), &result(), "", "first")?;
        let path = store.graph_path(&first.target);
        let budget = ResourceBudget::new(ResourceLimits::default());
        let admission = store.admit_query_revision("p", "c", "")?;
        let other = store.publish(
            Revision {
                project: "other".into(),
                target: project_target("other"),
                ..revision()
            },
            &result(),
            "",
            "other",
        )?;
        let writer = store.clone();
        let expected = first.id.clone();
        let next = std::thread::spawn(move || {
            writer.publish(first_revision, &result(), &expected, "next")
        });
        let until = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            if let Err(error) = store.pin_query_revision("p", "c", "", &budget) {
                assert_eq!(
                    error.downcast_ref::<DomainError>().unwrap().code,
                    ErrorCode::IndexUpdating
                );
                break;
            }
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(Duration::from_millis(5));
        }
        let second_budget = ResourceBudget::new(ResourceLimits::default());
        let other_lease = store.pin_query_revision("other", "c", "", &second_budget)?;
        assert_eq!(other_lease.revision().id, other.id);
        let error = store.gc(false).unwrap_err();
        assert_eq!(
            error.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::IndexUpdating
        );
        store.sweep_blobs()?;
        let lease = store.query_lease(admission, "p", &budget)?;
        let reader = store.read_query_lease(lease, budget, Arc::new(|| false))?;
        assert_eq!(reader.revision().id, first.id);
        assert!(reader.select(&FactFilter::default()).is_ok());
        drop(reader);
        let next = next.join().unwrap()?;
        assert!(
            store
                .query_readers
                .as_ref()
                .unwrap()
                .metadata(&first.id)
                .is_none()
        );
        assert!(store.read(&first.id).is_err());
        assert_eq!(store.graph_path(&next.target), path);
        let reopened = Store::open(home.path())?;
        assert_eq!(reopened.head(&next.target)?, next.id);
        assert_eq!(
            reopened.committed("first")?,
            Some(IndexCommit::from(&first))
        );
        Ok(())
    }
    #[test]
    fn recovery_ignores_interrupted_first_updates_without_a_committed_graph() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?;
        for checkout in ["before-file", "empty-file"] {
            store.register_task(
                checkout,
                &TaskInput {
                    request_id: checkout.into(),
                    command: codeana_model::OperationArgs {
                        operation: Operation::Index,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )?;
            let target = project_target(checkout);
            store.record_task_target(checkout, &target)?;
            if checkout == "empty-file" {
                let path = store.graph_path(&target);
                std::fs::create_dir(path.parent().unwrap())?;
                Connection::open(path)?;
            }
        }
        drop(store);
        let store = Store::open(home.path())?;
        let tasks = store.unfinished(RecoveryScope::AllUnfinished)?;
        assert_eq!(tasks.len(), 2);
        for (checkout, receipt) in tasks {
            assert!(receipt.is_none());
            let error = store.latest(&checkout, &checkout).unwrap_err();
            assert_eq!(
                error.downcast_ref::<DomainError>().unwrap().code,
                ErrorCode::NoIndex
            );
        }
        Ok(())
    }
    #[test]
    fn aggregate_replacement_is_rejected_without_changing_head() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let first = store.publish(revision(), &result(), "", "initial").unwrap();
        let mut delta = result();
        delta.mode = AnalysisMode::Delta;
        delta.baseline = first.id.clone();
        delta.replacements.push(Owner {
            world: "w".into(),
            producer: "mock".into(),
            kind: "aggregate".into(),
            id: "a".into(),
        });
        let error = store
            .publish(revision(), &delta, &first.id, "invalid")
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("GRAPH_REPLACEMENT_SOURCE_REQUIRED")
        );
        assert_eq!(store.head("t").unwrap(), first.id);
    }
    #[test]
    fn failed_receipt_write_rolls_back_facts_and_leaves_no_scratch() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?;
        let first = store.publish(revision(), &result(), "", "first")?;
        Connection::open(store.graph_path(&first.target))?.execute_batch(
            "CREATE TRIGGER fail_publish BEFORE INSERT ON index_commits
             BEGIN SELECT RAISE(ABORT,'injected receipt failure'); END;",
        )?;
        let error = store
            .publish(revision(), &result(), &first.id, "second")
            .unwrap_err();
        assert!(error.to_string().contains("injected receipt failure"));
        assert_eq!(store.head(&first.target)?, first.id);
        assert!(store.recover(false)?.orphans.is_empty());
        assert!(store.read(&first.id).is_ok());
        assert_eq!(Store::open(home.path())?.head(&first.target)?, first.id);
        Ok(())
    }
    #[test]
    fn hostile_selector_is_bound_as_data() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(d.path()).unwrap();
        let r = s.publish(revision(), &result(), "", "a").unwrap();
        let read = s.read(&r.id).unwrap();
        assert!(
            read.select(&FactFilter {
                name: Some("' OR 1=1; DROP TABLE facts; --".into()),
                ..Default::default()
            })
            .unwrap()
            .is_empty()
        );
        assert!(read.select(&FactFilter::default()).is_ok());
    }
    #[test]
    fn incompatible_catalogs_are_preserved() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = Store::open(directory.path())?;
        for schema in [10, 11, 12, 99] {
            store
                .catalog()?
                .pragma_update(None, "user_version", schema)?;
            let error = Store::open(directory.path())
                .err()
                .expect("incompatible catalog");
            assert!(error.to_string().contains("UNSUPPORTED_CATALOG_SCHEMA"));
            let after: i64 = store
                .catalog()?
                .pragma_query_value(None, "user_version", |row| row.get(0))?;
            assert_eq!(schema, after);
        }
        Ok(())
    }
    #[test]
    fn missing_graph_blocks_background_cleanup_until_verified() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?;
        let rev = store.publish(revision(), &result(), "", "first")?;
        let path = store.graph_path(&rev.target);
        let saved = home.path().join("saved");
        std::fs::rename(&path, &saved)?;
        let orphan = home.path().join("blobs").join(hash("orphan"));
        std::fs::write(&orphan, b"orphan")?;
        let store = Store::open(home.path())?;
        store.sweep_blobs()?;
        assert!(orphan.exists());
        assert!(store.gc(true)?.blob_gc_skipped);
        std::fs::rename(saved, path)?;
        assert!(store.recover(true)?.graph_issues.is_empty());
        store.sweep_blobs()?;
        assert!(!orphan.exists());
        Ok(())
    }

    #[test]
    fn missing_catalog_does_not_create_empty_ledger() -> Result<()> {
        let home = tempfile::tempdir()?;
        std::fs::create_dir_all(home.path().join("projects/orphan"))?;
        assert!(Store::open(home.path()).is_err());
        assert!(!home.path().join("catalog.db").exists());
        Ok(())
    }

    #[test]
    fn project_gc_preserves_active_graphs_in_other_projects() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?;
        let first = store.publish(revision(), &result(), "", "first")?;
        let mut other = revision();
        other.project = "other".into();
        other.target = "other".into();
        let other = store.publish(other, &result(), "", "other")?;
        let reader = store.read(&first.id)?;
        assert_eq!(
            store.gc_project(true, Some("p"))?.protected,
            BTreeSet::from([first.id.clone()])
        );
        assert!(reader.select(&FactFilter::default()).is_ok());
        assert!(store.read(&other.id).is_ok());
        Ok(())
    }
}
