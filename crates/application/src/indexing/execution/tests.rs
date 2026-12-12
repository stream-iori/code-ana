use super::*;

use crate::ports::storage::test_index_task;
use codeana_contracts::{
    envelope,
    worker::{Begin, envelope::Body},
};
use codeana_model::Manifest;
#[test]
fn regression_cancel_after_begin() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()?
        .block_on(cancel_during_staging())
}

async fn cancel_during_staging() -> Result<()> {
    let home = tempfile::tempdir()?;
    let task = test_index_task(home.path())?;
    let checkpoint = task.index.checkpoint("target", "checkout")?;
    let spool = tempfile::tempdir()?;
    let directory = Arc::new(tempfile::tempdir()?);
    let inputs = Arc::new(crate::supervisor::InputLease::directory(directory.clone()));
    let child = tokio::process::Command::new("/bin/sleep")
        .arg("15")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let group = child.id().unwrap();
    let (mut worker, mut peer) = crate::worker::tests::test_worker(child, group, inputs);
    worker
        .context
        .capabilities
        .push(codeana_worker_runtime::checkpoint::CAPABILITY.to_owned());
    let mut unit =
        RunningUnit::test_session(worker, PreparedInput::Fixture(directory.path().to_owned()));

    let rev = Revision {
        archive: Default::default(),
        unit_ownership: None,
        id: String::new(),
        target: "target".into(),
        project: "p".into(),
        checkout: "checkout".into(),
        manifest: Manifest::default(),
        profile: "profile".into(),
        producer: "javac-v3".into(),
        created: 0,
    };
    let context = GraphStagingContext {
        source: Arc::new(|_, _| Ok(vec![])),
        java_coordinates: Default::default(),
    };
    let update = UnitUpdate {
        unit: "java".into(),
        kind: UnitUpdateKind::Full,
        replacements: vec![],
    };
    let cancel = CancellationToken::new();
    // Keep staging queued until the call returns or a bounded wait expires.
    let (unlock, wait) = std::sync::mpsc::channel::<()>();
    let (ready, queued) = tokio::sync::oneshot::channel();
    let blocker = tokio::task::spawn_blocking(move || {
        ready.send(()).unwrap();
        let _ = wait.recv_timeout(Duration::from_secs(3));
    });
    queued.await?;
    let sent = cancel.clone();
    // Only the staging closure clones this field in stream_unit.
    let pressure = Arc::downgrade(&task.task.control.read_pressure);
    let (unblock, released) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut reader = codeana_worker_runtime::FrameReader::default();
        let frame = reader.next(&mut peer).await?;
        codeana_worker_runtime::write_frame(
            &mut peer,
            &envelope(
                &frame.attempt,
                Body::Begin(Begin {
                    mode: "full".into(),
                    manifest: Manifest::default().id(),
                    profile: "profile".into(),
                    producer: "javac-v3".into(),
                    ..Default::default()
                }),
            ),
        )
        .await?;
        while pressure.strong_count() < 2 {
            tokio::task::yield_now().await;
        }
        sent.cancel();
        let _ = reader.next(&mut peer).await;
        drop(peer);
        let _ = unblock.send(());
        Ok::<_, anyhow::Error>(())
    });
    let release = tokio::spawn(async move {
        released.await.unwrap();
        tokio::task::yield_now().await;
        let _ = unlock.send(());
    });
    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        task.stream_unit(
            &mut unit,
            rev,
            vec![update],
            "profile",
            None,
            &RevisionId::default(),
            vec![],
            context,
            Some((&checkpoint, spool.path())),
            &cancel,
        ),
    )
    .await?;
    let error = outcome.err().context("expected cancellation")?;
    let refs = Arc::strong_count(&task.task.control.read_pressure);
    blocker.await?;
    release.await?;
    server.await??;
    unit.shutdown().await?;
    assert_eq!(
        error.downcast_ref::<DomainError>().map(|e| &e.code),
        Some(&ErrorCode::Cancelled)
    );
    assert_eq!(
        refs, 1,
        "stream_unit returned while candidate staging was still queued"
    );
    Ok(())
}

