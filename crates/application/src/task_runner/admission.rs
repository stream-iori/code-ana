//! Idempotency, request validation, queue permits and task registration.
use super::{
    Activity, AfterReceipt, BoundCommand, Clock, Job, QueryClass, Registration, Submission,
    TaskControl, TaskRunner, TaskService, Trace, input_contract, project_path, query_service,
};
use anyhow::{Context, Result, ensure};
use codeana_model::{
    DomainError, ErrorCode, MAX_TASK_DEADLINE_SECONDS, Operation, PublicationFence, ResourceBudget,
    TaskCommand, TaskId, TaskInput, key, new_id, project_target,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio_util::sync::CancellationToken;
impl TaskRunner {
    pub(super) fn register(
        runtime: &Arc<TaskService>,
        (req, root, command): (TaskInput, PathBuf, BoundCommand),
        trace: Trace,
        started: Clock,
        activity: Option<Activity>,
        periodic: bool,
        deadline: Instant,
    ) -> Result<Registration> {
        ensure!(
            !req.command.verify_inventory && !req.command.verify_content,
            DomainError::new(
                ErrorCode::UnsupportedOperation,
                "verification requires a foreground query"
            )
        );
        if periodic {
            let normalized = req.project.as_str();
            let Some((project, checkout)) = runtime.store.known_project_path(normalized)? else {
                return Ok(Registration::Skipped(
                    "unindexed",
                    key("worktree_path", &[normalized]),
                ));
            };
            let target = project_target(&project);
            match runtime.store.active_checkout(&target) {
                None => return Ok(Registration::Skipped("unindexed", target)),
                Some(active) if active != checkout => {
                    return Ok(Registration::Skipped("inactive_checkout", target));
                }
                _ => {}
            }
        }
        let project = bind_project(runtime, &req, &root, deadline, &runtime.work_cancel)?;
        let worktree =
            (req.command.operation == Operation::Index).then(|| project_target(&project));
        let admission = runtime.submissions.lock().unwrap();
        if periodic
            && let Some(target) = &worktree
            && runtime.store.head(target)?.is_empty()
        {
            return Ok(Registration::Skipped("unindexed", target.clone()));
        }
        if periodic
            && runtime
                .jobs
                .lock()
                .unwrap()
                .values()
                .any(|job| job.refresh_target == worktree)
        {
            return Ok(Registration::Skipped(
                "refresh_in_progress",
                worktree
                    .clone()
                    .expect("periodic refresh targets a worktree"),
            ));
        }
        if let Some(id) = runtime.registration.find(&req)? {
            return Ok(Registration::Existing(id));
        }
        let activity = if periodic {
            runtime.begin_activity()
        } else {
            activity
        };
        let activity = activity.ok_or_else(|| DomainError::new(ErrorCode::DaemonDraining, ""))?;
        let queue_permit = runtime.scheduler.admit(&command, QueryClass::of(&req))?;
        let query_budget = if query_service::live_text(&command).is_some() {
            Some(ResourceBudget::new(codeana_config::query_limits(
                &root,
                runtime.store.home(),
            )?))
        } else {
            None
        };
        let id = TaskId::from(new_id("task"));
        ensure!(
            Instant::now() < deadline,
            DomainError::new(ErrorCode::Timeout, "admission")
        );
        let (id, new) = runtime.registration.register(&id, &req)?;
        if !new {
            return Ok(Registration::Existing(id));
        }
        let is_index = command.requires_analysis();
        let publication = Arc::new(PublicationFence::default());
        publication.tighten_deadline(deadline);
        let job = Arc::new(Job {
            refresh_target: worktree.clone(),
            query_budget,
            trace: trace.task(id.as_str()).project(&project),
            started,
            events: tokio::sync::watch::Sender::new(false),
            control: Arc::new(TaskControl {
                token: runtime.work_cancel.child_token(),
                publication,
                deadline: Some(deadline),
                index_phase: Mutex::new(is_index.then(|| ("awaiting_capture", Clock::start()))),
                after_receipt: AfterReceipt::default(),
                read_pressure: runtime.scheduler.read_pressure(),
            }),
            accepting_cancel: AtomicBool::new(true),
            submitting: AtomicBool::new(true),
            watchers: AtomicUsize::new(0),
            detached: req.background,
            disconnected: Mutex::new(Instant::now()),
        });
        runtime.jobs.lock().unwrap().insert(id.clone(), job.clone());
        if job.control.token.is_cancelled() {
            job.control.cancel();
        }
        drop(admission);
        Ok(Registration::New(Box::new(Submission {
            id,
            root,
            periodic,
            project,
            worktree,
            request: req,
            command,
            job,
            _admission: queue_permit,
            _activity: activity,
        })))
    }
}
pub(crate) fn bind_request(
    runtime: &TaskService,
    req: &mut TaskInput,
    deadline: Instant,
    cancel: &CancellationToken,
) -> Result<(PathBuf, String, BoundCommand)> {
    let (root, command) = normalize(req)?;
    let project = bind_project(runtime, req, &root, deadline, cancel)?;
    Ok((root, project, command))
}

/// Canonical request identity depends on the path, never on a live Git invocation.
pub(super) fn normalize(req: &mut TaskInput) -> Result<(PathBuf, BoundCommand)> {
    ensure!(
        req.deadline_seconds <= MAX_TASK_DEADLINE_SECONDS,
        codeana_model::DomainError::new(codeana_model::ErrorCode::DeadlineBudget, "")
    );
    ensure!(
        req.command.max_output_bytes <= 8 * 1024 * 1024,
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::OutputBudget,
            "maximum 8 MiB".to_string()
        )
    );
    input_contract::validate(req)?;
    let command = BoundCommand::bind(req, query_service::Route::compile)?;
    if !matches!(command, TaskCommand::Query(_)) {
        codeana_query::preflight(req)?;
    }
    let root = project_path(Path::new(&req.project))?;
    req.project = root
        .to_str()
        .context(DomainError::new(ErrorCode::NonUtf8Project, ""))?
        .to_owned();
    Ok((root, command))
}

