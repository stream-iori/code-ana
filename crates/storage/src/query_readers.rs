//! Daemon-owned read-only readers for immutable published revisions.
use super::{CancellationCheck, Clock, diagnostics, graph_query};
use anyhow::{Result, ensure};
use codeana_model::{DomainError, ErrorCode, ResourceBudget, Revision, SourceUnit};
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{
    cell::Cell,
    collections::VecDeque,
    ops::{Deref, DerefMut},
    sync::{Condvar, OnceLock, Weak},
};

const IDLE_METADATA_BYTES: u64 = 64 << 20;

pub(super) struct QueryRevision {
    pub revision: Arc<Revision>,
    pub catalog_bytes: u64,
    index: OnceLock<SourceIndex>,
}
impl QueryRevision {
    pub fn new(revision: Revision, catalog_bytes: u64) -> Self {
        Self {
            revision: Arc::new(revision),
            catalog_bytes,
            index: OnceLock::new(),
        }
    }

    pub fn index(&self, budget: &ResourceBudget) -> Result<&SourceIndex> {
        let files = &self.revision.manifest.files;
        let bytes = self.index.get().map_or_else(
            || files.iter().map(|file| file.path.len() as u64).sum(),
            |index| index.path_bytes,
        );
        budget.charge(files.len() as u64, bytes)?;
        Ok(self.index.get_or_init(|| SourceIndex::build(files, bytes)))
    }

    fn retained_bytes(&self) -> u64 {
        let index = self.index.get().map_or(0, |index| {
            index.path_bytes.saturating_add(
                index
                    .world_sources
                    .get()
                    .map_or(0, graph_query::WorldSources::bytes),
            )
        });
        self.catalog_bytes
            .saturating_add(index)
            .saturating_add((self.revision.manifest.files.len() as u64).saturating_mul(128))
    }
}

pub(super) struct SourceIndex {
    pub world_sources: Arc<OnceLock<graph_query::WorldSources>>,
    pub paths: Arc<BTreeMap<String, usize>>,
    pub sort_key_bytes: u64,
    path_bytes: u64,
}
impl SourceIndex {
    fn build(files: &[SourceUnit], path_bytes: u64) -> Self {
        let mut paths = BTreeMap::new();
        let mut sort_key_bytes = 328;
        for (index, source) in files.iter().enumerate() {
            sort_key_bytes =
                sort_key_bytes.max((source.path.len() + source.world.len()) as u64 + 328);
            paths.insert(source.path.clone(), index);
        }
        Self {
            paths: Arc::new(paths),
            world_sources: Default::default(),
            sort_key_bytes,
            path_bytes,
        }
    }
}

struct Idle {
    connection: Connection,
    metadata: Arc<QueryRevision>,
}

#[derive(Default)]
struct State {
    idle: VecDeque<Idle>,
    occupied: usize,
    metadata: BTreeMap<String, Weak<QueryRevision>>,
}

