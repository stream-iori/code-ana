//! Joins durable publication before the task can save its terminal or release permits.
use crate::ports::{BlobInstall, IndexPublication, IndexRepository};
use anyhow::{Result, ensure};
use codeana_contracts::diagnostics::{self, Clock};
use codeana_model::{DomainError, ErrorCode, IndexPublicationOutcome, PublicationFence, TaskId};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
pub(super) struct PublicationCoordinator;
impl PublicationCoordinator {
    pub(super) async fn install_blobs<R: IndexRepository>(
        repository: R,
        blobs: BlobInstall,
        cancel: CancellationToken,
        fence: Arc<PublicationFence>,
    ) -> Result<R::InstalledBlobs> {
        let trace = diagnostics::current();
        let cancel = cancel.child_token();
        let _cancel_on_drop = cancel.clone().drop_guard();
        tokio::task::spawn_blocking(move || {
            trace.clone().sync(|| {
                let started = Clock::start();
                let files = blobs.files.len();
                let metrics = codeana_contracts::performance::Report::new("blob-install-detail");
                let result = metrics.capture.sync(|| {
                    repository.install_blobs(blobs, &|| {
                        fence.check()?;
                        ensure!(
                            !cancel.is_cancelled(),
                            DomainError::new(ErrorCode::Cancelled, "")
                        );
                        Ok(())
                    })
                });
                trace.event(
                    "index_blob_install",
                    None,
                    started,
                    serde_json::json!({"files": files, "installed": result.is_ok()}),
                );
                result
            })
        })
        .await?
    }

    pub(super) async fn publish<R: IndexRepository>(
        repository: R,
        candidate: R::Candidate,
        task: TaskId,
        blobs: R::InstalledBlobs,
        publication: IndexPublication,
        cancel: CancellationToken,
        fence: Arc<PublicationFence>,
    ) -> Result<IndexPublicationOutcome> {
        let trace = diagnostics::current();
        tokio::task::spawn_blocking(move || {
            trace.sync(|| {
                let diagnostics = codeana_contracts::performance::Report::new("publish-detail");
                diagnostics.capture.sync(|| {
                    ensure!(
                        !cancel.is_cancelled(),
                        DomainError::new(ErrorCode::Cancelled, "")
                    );
                    repository.publish(candidate, &task, blobs, publication, &cancel, &fence)
                })
            })
        })
        .await?
    }
}
