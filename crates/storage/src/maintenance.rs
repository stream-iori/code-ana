//! Reference checks and durable deletion queues for catalog-owned files.
use super::*;
use crate::retention::{RETENTION_BATCH, Retained};

impl Store {
    pub fn gc(&self, execute: bool) -> Result<GcResult> {
        self.gc_project(execute, None)
    }

    pub fn gc_project(&self, execute: bool, project: Option<&str>) -> Result<GcResult> {
        let clock = Clock::start();
        let trace = diagnostics::current();
        let result = {
            let _sweep = self.reaper.lock().unwrap();
            self.coordinated("gc_coord_wait", "gc_coord_hold", |guard| {
                self.gc_locked(guard, execute, project)
            })
        };
        let result = if execute {
            // General blob failures cannot prevent processing durable file removals.
            let tasks = self.prune_tasks(now(), RETENTION_BATCH);
            let cleanup = self.reclaim_ready();
            result.and_then(|value| {
                tasks?;
                cleanup?;
                if project.is_none() {
                    self.sweep_index_checkpoints(true)?;
                }
                Ok(value)
            })
        } else {
            result
        };
        trace.event(
            "gc",
            None,
            clock,
            match &result {
                Ok(result) => serde_json::json!({
                    "execute": execute, "outcome": "ok", "active_graphs": result.protected.len(),
                    "blobs": result.blobs.len(), "expired": result.expired_objects.len(),
                    "retained_graph_bytes": result.retained_graph_bytes,
                }),
                Err(error) => serde_json::json!({
                    "execute": execute, "outcome": "failed",
                    "code": diagnostics::safe_id(diagnostics::error_code(error)),
                }),
            },
        );
        result
    }

    fn gc_locked(
        &self,
        state: &mut Coordination,
        execute: bool,
        project: Option<&str>,
    ) -> Result<GcResult> {
        // A graph transaction can hold an SQLite lock. Never wait for it while
        // holding the coordination lock that the writer uses to publish its head.
        ensure!(
            state.updating.is_empty(),
            DomainError::new(ErrorCode::IndexUpdating, "retry GC after indexing")
        );
        let mut catalog = self.catalog()?;
        let expired = Self::expired_objects(&catalog, now(), project, i64::MAX as usize)?;
        let mut roots = Self::pinned_blob_roots(state);
        let mut retained_graph_bytes = 0;
        let mut protected = BTreeSet::new();
        for (target, head) in &state.heads {
            let revision = self.revision_metered(target, &head.revision, None)?;
            roots.extend(
                revision
                    .archive
                    .files(&revision.manifest)
                    .map(|source| source.hash.clone()),
            );
            if project.is_some_and(|p| p != revision.project) {
                continue;
            }
            let path = self.graph_path(target);
            if execute && !state.readers.contains_key(&head.revision) {
                self.evict_query_readers(Some(&head.revision));
                let db = self.open_live_for_recovery(target)?;
                db.execute_batch("PRAGMA synchronous=EXTRA; PRAGMA incremental_vacuum(1024);")?;
            }
            retained_graph_bytes += path.metadata()?.len();
            protected.insert(head.revision.clone());
        }
        let blobs = self.orphan_blobs(&roots, usize::MAX)?;
        if execute {
            Self::expire_objects(&mut catalog, &expired)?;
            self.queue_orphan_pages(&catalog)?;
            self.remove_blobs(&blobs)?;
        }
        Ok(GcResult {
            execute,
            protected,
            blobs,
            expired_objects: expired
                .into_iter()
                .map(|(kind, id, _, _)| (kind, id))
                .collect(),
            retained_graph_bytes,
        })
    }

    fn pinned_blob_roots(state: &mut Coordination) -> BTreeSet<String> {
        let at = now();
        state
            .staged_blobs
            .retain(|_, staged| at.saturating_sub(*staged) < 7200);
        state
            .staged_blobs
            .keys()
            .chain(state.active_blobs.keys())
            .cloned()
            .collect()
    }