pub(super) struct QueryReaders {
    capacity: usize,
    state: Mutex<State>,
    available: Condvar,
}
impl QueryReaders {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            state: Mutex::default(),
            available: Condvar::new(),
        }
    }

    pub fn metadata(&self, id: &str) -> Option<Arc<QueryRevision>> {
        self.state
            .lock()
            .unwrap()
            .metadata
            .get(id)
            .and_then(Weak::upgrade)
    }

    pub fn remember(&self, metadata: Arc<QueryRevision>) -> Arc<QueryRevision> {
        let mut state = self.state.lock().unwrap();
        let id = metadata.revision.id.as_str();
        if let Some(shared) = state.metadata.get(id).and_then(Weak::upgrade) {
            return shared;
        }
        state
            .metadata
            .retain(|_, cached| cached.strong_count() != 0);
        state
            .metadata
            .insert(id.to_owned(), Arc::downgrade(&metadata));
        metadata
    }

    pub fn checkout(
        self: &Arc<Self>,
        metadata: Arc<QueryRevision>,
        check: &CancellationCheck,
        open: impl FnOnce() -> Result<Connection>,
    ) -> Result<GraphConnection> {
        let trace = diagnostics::current().revision(metadata.revision.id.as_str());
        let detailed = diagnostics::detailed();
        let waiting = if detailed {
            Clock::sync()
        } else {
            Clock::start()
        };
        let (reservation, cached, retired) = self.reserve(&metadata, check)?;
        trace.phase("pool_wait", waiting);
        let hit = cached.is_some();
        if let Some(retired) = retired {
            let clock = Clock::start();
            let revision = retired.metadata.revision.id.to_string();
            drop(retired);
            trace.clone().revision(&revision).event(
                "connection_pool",
                None,
                clock,
                serde_json::json!({"action":"evict", "reason":"capacity"}),
            );
        }
        let result = match cached {
            Some(connection) => Ok(connection),
            None => open(),
        };
        if detailed || result.is_err() {
            trace.event(
                "connection_pool",
                None,
                waiting,
                serde_json::json!({
                    "action": if hit { "hit" } else { "miss" },
                    "capacity": self.capacity,
                    "opened": !hit && result.is_ok(),
                }),
            );
        }
        let connection = result?;
        Ok(GraphConnection {
            connection: Some(connection),
            loan: Some(Loan {
                reservation,
                metadata,
            }),
            discarded: Cell::new(false),
        })
    }

    fn reserve(
        self: &Arc<Self>,
        metadata: &QueryRevision,
        check: &CancellationCheck,
    ) -> Result<(Reservation, Option<Connection>, Option<Idle>)> {
        let mut state = self.state.lock().unwrap();
        loop {
            ensure!(!check(), DomainError::new(ErrorCode::Cancelled, ""));
            let position = state
                .idle
                .iter()
                .position(|entry| entry.metadata.revision.id == metadata.revision.id);
            if let Some(position) = position {
                let cached = state.idle.remove(position).expect("idle position");
                state.occupied += 1;
                return Ok((
                    Reservation(Some(self.clone())),
                    Some(cached.connection),
                    None,
                ));
            }
            if state.occupied < self.capacity {
                let retired = if state.occupied + state.idle.len() == self.capacity {
                    state.idle.pop_front()
                } else {
                    None
                };
                state.occupied += 1;
                return Ok((Reservation(Some(self.clone())), None, retired));
            }
            state = self
                .available
                .wait_timeout(state, Duration::from_millis(20))
                .unwrap()
                .0;
        }
    }

    pub fn evict(&self, revision: Option<&str>) -> usize {
        let closing = {
            let mut state = self.state.lock().unwrap();
            let mut closing = Vec::new();
            let mut idle = VecDeque::new();
            for entry in state.idle.drain(..) {
                if revision.is_none_or(|id| entry.metadata.revision.id == id) {
                    closing.push(entry);
                } else {
                    idle.push_back(entry);
                }
            }
            state.idle = idle;
            state.occupied += closing.len();
            state.metadata.retain(|id, cached| {
                revision.is_some_and(|removed| removed != id) && cached.strong_count() != 0
            });
            closing
        };
        let count = closing.len();
        drop(closing);
        if count != 0 {
            self.state.lock().unwrap().occupied -= count;
            self.available.notify_all();
        }
        count
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap();
        state.occupied -= 1;
        self.available.notify_one();
    }
}

struct Reservation(Option<Arc<QueryReaders>>);
impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(pool) = self.0.take() {
            pool.release();
        }
    }
}
struct Loan {
    reservation: Reservation,
    metadata: Arc<QueryRevision>,
}
impl Loan {
    fn put_back(mut self, connection: Connection) -> bool {
        let pool = self.reservation.0.as_ref().unwrap().clone();
        let mut state = pool.state.lock().unwrap();
        let retained = state
            .idle
            .iter()
            .fold(self.metadata.retained_bytes(), |n, reader| {
                n.saturating_add(reader.metadata.retained_bytes())
            });
        if retained > IDLE_METADATA_BYTES {
            drop(state);
            drop(connection);
            return false;
        }
        state.idle.push_back(Idle {
            connection,
            metadata: self.metadata,
        });
        state.occupied -= 1;
        self.reservation.0.take();
        pool.available.notify_one();
        true
    }
}

