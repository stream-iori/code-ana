//! Process-isolated Rust analysis over immutable captured inputs.
use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use codeana_contracts::performance::{Capture, Metric, Report, Timer};
use codeana_contracts::{envelope, map, worker as w, worker::envelope::Body};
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
#[derive(Parser)]
struct Args {
    #[arg(long)]
    fd: Option<i32>,
    #[arg(long, hide = true)]
    diagnostics_fd: Option<i32>,
    /// Internal preparation helper: shares config validation and globset with capture.
    #[arg(long)]
    prepare_inputs: bool,
}
async fn run() -> Result<()> {
    let args = Args::parse();
    // SAFETY: the daemon exclusively transfers the optional diagnostic descriptor.
    let _diagnostics = unsafe { codeana_worker_runtime::diagnostics::start(args.diagnostics_fd) };
    if args.prepare_inputs {
        use std::io::Read;
        ensure!(args.fd.is_none(), "DEDICATED_FD_CONFLICT");
        let mut bytes = Vec::new();
        std::io::stdin()
            .take((32 << 20) + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 32 << 20, "RUST_INPUT_BUDGET");
        let result = codeana_config::rust_inputs::prepare(serde_json::from_slice(&bytes)?)?;
        println!("{}", serde_json::to_string(&result)?);
        return Ok(());
    }
    let fd = args.fd.context("DEDICATED_FD_REQUIRED")?;
    ensure!(fd >= 3, "DEDICATED_FD_REQUIRED");
    // SAFETY: descriptor 3 is exclusively transferred by the supervisor.
    let socket = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
    socket.set_nonblocking(true)?;
    session(UnixStream::from_std(socket)?).await
}
async fn session(socket: UnixStream) -> Result<()> {
    let (mut input, mut ipc) = socket.into_split();
    let mut frames = FrameReader::default();
    let mut selected: Option<(rust::AnalysisConfig, Manifest)> = None;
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
                    &mut ipc,
                    &envelope(
                        &attempt,
                        Body::Hello(w::Hello {
                            protocol: WORKER_PROTOCOL_VERSION,
                            fact_ir: VERSION,
                            producer: rust::PRODUCER.into(),
                            ..Default::default()
                        }),
                    ),
                )
                .await?;
            }
            Some(Body::Discover(d)) => {
                let discovered: Result<_> = async {
                    let context_languages =
                        codeana_contracts::build_context::discovery(&d, AnalysisBackend::Rust)?;
                    let Some(w::discover::Config::Rust(descriptor)) = d.config else {
                        bail!("RUST_DISCOVERY_CONFIG");
                    };
                    let config =
                        tokio::task::spawn_blocking(move || -> Result<rust::AnalysisConfig> {
                            use std::io::Read;
                            let mut bytes = Vec::new();
                            std::fs::File::open(&descriptor.input)?
                                .take(descriptor.bytes.saturating_add(1))
                                .read_to_end(&mut bytes)?;
                            ensure!(
                                bytes.len() as u64 == descriptor.bytes
                                    && hash(&bytes) == descriptor.sha256,
                                "RUST_INPUT_CHANGED"
                            );
                            let config: rust::AnalysisConfig = serde_json::from_slice(&bytes)?;
                            config.inputs.validate().map_err(anyhow::Error::msg)?;
                            Ok(config)
                        })
                        .await??;
                    let manifest: Manifest = map(&d.manifest.context("MANIFEST_REQUIRED")?)?;
                    let mut context = BuildContext {
                        unit: d.unit.clone().into(),
                        source_languages: context_languages,
                        worlds: BuildContext::worlds_for(&manifest, AnalysisBackend::Rust),
                        semantic_digest: String::new(),
                        modules: config
                            .inputs
                            .crates
                            .iter()
                            .filter(|c| c.publish)
                            .map(|c| c.module.clone())
                            .collect(),
                        details: BackendContext::Rust {
                            toolchain: config.inputs.toolchain.clone(),
                            adapter: codeana_rust_adaptor::ADAPTER_VERSION.into(),
                        },
                        producer: rust::PRODUCER.into(),
                        capabilities: vec![
                            "declarations".into(),
                            "references".into(),
                            "calls".into(),
                        ],
                    };
                    if codeana_rust_adaptor::checkpoint_batches(&config).len() >= 2 {
                        context
                            .capabilities
                            .push(codeana_worker_runtime::checkpoint::CAPABILITY.into());
                    }
                    context.seal();
                    write_frame(&mut ipc, &envelope(&attempt, Body::Context(map(&context)?)))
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
                        write_frame(&mut ipc, &envelope(&attempt, Body::Failure(failure))).await?;
                        return Ok(());
                    }
                }
            }
            Some(Body::Analyze(a)) => {
                let (config, captured) = selected.as_ref().context("DISCOVER_REQUIRED")?;
                let manifest: Manifest = map(a.manifest.as_ref().context("MANIFEST_REQUIRED")?)?;
                ensure!(manifest.id() == captured.id(), "INPUT_DRIFT");
                let deadline = codeana_worker_runtime::analysis::task_deadline(a.deadline_ms)?;
                let execution = AnalysisContext::execution(deadline);
                let timings = Report::worker(AnalysisBackend::Rust, &attempt);
                let result = tokio::select! {
                    biased;
                    incoming = frames.next_cancel(&mut input) => {
                        codeana_worker_runtime::analysis::expect_cancel(incoming?, &attempt)?;
                        let failure = w::Failure { code: "CANCELLED".into(), ..Default::default() };
                        let _ = tokio::time::timeout(std::time::Duration::from_millis(50),
                            write_frame(&mut ipc, &envelope(&attempt, Body::Failure(failure)))).await;
                        return Ok(());
                    }
                    result = timings.capture.scope(analyze_stream(config.clone(), a, manifest, attempt.clone(), &mut ipc, execution)) => result,
                };
                if let Err(error) = result {
                    let failure =
                        codeana_worker_runtime::analysis::failure(&error, "RUST_ANALYSIS_FAILED");
                    write_frame(&mut ipc, &envelope(&attempt, Body::Failure(failure))).await?;
                    return Ok(());
                }
                control.completed()?;
            }
            Some(Body::Ack(ack)) => {
                write_frame(
                    &mut ipc,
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
struct StopOnDrop(Arc<AtomicBool>);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}
#[allow(clippy::too_many_arguments)]
async fn analyze_stream(
    mut config: rust::AnalysisConfig,
    a: w::Analyze,
    manifest: Manifest,
    attempt: String,
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    budget: AnalysisContext,
) -> Result<()> {
    use codeana_graph_io::stream::{GraphStream, GraphStreamEvent};
    let stopped = Arc::new(AtomicBool::new(false));
    let _stop = StopOnDrop(stopped.clone());
    let (header_tx, header_rx) = tokio::sync::oneshot::channel();
    let (sender, mut records) = GraphStream::channel();
    let metrics = sender.metrics.clone();
    let meter = budget;
    let capture = Capture::current();
    let produce = move || -> Result<(u64, String)> {
        let check = || {
            ensure!(!stopped.load(Ordering::Relaxed), "CANCELLED");
            meter.checkpoint()?;
            Ok(())
        };
        let baseline: BaselineSummary = if a.full || a.baseline_summary_json.is_empty() {
            BaselineSummary::default()
        } else {
            match serde_json::from_slice::<BaselineInput>(&a.baseline_summary_json)? {
                BaselineInput::Inline(summary) => summary,
                BaselineInput::File(file) => {
                    ensure!(file.bytes <= 64 << 20, "BASELINE_BUDGET");
                    let mut bytes = Vec::new();
                    use std::io::Read;
                    std::fs::File::open(file.path)?
                        .take(file.bytes + 1)
                        .read_to_end(&mut bytes)?;
                    ensure!(
                        bytes.len() as u64 == file.bytes && hash(&bytes) == file.sha256,
                        "BASELINE_CHANGED"
                    );
                    serde_json::from_slice(&bytes)?
                }
            }
        };
        config.baseline = (!a.full).then_some(baseline.rust_states);

        let spool = codeana_worker_runtime::checkpoint::Spool::open(&a.checkpoint_spool)?;
        let analysis = if let Some(spool) = spool {
            use codeana_rust_adaptor::{Batch, analyze_with_batches};
            analyze_with_batches(
                &config,
                &check,
                &meter,
                &mut |catalogue, owners, extract| {
                    let id = digest(&("rust-owner-facts-v1", &a.profile, catalogue, owners));
                    if let Some(file) = spool.restore(&id)? {
                        meter.charge(1, 1, file.metadata()?.len())?;
                        let batch = Batch::decode(std::io::BufReader::new(file), owners)?;
                        spool.hit(&id, &check)?;
                        return Ok(batch);
                    }
                    Capture::checkpoint("rust_batch_extract", [owners.len(), 0]);
                    eprintln!("codeana-rust-batch=extract {id}");
                    let batch = extract()?;
                    spool.save(&id, &check, |output| batch.encode(output))?;
                    Ok(batch)
                },
            )?
        } else {
            codeana_rust_adaptor::analyze_with_context(&config, &check, &meter)?
        };
        let started = std::time::Instant::now();
        eprintln!("codeana-rust-phase=incremental");

        let prepared = codeana_rust_adaptor::records::prepare_with_context(
            &config,
            &analysis,
            config.baseline.as_deref(),
            Some(&meter),
        )?;
        eprintln!(
            "codeana-rust-timing incremental_ms={}",
            started.elapsed().as_millis()
        );
        let replacements = prepared
            .replacements
            .iter()
            .map(|(file, world)| {
                map(&Owner {
                    world: world.clone().into(),
                    producer: rust::PRODUCER.into(),
                    kind: "source".into(),
                    id: file.clone(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        header_tx
            .send(w::Begin {
                mode: if a.full { "full" } else { "delta" }.into(),
                baseline: a.baseline,
                manifest: manifest.id(),
                profile: a.profile,
                producer: rust::PRODUCER.into(),
                replacements,
            })
            .map_err(|_| anyhow::anyhow!("CANCELLED"))?;
        eprintln!("codeana-rust-phase=records");
        let started = std::time::Instant::now();
        let _records = Timer::start(Metric::RustRecords, 0, false);

        let (count, checksum) =
            codeana_graph_io::producer::produce(&sender, u64::MAX, u64::MAX, &check, |push| {
                codeana_rust_adaptor::records::emit_with_context(
                    &config,
                    &analysis,
                    &prepared,
                    Some(&meter),
                    push,
                )
            })?;
        eprintln!(
            "codeana-rust-timing records_and_backpressure_ms={}",
            started.elapsed().as_millis()
        );
        Ok((count, checksum))
    };
    let work = tokio::task::spawn_blocking(move || capture.sync(produce));
    let header = match header_rx.await {
        Ok(header) => header,
        Err(_) => {
            return match work.await? {
                Err(error) => Err(error),
                Ok(_) => bail!("RESULT_BEGIN_MISSING"),
            };
        }
    };
    let _delivery = Timer::wall(Metric::WorkerDelivery);
    write_frame(writer, &envelope(&attempt, Body::Begin(header))).await?;
    let mut seq = 0;
    while let Some(item) = records.recv().await {
        match item.event {
            GraphStreamEvent::Batch(rows) => {
                let frame = envelope(&attempt, Body::Chunk(w::Chunk { seq, rows }));
                // IPC serialization creates another buffer after archive hashing.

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
            &attempt,
            Body::End(w::End {
                chunks: seq,
                count,
                checksum,
            }),
        ),
    )
    .await?;
    eprintln!(
        "codeana-rust-stream {}",
        serde_json::to_string(&metrics.summary())?
    );
    Ok(())
}
#[tokio::main]
async fn main() -> Result<()> {
    run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::Message;
    use tokio::io::AsyncWriteExt;
    #[tokio::test]
    async fn rejects_legacy_handshake_before_discovery() -> Result<()> {
        let (mut client, server) = UnixStream::pair()?;
        let task = tokio::spawn(session(server));
        write_frame(
            &mut client,
            &envelope(
                "old",
                Body::Hello(w::Hello {
                    protocol: WORKER_PROTOCOL_VERSION - 1,
                    fact_ir: VERSION,
                    producer: "daemon".into(),
                    ..Default::default()
                }),
            ),
        )
        .await?;
        let error = tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await??
            .unwrap_err();
        assert!(error.to_string().contains("UNSUPPORTED_PROTOCOL"));
        Ok(())
    }
    #[tokio::test]
    async fn partial_control_frame_cancels_with_unconsumed_output() -> Result<()> {
        worker_fixture(false).await
    }
    #[tokio::test]
    async fn wire_deadline_returns_typed_failure() -> Result<()> {
        worker_fixture(true).await
    }
    async fn worker_fixture(expire: bool) -> Result<()> {
        use std::collections::BTreeMap;
        let scratch = tempfile::tempdir()?;
        let source = (0..5000)
            .map(|i| format!("pub fn function_{i}() {{}}\n"))
            .collect::<String>();
        let path = scratch.path().join("lib.rs");
        std::fs::write(&path, &source)?;
        let config = rust::AnalysisConfig {
            baseline: None,
            excluded: Default::default(),
            inputs: rust::Inputs {
                schema_version: 2,
                toolchain: "fixture".into(),
                policy: hash(b"policy"),
                controls: BTreeMap::new(),
                generated: BTreeMap::new(),
                dependency_sources: BTreeMap::new(),
                omitted_dependencies: BTreeMap::new(),
                selection: Default::default(),
                crates: vec![rust::CrateInput {
                    id: "crate".into(),
                    name: "fixture".into(),
                    module: "fixture".into(),
                    world: "world".into(),
                    scope: "MAIN".into(),
                    root: "lib.rs".into(),
                    directory: ".".into(),
                    edition: "2024".into(),
                    target: "fixture".into(),
                    cfg: vec![],
                    dependencies: BTreeMap::new(),
                    environment: BTreeMap::new(),
                    publish: true,
                    proc_macro: false,
                    gaps: vec![],
                }],
            },
            files: vec![rust::FrozenFile {
                path: "lib.rs".into(),
                hash: hash(&source),
                input: path,
                crates: vec!["crate".into()],
            }],
            mode: codeana_model::rust::RustAnalysisMode::Syntax,
            scratch: scratch.path().into(),
        };
        let manifest = Manifest {
            files: vec![SourceUnit {
                path: "lib.rs".into(),
                hash: hash(&source),
                size: source.len() as u64,
                module: "fixture".into(),
                world: "world".into(),
                scope: "MAIN".into(),
                language: "rust".into(),
                auxiliary: false,
            }],
        };
        let bytes = serde_json::to_vec(&config)?;
        let input = scratch.path().join("inputs.json");
        std::fs::write(&input, &bytes)?;
        let (mut client, server) = UnixStream::pair()?;
        let task = tokio::spawn(session(server));
        write_frame(
            &mut client,
            &envelope(
                "hello",
                Body::Hello(w::Hello {
                    protocol: WORKER_PROTOCOL_VERSION,
                    fact_ir: VERSION,
                    producer: "test".into(),
                    deadline_ms: Some(0),
                }),
            ),
        )
        .await?;
        assert!(matches!(
            codeana_worker_runtime::read_frame(&mut client).await?.body,
            Some(Body::Hello(_))
        ));
        write_frame(
            &mut client,
            &envelope(
                "discover",
                Body::Discover(w::Discover {
                    unit: "rust".into(),
                    source_languages: vec!["rust".into()],
                    deadline_ms: Some(0),

                    manifest: Some(map(&manifest)?),
                    config: Some(w::discover::Config::Rust(Box::new(w::RustConfig {
                        input: input.to_string_lossy().into_owned(),
                        sha256: hash(&bytes),
                        bytes: bytes.len() as u64,
                    }))),
                }),
            ),
        )
        .await?;
        let mut frames = FrameReader::default();
        assert!(matches!(
            frames.next(&mut client).await?.body,
            Some(Body::Context(_))
        ));
        write_frame(
            &mut client,
            &envelope(
                "analyze",
                Body::Analyze(w::Analyze {
                    manifest: Some(map(&manifest)?),
                    full: true,
                    profile: "fixture".into(),
                    deadline_ms: Some(if expire { 1 } else { 0 }),

                    ..Default::default()
                }),
            ),
        )
        .await?;
        if expire {
            let frame =
                tokio::time::timeout(std::time::Duration::from_secs(20), frames.next(&mut client))
                    .await??;
            let Some(Body::Failure(failure)) = frame.body else {
                bail!("deadline must fail before a publishable stream");
            };
            assert_eq!(failure.code, "TIMEOUT");
            tokio::time::timeout(std::time::Duration::from_secs(2), task).await???;
            return Ok(());
        }
        assert!(matches!(
            tokio::time::timeout(std::time::Duration::from_secs(20), frames.next(&mut client))
                .await??
                .body,
            Some(Body::Begin(_))
        ));
        let cancel = envelope("analyze", Body::Cancel(w::Cancel {})).encode_to_vec();
        let prefix = (cancel.len() as u32).to_be_bytes();
        client.write_all(&prefix[..2]).await?;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!task.is_finished());
        client.write_all(&prefix[2..]).await?;
        client.write_all(&cancel).await?;
        tokio::time::timeout(std::time::Duration::from_secs(2), task).await???;
        Ok(())
    }
}
