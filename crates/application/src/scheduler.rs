//! Independently bounded capture, analysis, interactive reads and maintenance.
use super::BoundCommand;
use anyhow::{Result, ensure};
use codeana_contracts::diagnostics::{self, Clock};
use codeana_model::{DomainError, ErrorCode, Operation, TaskInput};
use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::Notify;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

const LANE_ADMISSION: usize = 8;
const BULK_QUERY_ADMISSION: usize = 4;

#[derive(Clone, Copy)]
enum Lane {
    Analysis,
    Query,
    Maintenance,
}
impl Lane {
    fn of(command: &BoundCommand) -> Self {
        if command.requires_analysis() {
            Self::Analysis
        } else if command.requires_writer() {
            Self::Maintenance
        } else {
            Self::Query
        }
    }
    fn index(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum QueryClass {
    Short,
    Heavy,
}
impl QueryClass {
    fn index(self) -> usize {
        self as usize
    }
    fn label(self) -> &'static str {
        match self {
            Self::Short => "short",
            Self::Heavy => "bulk",
        }
    }

    pub(super) fn of(req: &TaskInput) -> Self {
        if !req.background
            && req.cursor.is_empty()
            && req.worktree_source.is_none()
            && req.command.max_records <= 100
            && req.command.max_output_bytes <= 128 * 1024
            && (matches!(
                req.command.operation,
                Operation::Resolve | Operation::CallSites | Operation::Source
            ) || req.command.operation == Operation::Calls && req.command.depth <= 1)
        {
            Self::Short
        } else {
            Self::Heavy
        }
    }
}

pub(super) struct Scheduler {
    queues: [Arc<Semaphore>; 3],
    analysis_slots: Arc<Semaphore>,
    maintenance_slot: Arc<Semaphore>,
    heavy_queue: Arc<Semaphore>,
    query_slots: Arc<QuerySlots>,
    capture: Arc<Semaphore>,
    lookups: Arc<Semaphore>,
    submissions: Arc<Semaphore>,
    read_pressure: Arc<AtomicUsize>,
    worktrees: Mutex<BTreeMap<String, Weak<Semaphore>>>,
    writers: Mutex<BTreeMap<String, Weak<Semaphore>>>,
    projects: Mutex<BTreeMap<String, Weak<Semaphore>>>,
}

pub(super) struct Admission {
    _queue: OwnedSemaphorePermit,
    _heavy: Option<OwnedSemaphorePermit>,
}

pub(super) struct AnalysisPermits {
    _project: OwnedSemaphorePermit,
    _slot: OwnedSemaphorePermit,
}

pub(super) struct ExecutionPermits {
    _writer: Option<OwnedSemaphorePermit>,
    _slot: Option<OwnedSemaphorePermit>,
    _query: Option<QueryPermits>,
}

pub(super) struct QueryPermits {
    _slot: QuerySlot,
    _pressure: ReadPressure,
}

struct QuerySlots {
    capacity: usize,
    state: Mutex<QuerySlotState>,
}

#[derive(Default)]
struct QuerySlotState {
    running: [usize; 2],
    waiting: [VecDeque<Arc<Notify>>; 2],
}

impl QuerySlotState {
    fn wake(&self) {
        for next in self.waiting.iter().filter_map(VecDeque::front) {
            next.notify_one();
        }
    }
}

struct QueryWaiter {
    slots: Arc<QuerySlots>,
    class: QueryClass,
    ready: Arc<Notify>,
    queued: bool,
}

impl Drop for QueryWaiter {
    fn drop(&mut self) {
        if self.queued {
            let mut state = self.slots.state.lock().unwrap();
            state.waiting[self.class.index()].retain(|entry| !Arc::ptr_eq(entry, &self.ready));
            state.wake();
        }
    }
}

struct QuerySlot {
    slots: Arc<QuerySlots>,
    class: QueryClass,
}

impl Drop for QuerySlot {
    fn drop(&mut self) {
        let mut state = self.slots.state.lock().unwrap();
        state.running[self.class.index()] -= 1;
        state.wake();
    }
}

impl QuerySlots {
    async fn acquire(
        self: &Arc<Self>,
        class: QueryClass,
        cancel: &CancellationToken,
    ) -> Result<QuerySlot> {
        let index = class.index();
        let ready = Arc::new(Notify::new());
        self.state.lock().unwrap().waiting[index].push_back(ready.clone());
        let mut waiter = QueryWaiter {
            slots: self.clone(),
            class,
            ready,
            queued: true,
        };
        loop {
            ensure!(
                !cancel.is_cancelled(),
                DomainError::new(ErrorCode::Cancelled, "")
            );
            {
                let mut state = self.state.lock().unwrap();
                let is_next = state.waiting[index]
                    .front()
                    .is_some_and(|next| Arc::ptr_eq(next, &waiter.ready));
                let can_run = state.running.iter().sum::<usize>() < self.capacity
                    && (class == QueryClass::Short
                        || (state.waiting[QueryClass::Short.index()].is_empty()
                            && state.running[index] < self.capacity.saturating_sub(1).max(1)));
                if is_next && can_run {
                    state.waiting[index].pop_front();
                    state.running[index] += 1;
                    waiter.queued = false;
                    state.wake();
                    return Ok(QuerySlot {
                        slots: self.clone(),
                        class,
                    });
                }
            }
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(DomainError::new(ErrorCode::Cancelled, "").into()),
                _ = waiter.ready.notified() => {}
            }
        }
    }
}

