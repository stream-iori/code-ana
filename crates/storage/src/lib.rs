//! Immutable fact revisions, catalog compare-and-swap, durable task and history records.
mod annotation_context;
mod blobs;
mod comment_reader;
mod graph_calls;
mod graph_comments;
mod graph_compact;
mod graph_query;
pub mod graph_store;
mod maintenance;
mod objects;
mod pages;
mod query_readers;
mod retention;
mod source_positions;
mod sql_budget;
#[cfg(all(test, unix))]
mod sql_budget_tests;
mod staged;
mod tasks;
mod text_search;
use anyhow::{Context, Result, ensure};
use codeana_contracts::diagnostics::{self, Clock};
use codeana_model::*;
pub use codeana_model::{CandidateStatistics, IndexSummary as StagedSummary};
pub use pages::PageSpool;
use query_readers::{GraphConnection, QueryReaders, QueryRevision};
pub use retention::ReplayLease;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};
pub use staged::{NamedSnapshot, StagedCandidate};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
pub use text_search::TextCandidates;
#[derive(Default)]
struct Coordination {
    readers: BTreeMap<String, usize>,
    staged_blobs: BTreeMap<String, u64>,
    staged_candidates: BTreeSet<String>,
    active_blobs: BTreeMap<String, usize>,
}
#[derive(Clone)]
pub struct Store {
    pub home: PathBuf,
    coord: Arc<Mutex<Coordination>>,
    blob_io: Arc<blobs::IoLimit>,
    reaper: Arc<Mutex<()>>,
    file_reaper: Arc<Mutex<()>>,
    replay_readers: Arc<Mutex<BTreeMap<String, usize>>>,
    query_readers: Option<Arc<QueryReaders>>,
}
pub type CancellationCheck = dyn Fn() -> bool + Send + Sync;
/// Pins immutable revision files without retaining a SQLite connection across async work.
pub struct RevisionPin {
    id: String,
    coord: Arc<Mutex<Coordination>>,
}
impl Drop for RevisionPin {
    fn drop(&mut self) {
        unpin_revision(&self.coord, &self.id);
    }
}
fn unpin_revision(coord: &Mutex<Coordination>, id: &str) {
    let mut c = coord.lock().unwrap();
    if let Some(n) = c.readers.get_mut(id) {
        *n -= 1;
        if *n == 0 {
            c.readers.remove(id);
        }
    }
}
pub struct AnalysisRead<'a> {
    pub root: &'a Path,
    pub context: Option<&'a GraphStagingContext>,
    pub cancellation: &'a dyn Fn() -> Result<()>,
    pub check_directory: &'a dyn Fn(&Path, u64) -> Result<()>,
}
pub struct ReadContext {
    analysis_budget: Option<AnalysisContext>,
    comment_sort_key_bytes: u64,
    cancellation: Option<Arc<CancellationCheck>>,
    budget: Option<ResourceBudget>,
    connection: GraphConnection,
    sources: Arc<BTreeMap<String, usize>>,
    home: PathBuf,
    revision: Arc<Revision>,
    _pin: Arc<RevisionPin>,
}
impl ReadContext {
    pub fn discard_query_connection(&self) {
        self.connection.discard();
    }

    fn open_published_sidecar(&self, name: &'static str) -> Option<Connection> {
        let path = self
            .home
            .join("revisions")
            .join(&self.revision.id)
            .join(name);
        Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()
    }
}

/// An immutable revision and its GC reference, shared by independent readers.
#[derive(Clone)]
pub struct RevisionLease {
    revision: Arc<Revision>,
    pin: Arc<RevisionPin>,
    query_metadata: Option<Arc<QueryRevision>>,
    stale: bool,
}