    fn orphan_blobs(&self, roots: &BTreeSet<String>, limit: usize) -> Result<Vec<String>> {
        let mut blobs = BTreeSet::new();
        for entry in std::fs::read_dir(self.home.join("blobs"))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if let Some(hash) = crate::blobs::archive_hash(&name)
                && !roots.contains(hash)
            {
                blobs.insert(hash.to_owned());
                if blobs.len() >= limit {
                    break;
                }
            }
        }
        Ok(blobs.into_iter().collect())
    }

    fn remove_blobs(&self, ids: &[String]) -> Result<()> {
        let mut failure = None;
        for id in ids {
            for path in self.blob_paths(id) {
                match std::fs::remove_file(path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        failure.get_or_insert(error);
                    }
                }
            }
        }
        failure.map_or(Ok(()), |error| Err(error.into()))
    }

    pub fn sweep_blobs(&self) -> Result<()> {
        let clock = Clock::start();
        let _sweep = self.reaper.lock().unwrap();
        let snapshot = self.coordinated("gc_coord_wait", "gc_coord_hold", |guard| {
            if !guard.updating.is_empty() {
                return Ok(None);
            }
            let mut roots = Self::pinned_blob_roots(guard);
            for (target, head) in &guard.heads {
                let revision = self.revision_metered(target, &head.revision, None)?;
                roots.extend(
                    revision
                        .archive
                        .files(&revision.manifest)
                        .map(|source| source.hash.clone()),
                );
            }
            let heads = guard
                .heads
                .iter()
                .map(|(target, head)| (target.clone(), head.revision.clone()))
                .collect::<BTreeMap<_, _>>();
            Ok::<_, anyhow::Error>(Some((heads, roots)))
        });
        let result = snapshot.and_then(|snapshot| {
            let Some((heads, roots)) = snapshot else {
                return Ok(0);
            };
            // Scanning the entire blob directory must not stall new query leases.
            let mut blobs = self.orphan_blobs(&roots, RETENTION_BATCH)?;
            if blobs.is_empty() {
                return Ok(0);
            }
            self.coordinated("gc_coord_wait", "gc_coord_hold", |guard| {
                if !guard.updating.is_empty()
                    || heads.len() != guard.heads.len()
                    || guard
                        .heads
                        .iter()
                        .any(|(target, head)| heads.get(target) != Some(&head.revision))
                {
                    return Ok(0);
                }
                blobs.retain(|hash| {
                    !guard.staged_blobs.contains_key(hash) && !guard.active_blobs.contains_key(hash)
                });
                self.remove_blobs(&blobs)?;
                Ok(blobs.len())
            })
        });
        diagnostics::current().event("blob_sweep", None, clock, match &result {
            Ok(removed) => serde_json::json!({"removed": removed}),
            Err(error) => serde_json::json!({"code": diagnostics::safe_id(diagnostics::error_code(error))}),
        });
        result.map(|_| ())
    }

    pub fn reclaim_ready(&self) -> Result<()> {
        let _files = self.file_reaper.lock().unwrap();
        self.finish_file_cleanup()
    }

    fn finish_file_cleanup(&self) -> Result<()> {
        let mut catalog = self.catalog()?;
        let mut q = catalog.prepare(
            "SELECT p.kind,p.id,p.created,p.attempts,p.retained_bytes
             FROM cleanup_pending p
             WHERE p.retry_at<=? ORDER BY p.created,p.id LIMIT ?",
        )?;
        let at = now();
        let (pending, oldest): (i64, Option<i64>) = catalog.query_row(
            "SELECT count(*),min(created) FROM cleanup_pending",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if let Some(oldest) = oldest {
            diagnostics::current().event(
                "cleanup_queue",
                None,
                Clock::start(),
                serde_json::json!({
                    "pending": pending, "oldest_seconds": at.saturating_sub(oldest as u64),
                }),
            );
        }
        let items = q
            .query_map(params![at as i64, RETENTION_BATCH as i64], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, u32>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(q);
        let mut failure = None;
        for (kind, id, created, attempts, bytes) in items {
            let clock = Clock::start();
            let result = self.remove_cleanup_file(&kind, &id);
            let trace = diagnostics::current();
            if let Err(error) = result {
                let retry = 1_u64.checked_shl(attempts).unwrap_or(u64::MAX).min(60);
                catalog.execute(
                    "UPDATE cleanup_pending SET attempts=attempts+1,retry_at=? WHERE kind=? AND id=?",
                    params![now().saturating_add(retry) as i64,kind,id],
                )?;
                trace.event("cleanup_retry", None, clock, serde_json::json!({
                    "kind": kind,"id": id,"pending_seconds": at.saturating_sub(created as u64),
                    "retry_seconds": retry,"code": diagnostics::safe_id(diagnostics::error_code(&error)),
                }));
                failure.get_or_insert(error);
                continue;
            }
            let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            Retained::Page.charge(&tx, bytes, 0)?;
            tx.execute(
                "DELETE FROM cleanup_pending WHERE kind=? AND id=?",
                params![kind, id],
            )?;
            tx.commit()?;
            trace.event(
                "cleanup_complete",
                None,
                clock,
                serde_json::json!({
                    "kind": kind,"id":id,"pending_seconds":at.saturating_sub(created as u64),
                }),
            );
        }
        failure.map_or(Ok(()), Err)
    }

    fn remove_cleanup_file(&self, kind: &str, id: &str) -> Result<()> {
        ensure!(
            kind == "page",
            DomainError::new(ErrorCode::InvalidCleanupId, kind)
        );
        let removed = std::fs::remove_file(self.page_path(id)?);
        let parent = self.home.join("pages");
        match removed {
            Ok(()) => sync_dir(&parent),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => sync_dir(&parent),
            Err(error) => Err(error.into()),
        }
    }

    /// Called during daemon startup, before admitting capture or worker tasks in this home.
    pub fn reclaim_abandoned_index_scratch(&self) -> Result<()> {
        for entry in std::fs::read_dir(&self.home)? {
            let entry = entry?;
            let name = entry.file_name();
            if [
                "codeana-capture-",
                "analysis-index-",
                "analysis-java-",
                "rust-index-",
            ]
            .iter()
            .any(|prefix| name.to_string_lossy().starts_with(prefix))
                && entry.file_type()?.is_dir()
            {
                std::fs::remove_dir_all(entry.path())?;
            }
        }
        self.sweep_index_checkpoints(true)?;
        sync_dir(&self.home)
    }

    pub fn recover(&self, execute: bool) -> Result<RecoveryResult> {
        let mut result = {
            let _sweep = self.reaper.lock().unwrap();
            let guard = self.coord.lock().unwrap();
            let catalog = self.catalog()?;
            let mut orphan = Vec::new();
            let mut q = catalog.prepare("SELECT id FROM cleanup_pending ORDER BY id")?;
            let pending = q
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for entry in std::fs::read_dir(self.home.join("candidates"))? {
                let entry = entry?;
                let id = entry.file_name().to_string_lossy().into_owned();
                if !(id.starts_with("rev_") || id.starts_with("page-spool-"))
                    || guard.staged_candidates.contains(&id)
                {
                    continue;
                }
                orphan.push(format!("candidates/{id}"));
                if execute {
                    if entry.file_type()?.is_dir() {
                        std::fs::remove_dir_all(entry.path())?;
                    } else {
                        std::fs::remove_file(entry.path())?;
                    }
                }
            }
            if execute {
                self.queue_orphan_pages(&catalog)?;
            }
            RecoveryResult {
                execute,
                orphans: orphan,
                pending,
            }
        };
        if execute {
            let _files = self.file_reaper.lock().unwrap();
            self.finish_file_cleanup()?;
        }
        result
            .orphans
            .extend(self.sweep_index_checkpoints(execute)?);
        Ok(result)
    }
}