struct ReadPressure(Arc<AtomicUsize>);
impl ReadPressure {
    fn enter(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter.clone())
    }
}
impl Drop for ReadPressure {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Scheduler {
    pub(super) fn new(workers: usize, queries: usize) -> Self {
        Self {
            queues: std::array::from_fn(|_| Arc::new(Semaphore::new(LANE_ADMISSION))),
            analysis_slots: Arc::new(Semaphore::new(workers)),
            maintenance_slot: Arc::new(Semaphore::new(1)),
            heavy_queue: Arc::new(Semaphore::new(BULK_QUERY_ADMISSION)),
            query_slots: Arc::new(QuerySlots {
                capacity: queries,
                state: Mutex::default(),
            }),
            capture: Arc::new(Semaphore::new(1)),
            lookups: Arc::new(Semaphore::new(16)),
            submissions: Arc::new(Semaphore::new(16)),
            read_pressure: Arc::default(),
            worktrees: Mutex::default(),
            writers: Mutex::default(),
            projects: Mutex::default(),
        }
    }

    fn admit_slot(gate: &Arc<Semaphore>) -> Result<OwnedSemaphorePermit> {
        gate.clone()
            .try_acquire_owned()
            .map_err(|_| DomainError::new(ErrorCode::QueueBudget, "").into())
    }

    pub(super) fn admit(&self, command: &BoundCommand, class: QueryClass) -> Result<Admission> {
        self.admit_lane(Lane::of(command), class)
    }

    fn admit_lane(&self, lane: Lane, class: QueryClass) -> Result<Admission> {
        let admitted = (|| {
            let heavy = match (lane, class) {
                (Lane::Query, QueryClass::Heavy) => Some(Self::admit_slot(&self.heavy_queue)?),
                _ => None,
            };
            Ok(Admission {
                _queue: Self::admit_slot(&self.queues[lane.index()])?,
                _heavy: heavy,
            })
        })();
        if matches!(lane, Lane::Query) && (diagnostics::detailed() || admitted.is_err()) {
            diagnostics::current().event(
                "query_admission",
                None,
                Clock::start(),
                serde_json::json!({
                    "class": class.label(),
                    "admitted": admitted.is_ok(),
                    "in_flight": LANE_ADMISSION - self.queues[Lane::Query.index()].available_permits(),
                    "bulk_in_flight": BULK_QUERY_ADMISSION - self.heavy_queue.available_permits(),
                }),
            );
        }
        admitted
    }

