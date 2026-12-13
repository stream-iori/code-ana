//! Owns worker policy and the healthy Java process pool. No task registry or graph store.
use super::*;
pub(super) struct UnitLaunch<'a> {
    pub capture: &'a Capture,
    pub manifest: &'a Manifest,
    pub input: &'a crate::analysis_unit::PreparedInput,
    pub cancel: &'a CancellationToken,
    pub unit: &'a AnalysisUnitId,
    pub deadline: Option<Instant>,
    pub previous: &'a [SourceUnit],
    pub baseline: &'a str,
}
pub(super) struct StartedUnit {
    pub worker: worker::Worker,
    pub pool_key: Option<String>,
}
pub(super) struct IdleJava {
    pub key: String,
    pub revision: String,
    id: String,
    pub worker: worker::Worker,
}
#[derive(Clone)]
pub(super) struct WorkerService {
    sampler: Arc<worker_budget::Sampler>,
    budget: Option<Arc<worker_budget::Budget>>,
    slots: Arc<Semaphore>,
    waiting: Arc<AtomicUsize>,
    reservation: Arc<Mutex<Option<OwnedSemaphorePermit>>>,
    isolated: bool,
    home: PathBuf,
    mock: Option<PathBuf>,
    user: codeana_config::UserConfig,
    idle_java: Arc<Mutex<Option<IdleJava>>>,
    pub(super) diagnostics: Option<worker_diagnostics::Incoming>,
}
impl WorkerService {
    pub(super) fn new(
        home: PathBuf,
        mock: Option<PathBuf>,
        user: codeana_config::UserConfig,
    ) -> Self {
        Self {
            sampler: Arc::default(),
            budget: None,
            slots: Arc::new(Semaphore::new(
                user.limits.max_worker_processes.unwrap_or(16),
            )),
            waiting: Arc::default(),
            reservation: Arc::default(),
            isolated: false,
            home,
            mock,
            user,
            idle_java: Arc::new(Mutex::new(None)),
            diagnostics: None,
        }
    }
    pub(super) fn track(
        &mut self,
        cancel: &CancellationToken,
        fence: Option<Arc<PublicationFence>>,
    ) {
        self.budget = self
            .user
            .limits
            .max_task_rss_bytes
            .map(|limit| self.sampler.track(limit, cancel.clone(), fence));
    }
    pub(super) fn check_budget(&self) -> Result<()> {
        if let Some(budget) = &self.budget {
            budget.check()?;
        }
        Ok(())
    }
    pub(super) fn scoped(&self) -> Self {
        Self {
            reservation: Arc::default(),
            ..self.clone()
        }
    }

