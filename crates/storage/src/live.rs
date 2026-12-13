//! The active graph, its read gate, and the durable index commit receipt.
use super::*;

pub(super) struct Head {
    pub revision: String,
    pub checkout: String,
    pub verified_commit: Option<String>,
    pub stale: bool,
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

    pub fn graph_issues(&self) -> Vec<GraphIssue> {
        self.coord
            .lock()
            .unwrap()
            .faults
            .values()
            .cloned()
            .collect()
    }

    pub(super) fn check_health(state: &Coordination, target: &str) -> Result<()> {
        if let Some(issue) = state.faults.get(target) {
            return Err(DomainError::new(
                ErrorCode::GraphUnavailable,
                format!(
                    "{} {} {}. {}",
                    target, issue.state, issue.reason, issue.action
                ),
            )
            .into());
        }
        Ok(())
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
        let issue = GraphIssue {
            target: target.into(), state: state.into(), reason,
            action: "Restore the matching facts.db and journal, then run storage recover --apply while idle or restart. Otherwise rebuild in a new home.".into(),
        };
        diagnostics::current().event(
            "graph_recovery_failed",
            Some("recovery"),
            Clock::start(),
            serde_json::json!(issue),
        );
        let mut guard = self.coord.lock().unwrap();
        guard.heads.remove(target);
        guard.faults.insert(target.into(), issue);
    }

    // A missing file is empty only before the first durable intent.
    #[allow(clippy::too_many_arguments)]
    fn probe_head(
        &self,
        target: &str,
        stale: &str,
        confirmed: &str,
        owner: &str,
        intent: &str,
        proposed: &str,
    ) -> Result<Option<Head>> {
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
        ensure!(revision.target == target && revision.id == id, mismatch());
        let task = if !intent.is_empty() && id == proposed {
            intent
        } else {
            ensure!(id == confirmed, mismatch());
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
            stale: id == stale,
            revision: id,
            checkout: revision.checkout,
            verified_commit: source.verified_commit,
        }))
    }

    pub(super) fn recover_heads(&self, catalog: &Connection, retry: bool) -> Result<()> {
        let mut query = catalog.prepare("SELECT target,stale_revision,confirmed,confirmed_task,intent,intent_revision FROM project_indexes")?;
        let rows = query
            .query_map([], |row| {
                Ok([
                    row.get::<_, String>(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ])
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for [target, stale, confirmed, owner, intent, proposed] in rows {
            if retry && !self.coord.lock().unwrap().faults.contains_key(&target) {
                continue;
            }
            let head =
                match self.probe_head(&target, &stale, &confirmed, &owner, &intent, &proposed) {
                    Ok(head) => head,
                    Err(error) => {
                        self.quarantine(&target, &error);
                        continue;
                    }
                };
            if !intent.is_empty() {
                Self::resolve_intent(
                    catalog,
                    &target,
                    head.as_ref().is_some_and(|h| h.revision == proposed),
                )?;
            }
            let mut state = self.coord.lock().unwrap();
            if let Some(head) = head {
                state.heads.insert(target.clone(), head);
            }
            state.faults.remove(&target);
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

    pub(super) fn pause_graph<'a>(
        &'a self,
        target: &'a str,
        expected: &str,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<UpdateGuard<'a>> {
        check()?;
        {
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