    pub(super) fn admit_batch(&self) -> Result<Admission> {
        self.admit_query(QueryClass::Heavy)
    }

    pub(super) fn admit_query(&self, class: QueryClass) -> Result<Admission> {
        self.admit_lane(Lane::Query, class)
    }

    pub(super) fn admit_lookup(&self) -> Result<OwnedSemaphorePermit> {
        Self::admit_slot(&self.lookups)
    }

    pub(super) fn admit_submission(&self) -> Result<OwnedSemaphorePermit> {
        Self::admit_slot(&self.submissions)
    }

    pub(super) fn read_pressure(&self) -> Arc<AtomicUsize> {
        self.read_pressure.clone()
    }

    fn gate(map: &Mutex<BTreeMap<String, Weak<Semaphore>>>, key: String) -> Arc<Semaphore> {
        let mut gates = map.lock().unwrap();
        gates.retain(|_, gate| gate.strong_count() > 0);
        if let Some(gate) = gates.get(&key).and_then(Weak::upgrade) {
            return gate;
        }
        let gate = Arc::new(Semaphore::new(1));
        gates.insert(key, Arc::downgrade(&gate));
        gate
    }
    async fn acquire(
        gate: Arc<Semaphore>,
        cancel: &CancellationToken,
    ) -> Result<OwnedSemaphorePermit> {
        tokio::select! { biased;
            _ = cancel.cancelled() => Err(DomainError::new(ErrorCode::Cancelled, "").into()),
            permit = gate.acquire_owned() => Ok(permit?),
        }
    }

    pub(super) fn try_refresh(&self, path: &str) -> Option<OwnedSemaphorePermit> {
        Self::gate(&self.worktrees, path.to_owned())
            .try_acquire_owned()
            .ok()
    }

    pub(super) async fn refresh(
        &self,
        path: String,
        cancel: &CancellationToken,
    ) -> Result<OwnedSemaphorePermit> {
        Self::acquire(Self::gate(&self.worktrees, path), cancel).await
    }

    pub(super) async fn capture(&self, cancel: &CancellationToken) -> Result<OwnedSemaphorePermit> {
        Self::acquire(self.capture.clone(), cancel).await
    }

    /// Waiters for one project must not occupy every analysis slot.
    pub(super) async fn analysis(
        &self,
        project: String,
        cancel: &CancellationToken,
    ) -> Result<AnalysisPermits> {
        let project = Self::acquire(Self::gate(&self.projects, project), cancel).await?;
        let slot = Self::acquire(self.analysis_slots.clone(), cancel).await?;
        Ok(AnalysisPermits {
            _project: project,
            _slot: slot,
        })
    }

    pub(super) async fn query(
        &self,
        class: QueryClass,
        cancel: &CancellationToken,
    ) -> Result<QueryPermits> {
        let pressure = ReadPressure::enter(&self.read_pressure);
        let queued = diagnostics::detailed().then(Clock::start);
        let slot = self.query_slots.acquire(class, cancel).await?;
        if let Some(queued) = queued {
            let [short, bulk] = self.query_slots.state.lock().unwrap().running;
            diagnostics::current().event(
                "query_execution",
                None,
                queued,
                serde_json::json!({
                    "class": class.label(),
                    "query_slots": self.query_slots.capacity,
                    "short_running": short,
                    "bulk_running": bulk,
                }),
            );
        }
        Ok(QueryPermits {
            _slot: slot,
            _pressure: pressure,
        })
    }

