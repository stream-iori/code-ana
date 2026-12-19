use super::{
    CandidateStatistics, Clock, InstalledBlobs, ReadContext, StagedSummary, Store, diagnostics,
    graph_store, json, sync_dir, test_fault,
};
use anyhow::{Result, ensure};
use codeana_model::{
    AnalysisHeader, AnalysisMode, DomainError, ErrorCode, IndexCommit, IndexPublicationOutcome,
    IndexSource, PublicationFence, Revision,
};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
#[path = "graph_candidate.rs"]
mod graph_candidate;

pub struct StagedCandidate {
    directory: CandidateDirectory,
    revision: Revision,
    expected: String,
    header: AnalysisHeader,
    dropped: u64,
    phase_ms: BTreeMap<String, u64>,
    #[cfg(test)]
    page_limit: Option<i64>,
}

pub struct ApplyIndex<'a> {
    pub source: IndexSource,
    pub blobs: Option<&'a InstalledBlobs>,
    pub strict: bool,
    pub fence: &'a PublicationFence,
    pub cancelled: &'a dyn Fn() -> bool,
}

impl StagedCandidate {
    pub fn retain_archived_blobs<T>(&self, blobs: &mut BTreeMap<String, T>) {
        let hashes = self
            .revision
            .archive
            .files(&self.revision.manifest)
            .map(|file| &file.hash)
            .collect::<BTreeSet<_>>();
        blobs.retain(|hash, _| hashes.contains(hash));
    }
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
    candidates: Arc<Mutex<BTreeSet<String>>>,
}
impl Drop for CandidatePin {
    fn drop(&mut self) {
        self.candidates.lock().unwrap().remove(&self.id);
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
    let mut statement = db.prepare("SELECT tbl_name,count(*) FROM sqlite_master WHERE type='index' AND tbl_name NOT LIKE 'sqlite_%' GROUP BY tbl_name ORDER BY tbl_name")?;
    let tables = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    let mut summary = CandidateStatistics::default();
    for (table, count) in tables {
        check()?;
        let result = db.execute_batch(&format!("ANALYZE main.\"{}\"", table.replace('"', "\"\"")));
        check()?;
        match result {
            Ok(()) => summary.analyzed_indexes += count,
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
                .push(format!("STATISTICS_FAILED:{table}:{error}")),
        }
    }
    summary.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(summary)
}
impl Store {
    pub fn publish_staged(&self, candidate: StagedCandidate, task: &str) -> Result<Revision> {
        match self.apply_staged(
            candidate,
            task,
            ApplyIndex {
                source: IndexSource::default(),
                blobs: None,
                strict: false,
                fence: &PublicationFence::default(),
                cancelled: &|| false,
            },
        )? {
            IndexPublicationOutcome::Committed { revision, .. } => Ok(*revision),
            IndexPublicationOutcome::Rejected(_) => unreachable!("non-strict update"),
        }
    }

