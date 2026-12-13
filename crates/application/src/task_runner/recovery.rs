//! Recover durable results through the task repository without access to live jobs.
use super::*;

#[derive(Clone)]
pub(crate) struct TaskReconciler {
    tasks: Arc<dyn TaskRepository>,
}

impl TaskReconciler {
    pub(super) fn new(tasks: Arc<dyn TaskRepository>) -> Self {
        Self { tasks }
    }

    pub(crate) fn reconcile_pending(&self) -> Result<()> {
        self.reconcile(RecoveryScope::PendingOnly)
    }

    pub(super) fn reconcile(&self, scope: RecoveryScope) -> Result<()> {
        for (id, published) in self.tasks.unfinished(scope)? {
            let mut result = if let Some(rev) = published {
                Trace::default()
                    .task(id.as_str())
                    .revision(&rev.revision)
                    .event(
                        "post_publication_interrupted",
                        Some("recovery"),
                        Clock::start(),
                        serde_json::json!({"cause": ErrorCode::DaemonRestarted.as_str()}),
                    );
                terminal::recovered_publication(
                    &rev,
                    ErrorCode::DaemonRestarted,
                    "Recovered durable publication; output was not delivered",
                )
            } else {
                TaskResult::failure("DAEMON_RESTARTED", "Task interrupted before publication", 1)
            };
            result.gate = GateState::Unknown;
            result.report = ReportState::Unknown;
            self.tasks
                .finish(&id, &result, &[], &Event::result(&result))?;
        }
        Ok(())
    }
}
