use super::{
    Args, Connection, Context, Duration, Endpoint, LocalOutputArgs, Path, Result, Subcommand,
    WatchOptions, authenticated, bail, connect, connection, ensure, local_response, output_io, p,
    private_home, watch,
};
use codeana_application::DoctorRuntime;
use codeana_model::{DomainError, ErrorCode, TaskResult};
use connection::{DaemonProbe, probe, verified_process, wait_for_exit};

#[derive(Subcommand)]
pub(super) enum DaemonAction {
    #[command(about = "Start the service or confirm it is already running")]
    Start(LocalOutputArgs),
    #[command(about = "Check service state without starting it")]
    Status(LocalOutputArgs),
    #[command(about = "Reject new work. Active tasks may still be draining when this returns")]
    Drain(LocalOutputArgs),
    #[command(about = "Cancel active work and wait for the service to exit")]
    Stop(ShutdownArgs),
    #[command(about = "Drain the service and start a new instance")]
    Restart(ShutdownArgs),
}

#[derive(Args)]
pub(super) struct ShutdownArgs {
    #[command(flatten)]
    output: LocalOutputArgs,
    #[arg(long="timeout", default_value_t = 10, value_parser = clap::value_parser!(u64).range(0..=codeana_model::MAX_TASK_DEADLINE_SECONDS), help = "Seconds to confirm the original service exited")]
    deadline_seconds: u64,
}

#[derive(Subcommand)]
pub(super) enum TaskAction {
    #[command(about = "Read the current state of a task")]
    Status(TaskArgs),
    #[command(
        about = "Follow events through completion. Reconnect with --after-seq using last_seq"
    )]
    Watch(TaskWatchArgs),
    #[command(about = "Request cancellation. Check task status for final state and publication")]
    Cancel(TaskArgs),
}

#[derive(Args)]
pub(super) struct TaskArgs {
    #[arg(value_name = "TASK_ID")]
    id: String,
    #[command(flatten)]
    output: LocalOutputArgs,
}

#[derive(Args)]
pub(super) struct TaskWatchArgs {
    #[command(flatten)]
    task: TaskArgs,
    #[arg(
        long,
        default_value_t = 0,
        help = "Resume after this event sequence number"
    )]
    after_seq: u64,
}

async fn manage(connection: &mut Connection, action: &str) -> Result<p::ManageReply> {
    let mut request = authenticated(
        p::ManageRequest {
            action: action.into(),
        },
        &connection.endpoint,
    )?;
    request.set_timeout(Duration::from_secs(2));
    Ok(connection.client.manage(request).await?.into_inner())
}

async fn start(home: &Path, mut state: DaemonProbe) -> Result<Connection> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        match state {
            DaemonProbe::Ready(connection) => return Ok(*connection),
            DaemonProbe::Stopped => return connect(&private_home(home)?, true).await,
            DaemonProbe::Starting if tokio::time::Instant::now() >= deadline => {
                bail!(DomainError::new(ErrorCode::DaemonStartTimeout, ""));
            }
            DaemonProbe::Starting => {
                tokio::time::sleep(Duration::from_millis(50)).await;
                state = probe(home).await?;
            }
        }
    }
}

