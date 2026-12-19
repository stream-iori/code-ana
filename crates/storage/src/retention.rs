//! Retention budgets for task metadata, observation payloads and frozen results.
use super::{Clock, Store, diagnostics, test_fault};
use anyhow::{Result, ensure};
use codeana_model::{DomainError, ErrorCode, now};
use rusqlite::{Connection, params};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

pub(crate) const REPLAY_TTL: u64 = 86400;
pub(crate) const RECEIPT_TTL: u64 = 30 * REPLAY_TTL;
pub(crate) const TERMINAL_RESERVE: usize = 16 * 1024;
pub(crate) const TASK_RESERVE: usize = 64 * 1024;
pub(crate) const RETENTION_BATCH: usize = 64;

pub(crate) fn artifact_expiration(kind: &str, body: &str) -> Result<Option<(Retained, i64)>> {
    let (budget, ttl) = match kind {
        "page" | "verification" => (Retained::Page, REPLAY_TTL),
        "report" => (Retained::Report, RECEIPT_TTL),
        _ => return Ok(None),
    };
    #[derive(serde::Deserialize)]
    struct Stamp {
        created: Option<u64>,
    }
    let created = serde_json::from_str::<Stamp>(body)?
        .created
        .unwrap_or_else(now);
    Ok(Some((
        budget,
        created.saturating_add(ttl).min(i64::MAX as u64) as i64,
    )))
}

#[derive(Clone, Copy)]
pub(crate) enum Retained {
    Task,
    Report,
    Page,
}

impl Retained {
    fn key(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Report => "report",
            Self::Page => "page",
        }
    }

    fn limit(self) -> i64 {
        match self {
            Self::Task => 512 << 20,
            Self::Report => 256 << 20,
            Self::Page => 1 << 30,
        }
    }

    fn error(self) -> ErrorCode {
        match self {
            Self::Task => ErrorCode::TaskRetentionBudget,
            Self::Report => ErrorCode::ReportBudget,
            Self::Page => ErrorCode::PageRetentionBudget,
        }
    }

    pub(crate) fn charge(self, catalog: &Connection, release: i64, add: i64) -> Result<()> {
        let adjusted = catalog.execute(
            "UPDATE retention_usage SET bytes=bytes-?1+?2
             WHERE kind=?3 AND bytes>=?1 AND bytes-?1+?2<=?4",
            params![release, add, self.key(), self.limit()],
        )?;
        if adjusted == 0 {
            diagnostics::current().event(
                "retention_budget",
                None,
                Clock::start(),
                serde_json::json!({
                    "kind": self.key(), "limit_bytes": self.limit(), "requested_bytes": add,
                }),
            );
        }
        ensure!(adjusted == 1, DomainError::new(self.error(), self.key()));
        Ok(())
    }
}

/// A watch entered before expiration may complete its replay.
pub struct ReplayLease {
    readers: Arc<Mutex<BTreeMap<String, usize>>>,
    task: String,
    pub was_terminal: bool,
    pub last_seq: u64,
}

impl Drop for ReplayLease {
    fn drop(&mut self) {
        let mut readers = self.readers.lock().unwrap();
        let count = readers
            .get_mut(&self.task)
            .expect("registered replay lease");
        *count -= 1;
        if *count == 0 {
            readers.remove(&self.task);
        }
    }
}

impl Store {
    pub fn pin_replay(&self, task: &str) -> Result<ReplayLease> {
        let mut readers = self.replay_readers.lock().unwrap();
        let (was_terminal, last_seq) = self.replay_position(task)?;
        *readers.entry(task.into()).or_default() += 1;
        Ok(ReplayLease {
            readers: self.replay_readers.clone(),
            task: task.into(),
            was_terminal,
            last_seq,
        })
    }