    pub fn apply_staged(
        &self,
        mut candidate: StagedCandidate,
        task: &str,
        apply: ApplyIndex<'_>,
    ) -> Result<IndexPublicationOutcome> {
        let fence = apply.fence;
        let check = || {
            if (apply.cancelled)() {
                fence.cancel();
            }
            Ok(fence.check()?)
        };
        check()?;
        let revision = &candidate.revision;
        if self
            .active_checkout(&revision.target)
            .is_some_and(|owner| owner != revision.checkout)
        {
            ensure!(
                candidate.header.mode == AnalysisMode::Full,
                DomainError::new(
                    ErrorCode::InactiveCheckout,
                    "checkout transfer requires a full index"
                )
            );
        }
        let archive = || revision.archive.files(&revision.manifest);
        let _pins = self.pin_blobs(archive().map(|source| &source.hash));
        use codeana_contracts::performance::{Metric, measure, monotonic_ns};
        measure(Metric::PublishBlobCheck, 0, false, || -> Result<()> {
            let hashes = archive()
                .map(|file| (file.hash.as_str(), file.size))
                .collect::<BTreeSet<_>>();
            for (hash, size) in hashes {
                check()?;
                let valid = match apply.blobs {
                    Some(installed) => installed.contains(self, hash),
                    None => {
                        self.verify_archived_blob(hash, size, &check)?;
                        true
                    }
                };
                ensure!(valid, DomainError::new(ErrorCode::CorruptBlob, ""));
            }
            Ok(())
        })?;

        let path = self.graph_path(&revision.target);
        let parent = path.parent().expect("graph directory");
        let pending = self.record_task_target(task, &revision.target)?;
        test_fault(&self.home, "before_apply")?;
        let mut timing = PublicationTiming {
            trace: diagnostics::current()
                .task(task)
                .revision(&revision.id)
                .project(&revision.project),
            clock: Clock::start(),
            acquired: None,
            commit: None,
            released: None,
        };
        let gate = self.pause_graph(&revision.target, &candidate.expected, &check)?;
        timing.acquired = monotonic_ns();
        if !parent.try_exists()? {
            std::fs::create_dir(parent)?;
            sync_dir(&self.home.join("projects"))?;
        }
        let scope = crate::index_db::Scope::new(&check);
        let result = (|| {
            let db = scope.open(&path)?;
            let mode: String = db.query_row("PRAGMA journal_mode=DELETE", [], |row| row.get(0))?;
            ensure!(
                mode == "delete",
                DomainError::new(ErrorCode::GraphFinalizeDurability, mode)
            );
            db.execute_batch(
                "PRAGMA synchronous=EXTRA; PRAGMA cache_size=-65536;
                PRAGMA temp_store=FILE; PRAGMA foreign_keys=ON; PRAGMA threads=0;",
            )?;
            let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
            if version == 0 {
                db.pragma_update(None, "page_size", graph_store::PAGE_SIZE)?;
                db.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
            }
            #[cfg(test)]
            if let Some(limit) = candidate.page_limit {
                db.pragma_update(None, "max_page_count", limit)?;
            }
            db.execute(
                "ATTACH DATABASE ? AS staged",
                [crate::index_db::read_only_uri(
                    &candidate.directory.path().join("stage.db"),
                )],
            )?;
            db.execute_batch("PRAGMA staged.cache_size=-65536")?;
            let tx = rusqlite::Transaction::new_unchecked(
                &db,
                rusqlite::TransactionBehavior::Immediate,
            )?;
            graph_store::initialize(&tx)?;
            let previous = crate::live::read_head(&tx)?.unwrap_or_default();
            ensure!(
                previous == candidate.expected,
                DomainError::new(ErrorCode::HeadConflict, "")
            );
            let started = std::time::Instant::now();
            graph_candidate::promote_staged(
                &tx,
                revision,
                &candidate.header,
                candidate.dropped,
                &check,
            )?;
            crate::source_positions::promote(&tx)?;
            candidate
                .phase_ms
                .insert("apply_graph".into(), started.elapsed().as_millis() as u64);
            let started = std::time::Instant::now();
            let mut summary = graph_candidate::verify_candidate(&tx, &check)?;
            candidate.phase_ms.insert(
                "graph_integrity_summary".into(),
                started.elapsed().as_millis() as u64,
            );
            if apply.strict && !summary.evidence.meets_strict_quality() {
                tx.rollback()?;
                summary.phase_ms = std::mem::take(&mut candidate.phase_ms);
                return Ok(IndexPublicationOutcome::Rejected(Box::new(summary)));
            }
            summary.statistics = prepare_statistics(&tx, &check)?;
            let receipt = IndexCommit::from(revision);
            tx.execute(
                "INSERT OR REPLACE INTO live_index VALUES(1,?,?,?,?)",
                params![
                    revision.id,
                    json(revision)?,
                    json(&apply.source)?,
                    json(&summary.evidence)?
                ],
            )?;
            {
                let mut rows = tx.prepare("SELECT task FROM index_commits")?;
                let old = rows
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                drop(rows);
                for id in old.iter().filter(|id| !pending.contains(*id)) {
                    tx.execute("DELETE FROM index_commits WHERE task=?", [id])?;
                }
            }
            tx.execute(
                "INSERT INTO index_commits VALUES(?,?,?,?)",
                params![task, receipt.revision, receipt.manifest, receipt.producer],
            )?;
            test_fault(&self.home, "before_graph_commit")?;
            check()?;
            let catalog = self.catalog()?;
            ensure!(catalog.execute(
                "UPDATE project_indexes SET intent=?,intent_revision=? WHERE target=? AND confirmed=? AND intent=''",
                params![task, revision.id, revision.target, previous])? == 1,
                DomainError::new(ErrorCode::HeadConflict,"unresolved publication"));
            if let Err(error) = check()
                .and_then(|_| Ok(fence.begin_commit()?))
                .and_then(|_| test_fault(&self.home, "graph_commit_admitted"))
            {
                Self::resolve_intent(&catalog, &revision.target, false)?;
                return Err(error);
            }
            let commit = diagnostics::measure("graph_commit", || tx.commit());
            drop(db);
            if let Err(error) = commit {
                // An I/O error at COMMIT can occur after the durable commit point.
                match self
                    .open_live_for_recovery(&revision.target)
                    .and_then(|db| crate::live::read_commit(&db, task))
                {
                    Ok(Some(recovered)) if recovered == receipt => {}
                    Ok(None) => {
                        Self::resolve_intent(&catalog, &revision.target, false)?;
                        return Err(error.into());
                    }
                    _ => {
                        self.quarantine(&revision.target, &error.into());
                        return Err(DomainError::new(ErrorCode::RecoveryPending, task).into());
                    }
                }
            }
            timing.commit = monotonic_ns();
            fence.committed();
            {
                let mut state = self.coord.lock().unwrap();
                state.heads.insert(
                    revision.target.clone(),
                    crate::live::Head {
                        revision: revision.id.clone(),
                        checkout: revision.checkout.clone(),
                        verified_commit: apply.source.verified_commit.clone(),
                        stale: false,
                        stale_writer: Arc::default(),
                    },
                );
                for file in archive() {
                    state.staged_blobs.remove(&file.hash);
                }
            }
            if let Err(error) = test_fault(&self.home, "before_catalog_confirmation")
                .and_then(|_| Self::resolve_intent(&catalog, &revision.target, true))
            {
                // COMMIT is durable. Keep the intent and prevent another writer.
                self.quarantine(&revision.target, &error);
            }
            test_fault(&self.home, "graph_committed")?;
            summary.phase_ms = std::mem::take(&mut candidate.phase_ms);
            Ok(IndexPublicationOutcome::Committed {
                revision: Box::new(revision.clone()),
                summary: Box::new(summary),
            })
        })();
        drop(gate);
        timing.released = monotonic_ns();
        scope.result(result)
    }
}
