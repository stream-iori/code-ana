//! Branch comparison needs a daemon only for graph evidence and worker verification.
use super::{
    Cli, Context, Duration, LocalOutputArgs, PathBuf, Result, TaskInput, connect, default_home,
    direct_query, map, new_id, output_io, p, private_home,
};
use codeana_model::{
    DeliveryOptions, Operation, OutputFormat,
    compare::{self, Options},
};

#[derive(clap::Args)]
pub(super) struct Args {
    #[arg(value_name = "BEFORE", required_unless_present_any = ["cursor", "verify_ref"])]
    before: Option<String>,
    #[arg(value_name = "AFTER", required_unless_present_any = ["cursor", "verify_ref"])]
    after: Option<String>,
    #[arg(long, help = "Include bounded Git patches in file rows")]
    patch: bool,
    #[arg(
        long,
        value_name = "REQUEST.json",
        help = "Verify one call or reference at before/after UTF-16 anchors"
    )]
    verify: Option<PathBuf>,
    #[arg(
        long,
        value_name = "REF",
        help = "Verify a retained comparison candidate"
    )]
    verify_ref: Option<String>,
    #[arg(
        long,
        value_name = "PATH",
        help = "Read one exact changed path, matching either side of a rename"
    )]
    path: Option<String>,
    #[arg(
        long,
        value_name = "REVISION",
        requires = "path",
        help = "Expected active graph revision for a file lookup"
    )]
    revision: Option<String>,
    #[arg(long, help = "Continue a comparison with its pinned commits")]
    cursor: Option<String>,
    #[arg(long="limit", default_value_t = codeana_model::DEFAULT_MAX_RECORDS, value_parser = clap::value_parser!(u32).range(2..=1024), help = "Maximum rows including the comparison summary")]
    max_records: u32,
    #[arg(long="timeout", hide_short_help = true, default_value_t = 120, value_parser = clap::value_parser!(u64).range(1..=codeana_model::MAX_TASK_DEADLINE_SECONDS), help = "Execution deadline in seconds")]
    deadline_seconds: u64,
    #[command(flatten)]
    output: LocalOutputArgs,
}

pub(super) async fn execute(cli: &Cli, args: &Args) -> Result<i32> {
    output_io::preflight(args.output.export.as_deref())?;
    let verify = if let Some(path) = &args.verify {
        let bytes = codeana_config::bounded_read(path, 16 << 10).with_context(|| {
            format!(
                "read --verify REQUEST.json at {} (use compare BEFORE AFTER --verify REQUEST.json)",
                path.display()
            )
        })?;
        match serde_json::from_slice(&bytes) {
            Ok(request) => Some(request),
            Err(error) => {
                eprintln!(
                    "invalid --verify request {}: {error}. Use compare BEFORE AFTER --verify REQUEST.json",
                    path.display()
                );
                return Ok(2);
            }
        }
    } else {
        None
    };
    let project = codeana_application::project_path(&cli.project)?;
    let mut req = TaskInput {
        project: project.to_str().context("NON_UTF8_PROJECT")?.into(),
        request_id: new_id("compare").into(),
        base: args.before.clone().unwrap_or_default(),
        cursor: args.cursor.clone().unwrap_or_default(),
        revision: args.revision.clone().unwrap_or_default(),
        comparison: Some(Options {
            patch: args.patch,
            verify,
            verify_ref: args.verify_ref.clone().unwrap_or_default(),
        }),
        delivery: DeliveryOptions {
            project_explicit: cli.project_explicit,
            ..args.output.request()?.delivery
        },
        deadline_seconds: args.deadline_seconds,
        command: codeana_model::OperationArgs {
            operation: Operation::Compare,
            target: args.after.clone().unwrap_or_default(),
            paths: args.path.iter().cloned().collect(),
            max_records: args.max_records,
            max_output_bytes: args.output.max_output_bytes,
            ..Default::default()
        },
        ..Default::default()
    };
    if args.cursor.is_none() && !args.output.json && !args.output.detail {
        req.delivery.format = Some(OutputFormat::CompactText);
    }
    if let Err(error) = compare::restore_format(&mut req)
        .map_err(Into::into)
        .and_then(|()| codeana_application::preflight_request(&req))
    {
        eprintln!("{error:#}");
        return Ok(2);
    }
    let home = cli.home.clone().map_or_else(default_home, Ok)?;
    if args.verify_ref.is_some()
        || args.verify.is_some() && !home.is_file()
        || home.join("catalog.db").is_file()
    {
        let home = private_home(&home)?;
        let mut connection = connect(&home, true).await?;
        if req.delivery.format() == OutputFormat::CompactText || !req.command.paths.is_empty() {
            connection.require_compact_output()?;
        }
        return direct_query::execute(
            &mut connection.client,
            &connection.endpoint,
            p::QueryInput {
                plan: Some(p::query_input::Plan::Query(map(&req)?)),
            },
            &req,
            args.output.export.as_deref(),
        )
        .await;
    }
    let cancel = tokio_util::sync::CancellationToken::new();
    let token = cancel.clone();
    let request = req.clone();
    let mut work = tokio::task::spawn_blocking(move || {
        codeana_application::compare_source(&project, &home, &request, &token)
    });
    let deadline = tokio::time::sleep(Duration::from_secs(req.deadline_seconds));
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut result = tokio::select! {
        result = &mut work => result??,
        _ = deadline => {
            cancel.cancel();
            let _ = work.await;
            eprintln!("TIMEOUT");
            return Ok(124);
        },
        _ = tokio::signal::ctrl_c() => {
            cancel.cancel();
            let _ = work.await;
            return Ok(130);
        },
        _ = term.recv() => {
            cancel.cancel();
            let _ = work.await;
            return Ok(130);
        }
    };
    let bytes = codeana_application::render_response(&req, &mut result)?;
    output_io::emit(&req, &result, &bytes, args.output.export.as_deref())
}
