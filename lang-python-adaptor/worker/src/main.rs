//! Process-isolated Pyrefly worker. Only captured inputs enter the backend.
use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use codeana_contracts::performance::{Capture, Metric, Report, Timer};
use codeana_contracts::{envelope, map, worker as w, worker::envelope::Body};
use codeana_graph_io::stream::{GraphStream, GraphStreamEvent};
use codeana_model::*;
use codeana_worker_runtime::{FrameReader, write_frame};
use std::{
    os::fd::FromRawFd,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::net::UnixStream;

#[cfg(test)]
mod tests;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    fd: i32,
    #[arg(long, hide = true)]
    diagnostics_fd: Option<i32>,
}

struct Stop(Arc<AtomicBool>);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[allow(clippy::too_many_arguments)]
async fn analyze(
    config: python::AnalysisConfig,
    manifest: Manifest,
    request: w::Analyze,
    attempt: &str,
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    budget: AnalysisContext,
) -> Result<()> {
    ensure!(request.full, "PYTHON_FULL_ANALYSIS_REQUIRED");
    let replacements = manifest
        .files
        .iter()
        .filter(|s| s.language == "python" && !s.auxiliary)
        .map(|s| {
            map(&Owner {
                world: s.world.clone().into(),
                producer: python::PRODUCER.into(),
                kind: "source".into(),
                id: s.path.clone(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    write_frame(
        writer,
        &envelope(
            attempt,
            Body::Begin(w::Begin {
                mode: "full".into(),
                baseline: request.baseline,
                manifest: manifest.id(),
                profile: request.profile.clone(),
                producer: python::PRODUCER.into(),
                replacements,
            }),
        ),
    )
    .await?;
    let stopped = Arc::new(AtomicBool::new(false));
    let _stop = Stop(stopped.clone());
    let (sender, mut records) = GraphStream::channel();
    let meter = budget;
    let capture = Capture::current();
    let produce = move || -> Result<_> {
        let check = || {
            if stopped.load(Ordering::Relaxed) {
                meter.cancel();
            }
            meter.checkpoint()?;
            Ok(())
        };
        eprintln!("codeana-python-phase=analyze");

        use codeana_graph_io::archive::{MAGIC, read_row_with_budget, write_row};
        use codeana_worker_runtime::checkpoint::Spool;
        use sha2::{Digest, Sha256};
        use std::io::{BufReader, Read, Write};

        let spool = Spool::open(&request.checkpoint_spool)?;
        codeana_graph_io::producer::produce(&sender, u64::MAX, u64::MAX, &check, |push| {
            codeana_python_adaptor::frozen::visit_worlds(&config, &check, &meter, |world, solve| {
                let emit =
                    |mut push: &mut dyn FnMut(codeana_contracts::graph::Row) -> Result<()>| {
                        eprintln!("codeana-python-world=solve {world}");
                        Capture::checkpoint("python_world_solve", [1, 0]);
                        let analysis = solve()?;
                        Capture::checkpoint("python_world_retained", [1, analysis.modules.len()]);
                        let _records = Timer::start(Metric::PythonRecords, 0, false);
                        codeana_python_adaptor::records::emit_with_context(
                            &[analysis],
                            &manifest,
                            &request.profile,
                            &meter,
                            &mut push,
                        )
                    };
                let Some(spool) = &spool else {
                    return emit(push);
                };
                let id = digest(&("python-world-rows-v1", &request.profile, world));
                let (file, hit) = match spool.restore(&id)? {
                    Some(file) => (file, true),
                    None => (
                        spool.save(&id, &check, |output| {
                            output.write_all(&MAGIC)?;
                            let mut sha = Sha256::new();
                            emit(&mut |row| {
                                write_row(output, &row, &mut sha)?;
                                Ok(())
                            })
                        })?,
                        false,
                    ),
                };
                let mut file = BufReader::new(file);
                let mut magic = [0; 4];
                file.read_exact(&mut magic)?;
                ensure!(magic == MAGIC, "PYTHON_CHECKPOINT_FORMAT");
                let mut sha = Sha256::new();
                while let Some(row) = read_row_with_budget(&mut file, &mut sha, Some(&meter))? {
                    check()?;
                    ensure!(
                        row.world.is_empty() || row.world == world,
                        "PYTHON_CHECKPOINT_WORLD"
                    );
                    push(row)?;
                }
                if hit {
                    spool.hit(&id, &check)?;
                }
                Ok(())
            })
        })
    };
    let work = tokio::task::spawn_blocking(move || capture.sync(produce));
    let mut seq = 0;
    let mut delivery = None;
    while let Some(item) = records.recv().await {
        // Python sends Begin before solving, so start delivery at the first available row batch.
        delivery.get_or_insert_with(|| Timer::wall(Metric::WorkerDelivery));
        match item.event {
            GraphStreamEvent::Batch(rows) => {
                let frame = envelope(attempt, Body::Chunk(w::Chunk { seq, rows }));

                write_frame(writer, &frame).await?;
                seq += 1;
            }
            GraphStreamEvent::VerifiedEnd(_) => break,
            GraphStreamEvent::Begin { .. } => anyhow::bail!("UNEXPECTED_GRAPH_BEGIN"),
        }
    }
    let (count, checksum) = work.await??;
    write_frame(
        writer,
        &envelope(
            attempt,
            Body::End(w::End {
                chunks: seq,
                count,
                checksum,
            }),
        ),
    )
    .await?;
    Ok(())
}

async fn session(socket: UnixStream) -> Result<()> {
    let (mut input, mut writer) = socket.into_split();
    let mut frames = FrameReader::default();
    let mut selected: Option<(python::AnalysisConfig, Manifest)> = None;
    let mut control = codeana_worker_runtime::session::Session::new(
        codeana_worker_runtime::session::ReusePolicy::FreshProcess,
    );
    loop {
        let frame = if control.attempt().is_none() {
            frames.next_bootstrap(&mut input).await?
        } else {
            frames.next(&mut input).await?
        };
        control.admit(&frame)?;
        let attempt = frame.attempt;
        match frame.body {
            Some(Body::Hello(h)) => {
                ensure!(
                    h.protocol == WORKER_PROTOCOL_VERSION && h.fact_ir == VERSION,
                    "UNSUPPORTED_PROTOCOL"
                );
                write_frame(
                    &mut writer,
                    &envelope(
                        &attempt,
                        Body::Hello(w::Hello {
                            protocol: WORKER_PROTOCOL_VERSION,
                            fact_ir: VERSION,
                            producer: python::PRODUCER.into(),
                            ..Default::default()
                        }),
                    ),
                )
                .await?;
            }
            Some(Body::Discover(d)) => {
                let discovered: Result<_> = async {
                    let context_languages =
                        codeana_contracts::build_context::discovery(&d, AnalysisBackend::Python)?;
                    let Some(w::discover::Config::Python(descriptor)) = d.config else {
                        bail!("PYTHON_DISCOVERY_CONFIG");
                    };
                    let config =
                        tokio::task::spawn_blocking(move || -> Result<python::AnalysisConfig> {
                            use std::io::Read;
                            let mut bytes = Vec::new();
                            std::fs::File::open(&descriptor.input)?
                                .take(descriptor.bytes.saturating_add(1))
                                .read_to_end(&mut bytes)?;
                            ensure!(
                                bytes.len() as u64 == descriptor.bytes
                                    && hash(&bytes) == descriptor.sha256,
                                "PYTHON_INPUT_CHANGED"
                            );
                            let config: python::AnalysisConfig = serde_json::from_slice(&bytes)?;
                            config.inputs.validate().map_err(anyhow::Error::msg)?;
                            Ok(config)
                        })
                        .await??;
                    let manifest: Manifest = map(&d.manifest.context("MANIFEST_REQUIRED")?)?;
                    let mut context = BuildContext {
                        unit: d.unit.clone().into(),
                        source_languages: context_languages,
                        worlds: BuildContext::worlds_for(&manifest, AnalysisBackend::Python),
                        semantic_digest: String::new(),
                        modules: config
                            .inputs
                            .contexts
                            .iter()
                            .map(|c| c.module.clone())
                            .collect(),
                        details: BackendContext::Python {
                            python_version: "3.12".into(),
                            platform: "darwin".into(),
                            adapter: python::ADAPTER_VERSION.into(),
                            backend_commit: codeana_python_adaptor::BACKEND_COMMIT.into(),
                        },
                        producer: python::PRODUCER.into(),
                        capabilities: vec![
                            "declarations".into(),
                            "references".into(),
                            "calls".into(),
                        ],
                    };
                    if config.inputs.contexts.len() >= 2 {
                        context
                            .capabilities
                            .push(codeana_worker_runtime::checkpoint::CAPABILITY.into());
                    }
                    context.seal();
                    write_frame(
                        &mut writer,
                        &envelope(&attempt, Body::Context(map(&context)?)),
                    )
                    .await?;
                    Ok((config, manifest))
                }
                .await;
                match discovered {
                    Ok(input) => {
                        selected = Some(input);
                        control.discovered()?;
                    }
                    Err(error) => {
                        let failure =
                            codeana_worker_runtime::analysis::failure(&error, "DISCOVERY_FAILED");
                        write_frame(&mut writer, &envelope(&attempt, Body::Failure(failure)))
                            .await?;
                        return Ok(());
                    }
                }
            }
            Some(Body::Analyze(request)) => {
                let (config, captured) = selected.as_ref().context("DISCOVER_REQUIRED")?;
                let manifest: Manifest =
                    map(request.manifest.as_ref().context("MANIFEST_REQUIRED")?)?;
                ensure!(manifest.id() == captured.id(), "INPUT_DRIFT");
                let deadline =
                    codeana_worker_runtime::analysis::task_deadline(request.deadline_ms)?;
                let execution = AnalysisContext::execution(deadline);
                let timings = Report::worker(AnalysisBackend::Python, &attempt);
                let result = tokio::select! {
                    biased;
                    incoming = frames.next_cancel(&mut input) => {
                        codeana_worker_runtime::analysis::expect_cancel(incoming?, &attempt)?;
                        let failure = w::Failure { code: "CANCELLED".into(), ..Default::default() };
                        let _ = tokio::time::timeout(std::time::Duration::from_millis(50),
                            write_frame(&mut writer, &envelope(&attempt, Body::Failure(failure)))).await;
                        return Ok(());
                    }
                    result = timings.capture.scope(analyze(config.clone(), manifest, request, &attempt, &mut writer, execution)) => result,
                };
                if let Err(error) = result {
                    let failure =
                        codeana_worker_runtime::analysis::failure(&error, "PYTHON_ANALYSIS_FAILED");
                    write_frame(&mut writer, &envelope(&attempt, Body::Failure(failure))).await?;
                    return Ok(());
                }
                control.completed()?;
            }
            Some(Body::Ack(ack)) => {
                write_frame(
                    &mut writer,
                    &envelope(
                        &attempt,
                        Body::Acked(w::Acked {
                            revision: ack.revision,
                        }),
                    ),
                )
                .await?;
                control.acked()?;
                return Ok(());
            }
            Some(Body::Cancel(_)) => return Ok(()),
            _ => bail!("UNEXPECTED_WORKER_MESSAGE"),
        }
    }
}
// Match the pinned backend's default thread-pool stack. Its recursive solver
// runs inline on our blocking thread; Tokio's 2 MiB default is insufficient.
const ANALYSIS_STACK_BYTES: usize = 10 * 1024 * 1024;

fn main() -> Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(1)
        .thread_stack_size(ANALYSIS_STACK_BYTES)
        .enable_all()
        .build()?
        .block_on(run())
}

async fn run() -> Result<()> {
    let args = Args::parse();
    // SAFETY: the daemon exclusively transfers the optional diagnostic descriptor.
    let _diagnostics = unsafe { codeana_worker_runtime::diagnostics::start(args.diagnostics_fd) };
    ensure!(args.fd >= 3, "DEDICATED_FD_REQUIRED");
    // SAFETY: the supervisor exclusively transfers this owned IPC descriptor.
    let socket = unsafe { std::os::unix::net::UnixStream::from_raw_fd(args.fd) };
    socket.set_nonblocking(true)?;
    session(UnixStream::from_std(socket)?).await
}
