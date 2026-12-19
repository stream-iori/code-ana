use super::{Checkpoint, Event, check_checkpoint_cancel};
use crate::indexing::IndexTask;
use anyhow::{Result, ensure};
use codeana_model::AnalysisUnitId;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

impl IndexTask {
    pub(super) async fn prepare_batch_spool(
        &self,
        store: &Checkpoint,
        unit: &AnalysisUnitId,
        scratch: &std::path::Path,
        cancel: &CancellationToken,
    ) -> Result<tempfile::TempDir> {
        let dir = tempfile::tempdir_in(scratch)?;
        let (store, unit, path, cancel) = (
            store.clone(),
            unit.clone(),
            dir.path().to_owned(),
            cancel.clone(),
        );
        tokio::task::spawn_blocking(move || {
            store.restore_batches(&unit, &path, &|| check_checkpoint_cancel(&cancel))
        })
        .await??;
        Ok(dir)
    }

    // Neither branch may be dropped mid-write. Stop polling on normal completion,
    // or interrupt the worker on checkpoint failure, then join the other branch.
    pub(super) async fn with_checkpoints<T>(
        &self,
        analysis: impl Future<Output = Result<T>>,
        batch: Option<(&Checkpoint, &std::path::Path)>,
        unit: &AnalysisUnitId,
        attempt: &CancellationToken,
    ) -> Result<T> {
        let Some((store, spool)) = batch else {
            return analysis.await;
        };
        let done = CancellationToken::new();
        let receiver = self.receive_batch_checkpoints(store, unit, spool, attempt, &done);
        tokio::pin!(analysis, receiver);
        tokio::select! {
            biased;
            failure = &mut receiver => {
                attempt.cancel();
                let result = analysis.await;
                failure.and(result)
            }
            result = &mut analysis => {
                done.cancel();
                let saved = receiver.await;
                let result = result?;
                saved?;
                Ok(result)
            }
        }
    }

    pub(super) async fn receive_batch_checkpoints(
        &self,
        store: &Checkpoint,
        unit: &AnalysisUnitId,
        spool: &std::path::Path,
        cancel: &CancellationToken,
        done: &CancellationToken,
    ) -> Result<()> {
        let mut poll = tokio::time::interval(Duration::from_millis(10));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => check_checkpoint_cancel(cancel)?,
                _ = done.cancelled() => return Ok(()),
                _ = poll.tick() => (),
            }
            for entry in std::fs::read_dir(spool)? {
                check_checkpoint_cancel(cancel)?;
                if done.is_cancelled() {
                    return Ok(());
                }
                let entry = entry?;
                let name = entry.file_name();
                let Some((id, event)) = name.to_str().and_then(|name| name.rsplit_once('.')) else {
                    continue;
                };
                if event == "offer" {
                    let progress = format!("batch_checkpoint_saved {unit} {id}");
                    let (store, unit, spool, id, cancel) = (
                        store.clone(),
                        unit.clone(),
                        spool.to_owned(),
                        id.to_owned(),
                        cancel.clone(),
                    );
                    tokio::task::spawn_blocking(move || {
                        store.save_batch(&unit, &spool, &id, &|| check_checkpoint_cancel(&cancel))
                    })
                    .await??;
                    self.task.event(&Event::Progress(progress))?;
                } else if event == "hit" {
                    ensure!(
                        id.len() == 64
                            && id.bytes().all(|b| b.is_ascii_hexdigit())
                            && spool.join(format!("{id}.restore")).is_file(),
                        "BATCH_CHECKPOINT_UNEXPECTED_HIT"
                    );
                    self.task.event(&Event::Progress(format!(
                        "batch_checkpoint_hit {unit} {id}"
                    )))?;
                } else {
                    continue;
                }
                std::fs::remove_file(entry.path())?;
            }
        }
    }
}