    pub(super) async fn execute(
        &self,
        command: &BoundCommand,
        target: String,
        class: QueryClass,
        cancel: &CancellationToken,
    ) -> Result<ExecutionPermits> {
        let writer = if command.requires_writer() {
            Some(Self::acquire(Self::gate(&self.writers, target), cancel).await?)
        } else {
            None
        };
        let (slot, query) = match Lane::of(command) {
            Lane::Analysis => (None, None),
            Lane::Query => (None, Some(self.query(class, cancel).await?)),
            Lane::Maintenance => (
                Some(Self::acquire(self.maintenance_slot.clone(), cancel).await?),
                None,
            ),
        };
        Ok(ExecutionPermits {
            _writer: writer,
            _slot: slot,
            _query: query,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query_service;
    use std::time::Duration;
    use std::{
        future::Future,
        pin::Pin,
        task::{Context, Poll, Waker},
    };

    fn poll_once<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(Waker::noop()))
    }

    #[tokio::test]
    async fn heavy_work_leaves_one_read_slot_and_has_a_cancelable_queue() -> Result<()> {
        let scheduler = Scheduler::new(1, 2);
        let token = CancellationToken::new();
        let heavy = scheduler.query(QueryClass::Heavy, &token).await?;
        let stopped = token.child_token();
        let pending = scheduler.query(QueryClass::Heavy, &stopped);
        tokio::pin!(pending);
        assert!(
            tokio::time::timeout(Duration::from_millis(10), &mut pending)
                .await
                .is_err()
        );
        let short = tokio::time::timeout(
            Duration::from_secs(1),
            scheduler.query(QueryClass::Short, &token),
        )
        .await??;
        assert_eq!(scheduler.read_pressure().load(Ordering::Relaxed), 3);
        stopped.cancel();
        assert!(pending.await.is_err());
        drop(short);
        assert_eq!(scheduler.read_pressure().load(Ordering::Relaxed), 1);
        drop(heavy);
        assert_eq!(scheduler.read_pressure().load(Ordering::Relaxed), 0);
        Ok(())
    }

    #[test]
    fn bulk_admission_cannot_fill_the_read_queue() -> Result<()> {
        let request = TaskInput {
            command: codeana_model::OperationArgs {
                operation: Operation::Trace,
                target: "callee".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let command = BoundCommand::bind(&request, query_service::Route::compile)?;
        let scheduler = Scheduler::new(1, 2);
        let _bulk = (0..3)
            .map(|_| scheduler.admit(&command, QueryClass::Heavy))
            .collect::<Result<Vec<_>>>()?;
        let _batch = scheduler.admit_batch()?;
        assert!(scheduler.admit(&command, QueryClass::Heavy).is_err());
        assert!(scheduler.admit_batch().is_err());
        assert!(scheduler.admit(&command, QueryClass::Short).is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn single_slot_serves_waiting_short_reads_first_and_removes_dropped_waiters() -> Result<()>
    {
        let scheduler = Scheduler::new(1, 1);
        let token = CancellationToken::new();
        let running = scheduler.query(QueryClass::Heavy, &token).await?;
        let mut first = Box::pin(scheduler.query(QueryClass::Heavy, &token));
        let mut dropped = Box::pin(scheduler.query(QueryClass::Short, &token));
        let mut short = Box::pin(scheduler.query(QueryClass::Short, &token));
        assert!(poll_once(first.as_mut()).is_pending());
        assert!(poll_once(dropped.as_mut()).is_pending());
        assert!(poll_once(short.as_mut()).is_pending());
        drop(dropped);
        drop(running);
        assert!(poll_once(first.as_mut()).is_pending());
        drop(short.await?);
        drop(first.await?);
        Ok(())
    }

    #[tokio::test]
    async fn three_slots_allow_two_bulk_readers_at_once() -> Result<()> {
        let scheduler = Scheduler::new(1, 3);
        let token = CancellationToken::new();
        let _first = scheduler.query(QueryClass::Heavy, &token).await?;
        let _second = scheduler.query(QueryClass::Heavy, &token).await?;
        let mut heavy = Box::pin(scheduler.query(QueryClass::Heavy, &token));
        assert!(poll_once(heavy.as_mut()).is_pending());
        let mut short = Box::pin(scheduler.query(QueryClass::Short, &token));
        assert!(poll_once(short.as_mut()).is_ready());
        Ok(())
    }
}
