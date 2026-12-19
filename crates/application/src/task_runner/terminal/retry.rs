//! Retry only the catalog write. The decision and the checkpoint lease survive retries.
use super::{Clock, Submission, TaskService, TerminalDecision, diagnostics};
use codeana_model::now;
use std::sync::Arc;
use std::time::Duration;

pub(super) async fn persist(
    mut decision: TerminalDecision,
    runtime: &Arc<TaskService>,
    submission: &Arc<Submission>,
) -> Option<TerminalDecision> {
    let mut delay = Duration::from_millis(50);
    let mut attempts = 0u64;
    let mut first = None;
    loop {
        let owner = submission.clone();
        let service = runtime.clone();
        let write = tokio::task::spawn_blocking(move || {
            let result = owner
                .job
                .trace
                .clone()
                .sync(|| decision.persist(&service, &owner));
            (decision, result)
        })
        .await;
        let error = match write {
            Ok((saved, Ok(()))) => return Some(saved),
            Ok((retry, Err(error))) => {
                decision = retry;
                error
            }
            Err(error) => {
                decision = TerminalDecision::failure(anyhow::anyhow!(error.to_string()));
                error.into()
            }
        };
        attempts += 1;
        let first = first.get_or_insert_with(now);
        if attempts.is_power_of_two() || runtime.is_draining() {
            eprintln!("task persistence failed: {}: {error}", submission.id);
            submission.job.trace.event(
                "terminal_retry",
                Some("persist_events"),
                Clock::start(),
                serde_json::json!({
                    "attempts": attempts,
                    "first_failure": first,
                    "code": diagnostics::safe_id(diagnostics::error_code(&error)),
                }),
            );
        }
        if runtime.is_draining() {
            return None;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(2));
    }
}
