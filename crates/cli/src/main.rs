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
use codeana_model::{Request, new_id};
use p::task_service_client::TaskServiceClient;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tonic::transport::Channel;
#[derive(Parser)]
#[command(name = "codeana-cli", about = "Index and inspect source code")]
struct Cli {
    #[arg(long, global = true)]
    home: Option<PathBuf>,
    #[arg(long, global = true, default_value = ".")]
    project: PathBuf,
    #[command(subcommand)]
    command: Command,
    #[arg(skip)]
    project_explicit: bool,
}
#[derive(Subcommand)]
enum Command {
    #[command(hide = true, about = "Development gRPC smoke check")]
    Hello {
        #[command(flatten)]
        output: LocalOutputArgs,
        #[arg(default_value = "world")]
        name: String,
    },
    Daemon {
        #[command(subcommand)]
        action: operations::DaemonAction,
    },
    Task {
        #[command(subcommand)]
        action: operations::TaskAction,
    },
    Index(IndexArgs),
    Compare(branch_compare::Args),
    Doctor(QueryArgs),
    Resolve(QueryArgs),
    SearchCode(QueryArgs),
    SearchComments(QueryArgs),
    Structure(QueryArgs),
    Calls(QueryArgs),
    CallSites(QueryArgs),
    References(QueryArgs),
    Source(QueryArgs),
    Annotations(QueryArgs),
    TypeRelations(QueryArgs),
    CallableRelations(QueryArgs),
    RuntimeImplementations(QueryArgs),
    Dispatch(QueryArgs),
    Trace(QueryArgs),
    Overview(QueryArgs),
    SearchText(QueryArgs),
    Pipeline(QueryArgs),
    QueryBatch {
        #[arg(
            value_name = "PLAN.json",
            help = "File with 1 to 8 independent branches"
        )]
        plan: PathBuf,
        #[arg(long, help = "Exit 3 on partial results and keep successful branches")]
        strict: bool,
        #[arg(long, hide_short_help = true, value_parser = ["text", "json"], default_value = "text", help = "Text output by default. Use --format json for structured output")]
        format: String,
    },
    Report(ReportArgs),
    Gc(QueryArgs),
    Recover(QueryArgs),
}
#[derive(Args)]
struct IndexArgs {
    #[command(flatten)]
    query: QueryArgs,
    #[arg(long, help = "Prepare configured inputs before indexing")]
    prepare: bool,
    #[arg(long, help = "Prepare configured inputs without submitting an index")]
    prepare_only: bool,
    #[arg(long, requires = "full", conflicts_with_all = ["prepare", "activate"], help = "Keep or resume completed units of a full index")]
    resume: bool,
}
#[derive(Args)]
struct ReportArgs {
    #[command(flatten)]
    query: QueryArgs,
}
#[derive(Args, Default)]
struct QueryArgs {
    #[arg(long, value_parser = ["text", "json", "markdown"])]
    format: Option<String>,
    #[arg(long, conflicts_with_all = ["detail", "background"], help = "Explicitly select the default compact call-site text")]
    compact: bool,
    #[arg(
        long,
        help = "Make this checkout active by rebuilding the project's graph in place"
    )]
    activate: bool,
    #[arg(long)]
    detail: bool,
    #[arg(skip)]
    supplied: Vec<String>,
    #[arg(long, default_value = "", value_parser = ["", "project", "modules", "packages", "dependencies"])]
    section: String,
    #[arg(long, default_value_t = 0)]
    package_depth: u32,
    #[arg(long, default_value = "")]
    signature: String,
    #[arg(long, default_value = "", conflicts_with = "package_prefix")]
    package: String,
    #[arg(long, default_value = "", conflicts_with = "package")]
    package_prefix: String,
    #[arg(long = "path")]
    paths: Vec<String>,
    #[arg(long, value_name = "START:END", value_parser = parse_source_lines)]
    lines: Option<(u32, u32)>,
    #[arg(long = "kind", default_value = "")]
    entity_kind: String,
    #[arg(long, default_value = "")]
    annotation: String,
    #[arg(long)]
    meta: bool,
    #[arg(long, default_value = "", value_parser = ["", "yes", "unknown", "all"])]
    instantiability: String,
    #[arg(long)]
    transitive: bool,
    #[arg(long, default_value = "", value_parser = ["", "auto", "exact", "cha"])]
    algorithm: String,
    #[arg(long, default_value = "", value_parser = ["", "workspace-open", "workspace-closed", "classpath-open"])]
    analysis_world: String,
    #[arg(long, default_value = "")]
    visibility: String,
    #[arg(long)]
    synthetic: Option<bool>,
    #[arg(long, value_parser = ["worktree", "archive"], help = "Select the source of checked text")]
    source_mode: Option<String>,
    #[arg(long)]
    regex: bool,
    #[arg(long)]
    ignore_case: bool,
    #[arg(long, default_value_t = 0)]
    context: u32,
    #[arg(long = "in", default_value = "names", value_parser = ["names", "comments", "names,comments"])]
    search_in: String,
    #[arg(default_value = "")]
    selector: String,
    #[arg(long, default_value = "")]
    revision: String,
    #[arg(long, default_value = "ALL")]
    scope: String,
    #[arg(long, default_value = "")]
    world: String,
    #[arg(long, default_value = "")]
    module: String,
    #[arg(long,value_parser=["in","out","both"])]
    direction: Option<String>,
    #[arg(long, default_value = "")]
    relation: String,
    #[arg(long)]
    unique: bool,
    #[arg(long)]
    full: bool,
    #[arg(long)]
    strict: bool,
    #[arg(long)]
    execute: bool,
    #[arg(long)]
    background: bool,
    #[arg(long, default_value = "")]
    base: String,
    #[arg(long, default_value = "")]
    target: String,
    #[arg(long, default_value = "")]
    cursor: String,
    #[arg(long, default_value = "")]
    name: String,
    #[arg(long, default_value_t = codeana_model::DEFAULT_MAX_RECORDS, help = "Maximum records in the response page")]
    max_records: u32,
    #[arg(long, default_value_t = codeana_model::DEFAULT_MAX_OUTPUT_BYTES, value_parser = clap::value_parser!(u64).range(2048..=8388608), help = "Maximum encoded response bytes per page")]
    max_output_bytes: u64,
    #[arg(long, default_value_t = 1)]
    depth: u32,
    #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(0..=codeana_model::MAX_TASK_DEADLINE_SECONDS))]
    deadline_seconds: u64,
    #[arg(long)]
    source_version: Option<String>,
    #[arg(long)]
    toolchain: Option<String>,
    #[arg(long)]
    suggestions: Option<bool>,
    #[arg(long, default_value = "")]
    expected_revision: String,
    #[arg(long)]
    request_id: Option<String>,
    #[arg(long)]
    export: Option<PathBuf>,
}
fn parse_source_lines(value: &str) -> Result<(u32, u32), &'static str> {
    let range = value
        .split_once(':')
        .and_then(|(start, end)| Some((start.parse().ok()?, end.parse().ok()?)))
        .filter(|&(start, end)| start > 0 && start <= end);
    range.ok_or("use START:END with 1 <= START <= END")
}