    // Tokio queues acquire_many in FIFO order. A waiter never holds a partial
    // set of running units while waiting for the remainder of its reservation.
    pub(super) async fn reserve(&self, count: usize, cancel: &CancellationToken) -> Result<()> {
        use codeana_contracts::diagnostics::{self, Clock};
        let limit = self.user.limits.max_worker_processes.unwrap_or(16);
        let clock = Clock::start();
        if count > limit {
            diagnostics::current().event(
                "worker_process_limit",
                Some("admission"),
                clock,
                serde_json::json!({"requested":count,"limit":limit}),
            );
            bail!(DomainError::new(
                ErrorCode::WorkerProcessLimit,
                format!("requested={count} limit={limit}")
            ));
        }
        struct Wait<'a>(&'a AtomicUsize);
        impl Drop for Wait<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.waiting.fetch_add(1, Ordering::SeqCst);
        let _waiting = Wait(&self.waiting);
        if self.slots.available_permits() < count || self.waiting.load(Ordering::SeqCst) > 1 {
            drop(self.take_java());
        }
        let permits = tokio::select! {
            biased;
            _=cancel.cancelled()=>bail!(DomainError::new(ErrorCode::Cancelled,"waiting for worker processes")),
            result=self.slots.clone().acquire_many_owned(count as u32)=>result?,
        };
        diagnostics::current().event(
            "worker_reservation",
            Some("admission"),
            clock,
            serde_json::json!({"requested":count,"limit":limit,"available":self.slots.available_permits()}),
        );
        *self.reservation.lock().unwrap() = Some(permits);
        Ok(())
    }

    fn slot(&self) -> Result<OwnedSemaphorePermit> {
        self.reservation
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|p| p.split(1))
            .context("worker reservation exhausted")
    }

    /// Launch a fresh worker or rebind the Java worker for this project and baseline.
    pub(super) async fn launch(&self, request: UnitLaunch<'_>) -> Result<StartedUnit> {
        let UnitLaunch {
            capture,
            manifest,
            input,
            cancel,
            unit,
            deadline,
            previous,
            baseline,
        } = request;
        ensure!(
            input.fixtures() == self.mock_fixtures(),
            "WORKER_FIXTURE_POLICY_MISMATCH"
        );
        let pool_key = input.java().map(|p| {
            digest(&(
                &capture.target,
                &capture.effective.semantic_digest,
                &p.library,
                &p.config.toolchain_digest,
                &p.config.semantic_identity,
                p.config.native_heap_bytes,
            ))
        });
        let launch = worker::LaunchSpec {
            budget: self.budget.clone(),
            slot: self.slot()?,
            fixtures: input.fixtures(),
            language: input.language(),
            checkout: &capture.root,
            manifest,
            inputs: crate::supervisor::InputLease::new(capture, input.directories()),
            publication: crate::analysis_unit::publication(capture, input.backend(), previous),
            diagnostics: self.diagnostics.as_ref(),
        };
        if let Some(key) = pool_key.as_ref()
            && self.can_keep_java()
            && let Some(mut idle) = self.take_java()
        {
            if idle.key == *key && idle.revision == baseline && idle.worker.alive().unwrap_or(false)
            {
                let rebind = codeana_contracts::diagnostics::Clock::start();
                let discovered = idle.worker.rediscover(launch, cancel, unit, deadline).await;
                codeana_contracts::diagnostics::current().phase("java_worker_rebind", rebind);
                if let Err(error) = discovered {
                    if let Err(cleanup) = idle.worker.shutdown().await {
                        eprintln!("java_rediscover_cleanup_warning: {cleanup:#}");
                    }
                    return Err(error);
                }
                return Ok(StartedUnit {
                    worker: idle.worker,
                    pool_key,
                });
            }
            if let Err(cleanup) = idle.worker.shutdown().await {
                eprintln!("java_idle_cleanup_warning: {cleanup:#}");
            }
        }
        let worker = worker::Worker::start_language(launch, cancel, unit, deadline).await?;
        Ok(StartedUnit { worker, pool_key })
    }
    pub(super) fn is_mock(&self) -> bool {
        self.mock.is_some()
    }
    pub(super) fn isolated(&self) -> Self {
        Self {
            isolated: true,
            ..self.scoped()
        }
    }
    pub(super) fn mock_fixtures(&self) -> Option<&Path> {
        self.mock.as_deref()
    }
    pub(super) fn java_toolchain(
        &self,
        effective: &codeana_config::Effective,
    ) -> Result<java::ToolchainEvidence> {
        java::toolchain_evidence(&self.user, effective)
    }
    pub(super) fn java_available(&self) -> bool {
        java::installed_library().is_ok()
    }
    pub(super) fn can_keep_java(&self) -> bool {
        !self.isolated && !self.is_mock() && self.user.daemon.java_warm_workers.unwrap_or(true)
    }
    fn take_java(&self) -> Option<IdleJava> {
        self.idle_java.lock().unwrap().take()
    }
    pub(super) async fn close_idle(&self) {
        let idle = self.take_java();
        if let Some(mut idle) = idle
            && let Err(error) = idle.worker.shutdown().await
        {
            use codeana_contracts::diagnostics::{self, Clock, Trace};
            Trace::default().event("worker_shutdown_failed", None, Clock::start(),
                serde_json::json!({"backend":"java", "code": diagnostics::safe_id(diagnostics::error_code(&error))}));
        }
    }

    pub(super) fn keep_java(&self, key: String, revision: String, worker: worker::Worker) {
        let id = new_id("idle-java");
        let mut idle = self.idle_java.lock().unwrap();
        if self.waiting.load(Ordering::SeqCst) > 0 {
            return;
        }
        *idle = Some(IdleJava {
            key,
            revision,
            id: id.clone(),
            worker,
        });
        drop(idle);
        let pool = self.idle_java.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let mut pool = pool.lock().unwrap();
            if pool.as_ref().is_some_and(|item| item.id == id) {
                pool.take();
            }
        });
    }
    pub(super) fn parallel_units(&self) -> usize {
        self.user.limits.max_parallel_units.unwrap_or(1)
    }
    pub(super) async fn prepare_java(
        &self,
        captured: Capture,
        cache: java::Toolchains,
    ) -> Result<java::PreparedJava> {
        let user = self.user.clone();
        let home = self.home.clone();
        let trace = codeana_contracts::diagnostics::current();
        tokio::task::spawn_blocking(move || {
            trace.sync(|| java::prepare(&captured, &user, &home, &cache))
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn stability_zero_units_and_cancelled_wait_do_not_leak_slots() -> Result<()> {
        let service = WorkerService::new(PathBuf::new(), None, Default::default());
        let cancel = CancellationToken::new();
        let all = service.scoped();
        all.reserve(16, &cancel).await?;
        let empty = service.scoped();
        empty.reserve(0, &cancel).await?;
        assert!(empty.slot().is_err());
        let stopped = cancel.child_token();
        stopped.cancel();
        let err = service.isolated().reserve(1, &stopped).await.unwrap_err();
        assert_eq!(
            codeana_contracts::diagnostics::error_code(&err),
            "CANCELLED"
        );
        drop(all);
        assert_eq!(service.slots.available_permits(), 16);
        Ok(())
    }

    #[tokio::test]
    async fn process_reservations_are_atomic_fifo_and_cancelable() -> Result<()> {
        let mut user = codeana_config::UserConfig::default();
        user.limits.max_worker_processes = Some(3);
        let service = WorkerService::new(PathBuf::new(), None, user);
        let cancel = CancellationToken::new();
        assert!(
            service
                .reserve(4, &cancel)
                .await
                .unwrap_err()
                .to_string()
                .contains("WORKER_PROCESS_LIMIT")
        );
        let first = service.scoped();
        first.reserve(2, &cancel).await?;
        let slot = first.slot()?;
        let second = service.scoped();
        let stopped = cancel.child_token();
        let future = second.reserve(2, &stopped);
        tokio::pin!(future);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut future)
                .await
                .is_err()
        );
        let last = service.isolated();
        let next = last.reserve(1, &cancel);
        tokio::pin!(next);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut next)
                .await
                .is_err()
        );
        stopped.cancel();
        assert!(future.await.is_err());
        next.await?;
        assert_eq!(service.slots.available_permits(), 0);
        drop(first);
        assert_eq!(service.slots.available_permits(), 1);
        drop(slot);
        assert_eq!(service.slots.available_permits(), 2);
        Ok(())
    }
}
