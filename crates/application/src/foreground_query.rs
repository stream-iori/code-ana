//! Foreground query admission, execution and delivery.
use super::*;
use codeana_contracts::diagnostics::{self, Clock, Trace};
use scheduler::QueryClass;
use task_runner::{TaskService, bind_request, enforce_strict, task_duration, task_failure};

pub(super) async fn direct_query(
    runtime: &Arc<TaskService>,
    execution: &crate::task_execution::TaskExecution,
    req: Request,
    cancel: CancellationToken,
) -> Result<crate::DirectQuery> {
    ensure!(
        !req.background
            && (req.operation == Operation::Compare
                || codeana_query::OPERATIONS.contains(&req.operation.as_str())),
        DomainError::new(ErrorCode::UnsupportedOperation, "foreground query required")
    );
    ensure!(
        req.deadline_seconds <= MAX_TASK_DEADLINE_SECONDS,
        DomainError::new(ErrorCode::DeadlineBudget, "")
    );
    let started = Clock::start();
    let deadline = tokio::time::Instant::now() + task_duration(&req);
    let mut trace = diagnostics::current();
    if trace.trace_id.is_none() {
        trace = Trace::incoming(None, &req.operation.to_string(), req.request_id.as_str());
    }
    let _activity = runtime
        .begin_activity()
        .ok_or_else(|| DomainError::new(ErrorCode::DaemonDraining, ""))?;
    let class = QueryClass::of(&req);
    let _admission = runtime.scheduler.admit_query(class)?;
    let prepare = runtime.clone();
    let paging = execution.paging.clone();
    let binding_trace = trace.clone();
    let (request, root, project) = tokio::task::spawn_blocking(move || {
        binding_trace.sync(|| {
            let mut request = if req.operation == Operation::Compare {
                let mut req = req;
                codeana_model::compare::restore_format(&mut req)?;
                req
            } else {
                paging.restore_request(&req)?
            };
            request.max_output_bytes = request.max_output_bytes.min(MAX_RESULT as u64);
            let (root, project) = bind_request(&prepare, &mut request)?;
            Ok::<_, anyhow::Error>((request, root, project))
        })
    })
    .await??;
    let command = TaskCommand::try_from(&request)?;
    let trace = trace.project(&project);
    trace.phase("admission", started);
    if diagnostics::detailed() {
        trace.event("request_start", None, started, serde_json::Value::Null);
    }
    let work = async {
        let queued = Clock::start();
        let _permit = runtime.scheduler.query(class, &cancel).await?;
        trace.phase("queue", queued);
        if let TaskCommand::Compare(comparison) = &command {
            let _analysis = if comparison.options.verify.is_some()
                || !comparison.options.verify_ref.is_empty()
            {
                Some(runtime.scheduler.analysis(project.clone(), &cancel).await?)
            } else {
                None
            };
            return crate::compare::Execution {
                root,
                project,
                req: request.clone(),
                command: comparison.as_ref().clone(),
                store: runtime.query_store(),
                workers: &execution.workers,
                limits: execution.user_query_limits,
                cancel: &cancel,
                deadline: deadline.into_std(),
            }
            .run()
            .await;
        }
        let operations = execution.operations.clone();
        let paging = execution.paging.clone();
        let active = runtime.active();
        let worker_request = request.clone();
        let check = cancel.clone();
        let worker_trace = trace.clone();
        let store = runtime.query_store();
        let live_text = query_service::uses_live_text(&command, &request);
        let live_source = request.cursor.is_empty() && request.worktree_source.is_some();
        let capture_permit = if live_text || live_source {
            Some(runtime.scheduler.capture(&cancel).await?)
        } else {
            None
        };
        let user_query_limits = execution.user_query_limits;
        let blocking = Clock::start();
        let mut result = tokio::task::spawn_blocking(move || {
            worker_trace.phase("blocking_wait", blocking);
            timings::source_scope(worker_trace, || {
                if let Some(_capture_permit) = capture_permit {
                    if let Some(selection) = worker_request.worktree_source.as_ref() {
                        let budget = ResourceBudget::new(user_query_limits);
                        let token = check.clone();
                        let capture = diagnostics::measure("capture_work", || {
                            codeana_config::capture_worktree_file(
                                &root,
                                &selection.path,
                                &budget,
                                deadline.into_std(),
                                Arc::new(move || token.is_cancelled()),
                            )
                        });
                        return match capture {
                            Ok((bytes, hash)) => query_service::execute_worktree_source(
                                &paging,
                                &worker_request,
                                &project,
                                selection,
                                (bytes, hash),
                                &budget,
                                &check,
                            ),
                            Err(error) if resource_error(&error) => {
                                paging.resource_page(&worker_request, &project, None, &budget)
                            }
                            Err(error) => Err(error),
                        };
                    }
                    let budget =
                        ResourceBudget::new(codeana_config::query_limits(&root, &store.home)?);
                    let binding =
                        query_service::live_text_binding(&store, &worker_request, &budget)?;
                    let selection =
                        query_service::text_selection(&worker_request).expect("text request");
                    let token = check.clone();
                    let capture = diagnostics::measure("capture_work", || {
                        codeana_storage::test_fault(&store.home, "before_capture")?;
                        codeana_config::capture_controlled(
                            &root,
                            selection.as_ref(),
                            Some(&budget),
                            Arc::new(move || token.is_cancelled()),
                        )
                    });
                    return match capture {
                        Ok(capture) => query_service::execute_live_text(
                            &paging,
                            &worker_request,
                            capture,
                            &budget,
                            &check,
                            binding.as_ref(),
                        ),
                        Err(_error) if budget.exhausted() => {
                            paging.resource_page(&worker_request, &project, None, &budget)
                        }
                        Err(error) => Err(error),
                    };
                }
                operations.execute(&command, &worker_request, &check, active)
            })
        })
        .await??;
        enforce_strict(&request, &mut result);
        Ok::<_, anyhow::Error>(result)
    };
    tokio::pin!(work);
    let mut result = tokio::select! {
        biased;
        result = &mut work => result,
        _ = tokio::time::sleep_until(deadline) => {
            cancel.cancel();
            let _ = work.await;
            Err(DomainError::new(ErrorCode::Timeout, "").into())
        }
        _ = cancel.cancelled() => {
            let _ = work.await;
            Err(DomainError::new(ErrorCode::Cancelled, "").into())
        }
    }
    .unwrap_or_else(task_failure);
    let world = request.world.clone();
    let output_request = request.clone();
    let encoding_trace = trace.clone();
    let (result, bytes) = tokio::task::spawn_blocking(move || {
        let encoding = Clock::sync();
        let bytes = output::render(&output_request, &mut result)?;
        result.output.records.clear();
        encoding_trace.phase("delivery_encode", encoding);
        Ok::<_, anyhow::Error>((result, bytes))
    })
    .await??;
    let outcome = match result.exit_code {
        0 => "ok",
        124 => "timeout",
        130 => "cancelled",
        _ => "failed",
    };
    trace.clone().revision(&result.output.revision).world(&world).event(
        "request_end", None, started, serde_json::json!({
            "outcome": outcome, "code": diagnostics::safe_id(result.code.as_str()),
            "result": {"transport":"direct", "exit_code":result.exit_code,
                "limits":result.output.evidence.limits,"enumeration":result.output.evidence.enumeration},
        })
    );
    Ok(crate::DirectQuery {
        result,
        bytes,
        _lease: Some((_activity, _admission)),
    })
}
