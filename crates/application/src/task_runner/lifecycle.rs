//! Daemon lifecycle, activity leases, task observation, recovery and maintenance.
use super::{
    Admission, Clock, Event, Job, TaskCompletion, TaskEventWriter, TaskReader, TaskReconciler,
    TaskRecovery, TaskRegistration, TaskWatch, Trace, diagnostics, ports, scheduler,
};
use crate::ports::repositories::{LifecycleRepository, RuntimeRepository};
use anyhow::Result;
use codeana_model::{DomainError, ErrorCode, GraphFault, RecoveryScope, TaskId};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
pub(crate) struct TaskService {
    pub(super) store: Arc<dyn RuntimeRepository>,
    pub(super) registration: Arc<dyn TaskRegistration>,
    reader: Arc<dyn TaskReader>,
    pub(super) events: Arc<dyn TaskEventWriter>,
    pub(super) completion: Arc<dyn TaskCompletion>,
    recovery: TaskReconciler,
    pub(super) jobs: Mutex<BTreeMap<TaskId, Arc<Job>>>,
    pub(super) submissions: Mutex<()>,
    pub(crate) scheduler: scheduler::Scheduler,
    status_slots: Arc<Semaphore>,
    lifecycle: Arc<Mutex<Lifecycle>>,
    pub(super) work_cancel: CancellationToken,
    shutdown: CancellationToken,
    idle_seconds: u64,
}
impl TaskService {
    pub(crate) fn new(
        store: impl RuntimeRepository
        + TaskRegistration
        + TaskReader
        + TaskEventWriter
        + TaskCompletion
        + TaskRecovery
        + 'static,
        user: &codeana_config::UserConfig,
    ) -> Result<Arc<Self>> {
        let store = Arc::new(store);
        Ok(Arc::new(Self {
            registration: store.clone(),
            reader: store.clone(),
            events: store.clone(),
            completion: store.clone(),
            recovery: TaskReconciler::new(store.clone()),
            store,
            jobs: Mutex::default(),
            submissions: Mutex::default(),
            scheduler: scheduler::Scheduler::new(
                user.limits.max_workers.unwrap_or(1),
                user.limits.max_query_tasks.unwrap_or(2),
            ),
            status_slots: Arc::new(Semaphore::new(16)),
            lifecycle: Arc::new(Mutex::new(Lifecycle {
                last_activity: Instant::now(),
                active: 0,
                reason: None,
                exit_check: Arc::new(Notify::new()),
                pending_stops: 0,
            })),
            work_cancel: CancellationToken::new(),
            shutdown: CancellationToken::new(),
            idle_seconds: if user.daemon.index_refresh.is_empty() {
                user.daemon.idle_timeout_seconds.unwrap_or(600)
            } else {
                0
            },
        }))
    }
    pub(crate) fn reconciler(&self) -> TaskReconciler {
        self.recovery.clone()
    }

    pub(crate) fn recover_unfinished(&self) -> Result<()> {
        self.reconciler().reconcile(RecoveryScope::AllUnfinished)?;
        if let Err(error) = self
            .store
            .recover(true)
            .and_then(|_| self.store.reclaim_abandoned_index_scratch())
        {
            Trace::default().event(
                "recovery_cleanup_failed",
                None,
                Clock::start(),
                serde_json::json!({"code": diagnostics::safe_id(diagnostics::error_code(&error))}),
            );
        }
        Ok(())
    }
    pub(crate) fn graph_issues(&self) -> Vec<GraphFault> {
        self.store.graph_issues()
    }
    pub fn is_draining(&self) -> bool {
        self.shutdown_reason().is_some()
    }

    pub fn shutdown_reason(&self) -> Option<ShutdownReason> {
        self.lifecycle.lock().unwrap().reason
    }

    pub fn drain(&self) {
        self.begin_shutdown(ShutdownReason::Drain);
    }

    fn begin_shutdown(&self, reason: ShutdownReason) {
        let mut state = self.lifecycle.lock().unwrap();
        let changed = state.reason.is_none()
            || state.reason == Some(ShutdownReason::Drain) && reason.cancels_work();
        let active = state.active;
        if changed {
            state.reason = Some(reason);
        }
        if reason.cancels_work() {
            // Do not let the last lease race ahead of cancellation bookkeeping.
            state.pending_stops += 1;
        } else {
            state.exit_check.notify_one();
        }
        drop(state);
        if changed {
            Trace::default().event(
                "daemon_draining",
                None,
                Clock::start(),
                serde_json::json!({"reason": reason, "active": active}),
            );
        }
    }