pub(super) async fn daemon(home: &Path, action: DaemonAction) -> Result<i32> {
    let operation = match &action {
        DaemonAction::Start(_) => "daemon-start",
        DaemonAction::Status(_) => "daemon-status",
        DaemonAction::Stop(_) => "daemon-stop",
        DaemonAction::Restart(_) => "daemon-restart",
        DaemonAction::Drain(_) => "daemon-drain",
    };
    let output = match &action {
        DaemonAction::Start(output)
        | DaemonAction::Status(output)
        | DaemonAction::Drain(output) => output,
        DaemonAction::Stop(args) | DaemonAction::Restart(args) => &args.output,
    };
    output_io::preflight(output.export.as_deref())?;
    let state = match &action {
        DaemonAction::Stop(args) | DaemonAction::Restart(args) => {
            connection::probe_for_shutdown(home, args.deadline_seconds).await?
        }
        _ => probe(home).await?,
    };
    match (&action, state) {
        (DaemonAction::Start(_), state) => {
            let mut connection = start(home, state).await?;
            status(&mut connection, output, true).await
        }
        (DaemonAction::Status(_), DaemonProbe::Stopped) => {
            local_response(operation, &serde_json::json!({"state":"stopped"}), output)
        }
        (DaemonAction::Status(_), DaemonProbe::Starting) => {
            local_response(operation, &serde_json::json!({"state":"starting"}), output)
        }
        (DaemonAction::Status(_), DaemonProbe::Ready(mut connection)) => {
            status(&mut connection, output, false).await
        }
        (DaemonAction::Stop(_), DaemonProbe::Stopped) => {
            local_response(operation, &serde_json::json!({"daemon":"stopped"}), output)
        }
        (DaemonAction::Restart(_), DaemonProbe::Stopped) => {
            start(home, DaemonProbe::Stopped).await?;
            local_response(operation, &serde_json::json!({"daemon":"started"}), output)
        }
        (_, DaemonProbe::Stopped) => {
            bail!(DomainError::new(ErrorCode::DaemonUnavailable, "stopped"))
        }
        (_, DaemonProbe::Starting) => bail!(DomainError::new(
            ErrorCode::DaemonStarting,
            "retry when ready"
        )),
        (DaemonAction::Drain(_), DaemonProbe::Ready(mut connection)) => {
            local_response(operation, &manage(&mut connection, "drain").await?, output)
        }
        (
            DaemonAction::Stop(args) | DaemonAction::Restart(args),
            DaemonProbe::Ready(mut connection),
        ) => {
            let restart = matches!(action, DaemonAction::Restart(_));
            ensure!(
                !restart || !connection.endpoint.mock,
                DomainError::new(ErrorCode::MockRestartRequiresExplicitFixture, "")
            );
            ensure!(
                verified_process(&connection.endpoint)? == Some(true),
                "PROCESS_STATE_UNAVAILABLE: daemon identity could not be confirmed"
            );
            let response = manage(&mut connection, if restart { "drain" } else { "stop" }).await?;
            if !wait_for_exit(&connection.endpoint, args.deadline_seconds).await? {
                let request = output.request()?;
                let mut result =
                    TaskResult::failure("TIMEOUT", "Original service exit was not confirmed", 124);
                result.publication = codeana_model::PublicationState::NotRequested;
                result.output.records = vec![codeana_model::Record::display(&serde_json::json!({
                    "daemon":response.state, "active_tasks":response.active_tasks,
                }))?];
                return codeana_cli::emit_local(
                    operation,
                    &request,
                    result,
                    output.export.as_deref(),
                );
            }
            if restart {
                let next = start(home, probe(home).await?).await?;
                ensure!(
                    next.endpoint.generation != connection.endpoint.generation,
                    "STALE_ENDPOINT: restart did not create a new instance"
                );
            }
            local_response(
                operation,
                &serde_json::json!({"daemon":if restart { "restarted" } else { "stopped" }}),
                output,
            )
        }
    }
}

async fn status(
    connection: &mut Connection,
    output: &LocalOutputArgs,
    require_running: bool,
) -> Result<i32> {
    let operation = if require_running {
        "daemon-start"
    } else {
        "daemon-status"
    };
    let status = manage(connection, "status").await?;
    ensure!(
        !require_running || status.state == "running",
        DomainError::new(ErrorCode::DaemonDraining, "retry after exit")
    );
    let observed = runtime_details(&connection.endpoint, &status.state)?;
    if !output.detail {
        let mut summary = serde_json::to_value(&status)?;
        summary["pid"] = observed.pid.into();
        summary["daemon_protocol"] = codeana_model::DAEMON_PROTOCOL_VERSION.into();
        return local_response(operation, &summary, output);
    }
    let mut details = serde_json::to_value(observed)?;
    details["active_tasks"] = status.active_tasks.into();
    details["graph_issues"] = serde_json::to_value(&status.graph_issues)?;
    for field in ["pid", "executable", "build_commit", "build_profile"] {
        if details[field].is_null() {
            details[field] = "unknown".into();
        }
    }
    local_response(operation, &details, output)
}

fn runtime_details(endpoint: &Endpoint, state: &str) -> Result<DoctorRuntime> {
    let pid = verified_process(endpoint)?
        .filter(|live| *live)
        .map(|_| endpoint.pid);
    let build = endpoint.build.as_ref().filter(|_| pid.is_some());
    Ok(DoctorRuntime {
        graph_issues: vec![],
        state: state.into(),
        generation: Some(endpoint.generation.clone()),
        mock: endpoint.mock,
        pid,
        executable: build.map(|build| build.executable.to_string_lossy().into_owned()),
        build_commit: build.map(|build| build.commit.clone()),
        build_profile: build.map(|build| build.profile.clone()),
        daemon_protocol: Some(codeana_model::DAEMON_PROTOCOL_VERSION),
        error: None,
    })
}

pub(super) async fn doctor_runtime(home: &Path) -> DoctorRuntime {
    let result = async {
        match probe(home).await? {
            DaemonProbe::Stopped => Ok(DoctorRuntime::new("stopped")),
            DaemonProbe::Starting => Ok(DoctorRuntime::new("starting")),
            DaemonProbe::Ready(mut connection) => {
                let status = manage(&mut connection, "status").await?;
                let mut details = runtime_details(&connection.endpoint, &status.state)?;
                details.graph_issues = status
                    .graph_issues
                    .into_iter()
                    .map(|i| codeana_model::GraphIssue {
                        target: i.target,
                        state: i.state,
                        reason: i.reason,
                        action: i.action,
                    })
                    .collect();
                Ok(details)
            }
        }
    }
    .await;
    result.unwrap_or_else(|error: anyhow::Error| {
        let status = error
            .downcast_ref::<tonic::Status>()
            .map(tonic::Status::code);
        let code = error
            .downcast_ref::<DomainError>()
            .map(|error| error.code.clone());
        let state = match (status, code) {
            (Some(tonic::Code::Unauthenticated | tonic::Code::PermissionDenied), _) => {
                "authentication_failed"
            }
            (Some(tonic::Code::FailedPrecondition), _)
            | (_, Some(ErrorCode::UnsupportedProtocol)) => "protocol_mismatch",
            (_, Some(ErrorCode::InvalidLocalEndpoint)) => "invalid_endpoint",
            (_, Some(ErrorCode::StaleEndpoint)) => "stale_endpoint",
            _ => "unreachable",
        };
        DoctorRuntime {
            error: Some(format!("{error:#}")),
            ..DoctorRuntime::new(state)
        }
    })
}

