//! Periodic worktree refresh timers tied to daemon shutdown.
use super::{task_execution, task_runner};
use codeana_model::{Operation, TaskInput, key, new_id};
use std::sync::Arc;
use std::time::Duration;

pub(super) fn start(
    entries: &[codeana_config::IndexRefresh],
    runtime: &Arc<task_runner::TaskService>,
    execution: &task_execution::TaskExecution,
) {
    for entry in entries {
        let entry = entry.clone();
        let runtime = runtime.clone();
        let execution = execution.clone();
        tokio::spawn(async move {
            let shutdown = runtime.shutdown_token();
            let Some(mut timer) = refresh_interval(Duration::from_secs(entry.interval_seconds))
            else {
                return;
            };
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = timer.tick() => {}
                }
                if runtime.is_draining() {
                    break;
                }
                let request = TaskInput {
                    project: entry.project.clone(),
                    request_id: new_id("periodic-index").into(),
                    background: true,
                    command: codeana_model::OperationArgs {
                        operation: Operation::Index,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let trace = codeana_contracts::diagnostics::Trace::incoming(
                    None,
                    "index",
                    request.request_id.as_str(),
                );
                if let Err(error) = trace
                    .clone()
                    .scope(task_runner::TaskRunner::submit(
                        runtime.clone(),
                        execution.clone(),
                        request,
                        true,
                    ))
                    .await
                {
                    trace.event("index_refresh_failed", None,
                            codeana_contracts::diagnostics::Clock::start(), serde_json::json!({
                                "worktree": key("worktree_path", &[&entry.project]),
                                "code": codeana_contracts::diagnostics::safe_id(codeana_contracts::diagnostics::error_code(&error))
                            }));
                }
            }
        });
    }
}

fn refresh_interval(period: Duration) -> Option<tokio::time::Interval> {
    let first = tokio::time::Instant::now().checked_add(period)?;
    let mut timer = tokio::time::interval_at(first, period);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    Some(timer)
}

#[cfg(test)]
mod refresh_tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn timer_waits_one_interval_and_skips_missed_checks() {
        let start = tokio::time::Instant::now();
        let mut ticks = refresh_interval(Duration::from_secs(10)).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(9), ticks.tick())
                .await
                .is_err()
        );
        assert_eq!(ticks.tick().await, start + Duration::from_secs(10));
        tokio::time::advance(Duration::from_secs(25)).await;
        ticks.tick().await;
        assert!(
            tokio::time::timeout(Duration::from_secs(4), ticks.tick())
                .await
                .is_err()
        );
        assert_eq!(ticks.tick().await, start + Duration::from_secs(40));
    }
}