    pub fn cancel_all(&self, reason: ShutdownReason) {
        self.begin_shutdown(reason);
        self.work_cancel.cancel();
        for job in self.jobs.lock().unwrap().values() {
            job.control.cancel();
        }
        let mut state = self.lifecycle.lock().unwrap();
        state.pending_stops -= 1;
        state.exit_check.notify_one();
    }

    fn should_exit(&self) -> bool {
        let mut state = self.lifecycle.lock().unwrap();
        if state.active != 0 || state.pending_stops != 0 {
            return false;
        }
        if state.reason.is_some() {
            return true;
        }
        if self.idle_seconds > 0
            && state.last_activity.elapsed() >= Duration::from_secs(self.idle_seconds)
        {
            state.reason = Some(ShutdownReason::Idle);
            return true;
        }
        false
    }

    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown.clone()
    }
    pub async fn task(&self, id: &str) -> Result<ports::TaskSnapshot> {
        let permit = self
            .status_slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| DomainError::new(ErrorCode::QueueBudget, "task status"))?;
        let tasks = self.reader.clone();
        let id = TaskId::from(id);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            tasks.get(&id)
        })
        .await?
    }
    pub fn task_events(&self, id: &str, after: u64) -> Result<Vec<(u64, Event)>> {
        self.reader.events(&TaskId::from(id), after)
    }
    pub fn pin_task_replay(&self, id: &str) -> Result<codeana_storage::ReplayLease> {
        self.reader.pin_replay(id)
    }
    pub fn watch_task(&self, id: &str) -> Option<TaskWatch> {
        let job = self.jobs.lock().unwrap().get(id).cloned()?;
        job.watchers.fetch_add(1, Ordering::SeqCst);
        let events = job.events.subscribe();
        Some(TaskWatch { job, events })
    }
    pub fn touch(&self) {
        self.lifecycle.lock().unwrap().last_activity = Instant::now();
    }
    pub fn active(&self) -> usize {
        self.lifecycle.lock().unwrap().active
    }
    pub(crate) fn begin_activity(&self) -> Option<Activity> {
        let mut state = self.lifecycle.lock().unwrap();
        if state.reason.is_some() {
            return None;
        }
        state.active += 1;
        state.last_activity = Instant::now();
        Some(Activity(self.lifecycle.clone()))
    }
    pub(crate) fn begin_batch(self: &Arc<Self>) -> Result<BatchAdmission> {
        let activity = self
            .begin_activity()
            .ok_or_else(|| DomainError::new(ErrorCode::DaemonDraining, ""))?;
        Ok(BatchAdmission {
            _permit: self.scheduler.admit_batch()?,
            _activity: activity,
        })
    }
    pub(crate) fn batch_token(&self) -> CancellationToken {
        self.work_cancel.child_token()
    }
    pub(crate) fn close_query_readers(&self) {
        self.store.close_query_readers();
    }
    pub fn signal_cancel(&self, id: &str) -> bool {
        let control = self
            .jobs
            .lock()
            .unwrap()
            .get(id)
            .filter(|job| job.accepting_cancel.load(Ordering::Acquire))
            .map(|job| job.control.clone());
        if let Some(control) = control {
            control.cancel();
            return true;
        }
        false
    }
    pub fn maintenance(self: &Arc<Self>) {
        self.background_cleanup(
            Duration::from_secs(1),
            |storage| storage.reclaim_ready(),
            "index_reclaim_failed",
        );
        self.background_cleanup(
            Duration::from_secs(60),
            |storage| storage.maintain_retention(),
            "retention_failed",
        );
        self.background_cleanup(
            Duration::from_secs(60),
            |storage| storage.sweep_blobs(),
            "blob_sweep_failed",
        );
        let e = self.clone();
        let exit_check = self.lifecycle.lock().unwrap().exit_check.clone();
        tokio::spawn(async move {
            loop {
                // notify_one retains a permit even before the first poll.
                tokio::select! {
                    _ = e.shutdown.cancelled() => break,
                    _ = exit_check.notified() => {},
                    _ = tokio::time::sleep(Duration::from_secs(1)) => e.cancel_disconnected(),
                }
                if e.should_exit() {
                    e.shutdown.cancel();
                    break;
                }
            }
        });
    }
    fn cancel_disconnected(&self) {
        for j in self.jobs.lock().unwrap().values() {
            if !j.detached
                && !j.submitting.load(Ordering::SeqCst)
                && j.watchers.load(Ordering::SeqCst) == 0
                && j.disconnected.lock().unwrap().elapsed() > Duration::from_secs(10)
            {
                j.control.cancel();
            }
        }
    }
    fn background_cleanup(
        &self,
        interval: Duration,
        run: fn(&dyn LifecycleRepository) -> Result<()>,
        event: &'static str,
    ) {
        let store = self.store.clone();
        let shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    _ = tokio::time::sleep(interval) => {}
                }
                let store = store.clone();
                let result = tokio::task::spawn_blocking(move || run(store.as_ref())).await;
                if let Err(error) = result
                    .map_err(anyhow::Error::from)
                    .and_then(|result| result)
                {
                    Trace::default().event(event, None, Clock::start(),
                        serde_json::json!({"code": diagnostics::safe_id(diagnostics::error_code(&error))}));
                }
            }
        });
    }
}

