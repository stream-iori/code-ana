//! Maintenance persistence over the shared catalog coordination.
use super::*;
impl Store {
    pub fn gc(&self, execute: bool) -> Result<GcResult> {
        self.gc_project(execute, None)
    }
    pub fn gc_project(&self, execute: bool, project: Option<&str>) -> Result<GcResult> {
        let clock = Clock::start();
        let trace = diagnostics::current();
        let _reaper = self.reaper.lock().unwrap();
        let result = self.coordinated("gc_coord_wait", "gc_coord_hold", |guard| {
            self.gc_locked(guard, execute, project)
        });
        let result = result.and_then(|(result, evicted)| {
            if execute {
                self.finish_retired_cleanup()?;
            }
            Ok((result, evicted))
        });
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
        // A task may take up to one hour. Keep its staged bytes for another hour,
        // then let ordinary reachability reclaim abandoned captures.
        guard
            .staged_blobs
            .retain(|_, at| now().saturating_sub(*at) < 7200);
        let mut c = self.catalog()?;
        let mut protected: BTreeSet<String> = guard.readers.keys().cloned().collect();
        let mut q = c.prepare("SELECT id,body FROM revisions ORDER BY rowid DESC")?;
        let all = q
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(q);
        let mut sizes = BTreeMap::new();
        for (id, body) in &all {
            let r: Revision = serde_json::from_str(body)?;
            let bytes =
                std::fs::metadata(self.home.join("revisions").join(id).join("facts.db"))?.len();
            sizes.insert(id.clone(), bytes);
            if project.is_some_and(|p| p != r.project) {
                protected.insert(id.clone());
                continue;
            }
        }
        let mut expired = BTreeSet::new();
        let mut q =
            c.prepare("SELECT kind,id,project,body FROM objects WHERE kind IN ('page','report')")?;
        for row in q.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })? {
            let (kind, id, p, body) = row?;
            if project.is_some_and(|selected| selected != p) {
                continue;
            }
            #[derive(serde::Deserialize)]
            struct ObjectAge {
                created: Option<u64>,
            }
            let value: ObjectAge = serde_json::from_str(&body)?;
            let created = value.created.unwrap_or_else(now);
            let ttl = if kind == "page" { 86400 } else { 30 * 86400 };
            if now().saturating_sub(created) >= ttl {
                expired.insert((kind, id, p));
            }
        }
        drop(q);
        for sql in [
            "SELECT revision FROM heads",
            "SELECT revision FROM commits JOIN tasks ON commits.task=tasks.id WHERE tasks.state!='terminal' AND tasks.state!='expired'",
        ] {
            let mut q = c.prepare(sql)?;
            for r in q.query_map([], |r| r.get::<_, String>(0))? {
                protected.insert(r?);
            }
        }
        let mut snapshots = BTreeSet::new();
        let mut q = c.prepare("SELECT kind,id,project,revision FROM refs")?;
        for row in q.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })? {
            let (k, id, p, r) = row?;
            if k == "snapshot" {
                snapshots.insert(r.clone());
            }
            if !expired.contains(&(k, id, p)) {
                protected.insert(r);
            }
        }
        drop(q);
        let removals: Vec<_> = all
            .iter()
            .map(|(id, _)| id.clone())
            .filter(|id| !protected.contains(id))
            .collect();
        let retained_bytes: u64 = all
            .iter()
            .filter(|(id, _)| protected.contains(id))
            .filter_map(|(id, body)| {
                let r: Revision = serde_json::from_str(body).ok()?;
                if project.is_none_or(|p| p == r.project) {
                    sizes.get(id).copied()
                } else {
                    None
                }
            })
            .sum();
        let snapshot_bytes = all
            .iter()
            .filter_map(|(id, body)| {
                let r: Revision = serde_json::from_str(body).ok()?;
                (snapshots.contains(id) && project.is_none_or(|p| p == r.project))
                    .then(|| sizes.get(id).copied())
                    .flatten()
            })
            .sum();
        if execute {
            let tx = c.transaction()?;
            for (k, id, p) in &expired {
                tx.execute(
                    "DELETE FROM refs WHERE kind=? AND id=? AND project=?",
                    params![k, id, p],
                )?;
                tx.execute(
                    "DELETE FROM objects WHERE kind=? AND id=? AND project=?",
                    params![k, id, p],
                )?;
            }
            // Task identities and terminal decisions remain; only replay payloads expire.
            let cutoff = now().saturating_sub(86400) as i64;
            tx.execute("DELETE FROM events WHERE task IN (SELECT id FROM tasks WHERE state='terminal' AND created<?)",[cutoff])?;
            tx.execute(
                "UPDATE tasks SET state='expired' WHERE state='terminal' AND created<?",
                [cutoff],
            )?;
            tx.commit()?;
            for (kind, id, _) in &expired {
                if kind == "page" {
                    self.remove_page(id)?;
                }
            }
            self.remove_orphan_pages(&c)?;
        }
        let mut blob_roots: BTreeSet<String> = guard
            .staged_blobs
            .keys()
            .chain(guard.active_blobs.keys())
            .cloned()
            .collect();
        for id in &protected {
            if let Ok(r) = self.revision_unlocked(id) {
                blob_roots.extend(r.manifest.files.into_iter().map(|s| s.hash));
            }
        }
        let mut q = c.prepare("SELECT body FROM objects WHERE kind='snapshot'")?;
        for row in q.query_map([], |r| r.get::<_, String>(0))? {
            #[derive(serde::Deserialize)]
            struct SnapshotRoots {
                manifest: Manifest,
            }
            let snapshot: SnapshotRoots = serde_json::from_str(&row?)?;
            blob_roots.extend(snapshot.manifest.files.into_iter().map(|s| s.hash));
        }
        drop(q);
        let mut blobs = Vec::new();
        for entry in std::fs::read_dir(self.home.join("blobs"))? {
            let e = entry?;
            let h = e.file_name().to_string_lossy().into_owned();
            if h.len() == 64 && !blob_roots.contains(&h) {
                blobs.push(h);
            }
        }
        blobs.sort();
        let mut evicted = 0;
        if execute {
            for id in &removals {
                evicted += self.evict_query_readers(Some(id));
                let tx = c.transaction()?;
                tx.execute(
                    "INSERT OR IGNORE INTO cleanup_pending(kind,id,created) VALUES('revision',?,?)",
                    params![id, now() as i64],
                )?;
                tx.execute("DELETE FROM revision_sources WHERE revision=?", [id])?;
                tx.execute("DELETE FROM revisions WHERE id=?", [id])?;
                tx.commit()?;
            }
            for h in &blobs {
                std::fs::remove_file(self.home.join("blobs").join(h))?;
            }
        }
        Ok((
            GcResult {
                execute,
                protected,
                revisions: removals,
                blobs,
                expired_objects: expired
                    .into_iter()
                    .map(|(kind, id, _)| (kind, id))
                    .collect(),
                retained_graph_bytes: retained_bytes,
                snapshot_graph_bytes: snapshot_bytes,
            },
            evicted,
        ))
    }
    pub fn reclaim_ready(&self) -> Result<()> {
        let c = self.catalog()?;
        let mut q = c.prepare("SELECT revision FROM retired_indexes UNION SELECT id FROM cleanup_pending WHERE kind='revision'")?;
        let ids = q
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let ready = !ids.is_empty() && {
            let guard = self.coord.lock().unwrap();
            ids.iter().any(|id| !guard.readers.contains_key(id))
        };
        if ready {
            self.gc(true)?;
        }
        Ok(())
    }

    fn finish_retired_cleanup(&self) -> Result<()> {
        let c = self.catalog()?;
        let mut q =
            c.prepare("SELECT id FROM cleanup_pending WHERE kind='revision' ORDER BY id")?;
        let ids = q
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(q);
        for id in ids {
            ensure!(
                id.starts_with("rev_") && safe_path(&id),
                DomainError::new(ErrorCode::InvalidCleanupId, "")
            );
            let path = self.home.join("revisions").join(&id);
            match std::fs::remove_dir_all(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            let mut c = self.catalog()?;
            let tx = c.transaction()?;
            tx.execute("DELETE FROM retired_indexes WHERE revision=?", [&id])?;
            tx.execute(
                "DELETE FROM cleanup_pending WHERE kind='revision' AND id=?",
                [&id],
            )?;
            tx.commit()?;
        }
        Ok(())
    }

    pub fn recover(&self, execute: bool) -> Result<RecoveryResult> {
        let _reaper = self.reaper.lock().unwrap();
        let _guard = self.coord.lock().unwrap();
        let c = self.catalog()?;
        let mut orphan = Vec::new();
        let mut pending = Vec::new();
        let mut q =
            c.prepare("SELECT id FROM cleanup_pending WHERE kind='revision' ORDER BY id")?;
        for row in q.query_map([], |r| r.get::<_, String>(0))? {
            let id = row?;
            ensure!(
                id.starts_with("rev_") && safe_path(&id),
                codeana_model::DomainError::new(codeana_model::ErrorCode::InvalidCleanupId, "")
            );
            pending.push(id.clone());
        }
        drop(q);
        for dir in ["candidates", "revisions"] {
            for e in std::fs::read_dir(self.home.join(dir))? {
                let e = e?;
                let id = e.file_name().to_string_lossy().into_owned();
                if !(id.starts_with("rev_") || dir == "candidates" && id.starts_with("page-spool-"))
                    || dir == "candidates" && _guard.staged_candidates.contains(&id)
                {
                    continue;
                }
                let known = dir == "revisions"
                    && c.query_row("SELECT 1 FROM revisions WHERE id=?", [&id], |_| Ok(()))
                        .optional()?
                        .is_some();
                if !known {
                    orphan.push(format!("{dir}/{id}"));
                    if execute {
                        if dir == "revisions" {
                            self.evict_query_readers(Some(&id));
                        }
                        if e.file_type()?.is_dir() {
                            std::fs::remove_dir_all(e.path())?;
                        } else {
                            std::fs::remove_file(e.path())?;
                        }
                    }
                }
            }
        }
        drop(_guard);
        if execute {
            self.finish_retired_cleanup()?;
        }
        Ok(RecoveryResult {
            execute,
            orphans: orphan,
            pending,
        })
    }
}
