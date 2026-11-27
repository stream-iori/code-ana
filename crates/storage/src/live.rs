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

    pub(super) fn recover_heads(&self, catalog: &Connection) -> Result<()> {
        let mut query = catalog.prepare("SELECT target,stale_revision FROM project_indexes")?;
        let mut state = self.coord.lock().unwrap();
        for row in query.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })? {
            let (target, stale) = row?;
            let path = self.graph_path(&target);
            if !path.try_exists()? {
                continue;
            }
            // Opening read/write lets SQLite replay a hot journal before serving reads or GC.
            let db = self.open_live_for_recovery(&target)?;
            let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
            if version == 0 {
                continue;
            }
            ensure!(
                version == graph_store::SCHEMA_VERSION,
                DomainError::new(
                    ErrorCode::GraphSchemaRebuildRequired,
                    "rebuild in a new app home"
                )
            );
            if let Some((body, source)) = db
                .query_row("SELECT body,source FROM live_index", [], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .optional()?
            {
                let revision: Revision = serde_json::from_str(&body)?;
                let source: IndexSource = serde_json::from_str(&source)?;
                ensure!(
                    revision.target == target,
                    DomainError::new(ErrorCode::GraphIdentityMismatch, "")
                );
                state.heads.insert(
                    target,
                    Head {
                        stale: revision.id == stale,
                        revision: revision.id,
                        checkout: revision.checkout,
                        verified_commit: source.verified_commit,
                    },
                );
            }
        }
        Ok(())
    }

    pub(super) fn check_read(state: &Coordination, target: &str) -> Result<()> {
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
                "use the active checkout or run index --activate"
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