struct WatchOptions<'a> {
    after_seq: u64,
    export: Option<&'a Path>,
    markdown: bool,
    requested: &'a Request,
    observing: bool,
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
            message = stream.message() => message.context(codeana_model::DomainError::new(codeana_model::ErrorCode::EventStreamInterrupted, format!("task={id}; last_seq={last_seq}")))?,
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
            request.operation = context.operation;
        }
        request.delivery.format = Some(context.format);
        request.delivery.detail = Some(context.detail);
        request.max_output_bytes = context.max_output_bytes;
    } else {
        if context.operation != codeana_model::Operation::Unspecified {
            request.operation = context.operation;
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
            std::process::exit(1);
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
    if let Some(query) = command_contract::query_mut(&mut cli.command) {
        output_io::preflight(query.export.as_deref())?;
    }
    if let Command::QueryBatch {
        plan,
        format,
        strict,
    } = &cli.command
    {
        return query_batch::execute(&cli, plan, format == "text", *strict).await;
    }
    let markdown = matches!(&cli.command, Command::Report(args) if args.query.format.as_deref() == Some("markdown"));
    let prepare_only = matches!(&cli.command, Command::Index(args) if args.prepare_only);
    let prepare = prepare_only || matches!(&cli.command, Command::Index(args) if args.prepare);
    let resume = matches!(&cli.command, Command::Index(args) if args.resume);
    let home = cli.home.map_or_else(default_home, Ok)?;
    let (operation, a) = match cli.command {
        Command::QueryBatch { .. } => unreachable!("batch has its own input syntax"),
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
            return local_response(&serde_json::json!({"hello":response.message}), &output);
        }
        Command::Daemon { action } => return operations::daemon(&home, action).await,
        Command::Task { action } => return operations::task(&home, action).await,
        Command::Index(a) => ("index", a.query),
        Command::Compare(_) => unreachable!("comparison handled before daemon discovery"),
        Command::Doctor(a) => ("doctor", a),
        Command::Resolve(a) => ("resolve", a),
        Command::SearchCode(a) => ("search-code", a),
        Command::SearchComments(a) => ("search-comments", a),
        Command::Structure(a) => ("structure", a),
        Command::Calls(a) => ("calls", a),
        Command::CallSites(a) => ("call-sites", a),
        Command::References(a) => ("references", a),
        Command::Source(a) => ("source", a),
        Command::Annotations(a) => ("annotations", a),
        Command::TypeRelations(a) => ("type-relations", a),
        Command::CallableRelations(a) => ("callable-relations", a),
        Command::RuntimeImplementations(a) => ("runtime-implementations", a),
        Command::Dispatch(a) => ("dispatch", a),
        Command::Trace(a) => ("trace", a),
        Command::Overview(a) => ("overview", a),
        Command::SearchText(a) => ("search-text", a),
        Command::Pipeline(a) => ("pipeline", a),
        Command::Report(a) => ("report", a.query),
        Command::Gc(a) => ("gc", a),
        Command::Recover(a) => ("recover", a),
    };
    let (stages, stage_lines) = if operation == "pipeline" && a.cursor.is_empty() {
        match pipeline::read(Path::new(&a.selector)) {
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
        && (a.direction.is_some() || !a.relation.is_empty()))
        || stages.iter().any(|stage| stage.operation == "references");
    let mut paths = a.paths;
    let worktree_source = a
        .lines
        .map(|(start_line, end_line)| codeana_model::WorktreeSource {
            path: paths.pop().expect("source --path validated with --lines"),
            start_line,
            end_line,
        });
    let compact_sites = operation == "call-sites"
        && a.cursor.is_empty()
        && !a.detail
        && !a.background
        && a.format.as_deref() != Some("json");
    let mut req = Request {
        source_mode: a.source_mode.as_deref().map(str::parse).transpose()?,
        worktree_source,
        delivery: codeana_model::DeliveryOptions {
            format: if a.compact || compact_sites {
                Some(codeana_model::OutputFormat::CompactText)
            } else {
                a.format
                    .as_deref()
                    .filter(|s| *s != "markdown")
                    .map(str::parse)
                    .transpose()?
            },
            detail: a.supplied.iter().any(|s| s == "detail").then_some(a.detail),
            supplied: a
                .supplied
                .iter()
                .filter(|field| *field != "prepare_only")
                .cloned()
                .collect(),
            project_explicit: cli.project_explicit,
        },
        overview_section: if operation == "overview" {
            a.section.clone()
        } else {
            String::new()
        },
        overview_depth: a.package_depth,
        signature: a.signature,
        package: a.package,
        package_prefix: a.package_prefix,
        paths,
        entity_kind: a.entity_kind,
        annotation: a.annotation,
        visibility: a.visibility,
        synthetic: a.synthetic,
        text_regex: a.regex,
        text_ignore_case: a.ignore_case,
        text_context: a.context,
        search_in: a.search_in.parse()?,
        request_id: a.request_id.unwrap_or_else(|| new_id("request")).into(),
        project: codeana_application::project_path(&cli.project)?
            .to_str()
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::NonUtf8Project,
                "",
            ))?
            .into(),
        operation: operation.parse()?,
        selector: if operation == "pipeline" {
            String::new()
        } else {
            a.selector
        },
        revision: a.revision,
        scope: a.scope,
        world: a.world,
        module: a.module,
        direction: a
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
        relation: a.relation,
        unique: a.unique,
        meta: a.meta,
        instantiability: a.instantiability.parse()?,
        transitive: a.transitive,
        algorithm: a.algorithm.parse()?,
        analysis_world: a.analysis_world.parse()?,
        full: a.full,
        resume,
        activate: a.activate,
        comparison: None,
        strict: a.strict,
        execute: a.execute,
        background: a.background,
        base: a.base,
        target: a.target,
        cursor: a.cursor,
        name: String::new(),
        stages,
        max_records: a.max_records,
        max_output_bytes: a.max_output_bytes,
        depth: a.depth,
        deadline_seconds: a.deadline_seconds,
        source_version: a.source_version,
        toolchain: a.toolchain,
        suggestions: a.suggestions,
        expected_revision: a.expected_revision,
    };
    if !req.cursor.is_empty() {
        req = Request {
            operation: req.operation,
            request_id: req.request_id,
            project: req.project,
            cursor: req.cursor,
            max_records: if a.supplied.iter().any(|s| s == "max_records") {
                req.max_records
            } else {
                0
            },
            max_output_bytes: if a.supplied.iter().any(|s| s == "max_output_bytes") {
                req.max_output_bytes
            } else {
                0
            },
            deadline_seconds: req.deadline_seconds,
            delivery: req.delivery,
            ..Default::default()
        };
    }
    if req.cursor.is_empty()
        && let Err(error) = codeana_application::preflight_request(&req)
    {
        eprintln!("{}", pipeline::diagnostic(&error, &req, &stage_lines));
        return Ok(2);
    }
    if req.operation == codeana_model::Operation::Doctor {
        let home = codeana_application::inspect_home(&home)?.unwrap_or(home);
        let runtime = operations::doctor_runtime(&home).await;
        let output = codeana_application::doctor(&home, Path::new(&req.project), &req, &runtime)?;
        return codeana_cli::emit_local(
            &req,
            codeana_model::TaskResult::success(output),
            a.export.as_deref(),
        );
    }
    if prepare {
        let show_details = a.detail;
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
                &prepared,
                &codeana_cli::LocalOutputArgs {
                    format: a.format,
                    detail: a.detail,
                    export: a.export,
                    max_output_bytes: a.max_output_bytes,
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
    if !req.background && codeana_application::is_query_operation(req.operation) {
        return direct_query::execute(
            &mut client,
            &e,
            p::QueryInput {
                plan: Some(p::query_input::Plan::Query(request)),
            },
            &req,
            a.export.as_deref(),
        )
        .await;
    }
    let accepted = connection::client_phase(
        "cli_submit",
        client.submit_task(authenticated(request, &e)?),
    )
    .await?
    .into_inner();
    if req.background {
        let output = LocalOutputArgs {
            format: a.format.clone(),
            detail: a.detail,
            export: None,
            max_output_bytes: a.max_output_bytes,
        };
        return local_response(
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
                export: a.export.as_deref(),
                markdown,
                requested: &req,
                observing: false,
            },
        ),
    )
    .await
}