pub(super) async fn task(home: &Path, action: TaskAction) -> Result<i32> {
    let (args, after_seq, cancel) = match action {
        TaskAction::Status(args) => (args, None, false),
        TaskAction::Cancel(args) => (args, None, true),
        TaskAction::Watch(args) => (args.task, Some(args.after_seq), false),
    };
    let TaskArgs { id, output } = args;
    output_io::preflight(output.export.as_deref())?;
    let home = codeana_application::inspect_home(home)?
        .context(DomainError::new(ErrorCode::DaemonUnavailable, "stopped"))?;
    let Connection {
        mut client,
        endpoint,
        ..
    } = connect(&home, false).await?;
    let task_id = p::TaskId {
        task_id: id.clone(),
    };
    if cancel {
        use p::cancel_task_reply::Disposition;
        let reply = client
            .cancel_task(authenticated(task_id, &endpoint)?)
            .await?
            .into_inner();
        ensure!(reply.task_id == id, "CANCEL_TASK_ID_MISMATCH");
        let mut view = match (reply.disposition(), reply.status) {
            (Disposition::SignalSent, None) => serde_json::json!({"disposition":"signal_sent"}),
            (Disposition::NotActive, Some(status)) if status.task_id == id => {
                if output.json || output.detail {
                    serde_json::json!({"disposition":"not_active","status":status})
                } else {
                    let mut view = compact_status(&status)?;
                    view["disposition"] = "not_active".into();
                    view
                }
            }
            _ => bail!("INVALID_CANCEL_REPLY"),
        };
        view["task_id"] = id.into();
        return local_response("task-cancel", &view, &output);
    }
    let status = client
        .get_task(authenticated(task_id, &endpoint)?)
        .await?
        .into_inner();
    if let Some(after_seq) = after_seq {
        let mut request = output.request()?;
        request.command.operation = status.operation.parse()?;
        return watch(
            &mut client,
            &endpoint,
            &id,
            WatchOptions {
                after_seq,
                export: output.export.as_deref(),
                markdown: false,
                requested: &request,
                observing: true,
            },
        )
        .await;
    }
    let view = if output.json || output.detail {
        serde_json::to_value(status)?
    } else {
        let mut view = compact_status(&status)?;
        view["task"] = status.task_id.into();
        view
    };
    local_response("task-status", &view, &output)
}

fn compact_status(status: &p::TaskStatus) -> Result<serde_json::Value> {
    let mut view = serde_json::json!({"state":status.state,"last-seq":status.last_seq});
    if let Some(terminal) = &status.terminal {
        let result = codeana_contracts::task_result(terminal)?;
        view["publication"] = serde_json::to_value(result.publication)?;
        if result.assessment != codeana_model::Assessment::Complete {
            view["assessment"] = serde_json::to_value(result.assessment)?;
        }
        if matches!(
            result.gate,
            codeana_model::GateState::Rejected | codeana_model::GateState::Unknown
        ) {
            view["gate"] = serde_json::to_value(result.gate)?;
        }
        if result.exit_code != 0 {
            view["task-error"] = serde_json::to_value(result.code)?;
            view["reason"] = result.message.into();
        }
        if matches!(result.report.as_str(), "pending" | "failed" | "unknown") {
            view["report"] = result.report.to_string().into();
        }
    }
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_status_preserves_terminal_failure_and_uncertain_publication() -> Result<()> {
        let mut status = p::TaskStatus {
            state: "running".into(),
            last_seq: 3,
            ..Default::default()
        };
        assert_eq!(
            compact_status(&status)?,
            serde_json::json!({"state":"running","last-seq":3})
        );
        let mut failed = TaskResult::failure("DAEMON_RESTARTED", "interrupted", 1);
        failed.gate = codeana_model::GateState::Unknown;
        failed.report = codeana_model::ReportState::Unknown;
        status.state = "terminal".into();
        status.terminal = Some(codeana_contracts::terminal(&failed));
        let view = compact_status(&status)?;
        assert_eq!(view["task-error"], "DAEMON_RESTARTED");
        assert_eq!(view["gate"], "unknown");
        assert_eq!(view["report"], "unknown");
        assert_eq!(view["reason"], "interrupted");
        assert_eq!(
            view["publication"],
            serde_json::to_value(failed.publication)?
        );
        Ok(())
    }
}