pub(super) fn replay(runtime: &TaskService, req: &TaskInput) -> Result<Option<TaskId>> {
    runtime.touch();
    ensure!(
        !req.request_id.is_empty(),
        DomainError::new(ErrorCode::RequestIdRequired, "")
    );
    // Registration installs the cancellation handle before exposing a new task to retries.
    let _admission = runtime.submissions.lock().unwrap();
    runtime.registration.find(req)
}

fn bind_project(
    runtime: &TaskService,
    req: &TaskInput,
    root: &Path,
    deadline: Instant,
    cancel: &CancellationToken,
) -> Result<String> {
    let path = req.project.as_str();
    if req.command.operation == Operation::Doctor {
        return Ok(runtime
            .store
            .known_project_path(path)?
            .map(|v| v.0)
            .unwrap_or_default());
    }
    let identity = || {
        let value = codeana_config::identity(root, &|| {
            cancel.is_cancelled() || Instant::now() >= deadline
        });
        ensure!(
            Instant::now() < deadline,
            DomainError::new(ErrorCode::Timeout, "Git identity")
        );
        value
    };
    if req.command.operation == Operation::Compare {
        return Ok(identity()?.0);
    }
    // Registered queries bind to the same worktree identity as the published
    // graph. Index submissions revalidate the identity against the filesystem.
    let query = codeana_query::OPERATIONS.contains(&req.command.operation.as_str());
    let registered = runtime.store.known_project_path(path)?;
    let (project, _) = match registered {
        Some(identity) if query || !root.exists() => identity,
        previous if root.exists() => {
            let identity = identity()?;
            if previous.as_ref() != Some(&identity) {
                runtime
                    .store
                    .register_project(path, &identity.0, &identity.1)?;
            }
            identity
        }
        _ => return Err(DomainError::new(ErrorCode::ProjectNotRegistered, "").into()),
    };
    Ok(project)
}
