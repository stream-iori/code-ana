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
    capacity: Arc<worker_capacity::WorkerCapacity>,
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
            capacity: Arc::new(worker_capacity::WorkerCapacity::new(
                user.limits.max_worker_processes,
            )),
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

    pub(super) async fn reserve(&self, count: usize, cancel: &CancellationToken) -> Result<()> {
        let permits = self
            .capacity
            .reserve(count, cancel, || drop(self.take_java()))
            .await?;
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
        if self.capacity.has_waiters() {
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