pub(super) struct GraphConnection {
    connection: Option<Connection>,
    loan: Option<Loan>,
    discarded: Cell<bool>,
}
impl GraphConnection {
    pub fn unpooled(connection: Connection) -> Self {
        Self {
            connection: Some(connection),
            loan: None,
            discarded: Cell::new(false),
        }
    }

    pub fn discard(&self) {
        self.discarded.set(true);
    }
}

impl Deref for GraphConnection {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.connection
            .as_ref()
            .expect("read context owns a connection")
    }
}
impl DerefMut for GraphConnection {
    fn deref_mut(&mut self) -> &mut Connection {
        self.connection
            .as_mut()
            .expect("read context owns a connection")
    }
}

impl Drop for GraphConnection {
    fn drop(&mut self) {
        let Some(loan) = self.loan.take() else { return };
        let connection = self.connection.take().expect("loan has connection");
        let trace = diagnostics::current().revision(loan.metadata.revision.id.as_str());
        let clock = Clock::start();
        let healthy = !self.discarded.get()
            && !std::thread::panicking()
            && connection.progress_handler(0, None::<fn() -> bool>).is_ok()
            && (connection.is_autocommit() || connection.execute_batch("ROLLBACK").is_ok());
        let retained = if healthy {
            loan.put_back(connection)
        } else {
            drop(connection);
            drop(loan);
            false
        };
        if diagnostics::detailed() {
            trace.event("connection_pool", None, clock, serde_json::json!({
                "action": if retained { "return" } else { "close" },
                "reason": if retained { None } else if healthy { Some("idle_budget") } else { Some("reader_state") },
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn queries_use_separate_handles_and_an_interruption_does_not_poison_reuse() {
        let pool = Arc::new(QueryReaders::new(2));
        let metadata = Arc::new(QueryRevision::new(crate::tests::revision(), 10));
        let opened = Cell::new(0);
        let open = || {
            opened.set(opened.get() + 1);
            Ok(Connection::open_in_memory()?)
        };
        let first = pool.checkout(metadata.clone(), &|| false, open).unwrap();
        let second = pool.checkout(metadata.clone(), &|| false, open).unwrap();
        assert_eq!(pool.state.lock().unwrap().occupied, 2);
        assert!(pool.checkout(metadata.clone(), &|| true, open).is_err());
        first.progress_handler(1, Some(|| true)).unwrap();
        assert!(
            first
                .query_row("SELECT 7", [], |row| row.get::<_, i64>(0))
                .is_err()
        );
        drop(first);
        let reused = pool.checkout(metadata, &|| false, open).unwrap();
        assert_eq!(
            reused
                .query_row("SELECT 7", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            7
        );
        assert_eq!(opened.get(), 2);
        reused.discard();
        drop(reused);
        drop(second);
        assert_eq!(pool.evict(None), 1);
        assert_eq!(pool.state.lock().unwrap().occupied, 0);
    }

    #[test]
    fn idle_budget_and_capacity_retire_readers() {
        let pool = Arc::new(QueryReaders::new(1));
        let mut source = crate::tests::revision();
        source.id = "old".into();
        let old = Arc::new(QueryRevision::new(source.clone(), 10));
        assert!(Arc::ptr_eq(&pool.remember(old.clone()), &old));
        drop(
            pool.checkout(old.clone(), &|| false, || Ok(Connection::open_in_memory()?))
                .unwrap(),
        );
        drop(old);
        assert!(pool.metadata("old").is_some());
        source.id = "large".into();
        let large = Arc::new(QueryRevision::new(source, IDLE_METADATA_BYTES + 1));
        let new = pool
            .checkout(large, &|| false, || Ok(Connection::open_in_memory()?))
            .unwrap();
        assert!(pool.metadata("old").is_none());
        drop(new);
        assert!(pool.state.lock().unwrap().idle.is_empty());
    }
}