    /// Caller supplies time so the same expiry rules can be exercised without waiting.
    pub(crate) fn prune_tasks(&self, at: u64, limit: usize) -> Result<usize> {
        let readers = self.replay_readers.lock().unwrap();
        let mut catalog = self.catalog()?;
        let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut query = tx.prepare(
            "SELECT id,finished FROM tasks
             WHERE (state='terminal' AND finished<=?1) OR (state='expired' AND finished<=?2)
             ORDER BY finished,id LIMIT ?3",
        )?;
        let receipts_cutoff = at.saturating_sub(RECEIPT_TTL) as i64;
        let candidates = query
            .query_map(
                params![
                    at.saturating_sub(REPLAY_TTL) as i64,
                    receipts_cutoff,
                    (limit.saturating_add(readers.len())) as i64
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(query);
        let mut pruned = 0;
        for (id, finished) in candidates
            .into_iter()
            .filter(|(id, _)| !readers.contains_key(id))
            .take(limit)
        {
            if finished <= receipts_cutoff {
                Self::remove_task(&tx, &id)?;
            } else {
                let bytes: i64 = tx.query_row(
                    "SELECT coalesce(sum(length(CAST(body AS BLOB))),0) FROM events WHERE task=?",
                    [&id],
                    |row| row.get(0),
                )?;
                Retained::Task.charge(&tx, bytes, 0)?;
                tx.execute("DELETE FROM events WHERE task=?", [&id])?;
                tx.execute(
                    "UPDATE tasks SET state='expired',retained_bytes=retained_bytes-? WHERE id=?",
                    params![bytes, id],
                )?;
            }
            pruned += 1;
        }
        tx.commit()?;
        Ok(pruned)
    }

    pub(crate) fn remove_task(catalog: &Connection, id: &str) -> Result<()> {
        let bytes: i64 =
            catalog.query_row("SELECT retained_bytes FROM tasks WHERE id=?", [id], |row| {
                row.get(0)
            })?;
        Retained::Task.charge(catalog, bytes, 0)?;
        catalog.execute("DELETE FROM events WHERE task=?", [id])?;
        catalog.execute("DELETE FROM tasks WHERE id=?", [id])?;
        Ok(())
    }

    pub fn finish_periodic_unchanged(
        &self,
        id: &str,
        target: &str,
        revision: &str,
        manifest: &str,
    ) -> Result<()> {
        let mut catalog = self.catalog()?;
        let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Removing this task and incrementing its counter are one transaction.
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?)",
            [id],
            |row| row.get::<_, bool>(0),
        )? {
            return Ok(());
        }
        tx.execute(
            "INSERT INTO periodic_refresh(target,checked,revision,manifest,unchanged_count)
             VALUES(?,?,?,?,1) ON CONFLICT(target) DO UPDATE SET
             checked=excluded.checked, revision=excluded.revision, manifest=excluded.manifest,
             unchanged_count=periodic_refresh.unchanged_count+1",
            params![target, now() as i64, revision, manifest],
        )?;
        Self::remove_task(&tx, id)?;
        tx.commit()?;
        test_fault(&self.home, "terminal_committed")
    }

