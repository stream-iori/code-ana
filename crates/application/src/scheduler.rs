//! Independently bounded capture, analysis, interactive reads and maintenance.
use super::*;

#[derive(Clone, Copy)]
enum Lane {
    Analysis,
    Query,
    Maintenance,
}
impl Lane {
    fn of(command: &TaskCommand) -> Self {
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
    pub(super) fn of(req: &Request) -> Self {
        if !req.background
            && req.cursor.is_empty()
            && req.max_records <= 100
            && req.max_output_bytes <= 128 * 1024
            && (matches!(
                req.operation,
                Operation::Resolve | Operation::CallSites | Operation::Source
            ) || req.operation == Operation::Calls && req.depth <= 1)
        {
            Self::Short
        } else {
            Self::Heavy
        }
    }
}

pub(super) struct Scheduler {
    queues: [Arc<Semaphore>; 3],
    slots: [Arc<Semaphore>; 3],
    heavy_queue: Arc<Semaphore>,
    heavy_slots: Arc<Semaphore>,
    capture: Arc<Semaphore>,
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
    _slot: OwnedSemaphorePermit,
    _heavy: Option<OwnedSemaphorePermit>,
    _short: Option<ReadPressure>,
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
            queues: std::array::from_fn(|_| Arc::new(Semaphore::new(8))),
            slots: [workers, queries, 1].map(|n| Arc::new(Semaphore::new(n))),
            heavy_queue: Arc::new(Semaphore::new(4)),
            heavy_slots: Arc::new(Semaphore::new(queries.saturating_sub(1).max(1))),
            capture: Arc::new(Semaphore::new(1)),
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

    pub(super) fn admit(&self, command: &TaskCommand, class: QueryClass) -> Result<Admission> {
        let lane = Lane::of(command);
        let heavy = match (lane, class) {
            (Lane::Query, QueryClass::Heavy) => Some(Self::admit_slot(&self.heavy_queue)?),
            _ => None,
        };
        Ok(Admission {
            _queue: Self::admit_slot(&self.queues[lane.index()])?,
            _heavy: heavy,
        })
    }

    pub(super) fn admit_batch(&self) -> Result<OwnedSemaphorePermit> {
        Self::admit_slot(&self.queues[Lane::Query.index()])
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
        let slot = Self::acquire(self.slots[Lane::Analysis.index()].clone(), cancel).await?;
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
        let short = (class == QueryClass::Short).then(|| ReadPressure::enter(&self.read_pressure));
        let heavy = if class == QueryClass::Heavy {
            Some(Self::acquire(self.heavy_slots.clone(), cancel).await?)
        } else {
            None
        };
        let slot = Self::acquire(self.slots[Lane::Query.index()].clone(), cancel).await?;
        Ok(QueryPermits {
            _slot: slot,
            _heavy: heavy,
            _short: short,
        })
    }

    pub(super) async fn execute(
        &self,
        command: &TaskCommand,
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
                Some(Self::acquire(self.slots[Lane::Maintenance.index()].clone(), cancel).await?),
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

    #[tokio::test]
    async fn heavy_work_leaves_one_read_slot_and_has_a_cancelable_queue() -> Result<()> {
        let scheduler = Scheduler::new(1, 2);
        let token = CancellationToken::new();
        let _heavy = scheduler.query(QueryClass::Heavy, &token).await?;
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
        assert_eq!(scheduler.read_pressure().load(Ordering::Relaxed), 1);
        stopped.cancel();
        assert!(pending.await.is_err());
        drop(short);
        assert_eq!(scheduler.read_pressure().load(Ordering::Relaxed), 0);
        Ok(())
    }

    #[test]
    fn bulk_admission_cannot_fill_the_read_queue() -> Result<()> {
        let request = Request {
            operation: Operation::Trace,
            ..Default::default()
        };
        let command = TaskCommand::try_from(&request)?;
        let scheduler = Scheduler::new(1, 2);
        let _bulk = (0..4)
            .map(|_| scheduler.admit(&command, QueryClass::Heavy))
            .collect::<Result<Vec<_>>>()?;
        assert!(scheduler.admit(&command, QueryClass::Heavy).is_err());
        assert!(scheduler.admit_batch().is_ok());
        Ok(())
    }
}