#[tokio::test]
async fn checkpoint_failure_waits_for_the_analysis_to_release_its_writer() -> Result<()> {
    let home = tempfile::tempdir()?;
    let task = test_index_task(home.path())?;
    let checkpoint = task.index.checkpoint("target", "checkout")?;
    let attempt = CancellationToken::new();
    let mut joined = false;
    let writer = async {
        attempt.cancelled().await;
        tokio::task::spawn_blocking(|| ()).await?;
        joined = true;
        Err::<(), _>(anyhow::anyhow!("interrupted"))
    };
    let error = task
        .with_checkpoints(
            writer,
            Some((&checkpoint, &home.path().join("absent"))),
            &"unit".into(),
            &attempt,
        )
        .await
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::NotFound
    );
    assert!(joined);
    Ok(())
}

/// A failing checkpoint sink proves both directions of the join: the analysis
/// cannot finish the task while a save still owns its spool, and a failed save
/// cannot release it until the producer has stopped.
struct FailingSave {
    started: tokio::sync::Notify,
    finished: std::sync::atomic::AtomicBool,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl crate::ports::CheckpointPort for FailingSave {
    fn save_batch(
        &self,
        unit: &AnalysisUnitId,
        spool: &std::path::Path,
        id: &str,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        assert_eq!(unit.as_str(), "unit");
        assert!(spool.join(format!("{id}.offer")).exists());
        check()?;
        self.started.notify_one();
        self.release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(4))?;
        self.finished
            .store(true, std::sync::atomic::Ordering::Release);
        bail!("SAVE_BATCH_FAILED")
    }
    fn committed_request(&self, _: &str) -> Result<Option<codeana_model::IndexCommit>> {
        unreachable!()
    }
    fn begin(&self, _: String) -> Result<()> {
        unreachable!()
    }
    fn unit(
        &self,
        _: &AnalysisUnitId,
    ) -> Result<Option<(AnalysisHeader, codeana_graph_io::archive::GraphArchive)>> {
        unreachable!()
    }
    fn save_unit(
        &self,
        _: &AnalysisUnitId,
        _: &AnalysisHeader,
        _: &codeana_graph_io::archive::GraphArchive,
        _: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        unreachable!()
    }
    fn restore_batches(
        &self,
        _: &AnalysisUnitId,
        _: &std::path::Path,
        _: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        unreachable!()
    }
    fn publishing(&self, _: &codeana_model::TaskId, _: String) -> Result<()> {
        unreachable!()
    }
    fn clear(&self) -> Result<()> {
        unreachable!()
    }
}

#[tokio::test]
async fn completed_analysis_still_waits_for_a_failing_batch_save() -> Result<()> {
    let home = tempfile::tempdir()?;
    let task = test_index_task(home.path())?;
    let spool = tempfile::tempdir()?;
    std::fs::write(spool.path().join("batch.offer"), [])?;
    let (release, wait) = std::sync::mpsc::channel();
    let sink = Arc::new(FailingSave {
        started: Default::default(),
        finished: Default::default(),
        release: std::sync::Mutex::new(wait),
    });
    let checkpoint: Checkpoint = sink.clone();
    let attempt = CancellationToken::new();
    let unit = "unit".into();
    let (done, ready) = tokio::sync::oneshot::channel();
    let analysis = async {
        sink.started.notified().await;
        done.send(()).unwrap();
        Ok(())
    };
    let work = task.with_checkpoints(analysis, Some((&checkpoint, spool.path())), &unit, &attempt);
    tokio::pin!(work);
    tokio::select! {
        biased;
        early = &mut work => panic!("returned before the save finished: {early:?}"),
        _ = ready => release.send(())?,
    }
    assert_eq!(work.await.unwrap_err().to_string(), "SAVE_BATCH_FAILED");
    assert!(sink.finished.load(std::sync::atomic::Ordering::Acquire));
    Ok(())
}