pub(crate) struct BatchAdmission {
    _permit: Admission,
    _activity: Activity,
}

struct Lifecycle {
    exit_check: Arc<Notify>,
    pending_stops: usize,
    last_activity: Instant,
    active: usize,
    reason: Option<ShutdownReason>,
}

pub(crate) struct Activity(Arc<Mutex<Lifecycle>>);
impl Drop for Activity {
    fn drop(&mut self) {
        let mut state = self.0.lock().unwrap();
        state.active -= 1;
        if state.active == 0 && state.reason.is_some() {
            state.exit_check.notify_one();
        }
        state.last_activity = Instant::now();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShutdownReason {
    Idle,
    Drain,
    Stop,
    Signal,
}
impl ShutdownReason {
    fn cancels_work(self) -> bool {
        matches!(self, Self::Stop | Self::Signal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_storage::Store;
    #[test]
    fn idle_exit_and_admission_share_the_active_work_gate() {
        let home = tempfile::tempdir().unwrap();
        let runtime =
            TaskService::new(Store::open(home.path()).unwrap(), &Default::default()).unwrap();
        assert_eq!(runtime.idle_seconds, 600);
        let activity = runtime.begin_activity().unwrap();
        let backdate = || {
            runtime.lifecycle.lock().unwrap().last_activity =
                Instant::now() - Duration::from_secs(601);
        };
        backdate();
        assert!(!runtime.should_exit());
        drop(activity);
        assert!(!runtime.should_exit());
        backdate();
        assert!(runtime.should_exit());
        assert_eq!(runtime.shutdown_reason(), Some(ShutdownReason::Idle));
        assert!(runtime.begin_activity().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_wakes_before_first_poll_and_after_the_last_lease() {
        for reason in [
            ShutdownReason::Drain,
            ShutdownReason::Stop,
            ShutdownReason::Signal,
        ] {
            for busy in [true, false] {
                let home = tempfile::tempdir().unwrap();
                let runtime =
                    TaskService::new(Store::open(home.path()).unwrap(), &Default::default())
                        .unwrap();
                let lease = busy.then(|| runtime.begin_activity().unwrap());
                let now = tokio::time::Instant::now();
                if reason.cancels_work() {
                    runtime.cancel_all(reason);
                } else {
                    runtime.drain();
                }
                runtime.maintenance();
                tokio::task::yield_now().await;
                assert!(runtime.begin_activity().is_none());
                if busy {
                    assert!(!runtime.shutdown.is_cancelled());
                    drop(lease);
                }
                runtime.shutdown.cancelled().await;
                assert_eq!(tokio::time::Instant::now(), now);
                assert_eq!(runtime.batch_token().is_cancelled(), reason.cancels_work());
            }
        }
    }

    #[test]
    fn persistent_daemon_drains_then_cancels_admitted_work_on_stop() {
        let home = tempfile::tempdir().unwrap();
        let mut user = codeana_config::UserConfig::default();
        user.daemon.idle_timeout_seconds = Some(0);
        let runtime = TaskService::new(Store::open(home.path()).unwrap(), &user).unwrap();
        runtime.lifecycle.lock().unwrap().last_activity = Instant::now() - Duration::from_secs(601);
        assert!(!runtime.should_exit());
        let activity = runtime.begin_activity().unwrap();
        runtime.drain();
        assert!(runtime.begin_batch().is_err());
        assert!(!runtime.batch_token().is_cancelled());
        runtime.cancel_all(ShutdownReason::Stop);
        assert!(runtime.batch_token().is_cancelled());
        assert!(!runtime.should_exit());
        drop(activity);
        assert!(runtime.should_exit());
        assert_eq!(runtime.shutdown_reason(), Some(ShutdownReason::Stop));
    }
}
