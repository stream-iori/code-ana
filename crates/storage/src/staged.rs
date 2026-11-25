use super::*;
#[path = "graph_candidate.rs"]
mod graph_candidate;

/// A named comparison graph is committed with its reference, without a worktree head.
pub struct NamedSnapshot {
    pub name: String,
    pub body: serde_json::Value,
}

pub struct StagedCandidate {
    directory: CandidateDirectory,
    revision: Revision,
    expected: String,
    _baseline: Option<ReadContext>,
    pub summary: StagedSummary,
}
struct CandidateDirectory {
    directory: tempfile::TempDir,
    _pin: CandidatePin,
}
impl CandidateDirectory {
    fn path(&self) -> &Path {
        self.directory.path()
    }
}
struct CandidatePin {
    id: String,
    coord: Arc<Mutex<Coordination>>,
}
impl Drop for CandidatePin {
    fn drop(&mut self) {
        self.coord
            .lock()
            .unwrap()
            .staged_candidates
            .remove(&self.id);
    }
}

struct PublicationTiming {
    trace: diagnostics::Trace,
    clock: Clock,
    acquired: Option<u64>,
    commit: Option<u64>,
    released: Option<u64>,
}
impl Drop for PublicationTiming {
    fn drop(&mut self) {
        self.trace.event(
            "publication",
            None,
            self.clock,
            serde_json::json!({
                "acquired_ns": self.acquired, "commit_ns": self.commit,
                "released_ns": self.released.or_else(codeana_contracts::performance::monotonic_ns),
                "published": self.commit.is_some(),
            }),
        );
    }
}
fn prepare_statistics(
    db: &Connection,
    check: &dyn Fn() -> Result<()>,
) -> Result<CandidateStatistics> {
    let started = std::time::Instant::now();
    let mut statement = db.prepare("SELECT name FROM sqlite_master WHERE type='index' AND tbl_name NOT LIKE 'sqlite_%' ORDER BY name")?;
    let indexes = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    let mut summary = CandidateStatistics::default();
    for index in indexes {
        check()?;
        let result = db.execute_batch(&format!("ANALYZE \"{}\"", index.replace('"', "\"\"")));
        check()?;
        match result {
            Ok(()) => summary.analyzed_indexes += 1,
            Err(rusqlite::Error::SqliteFailure(error, detail))
                if matches!(
                    error.code,
                    rusqlite::ErrorCode::SystemIoFailure
                        | rusqlite::ErrorCode::DiskFull
                        | rusqlite::ErrorCode::DatabaseCorrupt
                        | rusqlite::ErrorCode::NotADatabase
                        | rusqlite::ErrorCode::ReadOnly
                        | rusqlite::ErrorCode::OperationInterrupted
                ) =>
            {
                return Err(rusqlite::Error::SqliteFailure(error, detail).into());
            }
            Err(error) => summary
                .warnings
                .push(format!("STATISTICS_FAILED:{index}:{error}")),
        }
    }
    summary.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(summary)
}
impl Store {
    pub fn publish_staged(&self, candidate: StagedCandidate, task: &str) -> Result<Revision> {
        self.publish_staged_controlled(candidate, task, &PublicationFence::default())
    }
    pub fn publish_staged_controlled(
        &self,
        candidate: StagedCandidate,
        task: &str,
        fence: &PublicationFence,
    ) -> Result<Revision> {
        self.publish_staged_named(candidate, task, fence, None, None, None)
    }

    pub fn publish_staged_named(
        &self,
        candidate: StagedCandidate,
        task: &str,
        fence: &PublicationFence,
        snapshot: Option<NamedSnapshot>,
        source: Option<IndexSource>,
        installed: Option<&crate::blobs::InstalledBlobs>,
    ) -> Result<Revision> {
        let id = candidate.revision.id.clone();
        let worktree = snapshot
            .is_none()
            .then(|| candidate.revision.target.clone());
        let result = diagnostics::defer_phases(|| {
            self.publish_measured(candidate, task, fence, snapshot, source, installed)
        });
        if result.is_err()
            && self.home.join("revisions").join(&id).is_dir()
            && let Err(error) = self.queue_unpublished_cleanup(&id, worktree.as_deref())
        {
            diagnostics::current().event(
                "index_reclaim_failed",
                None,
                Clock::start(),
                serde_json::json!({"code": diagnostics::safe_id(diagnostics::error_code(&error))}),
            );
        }
        result
    }