    pub(crate) fn expired_objects(
        catalog: &Connection,
        at: u64,
        project: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, String, String, i64)>> {
        let mut q = catalog.prepare(
            "SELECT kind,id,project,retained_bytes FROM objects WHERE expires IS NOT NULL AND expires<=?
             AND (?2 IS NULL OR project=?2) ORDER BY expires,kind,project,id LIMIT ?3",
        )?;
        Ok(
            q.query_map(params![at as i64, project, limit as i64], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<rusqlite::Result<_>>()?,
        )
    }

    pub(crate) fn expire_objects(
        catalog: &mut Connection,
        rows: &[(String, String, String, i64)],
    ) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for (kind, id, project, bytes) in rows {
            if kind == "page" {
                // Keep the file charged until physical deletion succeeds.
                Self::queue_page_cleanup(&tx, id, *bytes)?;
            } else if kind == "verification" {
                Retained::Page.charge(&tx, *bytes, 0)?;
            } else {
                Retained::Report.charge(&tx, *bytes, 0)?;
            }
            tx.execute(
                "DELETE FROM objects WHERE kind=? AND id=? AND project=?",
                params![kind, id, project],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn queue_page_cleanup(catalog: &Connection, id: &str, bytes: i64) -> Result<()> {
        catalog.execute(
            "INSERT OR IGNORE INTO cleanup_pending(kind,id,created,retained_bytes)
                         VALUES('page',?,?,?)",
            params![id, now() as i64, bytes],
        )?;
        Ok(())
    }

    pub fn maintain_retention(&self) -> Result<()> {
        let clock = Clock::start();
        let at = now();
        let tasks = self.prune_tasks(at, RETENTION_BATCH)?;
        let objects = diagnostics::measure("retention_objects", || {
            let _objects = self.objects.write().unwrap();
            let mut catalog = self.catalog()?;
            let rows = Self::expired_objects(&catalog, at, None, RETENTION_BATCH - tasks)?;
            Self::expire_objects(&mut catalog, &rows)?;
            Ok::<_, anyhow::Error>(rows.len())
        })?;
        let catalog = self.catalog()?;
        let mut q = catalog.prepare("SELECT kind,bytes FROM retention_usage")?;
        let usage = q
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
        diagnostics::current().event(
            "retention",
            None,
            clock,
            serde_json::json!({
                "pruned_tasks": tasks, "expired_objects": objects, "bytes": usage,
            }),
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::{Output, TaskInput, TaskResult};

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        (dir, store)
    }

    fn usage(store: &Store, kind: &str) -> i64 {
        store
            .catalog()
            .unwrap()
            .query_row(
                "SELECT bytes FROM retention_usage WHERE kind=?",
                [kind],
                |row| row.get(0),
            )
            .unwrap()
    }

    #[test]
    fn retention_preserves_admitted_replay_and_then_releases_receipt() {
        let (_root, store) = store();
        store.register_task("task", &TaskInput::default()).unwrap();
        store.event("task", &"progress").unwrap();
        store
            .finish("task", &TaskResult::success(Output::default()), &"terminal")
            .unwrap();
        let saved = usage(&store, "task");
        assert!(saved > 0);
        let lease = store.pin_replay("task").unwrap();
        assert!(lease.was_terminal);
        assert_eq!(lease.last_seq, 2);
        assert_eq!(
            store
                .prune_tasks(now() + REPLAY_TTL, RETENTION_BATCH)
                .unwrap(),
            0
        );
        assert_eq!(store.events::<String>("task", 0).unwrap().len(), 2);
        drop(lease);
        assert_eq!(
            store
                .prune_tasks(now() + REPLAY_TTL, RETENTION_BATCH)
                .unwrap(),
            1
        );
        assert_eq!(store.task("task").unwrap().state, "expired");
        assert!(usage(&store, "task") < saved);
        assert!(store.pin_replay("task").is_err());
        assert_eq!(
            store
                .prune_tasks(now() + RECEIPT_TTL, RETENTION_BATCH)
                .unwrap(),
            1
        );
        assert!(store.task("task").is_err());
        assert!(store.committed("task").unwrap().is_none());
        assert_eq!(usage(&store, "task"), 0);
    }

    #[test]
    fn repeated_terminal_acknowledgements_charge_and_coalesce_once() -> Result<()> {
        let (_root, store) = store();
        store.register_task("manual", &TaskInput::default())?;
        let result = TaskResult::success(Output::default());
        store.finish("manual", &result, &"terminal")?;
        let bytes = usage(&store, "task");
        store.finish("manual", &result, &"terminal")?;
        assert_eq!(store.events::<String>("manual", 0)?.len(), 1);
        assert_eq!(usage(&store, "task"), bytes);
        store.register_task(
            "periodic",
            &TaskInput {
                request_id: "next".into(),
                ..Default::default()
            },
        )?;
        for _ in 0..2 {
            store.finish_periodic_unchanged("periodic", "worktree", "revision", "manifest")?;
        }
        assert_eq!(
            store.catalog()?.query_row(
                "SELECT unchanged_count FROM periodic_refresh",
                [],
                |row| row.get::<_, i64>(0)
            )?,
            1
        );
        assert_eq!(usage(&store, "task"), bytes);
        Ok(())
    }

    #[test]
    fn retained_reports_have_a_byte_limit_and_expire_without_a_new_graph() {
        let (_root, store) = store();
        let old = serde_json::json!({"created":0});
        store.put_object("report", "old", "project", &old).unwrap();
        assert!(
            store
                .object::<serde_json::Value>("report", "old", "project")
                .is_err()
        );
        assert!(usage(&store, "report") > 0);
        store.maintain_retention().unwrap();
        assert_eq!(usage(&store, "report"), 0);
        let c = store.catalog().unwrap();
        c.execute(
            "UPDATE retention_usage SET bytes=268435456 WHERE kind='report'",
            [],
        )
        .unwrap();
        assert!(
            store
                .put_object(
                    "report",
                    "new",
                    "project",
                    &serde_json::json!({"created":now()})
                )
                .is_err()
        );
    }

    #[test]
    fn reserved_bytes_allow_a_terminal_when_full_replay_will_not_fit() {
        let (_root, store) = store();
        store.register_task("task", &TaskInput::default()).unwrap();
        store.event("task", &"progress").unwrap();
        store
            .catalog()
            .unwrap()
            .execute(
                "UPDATE retention_usage SET bytes=536870912 WHERE kind='task'",
                [],
            )
            .unwrap();
        let result = TaskResult::success(Output::default());
        let error = store
            .finish_with_events(
                "task",
                &result,
                &["x".repeat(TASK_RESERVE * 2)],
                &"terminal".to_owned(),
            )
            .unwrap_err();
        assert_eq!(diagnostics::error_code(&error), "TASK_REPLAY_BUDGET");
        assert_eq!(store.events::<String>("task", 0).unwrap().len(), 1);
        store.finish("task", &result, &"compact").unwrap();
        assert_eq!(store.events::<String>("task", 0).unwrap().len(), 2);
    }
}
