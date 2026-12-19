//! Reference checks and durable deletion queues for catalog-owned files.
use super::{Clock, Coordination, Store, diagnostics, sync_dir};
use crate::retention::{RETENTION_BATCH, Retained};
use anyhow::{Result, ensure};
use codeana_model::{DomainError, ErrorCode, GcResult, GraphFault, RecoveryResult, now};
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};

impl Store {
    pub fn gc(&self, execute: bool) -> Result<GcResult<GraphFault>> {
        self.gc_project(execute, None)
    }

    pub fn gc_project(&self, execute: bool, project: Option<&str>) -> Result<GcResult<GraphFault>> {
        let clock = Clock::start();
        let trace = diagnostics::current();
        let result = {
            let _sweep = self.reaper.lock().unwrap();
            self.collect_garbage(execute, project, false)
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
                    "blob_gc_skipped": result.blob_gc_skipped, "graph_issues": result.graph_issues,
                }),
                Err(error) => serde_json::json!({
                    "execute": execute, "outcome": "failed",
                    "code": diagnostics::safe_id(diagnostics::error_code(error)),
                }),
            },
        );
        result
    }

    fn collect_garbage(
        &self,
        execute: bool,
        project: Option<&str>,
        background: bool,
    ) -> Result<GcResult<GraphFault>> {
        let snapshot = self.coordinated("gc_coord_wait", "gc_coord_hold", |state| {
            ensure!(
                state.updating.is_empty(),
                DomainError::new(ErrorCode::IndexUpdating, "retry GC after indexing")
            );
            let heads = state
                .heads
                .iter()
                .map(|(target, h)| (target.clone(), h.revision.clone()))
                .collect::<BTreeMap<_, _>>();
            let pins = heads
                .values()
                .map(|id| self.add_pin(state, id))
                .collect::<Vec<_>>();
            Ok::<_, anyhow::Error>((
                heads,
                pins,
                Self::pinned_blob_roots(state),
                state.faults.is_empty(),
            ))
        })?;
        let (heads, pins, mut roots, healthy) = snapshot;
        let mut protected = BTreeSet::new();
        let mut retained_graph_bytes = 0;
        // Read pins prevent replacement while manifests are expanded outside the lock.
        if healthy || !background {
            for (target, id) in &heads {
                let revision = match self.revision_metered(target, id, None) {
                    Ok(rev) => rev,
                    Err(error) => {
                        self.quarantine(target, &error);
                        continue;
                    }
                };
                roots.extend(
                    revision
                        .archive
                        .files(&revision.manifest)
                        .map(|file| file.hash.clone()),
                );
                if !background && project.is_none_or(|p| p == revision.project) {
                    retained_graph_bytes += self.graph_path(target).metadata()?.len();
                    protected.insert(id.clone());
                }
            }
        }
        drop(pins);
        let mut blobs = if healthy && self.graph_issues().is_empty() {
            self.orphan_blobs(
                &roots,
                if background {
                    RETENTION_BATCH
                } else {
                    usize::MAX
                },
            )?
        } else {
            Vec::new()
        };
        let roots_guard = execute.then(|| self.blob_gate.write().unwrap());
        let graph_issues = self.coordinated("gc_coord_wait", "gc_coord_hold", |state| {
            if state.faults.is_empty() {
                ensure!(
                    state.updating.is_empty()
                        && state.heads.len() == heads.len()
                        && state
                            .heads
                            .iter()
                            .all(|(t, h)| heads.get(t) == Some(&h.revision)),
                    DomainError::new(ErrorCode::IndexUpdating, "head changed during GC")
                );
                blobs.retain(|hash| {
                    !state.staged_blobs.contains_key(hash) && !state.active_blobs.contains_key(hash)
                });
            } else {
                blobs.clear();
            }
            Ok::<Vec<_>, anyhow::Error>(state.faults.values().cloned().collect())
        })?;
        if execute && graph_issues.is_empty() {
            self.remove_blobs(&blobs)?;
        }
        drop(roots_guard);
        if execute && graph_issues.is_empty() {
            for (target, id) in &heads {
                if protected.contains(id)
                    && let Some(_gate) = self.try_maintenance(target, id)
                {
                    self.evict_query_readers(Some(id));
                    self.open_live_for_recovery(target)?.execute_batch(
                        "PRAGMA synchronous=EXTRA; PRAGMA incremental_vacuum(1024);",
                    )?;
                }
            }
        }
        let mut expired_objects = BTreeSet::new();
        if !background {
            let _objects = self.objects.write().unwrap();
            let mut catalog = self.catalog()?;
            let expired = Self::expired_objects(&catalog, now(), project, i64::MAX as usize)?;
            if execute {
                Self::expire_objects(&mut catalog, &expired)?;
                self.queue_orphan_pages(&catalog)?;
            }
            expired_objects = expired
                .into_iter()
                .map(|(kind, id, _, _)| (kind, id))
                .collect();
        }
        Ok(GcResult {
            execute,
            blob_gc_skipped: !graph_issues.is_empty(),
            graph_issues,
            protected,
            blobs,
            expired_objects,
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
        let result = match self.collect_garbage(true, None, true) {
            Ok(gc) => Ok(gc.blobs.len()),
            Err(error) if diagnostics::error_code(&error) == "INDEX_UPDATING" => Ok(0),
            Err(error) => Err(error),
        };
        diagnostics::current().event("blob_sweep", None, clock, match &result {
            Ok(removed) => serde_json::json!({"removed": removed,"graph_issues": self.graph_issues()}),
            Err(error) => serde_json::json!({"code": diagnostics::safe_id(diagnostics::error_code(error))}),
        });
        result.map(|_| ())
    }

    pub fn reclaim_ready(&self) -> Result<()> {
        let _files = self.file_reaper.lock().unwrap();
        self.finish_file_cleanup()
    }

    fn finish_file_cleanup(&self) -> Result<()> {
        let _objects = self.objects.write().unwrap();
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

    pub fn recover(&self, execute: bool) -> Result<RecoveryResult<GraphFault>> {
        let mut result = {
            let _sweep = self.reaper.lock().unwrap();
            let catalog = self.catalog()?;
            if execute {
                self.recover_heads(&catalog, true)?;
            }
            let mut orphan = Vec::new();
            let mut q = catalog.prepare("SELECT id FROM cleanup_pending ORDER BY id")?;
            let pending = q
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let abandoned = {
                // Registration is atomic with tempfile creation. Names are unique to each
                // candidate and one reaper owns this list until removal completes.
                let active = self.candidates.lock().unwrap();
                let mut abandoned = Vec::new();
                for entry in std::fs::read_dir(self.home.join("candidates"))? {
                    let entry = entry?;
                    let id = entry.file_name().to_string_lossy().into_owned();
                    if !(id.starts_with("rev_") || id.starts_with("page-spool-"))
                        || active.contains(&id)
                        || ["-journal", "-wal", "-shm"].iter().any(|suffix| {
                            id.strip_suffix(suffix)
                                .is_some_and(|name| active.contains(name))
                        })
                    {
                        continue;
                    }
                    orphan.push(format!("candidates/{id}"));
                    abandoned.push(entry);
                }
                abandoned
            };
            if execute {
                for entry in abandoned {
                    if entry.file_type()?.is_dir() {
                        std::fs::remove_dir_all(entry.path())?;
                    } else {
                        std::fs::remove_file(entry.path())?;
                    }
                }
            }
            if execute {
                let _objects = self.objects.write().unwrap();
                self.queue_orphan_pages(&catalog)?;
            }
            RecoveryResult {
                graph_issues: self.graph_issues(),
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