    fn queue_unpublished_cleanup(&self, id: &str, worktree: Option<&str>) -> Result<()> {
        let _guard = self.coord.lock().unwrap();
        let mut catalog = self.catalog()?;
        let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // A write can fail after the durable commit. The catalog decides whether
        // the renamed graph is an orphan before any cleanup is recorded.
        let published: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM revisions WHERE id=?)",
            [id],
            |row| row.get(0),
        )?;
        if !published {
            tx.execute(
                "INSERT OR IGNORE INTO cleanup_pending(kind,id,created) VALUES('revision',?,?)",
                params![id, now() as i64],
            )?;
            if let Some(target) = worktree {
                tx.execute(
                    "INSERT OR IGNORE INTO retired_indexes VALUES(?,?)",
                    params![target, id],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn publish_measured(
        &self,
        candidate: StagedCandidate,
        task: &str,
        fence: &PublicationFence,
        snapshot: Option<NamedSnapshot>,
        source: Option<IndexSource>,
        installed: Option<&crate::blobs::InstalledBlobs>,
    ) -> Result<Revision> {
        fence.check()?;
        let revision = &candidate.revision;
        let live = snapshot.is_none();
        let retire =
            live && revision.target == worktree_target(&revision.project, &revision.checkout);
        let _pins = self.pin_blobs(revision.manifest.files.iter().map(|s| &s.hash));
        ensure!(
            !live || self.head(&revision.target)? == candidate.expected,
            codeana_model::DomainError::new(codeana_model::ErrorCode::HeadConflict, "")
        );
        use codeana_contracts::performance::{Metric, measure};
        measure(Metric::PublishBlobCheck, 0, false, || -> Result<()> {
            let hashes = revision
                .manifest
                .files
                .iter()
                .map(|file| file.hash.as_str())
                .collect::<BTreeSet<_>>();
            for hash in hashes {
                fence.check()?;
                let valid = match installed {
                    Some(blobs) => blobs.contains(self, hash),
                    None => hash_file(&self.home.join("blobs").join(hash))? == hash,
                };
                ensure!(valid, DomainError::new(ErrorCode::CorruptBlob, ""));
            }
            Ok(())
        })?;
        measure(Metric::PublishFileSync, 0, false, || {
            std::fs::File::open(candidate.directory.path().join("facts.db"))?.sync_all()
        })?;
        let positions = candidate
            .directory
            .path()
            .join(crate::source_positions::FILE);
        if positions.try_exists()? {
            std::fs::File::open(positions)?.sync_all()?;
        }
        durable_write(
            &candidate.directory.path().join("revision.json"),
            json(revision)?.as_bytes(),
        )?;
        sync_dir(candidate.directory.path())?;
        test_fault(&self.home, "candidate_synced")?;
        fence.check()?;
        use codeana_contracts::performance::monotonic_ns;
        let mut timing = PublicationTiming {
            trace: diagnostics::current()
                .task(task)
                .revision(revision.id.as_str())
                .project(&revision.project),
            clock: Clock::start(),
            acquired: None,
            commit: None,
            released: None,
        };
        let mut lock = self.coord.lock().unwrap();
        timing.acquired = monotonic_ns();
        ensure!(
            !live || self.head(&revision.target)? == candidate.expected,
            DomainError::new(ErrorCode::HeadConflict, "")
        );
        measure(Metric::PublishMove, 0, false, || {
            std::fs::rename(
                candidate.directory.path(),
                self.home.join("revisions").join(&revision.id),
            )
        })?;
        sync_dir(&self.home.join("revisions"))?;
        test_fault(&self.home, "revision_renamed")?;
        let mut catalog = self.catalog()?;
        let tx = catalog.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if retire {
            let pending: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM retired_indexes WHERE target=?)",
                [&revision.target],
                |row| row.get(0),
            )?;
            ensure!(
                !pending,
                DomainError::new(ErrorCode::HeadConflict, "previous index awaits reclamation")
            );
        }
        let actual: String = tx
            .query_row(
                "SELECT revision FROM heads WHERE target=?",
                [&revision.target],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default();
        ensure!(
            !live || actual == candidate.expected,
            codeana_model::DomainError::new(codeana_model::ErrorCode::HeadConflict, "")
        );
        fence.begin_commit()?;
        test_fault(&self.home, "before_catalog_commit")?;
        tx.execute(
            "INSERT INTO revisions VALUES(?,?,?,?)",
            params![
                revision.id,
                revision.target,
                revision.project,
                json(revision)?
            ],
        )?;
        if let Some(source) = source {
            tx.execute(
                "INSERT INTO revision_sources VALUES(?,?)",
                params![revision.id, json(&source)?],
            )?;
        }
        if let Some(mut snapshot) = snapshot {
            snapshot.body["revision"] = revision.id.clone().into();
            snapshot.body["profile"] = revision.profile.clone().into();
            tx.execute(
                "INSERT OR REPLACE INTO objects(kind,id,project,body) VALUES('snapshot',?,?,?)",
                params![snapshot.name, revision.project, json(&snapshot.body)?],
            )?;
            tx.execute("INSERT OR IGNORE INTO retired_indexes SELECT r.target,r.id FROM revisions r JOIN refs f ON f.revision=r.id WHERE f.kind='snapshot' AND f.id=? AND f.project=?",
                params![snapshot.name, revision.project])?;
            tx.execute(
                "DELETE FROM refs WHERE kind='snapshot' AND id=? AND project=?",
                params![snapshot.name, revision.project],
            )?;
            tx.execute(
                "INSERT INTO refs VALUES('snapshot',?,?,?)",
                params![snapshot.name, revision.project, revision.id],
            )?;
        } else {
            tx.execute(
                "INSERT OR REPLACE INTO heads(target,revision,stale,evidence) VALUES(?,?,0,?)",
                params![
                    revision.target,
                    revision.id,
                    json(&candidate.summary.evidence)?
                ],
            )?;
            if retire && !actual.is_empty() {
                tx.execute(
                    "INSERT INTO retired_indexes VALUES(?,?)",
                    params![revision.target, actual],
                )?;
            }
        }
        tx.execute(
            "INSERT INTO commits VALUES(?,?)",
            params![task, revision.id],
        )?;
        diagnostics::measure("catalog_commit", || {
            measure(Metric::CatalogCommit, 0, false, || tx.commit())
        })?;
        timing.commit = monotonic_ns();
        fence.committed();
        test_fault(&self.home, "catalog_committed")?;
        for source in &revision.manifest.files {
            lock.staged_blobs.remove(&source.hash);
        }
        let published = revision.clone();
        // Release the baseline reader outside the coordination mutex.
        drop(lock);
        timing.released = monotonic_ns();
        drop(candidate);
        Ok(published)
    }
}

// The DISTINCT subquery is deliberately not flattened: validate each endpoint
// once using covering indexes, rather than probing the same ID for every facet.
