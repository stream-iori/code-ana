use super::*;

use crate::worker_service::WorkerService;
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
    let store = codeana_storage::Store::open(home.path())?;
    let checkpoint = Arc::new(store.index_checkpoint("target", "checkout")?);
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
    let task = task(store);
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

fn task(store: codeana_storage::Store) -> IndexTask {
    let task = crate::task_runner::TaskContext::for_test(Arc::new(store.clone()));
    let task = IndexTask {
        index: IndexService::new(IndexAdapter(store.clone())),
        worktree: Arc::new(IndexAdapter(store.clone())),
        task,
        workers: Arc::new(WorkerService::new(
            store.home.clone(),
            None,
            Default::default(),
        )),
        reports: crate::reports::ReportService::new(store),
    };
    task
}

#[tokio::test]
async fn checkpoint_failure_waits_for_the_analysis_to_release_its_writer() -> Result<()> {
    let home = tempfile::tempdir()?;
    let store = codeana_storage::Store::open(home.path())?;
    let checkpoint = Arc::new(store.index_checkpoint("target", "checkout")?);
    let attempt = CancellationToken::new();
    let mut joined = false;
    let writer = async {
        attempt.cancelled().await;
        tokio::task::spawn_blocking(|| ()).await?;
        joined = true;
        Err::<(), _>(anyhow::anyhow!("interrupted"))
    };
    let error = task(store)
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
