use super::*;
#[path = "graph_candidate.rs"]
mod graph_candidate;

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
        diagnostics::defer_phases(|| self.publish_measured(candidate, task, fence))
    }

    fn publish_measured(
        &self,
        candidate: StagedCandidate,
        task: &str,
        fence: &PublicationFence,
    ) -> Result<Revision> {
        fence.check()?;
        let revision = &candidate.revision;
        let _pins = self.pin_blobs(revision.manifest.files.iter().map(|s| &s.hash));
        ensure!(
            self.head(&revision.target)? == candidate.expected,
            codeana_model::DomainError::new(codeana_model::ErrorCode::HeadConflict, "")
        );
        use codeana_contracts::performance::{Metric, measure};
        measure(Metric::PublishBlobCheck, 0, false, || -> Result<()> {
            for source in &revision.manifest.files {
                fence.check()?;
                ensure!(
                    hash_file(&self.home.join("blobs").join(&source.hash))? == source.hash,
                    DomainError::new(ErrorCode::CorruptBlob, "")
                );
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
            self.head(&revision.target)? == candidate.expected,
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
        let actual: String = tx
            .query_row(
                "SELECT revision FROM heads WHERE target=?",
                [&revision.target],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default();
        ensure!(
            actual == candidate.expected,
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
        tx.execute(
            "INSERT OR REPLACE INTO heads VALUES(?,?)",
            params![revision.target, revision.id],
        )?;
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
