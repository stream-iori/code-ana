//! The active graph, its read gate, and the durable index commit receipt.
use super::{Coordination, Store};
use anyhow::{Context, Result, ensure};
use codeana_model::{DomainError, ErrorCode, IndexCommit, hash};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(super) struct Head {
    pub revision: String,
    pub checkout: String,
    pub verified_commit: Option<String>,
    pub stale: bool,
    pub stale_writer: Arc<Mutex<()>>,
}

pub(super) struct UpdateGuard<'a> {
    store: &'a Store,
    target: &'a str,
}

impl Drop for UpdateGuard<'_> {
    fn drop(&mut self) {
        self.store
            .coord
            .lock()
            .unwrap()
            .updating
            .remove(self.target);
    }
}

impl Store {
    pub(super) fn graph_path(&self, target: &str) -> PathBuf {
        self.home
            .join("projects")
            .join(hash(target))
            .join("facts.db")
    }

    pub(super) fn open_live(&self, target: &str) -> Result<Connection> {
        Ok(Connection::open_with_flags(
            self.graph_path(target),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?)
    }

    pub(super) fn open_live_for_recovery(&self, target: &str) -> Result<Connection> {
        Ok(Connection::open_with_flags(
            self.graph_path(target),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?)
    }

    pub(super) fn check_health(state: &Coordination, target: &str) -> Result<()> {
        if let Some(issue) = state.faults.get(target) {
            return Err(DomainError::new(
                ErrorCode::GraphUnavailable,
                format!("{} {} {}", target, issue.state, issue.reason),
            )
            .into());
        }
        Ok(())
    }

    pub(super) fn resolve_intent(
        catalog: &Connection,
        target: &str,
        committed: bool,
    ) -> Result<()> {
        catalog.execute("UPDATE project_indexes SET confirmed=CASE WHEN ?1 THEN intent_revision ELSE confirmed END,
            confirmed_task=CASE WHEN ?1 THEN intent ELSE confirmed_task END,intent='',intent_revision='' WHERE target=?2 AND intent<>''",
            params![committed,target])?;
        Ok(())
    }

    pub(super) fn check_read(state: &Coordination, target: &str) -> Result<()> {
        Self::check_health(state, target)?;
        ensure!(
            !state.updating.contains(target),
            DomainError::new(
                ErrorCode::IndexUpdating,
                "retry the graph query after indexing"
            )
        );
        Ok(())
    }

    pub fn active_checkout(&self, target: &str) -> Option<String> {
        self.coord
            .lock()
            .unwrap()
            .heads
            .get(target)
            .map(|h| h.checkout.clone())
    }

    pub fn verified_commit(&self, target: &str) -> Option<String> {
        self.coord
            .lock()
            .unwrap()
            .heads
            .get(target)
            .and_then(|h| h.verified_commit.clone())
    }

    pub(super) fn check_checkout(head: &Head, checkout: &str) -> Result<()> {
        ensure!(
            head.checkout == checkout,
            DomainError::new(
                ErrorCode::InactiveCheckout,
                "use the active checkout or run index activate"
            )
        );
        Ok(())
    }

    pub(super) fn target_for<'a>(state: &'a Coordination, revision: &str) -> Result<&'a str> {
        let (target, _) = state
            .heads
            .iter()
            .find(|(_, head)| head.revision == revision)
            .context(DomainError::new(ErrorCode::RevisionNotFound, ""))?;
        Self::check_read(state, target)?;
        Ok(target)
    }

    /// Reserve an idle head only. Maintenance must never drain active queries.
    pub(super) fn try_maintenance<'a>(
        &'a self,
        target: &'a str,
        id: &str,
    ) -> Option<UpdateGuard<'a>> {
        let mut state = self.coord.lock().unwrap();
        if state.readers.contains_key(id)
            || !state
                .heads
                .get(target)
                .is_some_and(|head| head.revision == id)
            || !state.updating.insert(target.into())
        {
            return None;
        }
        Some(UpdateGuard {
            store: self,
            target,
        })
    }

    pub(super) fn pause_graph<'a>(
        &'a self,
        target: &'a str,
        expected: &str,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<UpdateGuard<'a>> {
        check()?;
        {
            let _roots = self.blob_gate.read().unwrap();
            let mut state = self.coord.lock().unwrap();
            Self::check_read(&state, target)?;
            ensure!(
                state
                    .heads
                    .get(target)
                    .map_or("", |head| head.revision.as_str())
                    == expected,
                DomainError::new(ErrorCode::HeadConflict, "")
            );
            state.updating.insert(target.into());
        }
        let gate = UpdateGuard {
            store: self,
            target,
        };
        let until = std::time::Instant::now() + Duration::from_secs(5);
        let mut state = self.coord.lock().unwrap();
        while state.readers.contains_key(expected) {
            check()?;
            ensure!(
                std::time::Instant::now() < until,
                DomainError::new(ErrorCode::Timeout, "active graph readers did not drain")
            );
            state = self
                .readers_drained
                .wait_timeout(state, Duration::from_millis(20))
                .unwrap()
                .0;
        }
        drop(state);
        if !expected.is_empty() {
            // A returning loan is put back in the pool before its read pin drops.
            self.evict_query_readers(Some(expected));
        }
        Ok(gate)
    }

    pub(super) fn record_task_target(&self, task: &str, target: &str) -> Result<BTreeSet<String>> {
        let mut catalog = self.catalog()?;
        let tx = catalog.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO project_indexes(target) VALUES(?)",
            [target],
        )?;
        tx.execute(
            "UPDATE tasks SET index_target=? WHERE id=?",
            params![target, task],
        )?;
        tx.commit()?;
        let mut query =
            catalog.prepare("SELECT id FROM tasks WHERE index_target=? AND finished IS NULL")?;
        Ok(query
            .query_map([target], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}

pub(super) fn read_head(db: &Connection) -> Result<Option<String>> {
    Ok(db
        .query_row("SELECT revision FROM live_index", [], |row| row.get(0))
        .optional()?)
}

pub(super) fn read_commit(db: &Connection, task: &str) -> Result<Option<IndexCommit>> {
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version == 0 {
        return Ok(None);
    }
    Ok(db
        .query_row(
            "SELECT revision,manifest,producer FROM index_commits WHERE task=?",
            [task],
            |row| {
                Ok(IndexCommit {
                    revision: row.get(0)?,
                    manifest: row.get(1)?,
                    producer: row.get(2)?,
                })
            },
        )
        .optional()?)
}
