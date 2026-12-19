//! Reconcile catalog claims with the live graph before reopening a project.
use super::{Clock, Store, diagnostics, graph_store};
use crate::live::{Head, read_commit};
use anyhow::{Result, ensure};
use codeana_model::{DomainError, ErrorCode, GraphFault, IndexCommit, IndexSource, Revision};
use rusqlite::Connection;
use std::sync::Arc;

struct PublishedHead {
    target: String,
    stale: String,
    confirmed: String,
    owner: String,
    intent: String,
    proposed: String,
}

impl Store {
    pub fn graph_issues(&self) -> Vec<GraphFault> {
        self.coord
            .lock()
            .unwrap()
            .faults
            .values()
            .cloned()
            .collect()
    }

    pub(super) fn quarantine(&self, target: &str, error: &anyhow::Error) {
        let reason = if let Some(sql) = error
            .downcast_ref::<rusqlite::Error>()
            .and_then(|e| e.sqlite_error())
        {
            format!("SQLITE_{}", sql.extended_code)
        } else if let Some(domain) = error.downcast_ref::<DomainError>() {
            domain.code.as_str().to_owned()
        } else {
            diagnostics::error_code(error).to_owned()
        };
        let state = match self.graph_path(target).try_exists() {
            Ok(false) => "missing",
            _ if matches!(
                reason.as_str(),
                "SQLITE_26" | "SQLITE_11" | "GRAPH_IDENTITY_MISMATCH"
            ) || error.is::<serde_json::Error>() =>
            {
                "corrupt"
            }
            _ => "unavailable",
        };
        let issue = GraphFault {
            target: target.into(),
            state: state.into(),
            reason,
        };
        diagnostics::current().event(
            "graph_recovery_failed",
            Some("recovery"),
            Clock::start(),
            serde_json::json!(issue),
        );
        let _roots = self.blob_gate.read().unwrap();
        let mut guard = self.coord.lock().unwrap();
        guard.heads.remove(target);
        guard.faults.insert(target.into(), issue);
    }

    // A missing file is empty only before the first durable intent.
    fn probe_head(&self, record: &PublishedHead) -> Result<Option<Head>> {
        let PublishedHead {
            target,
            stale,
            confirmed,
            owner,
            intent,
            proposed,
        } = record;
        let empty = confirmed.is_empty() && intent.is_empty();
        let mismatch = || {
            DomainError::new(
                ErrorCode::GraphIdentityMismatch,
                "catalog and live graph disagree",
            )
        };
        if !self.graph_path(target).try_exists()? {
            ensure!(
                empty,
                DomainError::new(ErrorCode::GraphUnavailable, "missing facts.db")
            );
            return Ok(None);
        }
        let db = self.open_live_for_recovery(target)?;
        let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version == 0 && confirmed.is_empty() {
            let objects: i64 =
                db.query_row("SELECT count(*) FROM sqlite_schema", [], |r| r.get(0))?;
            ensure!(objects == 0, mismatch());
            return Ok(None);
        }
        ensure!(
            version == graph_store::SCHEMA_VERSION,
            DomainError::new(
                ErrorCode::GraphSchemaRebuildRequired,
                "rebuild in a new app home"
            )
        );
        let (id, body, source): (String, String, String) =
            db.query_row("SELECT revision,body,source FROM live_index", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?;
        let revision: Revision = serde_json::from_str(&body)?;
        let source: IndexSource = serde_json::from_str(&source)?;
        ensure!(revision.target == *target && revision.id == id, mismatch());
        let task = if !intent.is_empty() && id == *proposed {
            intent
        } else {
            ensure!(id == *confirmed, mismatch());
            if !intent.is_empty() {
                ensure!(read_commit(&db, intent)?.is_none(), mismatch());
            }
            owner
        };
        ensure!(
            read_commit(&db, task)? == Some(IndexCommit::from(&revision)),
            mismatch()
        );
        Ok(Some(Head {
            stale_writer: Arc::default(),
            stale: id == *stale,
            revision: id,
            checkout: revision.checkout,
            verified_commit: source.verified_commit,
        }))
    }

    pub(super) fn recover_heads(&self, catalog: &Connection, retry: bool) -> Result<()> {
        let mut query = catalog.prepare("SELECT target,stale_revision,confirmed,confirmed_task,intent,intent_revision FROM project_indexes")?;
        let rows = query
            .query_map([], |row| {
                Ok(PublishedHead {
                    target: row.get(0)?,
                    stale: row.get(1)?,
                    confirmed: row.get(2)?,
                    owner: row.get(3)?,
                    intent: row.get(4)?,
                    proposed: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for record in rows {
            let target = &record.target;
            if retry && !self.coord.lock().unwrap().faults.contains_key(target) {
                continue;
            }
            let head = match self.probe_head(&record) {
                Ok(head) => head,
                Err(error) => {
                    self.quarantine(target, &error);
                    continue;
                }
            };
            if !record.intent.is_empty() {
                Self::resolve_intent(
                    catalog,
                    target,
                    head.as_ref().is_some_and(|h| h.revision == record.proposed),
                )?;
            }
            let mut state = self.coord.lock().unwrap();
            if let Some(head) = head {
                state.heads.insert(target.clone(), head);
            }
            state.faults.remove(target);
        }
        Ok(())
    }
}
