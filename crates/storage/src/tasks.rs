//! Tasks persistence over the shared catalog coordination.
use super::{Clock, Store, diagnostics, json, test_fault};
use crate::retention::{RECEIPT_TTL, REPLAY_TTL, Retained, TASK_RESERVE, TERMINAL_RESERVE};
use anyhow::{Context, Result, ensure};
use codeana_model::{
    DomainError, ErrorCode, IndexCommit, Operation, RecoveryScope, TaskInput, TaskResult, digest,
    now,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde::de::DeserializeOwned;

/// One catalog snapshot, including the last event visible with this result.
#[derive(Debug)]
pub struct StoredTask {
    pub operation: Operation,
    pub state: String,
    pub result: Option<TaskResult>,
    pub last_seq: u64,
}

fn request_hash(request: &TaskInput) -> String {
    let mut normalized = request.clone();
    normalized.request_id.clear();
    normalized.delivery.normalize_identity();
    digest(&normalized)
}

fn check_request_hash(request: &TaskInput, hash: &str) -> Result<()> {
    ensure!(
        hash == request_hash(request),
        DomainError::new(ErrorCode::RequestIdConflict, "")
    );
    Ok(())
}

fn observed_state(state: String, finished: Option<i64>) -> Result<String> {
    if let Some(finished) = finished {
        let age = now().saturating_sub(finished as u64);
        ensure!(
            age < RECEIPT_TTL,
            DomainError::new(ErrorCode::TaskNotFound, "")
        );
        if age >= REPLAY_TTL {
            return Ok("expired".into());
        }
    }
    Ok(state)
}

impl Store {
    pub fn find_task(&self, request: &TaskInput) -> Result<Option<String>> {
        let found: Option<(String, String)> = self.catalog()?.query_row(
            "SELECT id,request_hash FROM tasks WHERE request_id=? AND (finished IS NULL OR finished>?)",
            params![request.request_id.as_str(), now().saturating_sub(RECEIPT_TTL) as i64],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        found
            .map(|(id, hash)| {
                check_request_hash(request, &hash)?;
                Ok(id)
            })
            .transpose()
    }

    pub fn register_task(&self, id: &str, request: &TaskInput) -> Result<(String, bool)> {
        let operation = request.command.operation.as_str();
        let hash = request_hash(request);
        let readers = self.replay_readers.lock().unwrap();
        let mut catalog = self.catalog()?;
        let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let existing: Option<(String, String, Option<i64>)> = tx
            .query_row(
                "SELECT id,request_hash,finished FROM tasks WHERE request_id=?",
                [request.request_id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((existing, previous_hash, finished)) = existing {
            if finished.is_none_or(|value| now().saturating_sub(value as u64) < RECEIPT_TTL) {
                check_request_hash(request, &previous_hash)?;
                return Ok((existing, false));
            }
            ensure!(
                !readers.contains_key(&existing),
                DomainError::new(
                    ErrorCode::TaskRetentionBudget,
                    "expired replay is still open"
                )
            );
            Self::remove_task(&tx, &existing)?;
        }
        // Account for the retained identity and a small receipt/commit slot at admission.
        let bytes = (operation.len()
            + request.project.len()
            + id.len()
            + hash.len()
            + request.request_id.as_str().len()
            + TASK_RESERVE
            + 256) as i64;
        Retained::Task.charge(&tx, 0, bytes)?;
        tx.execute(
            "INSERT INTO tasks(id,request_id,request_hash,operation,project_path,state,created,retained_bytes,reserved)
             VALUES(?,?,?,?,?,'queued',?,?,?)",
            params![id, request.request_id.as_str(), hash, operation, request.project, now() as i64, bytes, TASK_RESERVE as i64],
        )?;
        tx.commit()?;
        Ok((id.into(), true))
    }

    pub(crate) fn replay_position(&self, id: &str) -> Result<(bool, u64)> {
        let (state, finished, seq) = self
            .catalog()?
            .query_row(
                "SELECT state,finished,
                 (SELECT coalesce(max(seq),0) FROM events WHERE task=t.id)
                 FROM tasks t WHERE t.id=?",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, i64>(2)?)),
            )
            .optional()?
            .context(DomainError::new(ErrorCode::TaskNotFound, ""))?;
        let state = observed_state(state, finished)?;
        ensure!(
            state != "expired",
            DomainError::new(ErrorCode::TaskEventsExpired, "")
        );
        Ok((state == "terminal", seq as u64))
    }

    pub fn task(&self, id: &str) -> Result<StoredTask> {
        let catalog = self.catalog()?;
        // A single statement sees either side of the terminal and expiration commits.
        let (state, result, finished, seq, operation) =
            catalog.query_row(
                "SELECT t.state,t.result,t.finished,
                 (SELECT COALESCE(MAX(seq),0) FROM events WHERE task=t.id), t.operation FROM tasks t WHERE t.id=?",
                [id],
                |row| Ok((row.get(0)?, row.get::<_, Option<String>>(1)?, row.get(2)?, row.get::<_, i64>(3)?, row.get::<_, String>(4)?)),
            ).optional()?.context(DomainError::new(ErrorCode::TaskNotFound, ""))?;
        let state = observed_state(state, finished)?;
        let seq = if state == "expired" { 0 } else { seq as u64 };
        Ok(StoredTask {
            operation: operation.parse()?,
            state,
            result: result.map(|body| serde_json::from_str(&body)).transpose()?,
            last_seq: seq,
        })
    }

    pub fn running<T: Serialize>(&self, id: &str, event: &T) -> Result<()> {
        let body = json(event)?;
        let mut catalog = self.catalog()?;
        let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE tasks SET state='running' WHERE id=? AND state='queued'",
            [id],
        )?;
        let _ = Self::append_events(&tx, id, &[body])?;
        tx.commit()?;
        Ok(())
    }

    pub fn event<T: Serialize>(&self, id: &str, event: &T) -> Result<u64> {
        self.event_batch(id, std::iter::once(event))?
            .context(DomainError::new(ErrorCode::EmptyEventBatch, ""))
    }

    /// Persist a contiguous batch. Serialization errors have no catalog side effects.
    pub fn event_batch<T: Serialize>(
        &self,
        id: &str,
        events: impl IntoIterator<Item = T>,
    ) -> Result<Option<u64>> {
        let bodies = events
            .into_iter()
            .map(|event| json(&event))
            .collect::<Result<Vec<_>>>()?;
        if bodies.is_empty() {
            return Ok(None);
        }
        let mut catalog = self.catalog()?;
        let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let last = Self::append_events(&tx, id, &bodies)?;
        tx.commit()?;
        Ok(Some(last))
    }

    fn task_reservation(catalog: &Connection, id: &str) -> Result<i64> {
        catalog
            .query_row(
                "SELECT reserved FROM tasks WHERE id=? AND finished IS NULL",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .context(DomainError::new(
                ErrorCode::InvalidTaskState,
                "task is no longer active",
            ))
    }

    fn append_events(catalog: &Connection, id: &str, bodies: &[String]) -> Result<u64> {
        let reserve = Self::task_reservation(catalog, id)?;
        let bytes = bodies.iter().map(|body| body.len() as i64).sum();
        let release = (reserve - TERMINAL_RESERVE as i64).max(0).min(bytes);
        Retained::Task.charge(catalog, release, bytes)?;
        catalog.execute(
            "UPDATE tasks SET reserved=reserved-?1,retained_bytes=retained_bytes-?1+?2 WHERE id=?3",
            params![release, bytes, id],
        )?;
        Self::insert_events(catalog, id, bodies)
    }

    fn insert_events(catalog: &Connection, id: &str, bodies: &[String]) -> Result<u64> {
        let mut last: i64 = catalog.query_row(
            "SELECT COALESCE(MAX(seq),0) FROM events WHERE task=?",
            [id],
            |row| row.get(0),
        )?;
        let mut insert = catalog.prepare("INSERT INTO events VALUES(?,?,?)")?;
        for body in bodies {
            last = last
                .checked_add(1)
                .context(DomainError::new(ErrorCode::EventSequenceOverflow, ""))?;
            insert.execute(params![id, last, body])?;
        }
        Ok(last as u64)
    }

    pub fn events<T: DeserializeOwned>(&self, id: &str, after: u64) -> Result<Vec<(u64, T)>> {
        let catalog = self.catalog()?;
        let mut q = catalog
            .prepare("SELECT seq,body FROM events WHERE task=? AND seq>? ORDER BY seq LIMIT 64")?;
        let rows = q.query_map(params![id, i64::try_from(after)?], |row| {
            Ok((row.get::<_, i64>(0)? as u64, row.get::<_, String>(1)?))
        })?;
        rows.map(|row| {
            let (seq, body) = row?;
            Ok((seq, serde_json::from_str(&body)?))
        })
        .collect()
    }

    pub fn finish<T: Serialize>(&self, id: &str, result: &TaskResult, event: &T) -> Result<()> {
        self.finish_with_events(id, result, &[], event)
    }

    pub fn finish_with_events<T: Serialize>(
        &self,
        id: &str,
        result: &TaskResult,
        records: &[T],
        event: &T,
    ) -> Result<()> {
        let body = json(result)?;
        let events = records
            .iter()
            .chain(std::iter::once(event))
            .map(json)
            .collect::<Result<Vec<_>>>()?;
        let bytes = body.len() as i64 + events.iter().map(|event| event.len() as i64).sum::<i64>();
        let mut catalog = self.catalog()?;
        let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // A previous COMMIT may have succeeded even when its acknowledgement failed.
        if tx
            .query_row(
                "SELECT finished IS NOT NULL FROM tasks WHERE id=?",
                [id],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            == Some(true)
        {
            return Ok(());
        }
        let reserve = Self::task_reservation(&tx, id)?;
        Retained::Task
            .charge(&tx, reserve, bytes)
            .map_err(|error| {
                if diagnostics::error_code(&error) == ErrorCode::TaskRetentionBudget.as_str() {
                    DomainError::new(ErrorCode::TaskReplayBudget, "").into()
                } else {
                    error
                }
            })?;
        Self::insert_events(&tx, id, &events)?;
        tx.execute(
            "UPDATE tasks SET state='terminal',result=?1,finished=?2,retained_bytes=retained_bytes-reserved+?3,
             reserved=0 WHERE id=?4",
            params![body, now() as i64, bytes, id],
        )?;
        tx.commit()?;
        test_fault(&self.home, "terminal_committed")
    }

    pub fn committed(&self, task: &str) -> Result<Option<IndexCommit>> {
        let target: Option<String> = self
            .catalog()?
            .query_row("SELECT index_target FROM tasks WHERE id=?", [task], |row| {
                row.get::<_, Option<String>>(0)
            })
            .optional()?
            .flatten();
        let Some(target) = target else {
            return Ok(None);
        };
        {
            let state = self.coord.lock().unwrap();
            Self::check_read(&state, &target)?;
            if !state.heads.contains_key(&target) {
                return Ok(None);
            }
        }
        let result = self.open_live(&target).and_then(|db| {
            let receipt = crate::live::read_commit(&db, task)?;
            if receipt.is_none() {
                let confirmed: bool = self.catalog()?.query_row(
                    "SELECT confirmed_task=? FROM project_indexes WHERE target=?",
                    params![task, target],
                    |row| row.get(0),
                )?;
                ensure!(
                    !confirmed,
                    DomainError::new(
                        ErrorCode::GraphIdentityMismatch,
                        "missing confirmed receipt"
                    )
                );
            }
            Ok(receipt)
        });
        if let Err(error) = &result {
            self.quarantine(&target, error);
        }
        result
    }

    pub fn mark_pending(&self, task: &str) -> Result<()> {
        self.catalog()?.execute(
            "UPDATE tasks SET state='recovery_pending' WHERE id=? AND finished IS NULL",
            [task],
        )?;
        Ok(())
    }

    pub fn unfinished(&self, scope: RecoveryScope) -> Result<Vec<(String, Option<IndexCommit>)>> {
        let catalog = self.catalog()?;
        let mut query = catalog.prepare(
            "SELECT id FROM tasks WHERE finished IS NULL AND (?=0 OR state='recovery_pending')",
        )?;
        let ids = query
            .query_map([scope == RecoveryScope::PendingOnly], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut ready = Vec::new();
        for id in ids {
            match self.committed(&id) {
                Ok(verdict) => ready.push((id, verdict)),
                Err(error) => {
                    diagnostics::current().task(&id).event("publication_pending",Some("recovery"),Clock::start(),
                        serde_json::json!({"code":diagnostics::safe_id(diagnostics::error_code(&error))}));
                    self.mark_pending(&id)?;
                }
            }
        }
        Ok(ready)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::OperationArgs;

    #[test]
    fn stability_manual_recovery_only_selects_pending() -> Result<()> {
        let home = tempfile::tempdir()?;
        let store = Store::open(home.path())?;
        for id in ["active", "uncertain"] {
            store.register_task(
                id,
                &TaskInput {
                    request_id: id.into(),
                    command: OperationArgs {
                        operation: Operation::Index,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )?;
        }
        store.mark_pending("uncertain")?;
        store.mark_pending("uncertain")?;
        assert_eq!(store.task("uncertain")?.state, "recovery_pending");
        assert!(store.task("uncertain")?.result.is_none());
        assert_eq!(
            store.unfinished(RecoveryScope::PendingOnly)?,
            vec![("uncertain".into(), None)]
        );
        assert_eq!(store.unfinished(RecoveryScope::AllUnfinished)?.len(), 2);
        Ok(())
    }

    #[test]
    fn registered_command_and_idempotency_survive_catalog_reopen() -> Result<()> {
        let home = tempfile::tempdir()?;
        let mut input = TaskInput {
            request_id: "same-request".into(),
            command: OperationArgs {
                operation: Operation::Calls,
                selector: "main".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        Store::open(home.path())?.register_task("original", &input)?;
        let reopened = Store::open(home.path())?;
        assert_eq!(reopened.task("original")?.operation, Operation::Calls);
        assert_eq!(reopened.find_task(&input)?.as_deref(), Some("original"));
        input.command.selector = "other".into();
        let error = reopened.find_task(&input).unwrap_err();
        assert_eq!(
            error.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::RequestIdConflict
        );
        Ok(())
    }
}
