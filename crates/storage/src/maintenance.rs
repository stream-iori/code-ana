//! Reference checks and durable deletion queues for catalog-owned files.
use super::*;
use crate::retention::{RETENTION_BATCH, Retained};
use anyhow::bail;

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
                Ok(value)
            })
        } else {
            result
        };
        let record = match &result {
            Ok((result, evicted)) => serde_json::json!({
                "execute": execute, "outcome": "ok", "revisions": result.revisions.len(),
                "blobs": result.blobs.len(), "expired": result.expired_objects.len(),
                "retained_graph_bytes": result.retained_graph_bytes, "evicted_connections": evicted,
            }),
            Err(error) => serde_json::json!({
                "execute": execute, "outcome": "failed",
                "code": diagnostics::safe_id(diagnostics::error_code(error)),
            }),
        };
        trace.event("gc", None, clock, record);
        result.map(|(result, _)| result)
    }

    fn gc_locked(
        &self,
        guard: &mut Coordination,
        execute: bool,
        project: Option<&str>,
    ) -> Result<(GcResult, usize)> {
        let mut catalog = self.catalog()?;
        let expired = Self::expired_objects(&catalog, now(), project, i64::MAX as usize)?;
        let expired_names = expired
            .iter()
            .map(|(kind, id, project, _)| (kind, id, project))
            .collect::<BTreeSet<_>>();
        let mut protected: BTreeSet<String> = guard.readers.keys().cloned().collect();
        for sql in [
            "SELECT revision FROM heads",
            "SELECT revision FROM commits JOIN tasks ON commits.task=tasks.id WHERE tasks.finished IS NULL",
        ] {
            let mut query = catalog.prepare(sql)?;
            for row in query.query_map([], |row| row.get::<_, String>(0))? {
                protected.insert(row?);
            }
        }
        let mut snapshots = BTreeSet::new();
        let mut query = catalog.prepare("SELECT kind,id,project,revision FROM refs")?;
        for row in query.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })? {
            let (kind, id, owner, revision) = row?;
            if kind == "snapshot" {
                snapshots.insert(revision.clone());
            }
            if !expired_names.contains(&(&kind, &id, &owner)) {
                protected.insert(revision);
            }
        }
        drop(query);
        let all = Self::catalog_revisions(&catalog)?;
        for revision in &all {
            if project.is_some_and(|p| p != revision.project) {
                protected.insert(revision.id.clone());
            }
        }
        let mut retained_graph_bytes = 0;
        let mut snapshot_graph_bytes = 0;
        for revision in all
            .iter()
            .filter(|revision| project.is_none_or(|p| p == revision.project))
        {
            let bytes = std::fs::metadata(
                self.home
                    .join("revisions")
                    .join(&revision.id)
                    .join("facts.db"),
            )?
            .len();
            if protected.contains(&revision.id) {
                retained_graph_bytes += bytes;
            }
            if snapshots.contains(&revision.id) {
                snapshot_graph_bytes += bytes;
            }
        }
        let removals = all
            .iter()
            .filter(|revision| !protected.contains(&revision.id))
            .map(|revision| revision.id.clone())
            .collect::<Vec<_>>();
        let roots = Self::blob_roots(
            &catalog,
            guard,
            all.iter()
                .filter(|revision| protected.contains(&revision.id)),
        )?;
        let blobs = self.orphan_blobs(&roots, usize::MAX)?;
        let mut evicted = 0;
        if execute {
            Self::expire_objects(&mut catalog, &expired)?;
            let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            for id in &removals {
                evicted += self.evict_query_readers(Some(id));
                Self::queue_revision_cleanup(&tx, id)?;
            }
            tx.commit()?;
            self.queue_orphan_pages(&catalog)?;
            self.remove_blobs(&blobs)?;
        }
        Ok((
            GcResult {
                execute,
                protected,
                revisions: removals,
                blobs,
                expired_objects: expired
                    .into_iter()
                    .map(|(kind, id, _, _)| (kind, id))
                    .collect(),
                retained_graph_bytes,
                snapshot_graph_bytes,
            },
            evicted,
        ))
    }

    fn catalog_revisions(catalog: &Connection) -> Result<Vec<Revision>> {
        let mut q = catalog.prepare("SELECT body FROM revisions ORDER BY rowid DESC")?;
        q.query_map([], |row| row.get::<_, String>(0))?
            .map(|row| Ok(serde_json::from_str(&row?)?))
            .collect()
    }

    fn blob_roots<'a>(
        catalog: &Connection,
        guard: &mut Coordination,
        revisions: impl Iterator<Item = &'a Revision>,
    ) -> Result<BTreeSet<String>> {
        let now = now();
        // Keep captured but uncommitted bytes for up to two hours.
        guard
            .staged_blobs
            .retain(|_, at| now.saturating_sub(*at) < 7200);
        let mut roots: BTreeSet<_> = guard
            .staged_blobs
            .keys()
            .chain(guard.active_blobs.keys())
            .cloned()
            .collect();
        for revision in revisions {
            roots.extend(
                revision
                    .manifest
                    .files
                    .iter()
                    .map(|source| source.hash.clone()),
            );
        }
        #[derive(serde::Deserialize)]
        struct SnapshotRoots {
            manifest: Manifest,
        }
        let mut q = catalog.prepare("SELECT body FROM objects WHERE kind='snapshot'")?;
        for row in q.query_map([], |row| row.get::<_, String>(0))? {
            let snapshot: SnapshotRoots = serde_json::from_str(&row?)?;
            roots.extend(
                snapshot
                    .manifest
                    .files
                    .into_iter()
                    .map(|source| source.hash),
            );
        }
        Ok(roots)
    }

    fn orphan_blobs(&self, roots: &BTreeSet<String>, limit: usize) -> Result<Vec<String>> {
        let mut blobs = Vec::new();
        for entry in std::fs::read_dir(self.home.join("blobs"))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if name.len() == 64 && !roots.contains(&name) {
                blobs.push(name);
                if blobs.len() >= limit {
                    break;
                }
            }
        }
        blobs.sort();
        Ok(blobs)
    }

    fn remove_blobs(&self, ids: &[String]) -> Result<()> {
        let mut failure = None;
        for id in ids {
            match std::fs::remove_file(self.home.join("blobs").join(id)) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        failure.map_or(Ok(()), |error| Err(error.into()))
    }

    pub fn sweep_blobs(&self) -> Result<()> {
        let clock = Clock::start();
        let _sweep = self.reaper.lock().unwrap();
        let result = self.coordinated("gc_coord_wait", "gc_coord_hold", |guard| {
            let catalog = self.catalog()?;
            let revisions = Self::catalog_revisions(&catalog)?;
            let roots = Self::blob_roots(&catalog, guard, revisions.iter())?;
            let blobs = self.orphan_blobs(&roots, RETENTION_BATCH)?;
            self.remove_blobs(&blobs)?;
            Ok::<_, anyhow::Error>(blobs.len())
        });
        diagnostics::current().event("blob_sweep", None, clock, match &result {
            Ok(removed) => serde_json::json!({"removed": removed}),
            Err(error) => serde_json::json!({"code": diagnostics::safe_id(diagnostics::error_code(error))}),
        });
        result.map(|_| ())
    }

    fn queue_revision_cleanup(catalog: &Connection, revision: &str) -> Result<()> {
        catalog.execute(
            "INSERT OR IGNORE INTO cleanup_pending(kind,id,created) VALUES('revision',?,?)",
            params![revision, now() as i64],
        )?;
        catalog.execute("DELETE FROM revision_sources WHERE revision=?", [revision])?;
        catalog.execute("DELETE FROM revisions WHERE id=?", [revision])?;
        Ok(())
    }

    pub fn reclaim_ready(&self) -> Result<()> {
        let _files = self.file_reaper.lock().unwrap();
        self.coordinated("reclaim_coord_wait", "reclaim_coord_hold", |guard| {
            let mut catalog = self.catalog()?;
            let mut query = catalog.prepare(
                "SELECT retired.revision FROM retired_indexes retired
                 WHERE NOT EXISTS(SELECT 1 FROM cleanup_pending p WHERE p.kind='revision' AND p.id=retired.revision)
                 AND NOT EXISTS(SELECT 1 FROM heads WHERE revision=retired.revision)
                 AND NOT EXISTS(SELECT 1 FROM refs WHERE revision=retired.revision)
                 AND NOT EXISTS(SELECT 1 FROM commits c JOIN tasks t ON t.id=c.task
                     WHERE c.revision=retired.revision AND t.finished IS NULL)
                 ORDER BY retired.rowid LIMIT ?",
            )?;
            let candidates = query.query_map(
                [(RETENTION_BATCH.saturating_add(guard.readers.len())) as i64],
                |row| row.get::<_,String>(0),
            )?.collect::<rusqlite::Result<Vec<_>>>()?;
            drop(query);
            let mut candidates = candidates.iter().filter(|id| !guard.readers.contains_key(*id)).take(RETENTION_BATCH).peekable();
            if candidates.peek().is_some() {
                let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                for id in candidates {
                    self.evict_query_readers(Some(id));
                    Self::queue_revision_cleanup(&tx, id)?;
                }
                tx.commit()?;
            }
            Ok::<_,anyhow::Error>(())
        })?;
        self.finish_file_cleanup()
    }

    // The file reaper is serial. Coordination and catalog transactions are
    // released before deleting a directory or frozen page.
    fn finish_file_cleanup(&self) -> Result<()> {
        let mut catalog = self.catalog()?;
        let mut q = catalog.prepare(
            "SELECT p.kind,p.id,p.created,p.attempts,p.retained_bytes,r.target
             FROM cleanup_pending p LEFT JOIN retired_indexes r ON p.kind='revision' AND r.revision=p.id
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
                    row.get::<_, Option<String>>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(q);
        let mut failure = None;
        for (kind, id, created, attempts, bytes, target) in items {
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
                    "kind": kind,"id": id,"worktree": target,"pending_seconds": at.saturating_sub(created as u64),
                    "retry_seconds": retry,"code": diagnostics::safe_id(diagnostics::error_code(&error)),
                }));
                failure.get_or_insert(error);
                continue;
            }
            let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if kind == "revision" {
                tx.execute("DELETE FROM retired_indexes WHERE revision=?", [&id])?;
            } else {
                Retained::Page.charge(&tx, bytes, 0)?;
            }
            tx.execute(
                "DELETE FROM cleanup_pending WHERE kind=? AND id=?",
                params![kind, id],
            )?;
            tx.commit()?;
            trace.event("cleanup_complete", None, clock, serde_json::json!({
                "kind": kind,"id":id,"worktree":target,"pending_seconds":at.saturating_sub(created as u64),
            }));
        }
        failure.map_or(Ok(()), Err)
    }

    fn remove_cleanup_file(&self, kind: &str, id: &str) -> Result<()> {
        let (removed, parent) = match kind {
            "revision" => {
                ensure!(
                    id.starts_with("rev_") && safe_path(id),
                    DomainError::new(ErrorCode::InvalidCleanupId, "")
                );
                test_fault(&self.home, "revision_cleanup")?;
                (
                    std::fs::remove_dir_all(self.home.join("revisions").join(id)),
                    "revisions",
                )
            }
            "page" => (std::fs::remove_file(self.page_path(id)?), "pages"),
            _ => bail!(DomainError::new(ErrorCode::InvalidCleanupId, kind)),
        };
        match removed {
            Ok(()) => sync_dir(&self.home.join(parent)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                sync_dir(&self.home.join(parent))
            }
            Err(error) => Err(error.into()),
        }
    }

    pub fn recover(&self, execute: bool) -> Result<RecoveryResult> {
        let result = {
            let _sweep = self.reaper.lock().unwrap();
            let guard = self.coord.lock().unwrap();
            let catalog = self.catalog()?;
            let mut orphan = Vec::new();
            let mut q = catalog
                .prepare("SELECT id FROM cleanup_pending WHERE kind='revision' ORDER BY id")?;
            let pending = q
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for dir in ["candidates", "revisions"] {
                for entry in std::fs::read_dir(self.home.join(dir))? {
                    let entry = entry?;
                    let id = entry.file_name().to_string_lossy().into_owned();
                    if !(id.starts_with("rev_")
                        || dir == "candidates" && id.starts_with("page-spool-"))
                        || dir == "candidates" && guard.staged_candidates.contains(&id)
                    {
                        continue;
                    }
                    let known = dir == "revisions"
                        && catalog.query_row(
                            "SELECT EXISTS(SELECT 1 FROM revisions WHERE id=?)",
                            [&id],
                            |row| row.get::<_, bool>(0),
                        )?;
                    if known {
                        continue;
                    }
                    orphan.push(format!("{dir}/{id}"));
                    if execute {
                        if dir == "revisions" {
                            ensure!(
                                safe_path(&id),
                                DomainError::new(ErrorCode::InvalidCleanupId, "")
                            );
                            Self::queue_revision_cleanup(&catalog, &id)?;
                        } else if entry.file_type()?.is_dir() {
                            std::fs::remove_dir_all(entry.path())?;
                        } else {
                            std::fs::remove_file(entry.path())?;
                        }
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
        Ok(result)
    }
}
