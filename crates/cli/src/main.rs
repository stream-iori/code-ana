mod branch_compare;
mod command_contract;
mod connection;
use connection::{Connection, authenticated, connect};
mod direct_query;
mod operations;
use codeana_cli::{LocalOutputArgs, local_response, output_io};
mod pipeline;
mod query_batch;
mod watch_output;
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Parser, Subcommand};
use codeana_application::{Endpoint, default_home, private_home};
use codeana_contracts::diagnostics::{self, Clock};
use codeana_contracts::{map, v1 as p};
use codeana_model::{Operation, TaskInput, new_id};
use p::task_service_client::TaskServiceClient;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tonic::transport::Channel;
mod commands;
use commands::{
    Cli, Command, IndexAction, QueryAction, QueryArgs, RelationsAction, ReportAction, SearchAction,
    StorageAction,
};
struct WatchOptions<'a> {
    after_seq: u64,
    export: Option<&'a Path>,
    markdown: bool,
    requested: &'a TaskInput,
    observing: bool,
}
fn rpc_deadline(seconds: u64) -> Duration {
    Duration::from_secs(
        if seconds == 0 {
            120
        } else {
            seconds.min(codeana_model::MAX_TASK_DEADLINE_SECONDS)
        } + 2,
    )
}

async fn watch(
    client: &mut TaskServiceClient<Channel>,
    endpoint: &Endpoint,
    id: &str,
    options: WatchOptions<'_>,
) -> Result<i32> {
    watch_inner(client, endpoint, id, options)
        .await
        .with_context(|| format!("task={id}; output not confirmed"))
}
async fn watch_inner(
    client: &mut TaskServiceClient<Channel>,
    e: &Endpoint,
    id: &str,
    options: WatchOptions<'_>,
) -> Result<i32> {
    let WatchOptions {
        after_seq,
        export,
        markdown,
        requested,
        observing,
    } = options;
    let mut stream = client
        .watch_task(authenticated(
            p::WatchRequest {
                task_id: id.into(),
                after_seq,
            },
            e,
        )?)
        .await?
        .into_inner();
    let mut records = Vec::new();
    let mut payload_bytes = 0usize;
    let mut cancelled = false;
    let mut terminal = None;
    let mut last_seq = after_seq;
    let mut observation = watch_output::WatchOutput::new(requested, id, after_seq);
    loop {
        let next = tokio::select! {
            message = stream.message() => message.map_err(|status| {
                let code = if status.message().starts_with("TASK_TERMINAL_UNAVAILABLE") {
                    codeana_model::ErrorCode::TaskTerminalUnavailable
                } else {codeana_model::ErrorCode::EventStreamInterrupted};
                codeana_model::DomainError::new(code,format!("task={id}; last_seq={last_seq}"))
            })?,
            _ = tokio::time::sleep(Duration::from_millis(100)), if export.is_none() => {
                if let Err(error) = output_io::ensure_open() {
                    if !observing { let _ = client.cancel_task(authenticated(p::TaskId { task_id: id.into() }, e)?).await; }
                    return Err(error);
                }
                continue;
            }
            _ = tokio::signal::ctrl_c(), if !cancelled => { cancelled = true; client.cancel_task(authenticated(p::TaskId { task_id: id.into() }, e)?).await?; continue; }
        };
        let Some(event) = next else {
            break;
        };
        ensure!(
            event.seq == last_seq.saturating_add(1),
            "EVENT_ORDER_INVALID: task={id}; after_seq={last_seq}"
        );
        let seq = event.seq;
        match event.event {
            Some(p::task_event::Event::Progress(progress)) => {
                if observing {
                    observation.progress(event.seq, &progress.phase)?;
                }
            }
            Some(p::task_event::Event::Record(record)) => {
                ensure!(
                    record.projection_version == codeana_model::PUBLIC_PROJECTION_VERSION,
                    codeana_model::DomainError::new(
                        codeana_model::ErrorCode::OutputFormatUnavailable,
                        "task projection changed"
                    )
                );
                payload_bytes = payload_bytes.saturating_add(record.record.len());
                ensure!(
                    payload_bytes <= codeana_model::MAX_RESULT && records.len() < 10000,
                    codeana_model::DomainError::new(
                        codeana_model::ErrorCode::ExportBudget,
                        "bounded task observation exceeded"
                    )
                );
                let record = codeana_model::Record::decode_current(&record.record)?;
                if observing {
                    observation.record(event.seq, record)?;
                } else {
                    records.push(record);
                }
            }
            Some(p::task_event::Event::Terminal(value)) => {
                terminal = Some(value);
                last_seq = seq;
                break;
            }
            None => bail!(codeana_model::DomainError::new(
                codeana_model::ErrorCode::EmptyTaskEvent,
                ""
            )),
        }
        last_seq = seq;
    }
    let terminal = terminal.context(codeana_model::DomainError::new(
        codeana_model::ErrorCode::EventStreamInterrupted,
        format!("task={id}; last_seq={last_seq}; body not confirmed"),
    ))?;
    let mut result = codeana_contracts::task_result(&terminal)?;
    result.output.records = records;
    let mut request = requested.clone();
    let context = &result.output.delivery.context;
    if !observing {
        if context.operation != codeana_model::Operation::Unspecified {
            request.command.operation = context.operation;
        }
        request.delivery.format = Some(context.format);
        request.delivery.detail = Some(context.detail);
        request.command.max_output_bytes = context.max_output_bytes;
    } else {
        if context.operation != codeana_model::Operation::Unspecified {
            request.command.operation = context.operation;
        }
    }
    if observing && after_seq > 0 {
        result.output.delivery.state = codeana_model::DeliveryState::Partial;
    }
    if markdown && result.exit_code == 0 {
        let value = result
            .output
            .records
            .first()
            .context("REPORT_OUTPUT_UNAVAILABLE")?
            .wire()?;
        let bytes = codeana_application::report_markdown(value)?.into_bytes();
        return output_io::emit(&request, &result, &bytes, export)
            .with_context(|| response_context(id, &result));
    }
    let bytes = if observing {
        observation
            .finish(&mut result, last_seq)
            .with_context(|| response_context(id, &result))?
    } else {
        codeana_application::render_response(&request, &mut result)
            .with_context(|| response_context(id, &result))?
    };
    output_io::emit(&request, &result, &bytes, export)
        .with_context(|| response_context(id, &result))
}
fn response_context(id: &str, result: &codeana_model::TaskResult) -> String {
    format!(
        "task={id}; execution={}; publication={}; gate={}; response incomplete",
        result.execution, result.publication, result.gate
    )
}
#[tokio::main]
async fn main() {
    let clock = diagnostics::client().map(|_| Clock::start());
    let result = run().await;
    if let Some(clock) = clock {
        diagnostics::client_event(
            "client_end",
            None,
            clock,
            serde_json::json!({
                "exit_code": result.as_ref().copied().unwrap_or(1),
                "code": result.as_ref().err().and_then(|error| diagnostics::safe_id(diagnostics::error_code(error))),
            }),
        );
    }
    match result {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("{e:#}");
            let timed_out = e.downcast_ref::<tonic::Status>().is_some_and(|s| {
                s.code() == tonic::Code::DeadlineExceeded || s.message().starts_with("TIMEOUT")
            });
            std::process::exit(if timed_out { 124 } else { 1 });
        }
    }
}
async fn run() -> Result<i32> {
    let mut cli = match command_contract::parse() {
        Ok(cli) => cli,
        Err(error) => {
            if error.kind() == clap::error::ErrorKind::UnknownArgument
                && ["--context-before", "--context-after"]
                    .iter()
                    .any(|flag| error.to_string().contains(flag))
            {
                eprintln!(
                    "Removed comment context options: delete --context-before/--context-after; use source with the declaration symbol."
                );
            }
            error.exit()
        }
    };
    output_io::ensure_open()?;
    if let Command::Compare(args) = &cli.command {
        return branch_compare::execute(&cli, args).await;
    }
    if let Some(query) = cli.command.query_mut() {
        output_io::preflight(query.delivery.export.as_deref())?;
    }
    if let Command::Query(QueryAction::Batch { plan, json, strict }) = &cli.command {
        return query_batch::execute(&cli, plan, !*json, *strict).await;
    }
    let markdown =
        matches!(&cli.command, Command::Report(ReportAction::Show(args)) if args.markdown);
    let prepare_only = matches!(&cli.command, Command::Index(IndexAction::Prepare(_)));
    let prepare = prepare_only
        || matches!(&cli.command, Command::Index(IndexAction::Build(args) | IndexAction::Activate(args)) if args.prepare);
    let resume = matches!(&cli.command, Command::Index(IndexAction::Resume(_)));
    let activate = matches!(&cli.command, Command::Index(IndexAction::Activate(_)));
    let mut base = String::new();
    let home = cli.home.map_or_else(default_home, Ok)?;
    let (operation, args) = match cli.command {
        Command::Query(QueryAction::Batch { .. }) => unreachable!("batch has its own input syntax"),
        Command::Hello { name, output } => {
            output_io::preflight(output.export.as_deref())?;
            let port: u16 = std::env::var("CODEANA_PORT")
                .context("development hello requires CODEANA_PORT")?
                .parse()?;
            let mut client = p::hello_service_client::HelloServiceClient::connect(format!(
                "http://127.0.0.1:{port}"
            ))
            .await?;
            let response = client
                .say_hello(p::HelloRequest { name })
                .await?
                .into_inner();
            return local_response(
                "hello",
                &serde_json::json!({"hello":response.message}),
                &output,
            );
        }
        Command::Daemon { action } => return operations::daemon(&home, action).await,
        Command::Task { action } => return operations::task(&home, action).await,
        Command::Index(IndexAction::Build(a) | IndexAction::Activate(a)) => {
            (Operation::Index, a.query)
        }
        Command::Index(IndexAction::Prepare(a) | IndexAction::Resume(a)) => (Operation::Index, a),
        Command::Compare(_) => unreachable!("comparison handled before daemon discovery"),
        Command::Doctor(a) => (Operation::Doctor, a),
        Command::Resolve(a) => (Operation::Resolve, a),
        Command::Search(SearchAction::Code(a)) => (Operation::SearchCode, a),
        Command::Search(SearchAction::Comments(a)) => (Operation::SearchComments, a),
        Command::Structure(a) => (Operation::Structure, a),
        Command::Calls(a) => (Operation::Calls, a),
        Command::CallSites(a) => (Operation::CallSites, a),
        Command::References(a) => (Operation::References, a),
        Command::Source(a) => (Operation::Source, a),
        Command::Annotations(a) => (Operation::Annotations, a),
        Command::Relations(RelationsAction::Type(a)) => (Operation::TypeRelations, a),
        Command::Relations(RelationsAction::Callable(a)) => (Operation::CallableRelations, a),
        Command::Relations(RelationsAction::Runtime(a)) => (Operation::RuntimeImplementations, a),
        Command::Dispatch(a) => (Operation::Dispatch, a),
        Command::Trace(a) => (Operation::Trace, a),
        Command::Overview(a) => (Operation::Overview, a),
        Command::Search(SearchAction::Text(a)) => (Operation::SearchText, a),
        Command::Query(QueryAction::Pipeline(a)) => (Operation::Pipeline, *a),
        Command::Report(ReportAction::Show(a)) => (Operation::Report, a.query),
        Command::Report(ReportAction::Compare(a)) => {
            base = a.base;
            (Operation::Report, a.query)
        }
        Command::Storage(StorageAction::Gc(a)) => (Operation::Gc, a),
        Command::Storage(StorageAction::Recover(a)) => (Operation::Recover, a),
    };
    let (stages, stage_lines) = if operation == "pipeline" && args.delivery.cursor.is_empty() {
        match if cli.inline {
            pipeline::inline(&args.selector)
        } else {
            pipeline::read(Path::new(&args.selector))
        } {
            Ok(specification) => specification,
            Err(error) if error.downcast_ref::<std::io::Error>().is_some() => return Err(error),
            Err(error) => {
                eprintln!("{error:#}");
                return Ok(2);
            }
        }
    } else {
        (vec![], vec![])
    };
    let reference_options = (operation == "references"
        && (args.traversal.direction.is_some() || !args.traversal.relation.is_empty()))
        || stages.iter().any(|stage| stage.operation == "references");
    let mut paths = args.filters.paths;
    let worktree_source =
        args.source
            .lines
            .map(|(start_line, end_line)| codeana_model::WorktreeSource {
                path: paths.pop().expect("source --path validated with --lines"),
                start_line,
                end_line,
            });
    let compact_sites = operation == "call-sites"
        && args.delivery.cursor.is_empty()
        && !args.delivery.detail
        && !args.delivery.debug
        && !args.delivery.ids
        && !args.delivery.count
        && !args.execution.background
        && !args.delivery.json;
    let mut req = TaskInput {
        worktree_source,
        delivery: codeana_model::DeliveryOptions {
            view: if args.delivery.count {
                codeana_model::QueryView::Count
            } else if args.delivery.ids {
                codeana_model::QueryView::Ids
            } else if args.delivery.debug {
                codeana_model::QueryView::Debug
            } else {
                Default::default()
            },
            format: if compact_sites {
                Some(codeana_model::OutputFormat::CompactText)
            } else {
                args.delivery
                    .json
                    .then_some(codeana_model::OutputFormat::Json)
            },
            detail: args
                .supplied
                .iter()
                .any(|s| s == "detail" || s == "debug")
                .then_some(args.delivery.detail || args.delivery.debug),
            supplied: args.supplied.clone(),
            project_explicit: cli.project_explicit,
        },
        request_id: args
            .execution
            .request_id
            .unwrap_or_else(|| new_id("request"))
            .into(),
        project: codeana_application::project_path(&cli.project)?
            .to_str()
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::NonUtf8Project,
                "",
            ))?
            .into(),
        revision: args.scope.revision,
        full: args.build.full || activate || resume,
        resume,
        activate,
        comparison: None,
        strict: args.execution.strict,
        execute: args.execute,
        background: args.execution.background,
        base,
        cursor: args.delivery.cursor,
        deadline_seconds: args.execution.deadline_seconds,
        expected_revision: args.build.expected_revision,
        command: codeana_model::OperationArgs {
            verify_inventory: args.verify_inventory,
            verify_content: args.verify_content,
            before: args.source.before,
            after: args.source.after,
            owner: args.source.owner,
            source_mode: args
                .source
                .source_mode
                .as_deref()
                .map(str::parse)
                .transpose()?,
            overview_section: if operation == "overview" {
                args.overview.section.clone()
            } else {
                String::new()
            },
            overview_depth: args.overview.package_depth,
            signature: args.filters.signature,
            package: args.filters.package,
            package_prefix: args.filters.package_prefix,
            paths,
            entity_kind: args.filters.entity_kind,
            annotation: args.filters.annotation,
            visibility: args.filters.visibility,
            synthetic: args.filters.synthetic,
            text_regex: args.source.regex,
            text_ignore_case: args.source.ignore_case,
            text_context: args.source.context,
            search_in: args.source.search_in.parse()?,
            operation,
            selector: if operation == "pipeline" {
                String::new()
            } else {
                args.selector
            },
            scope: args.scope.scope,
            world: args.scope.world,
            module: args.scope.module,
            direction: args
                .traversal
                .direction
                .unwrap_or_else(|| {
                    if operation == "references" {
                        "in"
                    } else {
                        "out"
                    }
                    .into()
                })
                .parse()?,
            relation: args.traversal.relation,
            unique: args.traversal.unique,
            meta: args.traversal.meta,
            instantiability: args.traversal.instantiability.parse()?,
            transitive: args.traversal.transitive,
            algorithm: args.traversal.algorithm.parse()?,
            analysis_world: args.traversal.analysis_world.parse()?,
            target: args.traversal.target,
            name: String::new(),
            stages,
            max_records: args.delivery.max_records,
            max_output_bytes: args.delivery.max_output_bytes,
            depth: args.traversal.depth,
        },
        overrides: codeana_model::BuildOverrides {
            source_version: args.build.source_version,
            toolchain: args.build.toolchain,
            suggestions: args.build.suggestions,
        },
    };
    if !req.cursor.is_empty() {
        req = TaskInput {
            request_id: req.request_id,
            project: req.project,
            cursor: req.cursor,
            deadline_seconds: req.deadline_seconds,
            delivery: req.delivery,
            command: codeana_model::OperationArgs {
                operation: req.command.operation,
                max_records: if args.supplied.iter().any(|s| s == "max_records") {
                    req.command.max_records
                } else {
                    0
                },
                max_output_bytes: if args.supplied.iter().any(|s| s == "max_output_bytes") {
                    req.command.max_output_bytes
                } else {
                    0
                },
                ..Default::default()
            },
            ..Default::default()
        };
    }
    if req.cursor.is_empty()
        && let Err(error) = codeana_application::preflight_request(&req)
    {
        eprintln!("{}", pipeline::diagnostic(&error, &req, &stage_lines));
        return Ok(2);
    }
    if req.command.operation == codeana_model::Operation::Doctor {
        let home = codeana_application::inspect_home(&home)?.unwrap_or(home);
        if req.command.verify_inventory || req.command.verify_content {
            if let Ok(mut conn) = connect(&home, false).await {
                return direct_query::execute(
                    &mut conn.client,
                    &conn.endpoint,
                    p::QueryInput {
                        plan: Some(p::query_input::Plan::Query(map(&req)?)),
                    },
                    &req,
                    args.delivery.export.as_deref(),
                )
                .await;
            }
            let runtime = operations::doctor_runtime(&home).await;
            let output = codeana_model::Output {
                records: vec![codeana_model::Record::display(&serde_json::json!({
                    "verification":{"state":"unverified","reason":runtime.state,"next":"codeana-cli daemon status"}
                }))?],
                ..Default::default()
            };
            return codeana_cli::emit_local(
                "doctor",
                &req,
                codeana_model::TaskResult::success(output),
                args.delivery.export.as_deref(),
            );
        }
        let runtime = operations::doctor_runtime(&home).await;
        let output =
            codeana_application::doctor(&home, Path::new(&req.project), &req.overrides, &runtime)?;
        return codeana_cli::emit_local(
            "doctor",
            &req,
            codeana_model::TaskResult::success(output),
            args.delivery.export.as_deref(),
        );
    }
    if prepare {
        let show_details = args.delivery.detail;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let project = cli.project.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let task_cancel = cancel.clone();
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let mut task = tokio::task::spawn_blocking(move || {
            codeana_application::inputs::prepare(&project, &task_cancel)
        });
        let prepared = tokio::select! {
            result = &mut task => result?,
            _ = tokio::signal::ctrl_c() => { cancel.store(true, Ordering::Release); task.await? },
            _ = term.recv() => { cancel.store(true, Ordering::Release); task.await? },
        };
        if cancel.load(Ordering::Acquire) {
            if let Err(error) = prepared {
                eprintln!("{error:#}");
            }
            return Ok(130);
        }
        let prepared = prepared?;
        if prepare_only {
            return local_response(
                "index-prepare",
                &prepared,
                &codeana_cli::LocalOutputArgs {
                    json: args.delivery.json,
                    detail: args.delivery.detail,
                    export: args.delivery.export,
                    max_output_bytes: args.delivery.max_output_bytes,
                },
            );
        }
        if show_details {
            eprintln!(
                "input preparation: {}; units={}; report={}",
                prepared.status,
                prepared.units.len(),
                prepared.report
            );
        }
    }
    let home = private_home(&home)?;
    let connection = connect(&home, true).await?;
    connection.check_capabilities(&req, reference_options)?;
    let Connection {
        mut client,
        endpoint: e,
        ..
    } = connection;
    let request: p::TaskRequest = map(&req)?;
    if !req.background && codeana_application::is_query_operation(req.command.operation) {
        return direct_query::execute(
            &mut client,
            &e,
            p::QueryInput {
                plan: Some(p::query_input::Plan::Query(request)),
            },
            &req,
            args.delivery.export.as_deref(),
        )
        .await;
    }
    let mut request = authenticated(request, &e)?;
    request.set_timeout(rpc_deadline(req.deadline_seconds));
    let accepted = connection::client_phase("cli_submit", client.submit_task(request))
        .await?
        .into_inner();
    if req.background {
        let output = LocalOutputArgs {
            json: args.delivery.json,
            detail: args.delivery.detail,
            export: None,
            max_output_bytes: args.delivery.max_output_bytes,
        };
        return local_response(
            operation.as_str(),
            &serde_json::json!({"task":accepted.task_id,"state":"accepted"}),
            &output,
        );
    }
    connection::client_phase(
        "cli_observe",
        watch(
            &mut client,
            &e,
            &accepted.task_id,
            WatchOptions {
                after_seq: 0,
                export: args.delivery.export.as_deref(),
                markdown,
                requested: &req,
                observing: false,
            },
        ),
    )
    .await
}
