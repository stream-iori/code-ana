use anyhow::Result;
use clap::Parser;
use codeana_application::maven_inputs::{ExportOptions, export, preflight_destinations};
use codeana_cli::{LocalOutputArgs, local_response, output_io};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Parser)]
#[command(
    version,
    about = "Export Maven metadata for a Java index",
    after_help = "Use --export to save the receipt separately from the manifest."
)]
struct Args {
    #[arg(long, default_value = ".", help = "Maven reactor root")]
    project: PathBuf,
    #[arg(
        long,
        value_name = "NEWPATH",
        help = "Write the schema 4 input manifest"
    )]
    output: PathBuf,
    #[arg(long, default_value = "mvn", help = "Maven executable")]
    maven: String,
    #[arg(long, help = "Maven user settings file")]
    settings: Option<PathBuf>,
    #[arg(long = "profile", help = "Select a Maven profile (repeatable)")]
    profiles: Vec<String>,
    #[arg(long = "module", help = "Select a reactor module (repeatable)")]
    modules: Vec<String>,
    #[arg(long = "scope", value_parser = ["MAIN", "TEST"], default_values = ["MAIN", "TEST"])]
    scopes: Vec<String>,
    #[arg(long, help = "Resolve dependencies offline")]
    offline: bool,
    #[arg(long, help = "Export source roots without dependency resolution")]
    source_only: bool,
    #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u64).range(1..=3600), help = "Maven time limit in seconds")]
    timeout: u64,
    #[arg(long, help = "Use this Maven extension JAR")]
    extension: Option<PathBuf>,
    #[arg(long, help = "Use this Java 8 JDK for Maven")]
    java_home: Option<PathBuf>,
    #[command(flatten)]
    response: LocalOutputArgs,
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    let code = match run(args).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{error:#}");
            1
        }
    };
    std::process::exit(code);
}

async fn run(args: Args) -> Result<i32> {
    output_io::ensure_open()?;
    output_io::preflight(args.response.export.as_deref())?;
    preflight_destinations(&args.output, args.response.export.as_deref())?;
    let options = ExportOptions {
        project: args.project,
        manifest: None,
        output: args.output.clone(),
        maven: args.maven,
        settings: args.settings,
        profiles: args.profiles,
        modules: args.modules,
        scopes: args.scopes,
        offline: args.offline,
        source_only: args.source_only,
        timeout: args.timeout,
        extension: args.extension,
        java_home: args.java_home,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let task_cancel = cancel.clone();
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut task = tokio::task::spawn_blocking(move || export(&options, &task_cancel));
    let result = tokio::select! {
        result = &mut task => result?,
        _ = tokio::signal::ctrl_c() => { cancel.store(true, Ordering::Release); task.await? },
        _ = term.recv() => { cancel.store(true, Ordering::Release); task.await? },
    };
    let result = match result {
        Ok(result) => result,
        Err(error) if cancel.load(Ordering::Acquire) => {
            eprintln!("{error:#}");
            return Ok(130);
        }
        Err(error) => return Err(error),
    };
    let partial = !result.dependency_failures.is_empty()
        && result
            .modules
            .iter()
            .any(|m| m.classpath.values().any(|c| !c.is_empty()));
    let value = serde_json::json!({
        "manifest": args.output,
        "modules": result.modules.len(),
        "analysis_mode": if result.resolved_classpath || partial { "semantic" } else { "source_only" },
        "classpath_status": if partial {"partial"} else if result.resolved_classpath { "available" } else { "unavailable" },
        "dependency_mode": result.dependency_mode,
        "dependency_failures": result.dependency_failures,
    });
    local_response("java-inputs-export", &value, &args.response)
}