pub enum NamedQuery<T> {
    Analysis(RevisionLease),
    Files(T, blobs::BlobPins),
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
/// Debug-only fault points for the isolated mock daemon. Release builds and
/// ordinary homes cannot activate them.
pub fn test_fault(home: &Path, point: &str) -> Result<()> {
    #[cfg(debug_assertions)]
    if std::fs::read_to_string(home.join("mode")).ok().as_deref() == Some("mock-v1")
        && let Ok(spec) = std::env::var("CODEANA_TEST_FAULT")
    {
        if spec == format!("crash:{point}") {
            std::process::exit(75);
        }
        if spec == format!("error:{point}") {
            anyhow::bail!(codeana_model::DomainError::new(
                codeana_model::ErrorCode::TestFault,
                point.to_string()
            ));
        }
        if spec == format!("pause:{point}") {
            durable_write(&home.join("test-fault-reached"), point.as_bytes())?;
            let until = std::time::Instant::now() + Duration::from_secs(10);
            while !home.join("test-fault-release").exists() {
                ensure!(
                    std::time::Instant::now() < until,
                    codeana_model::DomainError::new(
                        codeana_model::ErrorCode::TestFaultTimeout,
                        point.to_string()
                    )
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    let _ = (home, point);
    Ok(())
}
impl Store {
    pub fn open(home: &Path) -> Result<Self> {
        std::fs::create_dir_all(home)?;
        for p in ["revisions", "candidates", "blobs", "reports", "pages"] {
            std::fs::create_dir_all(home.join(p))?;
        }
        let s = Self {
            home: home.to_owned(),
            coord: Arc::default(),
            blob_io: Arc::default(),
            reaper: Arc::default(),
            file_reaper: Arc::default(),
            replay_readers: Arc::default(),
            query_readers: None,
        };
        let c = s.catalog()?;
        let schema: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        ensure!(
            matches!(schema, 0 | 5),
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::UnsupportedCatalogSchema,
                "rebuild the index in a new app home"
            )
        );
        c.execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE;
 CREATE TABLE IF NOT EXISTS project_paths(path TEXT PRIMARY KEY,project TEXT NOT NULL,checkout TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS revisions(id TEXT PRIMARY KEY,target TEXT NOT NULL,project TEXT NOT NULL,body TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS heads(target TEXT PRIMARY KEY,revision TEXT NOT NULL,stale INTEGER NOT NULL DEFAULT 0,evidence TEXT NOT NULL DEFAULT '{}');
 CREATE INDEX IF NOT EXISTS heads_revision ON heads(revision);
 CREATE TABLE IF NOT EXISTS revision_sources(revision TEXT PRIMARY KEY,body TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS retired_indexes(target TEXT NOT NULL,revision TEXT PRIMARY KEY);
 CREATE INDEX IF NOT EXISTS retired_target ON retired_indexes(target);
 CREATE TABLE IF NOT EXISTS objects(kind TEXT NOT NULL,id TEXT NOT NULL,project TEXT NOT NULL,body TEXT NOT NULL,
   expires INTEGER,retained_bytes INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(kind,project,id));
 CREATE UNIQUE INDEX IF NOT EXISTS page_id ON objects(id) WHERE kind='page';
 CREATE INDEX IF NOT EXISTS object_expiration ON objects(expires) WHERE expires IS NOT NULL;
 CREATE TABLE IF NOT EXISTS refs(kind TEXT NOT NULL,id TEXT NOT NULL,project TEXT NOT NULL,revision TEXT NOT NULL,PRIMARY KEY(kind,project,id,revision));
 CREATE INDEX IF NOT EXISTS reverse_refs ON refs(revision);
 CREATE TABLE IF NOT EXISTS tasks(id TEXT PRIMARY KEY,request_id TEXT UNIQUE NOT NULL,request_hash TEXT NOT NULL,request TEXT NOT NULL,
   state TEXT NOT NULL,result TEXT,created INTEGER NOT NULL,finished INTEGER,retained_bytes INTEGER NOT NULL,reserved INTEGER NOT NULL);
 CREATE INDEX IF NOT EXISTS task_expiration ON tasks(finished) WHERE finished IS NOT NULL;
 CREATE TABLE IF NOT EXISTS events(task TEXT NOT NULL,seq INTEGER NOT NULL,body TEXT NOT NULL,PRIMARY KEY(task,seq));
 CREATE TABLE IF NOT EXISTS commits(task TEXT PRIMARY KEY,revision TEXT NOT NULL);
 CREATE INDEX IF NOT EXISTS commits_revision ON commits(revision);
 CREATE TABLE IF NOT EXISTS cleanup_pending(kind TEXT NOT NULL,id TEXT NOT NULL,created INTEGER NOT NULL,
   attempts INTEGER NOT NULL DEFAULT 0,retry_at INTEGER NOT NULL DEFAULT 0,retained_bytes INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(kind,id));
 CREATE INDEX IF NOT EXISTS cleanup_created ON cleanup_pending(created,id);
 CREATE TABLE IF NOT EXISTS retention_usage(kind TEXT PRIMARY KEY,bytes INTEGER NOT NULL CHECK(bytes>=0));
 INSERT OR IGNORE INTO retention_usage VALUES('task',0),('report',0),('page',0);
 CREATE TABLE IF NOT EXISTS periodic_refresh(target TEXT PRIMARY KEY,checked INTEGER NOT NULL,
   revision TEXT NOT NULL,manifest TEXT NOT NULL,unchanged_count INTEGER NOT NULL);
 PRAGMA user_version=5; COMMIT;")?;
        Ok(s)
    }
    pub fn with_query_readers(mut self, capacity: usize) -> Self {
        self.query_readers = Some(Arc::new(QueryReaders::new(capacity)));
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
        Ok(self
            .catalog()?
            .query_row("SELECT revision FROM heads WHERE target=?", [target], |r| {
                r.get(0)
            })
            .optional()?
            .unwrap_or_default())
    }
    fn worktree_head(&self, project: &str, checkout: &str) -> Result<(String, bool)> {
        let target = worktree_target(project, checkout);
        self.catalog()?
            .query_row(
                "SELECT revision,stale FROM heads WHERE target=?",
                [target],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .context(DomainError::new(ErrorCode::NoIndex, ""))
    }

    pub fn latest(&self, project: &str, checkout: &str) -> Result<String> {
        Ok(self.worktree_head(project, checkout)?.0)
    }

    pub fn set_stale(&self, target: &str, revision: &str, stale: bool) -> Result<()> {
        self.catalog()?.execute(
            "UPDATE heads SET stale=? WHERE target=? AND revision=? AND stale!=?",
            params![stale, target, revision, stale],
        )?;
        Ok(())
    }

    pub fn index_source(&self, id: &str) -> Result<IndexSource> {
        let raw: Option<String> = self
            .catalog()?
            .query_row(
                "SELECT body FROM revision_sources WHERE revision=?",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        raw.map(|body| serde_json::from_str(&body).map_err(Into::into))
            .unwrap_or_else(|| Ok(IndexSource::default()))
    }

    pub fn worktree_evidence(&self, target: &str, revision: &str) -> Result<Evidence> {
        let raw: String = self.catalog()?.query_row(
            "SELECT evidence FROM heads WHERE target=? AND revision=?",
            params![target, revision],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn has_retired_index(&self, target: &str) -> Result<bool> {
        Ok(self.catalog()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM retired_indexes WHERE target=?)",
            [target],
            |row| row.get(0),
        )?)
    }

    /// Metadata-only access permits an explicit full rebuild of an older graph schema.
    pub fn revision_metadata(&self, id: &str) -> Result<Revision> {
        self.revision_metered(id, None)
    }
    fn revision_metered(&self, id: &str, budget: Option<&ResourceBudget>) -> Result<Revision> {
        self.revision_admitted(id, |bytes| {
            if let Some(b) = budget {
                b.charge(1, bytes as u64)?;
            }
            Ok(())
        })
    }
    pub fn pin_revision(
        &self,
        id: &str,
        budget: Option<&AnalysisContext>,
    ) -> Result<(Revision, RevisionPin)> {
        let mut coordination = self.coord.lock().unwrap();
        let revision = self.revision_admitted(id, |bytes| {
            if let Some(budget) = budget {
                budget
                    .charge(1, 1, (bytes as u64).saturating_mul(8))
                    .map_err(DomainError::analysis)?;
            }
            Ok(())
        })?;
        *coordination.readers.entry(id.into()).or_default() += 1;
        Ok((
            revision,
            RevisionPin {
                id: id.into(),
                coord: self.coord.clone(),
            },
        ))
    }
    fn revision_admitted(
        &self,
        id: &str,
        admit: impl FnOnce(usize) -> Result<()>,
    ) -> Result<Revision> {
        self.revision_with_bytes(id, admit)
            .map(|(revision, _)| revision)
    }

    fn revision_with_bytes(
        &self,
        id: &str,
        admit: impl FnOnce(usize) -> Result<()>,
    ) -> Result<(Revision, u64)> {
        let reading = diagnostics::detailed().then(Clock::sync);
        let connection = self.catalog()?;
        let mut statement = connection.prepare("SELECT body FROM revisions WHERE id=?")?;
        let mut rows = statement.query([id])?;
        let row = rows
            .next()?
            .context(DomainError::new(ErrorCode::RevisionNotFound, ""))?;
        let body = row.get_ref(0)?.as_str()?;
        if let Some(reading) = reading {
            diagnostics::current().phase("revision_catalog", reading);
        }
        admit(body.len())?;
        diagnostics::measure("revision_decode", || {
            Ok((serde_json::from_str(body)?, body.len() as u64))
        })
    }
    /// Task-owned baseline SQL shares the caller's existing host account and
    /// scratch admission; the pinned reader cannot escape the callback.
    pub fn with_analysis_reader<T>(
        &self,
        id: &str,
        request: AnalysisRead<'_>,
        read: impl FnOnce(&ReadContext) -> Result<T>,
    ) -> Result<T> {
        let scope = sql_budget::Scope::new(
            request.root,
            request.context,
            request.cancellation,
            request.check_directory,
        )?;
        scope.with_reader(self, id, read)
    }
    pub fn read(&self, id: &str) -> Result<ReadContext> {
        self.read_metered(id, None, None)
    }
    pub fn read_budgeted(&self, id: &str, budget: ResourceBudget) -> Result<ReadContext> {
        self.read_metered(id, Some(budget), None)
    }
    fn read_staging(&self, id: &str, context: Option<&GraphStagingContext>) -> Result<ReadContext> {
        let analysis = context.and_then(GraphStagingContext::common_host).cloned();
        let result = self.read_metered(id, None, analysis.clone());
        if result.is_err()
            && let Some(budget) = &analysis
        {
            budget.checkpoint().map_err(DomainError::analysis)?;
        }
        result
    }
    pub fn pin_query_revision(
        &self,
        project: &str,
        checkout: &str,
        requested: &str,
        budget: &ResourceBudget,
    ) -> Result<RevisionLease> {
        self.coordinated("coord_wait", "coord_hold", |lock| -> Result<_> {
            let id;
            let stale;
            if let Some(name) = requested.strip_prefix("snapshot:") {
                let c = self.catalog()?;
                id = c.query_row(
                    "SELECT json_extract(body,'$.revision') FROM objects WHERE kind='snapshot' AND id=? AND project=?",
                    params![name, project],
                    |row| row.get::<_, String>(0),
                ).optional()?.context(DomainError::new(ErrorCode::ObjectNotFound, ""))?;
                ensure!(!id.is_empty(), DomainError::new(ErrorCode::AnalysisSnapshotRequired, ""));
                stale = false;
            } else {
                (id, stale) = diagnostics::measure("select_head", || self.worktree_head(project, checkout))?;
                ensure!(requested.is_empty() || requested == id, DomainError::revision_changed(requested, &id));
            }
            self.query_lease(lock, project, &id, stale, budget)
        })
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

    pub fn pin_named_query<T: DeserializeOwned>(
        &self,
        project: &str,
        name: &str,
        budget: &ResourceBudget,
        describe: impl FnOnce(&T) -> (&str, &Manifest),
    ) -> Result<NamedQuery<T>> {
        self.coordinated("coord_wait", "coord_hold", |lock| {
            let snapshot = self.object_budgeted("snapshot", name, project, budget)?;
            let (revision, manifest) = describe(&snapshot);
            if !revision.is_empty() {
                return Ok(NamedQuery::Analysis(
                    self.query_lease(lock, project, revision, false, budget)?,
                ));
            }
            let hashes = manifest
                .files
                .iter()
                .map(|source| source.hash.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let pin = self.register_blob_pins(lock, hashes);
            Ok(NamedQuery::Files(snapshot, pin))
        })
    }

    fn query_lease(
        &self,
        lock: &mut Coordination,
        project: &str,
        id: &str,
        stale: bool,
        budget: &ResourceBudget,
    ) -> Result<RevisionLease> {
        let Some(pool) = &self.query_readers else {
            let revision = self.revision_metered(id, Some(budget))?;
            ensure!(
                revision.project == project,
                DomainError::new(ErrorCode::ProjectMismatch, "")
            );
            return Ok(RevisionLease {
                stale,
                ..RevisionLease::new(revision, self.add_pin(lock, id))
            });
        };
        let metadata = if let Some(cached) = pool.metadata(id) {
            budget.charge(1, cached.catalog_bytes)?;
            cached
        } else {
            let (revision, bytes) = self.revision_with_bytes(id, |bytes| {
                budget.charge(1, bytes as u64)?;
                Ok(())
            })?;
            ensure!(
                revision.project == project,
                DomainError::new(ErrorCode::ProjectMismatch, "")
            );
            let metadata = Arc::new(QueryRevision::new(revision, bytes));
            pool.remember(&metadata);
            metadata
        };
        ensure!(
            metadata.revision.project == project,
            DomainError::new(ErrorCode::ProjectMismatch, "")
        );
        Ok(RevisionLease {
            revision: metadata.revision.clone(),
            pin: Arc::new(self.add_pin(lock, id)),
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
                .open_lease(lease, Some(budget), None)?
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
            connection,
            home: self.home.clone(),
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
        }
    }

    fn read_metered(
        &self,
        id: &str,
        budget: Option<ResourceBudget>,
        analysis: Option<AnalysisContext>,
    ) -> Result<ReadContext> {
        let lease = if let Some(host) = &analysis {
            // This immutable connection validates identity and serves backup pages.
            host.charge(1, 0, sql_budget::READ_BYTES)
                .map_err(DomainError::analysis)?;
            let (revision, pin) = self.pin_revision(id, analysis.as_ref())?;
            RevisionLease::new(revision, pin)
        } else {
            self.coordinated("coord_wait", "coord_hold", |lock| -> Result<_> {
                let revision = self.revision_metered(id, budget.as_ref())?;
                Ok(RevisionLease::new(revision, self.add_pin(lock, id)))
            })?
        };
        self.open_lease(lease, budget, analysis)
    }

    fn open_lease(
        &self,
        lease: RevisionLease,
        budget: Option<ResourceBudget>,
        analysis: Option<AnalysisContext>,
    ) -> Result<ReadContext> {
        let c = self.open_graph_db(&lease.revision)?;
        if let Some(host) = &analysis {
            let host = host.clone();
            c.progress_handler(128, Some(move || host.charge(1, 0, 0).is_err()))?;
            c.execute_batch("PRAGMA main.cache_size=-1024; PRAGMA mmap_size=0; PRAGMA threads=0;")?;
        }
        self.reader_from_connection(lease, c, budget, analysis)
    }

    fn open_graph_db(&self, revision: &Revision) -> Result<Connection> {
        diagnostics::measure("sqlite_open", || {
            Connection::open_with_flags(
                self.home
                    .join("revisions")
                    .join(&revision.id)
                    .join("facts.db"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
        })
        .map_err(anyhow::Error::from)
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
            connection: GraphConnection::unpooled(c),
            home: self.home.clone(),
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
                    "expected={} actual={schema_version}; run index --full",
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
            |_, _| Ok(()),
        )?;
        self.publish_staged(candidate, task)
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn worktree_lease_captures_freshness_with_the_fixed_head() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap().with_query_readers(2);
        let mut proposed = revision();
        proposed.target = worktree_target(&proposed.project, &proposed.checkout);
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
        assert!(store.has_retired_index(&proposed.target).unwrap());
        store.reclaim_ready().unwrap();
        assert!(store.home.join("revisions").join(&first.id).is_dir());
        drop(before);
        drop(stale);
        store.reclaim_ready().unwrap();
        assert!(!store.has_retired_index(&proposed.target).unwrap());
        assert!(!store.home.join("revisions").join(&first.id).exists());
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
        store.register_task("task", &Request::default()).unwrap();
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
        store.register_task("task", &Request::default()).unwrap();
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
    fn published_file_dependencies_page_by_world_and_keep_the_old_revision() {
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
        assert_eq!(
            baseline
                .reverse_file_dependencies(&keys, None, "", 1024)
                .unwrap()
                .len(),
            2
        );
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
        let make =
            |id: &str, kind: &str, path: &str, world: &str, parent: &str, target: &str| -> Fact {
                serde_json::from_value(
                    serde_json::json!({"id":id,"signature":id,"kind":kind,"source":path,
                "owner":{"world":world,"producer":"mock","kind":"source","id":path},
                "parent":parent,"target":target,"relation":"type_reference","origin":"mock"}),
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
        assert!(incoming.iter().all(|f| f.parent == "a" && f.target == "b"));
        assert_eq!(
            baseline
                .reverse_dependencies(&["a".into()], &scoped, "", 1024)
                .unwrap()[0]
                .parent,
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
        assert_eq!(unresolved[0].parent, "b");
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
    }

    #[test]
    fn page_spool_survives_revision_removal_and_cleans_up_on_expiry() {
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

    #[test]
    fn named_files_query_pins_the_captured_blob_through_removal_and_sweep() {
        #[derive(Serialize, serde::Deserialize)]
        struct NamedFiles {
            revision: String,
            manifest: Manifest,
        }
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let text = b"int sample;";
        let content = hash(text);
        store
            .put_blobs(&BTreeMap::from([(content.clone(), text.to_vec())]))
            .unwrap();
        let mut manifest = revision().manifest;
        manifest.files = vec![SourceUnit {
            path: "A.java".into(),
            hash: content.clone(),
            size: text.len() as u64,
            module: "app".into(),
            world: "main".into(),
            scope: "MAIN".into(),
            language: "java".into(),
            auxiliary: false,
        }];
        let snapshot = NamedFiles {
            revision: String::new(),
            manifest,
        };
        store
            .put_object("snapshot", "A", "p", &snapshot, &[])
            .unwrap();
        let read = store
            .pin_named_query(
                "p",
                "A",
                &ResourceBudget::new(Default::default()),
                |object: &NamedFiles| (&object.revision, &object.manifest),
            )
            .unwrap();
        let NamedQuery::Files(captured, pins) = read else {
            panic!("file-only snapshot")
        };
        store.delete_object("snapshot", "A", "p").unwrap();
        store.sweep_blobs().unwrap();
        let file = store
            .home
            .join("blobs")
            .join(&captured.manifest.files[0].hash);
        assert_eq!(std::fs::read(&file).unwrap(), text);
        drop(pins);
        store.sweep_blobs().unwrap();
        assert!(!file.exists());
    }

    use super::*;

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
    fn gc_evicts_idle_readers_but_preserves_the_revisions_of_active_leases() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap().with_query_readers(2);
        let mut worktree = revision();
        worktree.target = worktree_target("p", "c");
        let first = store
            .publish(worktree.clone(), &result(), "", "first")
            .unwrap();
        let budget = ResourceBudget::new(ResourceLimits::default());
        let lease = store
            .pin_query_revision("p", "c", &first.id, &budget)
            .unwrap();
        let active = store
            .read_query_lease(lease.clone(), budget.clone(), Arc::new(|| false))
            .unwrap();
        let idle = store
            .read_query_lease(lease, budget, Arc::new(|| false))
            .unwrap();
        drop(idle);
        let second = store
            .publish(worktree.clone(), &result(), &first.id, "second")
            .unwrap();
        let facts = store
            .home
            .join("revisions")
            .join(&first.id)
            .join("facts.db");
        store.gc(true).unwrap();
        assert!(facts.is_file());
        assert!(
            store
                .query_readers
                .as_ref()
                .unwrap()
                .metadata(&first.id)
                .is_some()
        );
        drop(active);
        store.gc(true).unwrap();
        assert!(!facts.exists());
        assert!(
            store
                .query_readers
                .as_ref()
                .unwrap()
                .metadata(&first.id)
                .is_none()
        );
        assert_eq!(store.head(&worktree.target).unwrap(), second.id);
    }
    #[test]
    fn metadata_pin_survives_head_change_and_gc_without_opening_an_old_graph_schema() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let first = store.publish(revision(), &result(), "", "first").unwrap();
        let (metadata, pin) = store.pin_revision(&first.id, None).unwrap();
        assert_eq!(metadata.id, first.id);
        let second = store
            .publish(revision(), &result(), &first.id, "second")
            .unwrap();
        let gc = store.clone();
        std::thread::spawn(move || gc.gc(true).unwrap())
            .join()
            .unwrap();
        assert!(store.home.join("revisions").join(&first.id).is_dir());
        let graph = Connection::open(
            store
                .home
                .join("revisions")
                .join(&first.id)
                .join("facts.db"),
        )
        .unwrap();
        graph.pragma_update(None, "user_version", 0).unwrap();
        drop(graph);
        assert!(store.read(&first.id).is_err());
        let (_, another_pin) = store.pin_revision(&first.id, None).unwrap();
        drop(another_pin);
        drop(pin);
        store.gc(true).unwrap();
        assert!(!store.home.join("revisions").join(&first.id).exists());
        assert_eq!(store.head("t").unwrap(), second.id);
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
        let id = "rev_pending";
        let folder = dir.path().join("revisions").join(id);
        std::fs::create_dir(&folder).unwrap();
        store
            .catalog()
            .unwrap()
            .execute(
                "INSERT INTO cleanup_pending(kind,id,created) VALUES('revision',?,0)",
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
    fn publish_cas_reader_and_gc() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(d.path()).unwrap();
        let r = s.publish(revision(), &result(), "", "task1").unwrap();
        let reader = s.read(&r.id).unwrap();
        assert!(s.publish(revision(), &result(), "", "task2").is_err());
        let next = s.publish(revision(), &result(), &r.id, "task3").unwrap();
        s.gc(true).unwrap();
        assert!(s.read(&r.id).is_ok());
        drop(reader);
        s.gc(true).unwrap();
        assert!(s.read(&r.id).is_err());
        assert_eq!(s.head("t").unwrap(), next.id);
    }
    #[test]
    fn concurrent_gc_cannot_delete_an_active_reader() {
        use std::sync::{Arc, Barrier};
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(d.path()).unwrap();
        let first = s.publish(revision(), &result(), "", "first").unwrap();
        let reader = s.read(&first.id).unwrap();
        let next = s.publish(revision(), &result(), &first.id, "next").unwrap();
        let gate = Arc::new(Barrier::new(2));
        let worker_store = s.clone();
        let worker_gate = gate.clone();
        let gc = std::thread::spawn(move || {
            worker_gate.wait();
            worker_store.gc(true).unwrap();
        });
        gate.wait();
        assert!(reader.select(&FactFilter::default()).is_ok());
        gc.join().unwrap();
        assert!(reader.select(&FactFilter::default()).is_ok());
        assert!(s.read(&first.id).is_ok());
        drop(reader);
        s.gc(true).unwrap();
        assert!(s.read(&first.id).is_err());
        assert_eq!(s.head("t").unwrap(), next.id);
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
    fn catalog_failure_leaves_head_and_recovers_orphan() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(d.path()).unwrap();
        let first = s.publish(revision(), &result(), "", "a").unwrap();
        s.catalog().unwrap().execute_batch("CREATE TRIGGER fail_publish BEFORE INSERT ON heads BEGIN SELECT RAISE(ABORT,'injected catalog failure'); END;").unwrap();
        assert!(s.publish(revision(), &result(), &first.id, "b").is_err());
        assert_eq!(s.head("t").unwrap(), first.id);
        let preview = serde_json::to_value(s.recover(false).unwrap()).unwrap();
        assert_eq!(preview["orphans"].as_array().unwrap().len(), 1);
        s.recover(true).unwrap();
        assert!(
            serde_json::to_value(s.recover(false).unwrap()).unwrap()["orphans"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(s.read(&first.id).is_ok());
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
    fn future_schema_is_not_downgraded() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(d.path()).unwrap();
        s.catalog()
            .unwrap()
            .execute_batch("PRAGMA user_version=99;")
            .unwrap();
        assert!(Store::open(d.path()).is_err());
    }
    #[test]
    fn project_gc_preserves_active_readers_and_other_projects() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(d.path()).unwrap();
        let first = s.publish(revision(), &result(), "", "a").unwrap();
        let second = s.publish(revision(), &result(), &first.id, "b").unwrap();
        let mut other = revision();
        other.project = "other".into();
        other.target = "other".into();
        let other = s.publish(other, &result(), "", "c").unwrap();
        let read = s.read(&first.id).unwrap();
        s.gc_project(true, Some("p")).unwrap();
        assert!(s.read(&first.id).is_ok());
        drop(read);
        s.gc_project(true, Some("p")).unwrap();
        assert!(s.read(&first.id).is_err());
        assert!(s.read(&second.id).is_ok());
        assert!(s.read(&other.id).is_ok());
    }
    #[test]
    fn expired_pages_release_revision_refs() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(d.path()).unwrap();
        let first = s.publish(revision(), &result(), "", "a").unwrap();
        s.freeze_page(
            "expired",
            "p",
            &serde_json::json!({"created":0}),
            s.page_spool().unwrap(),
        )
        .unwrap();
        s.catalog()
            .unwrap()
            .execute(
                "INSERT INTO refs VALUES('page','expired','p',?)",
                [&first.id],
            )
            .unwrap();
        s.publish(revision(), &result(), &first.id, "b").unwrap();
        let preview = serde_json::to_value(s.gc_project(false, Some("p")).unwrap()).unwrap();
        assert_eq!(preview["expired_objects"].as_array().unwrap().len(), 1);
        assert!(s.read(&first.id).is_ok());
        s.gc_project(true, Some("p")).unwrap();
        assert!(s.read(&first.id).is_err());
    }
}
