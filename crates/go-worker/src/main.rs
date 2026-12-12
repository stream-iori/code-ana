//! Go worker. Discovery binds a frozen descriptor to the host manifest before any analysis.
mod native;
mod projection;
use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use codeana_contracts::{
    bundle::BundleManifest, envelope, map, worker as w, worker::envelope::Body,
};
use codeana_graph_io::stream::{GraphStream, GraphStreamEvent};
use codeana_model::*;
use codeana_worker_runtime::{
    FrameReader, analysis,
    session::{Phase, ReusePolicy, Session},
    write_frame,
};
use std::{os::fd::FromRawFd, path::PathBuf};
use tokio::net::UnixStream;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    fd: i32,
    #[arg(long)]
    diagnostics_fd: Option<i32>,
    #[arg(long)]
    sdk: PathBuf,
}
struct Selected {
    manifest: Manifest,
    config: go::FrozenInputs,
    bytes: Vec<u8>,
    output: PathBuf,
}
fn discover(d: w::Discover, adapter: &str) -> Result<(Selected, BuildContext)> {
    analysis::task_deadline(d.deadline_ms)?;
    let langs = codeana_contracts::build_context::discovery(&d, AnalysisBackend::Go)?;
    let Some(w::discover::Config::Go(v)) = d.config else {
        bail!("GO_CONFIG")
    };
    let path = PathBuf::from(v.input);
    ensure!(
        path.is_absolute()
            && !path.is_symlink()
            && path.is_file()
            && v.bytes <= 32 << 20
            && path.metadata()?.len() == v.bytes,
        "GO_DESCRIPTOR"
    );
    let bytes = std::fs::read(&path)?;
    ensure!(
        bytes.len() as u64 == v.bytes && hash(&bytes) == v.sha256,
        "GO_DESCRIPTOR_SHA"
    );
    let config: go::FrozenInputs = serde_json::from_slice(&bytes)?;
    let manifest: Manifest = map(d.manifest.as_ref().context("GO_MANIFEST")?)?;
    ensure!(
        config.version == go::FROZEN_INPUT_SCHEMA
            && config.adapter == adapter
            && config.graph.is_absolute()
            && manifest
                .files
                .iter()
                .any(|s| s.scope == "PREPARATION" && s.hash == config.hash),
        "GO_IDENTITY"
    );
    let mut files = manifest.files.iter().filter(|s| s.language == "go");
    ensure!(
        files.clone().count() == config.files.len()
            && files.all(
                |s| config.files.get(&s.path).is_some_and(|f| f.hash == s.hash
                    && f.blob.is_absolute()
                    && f.world == s.world
                    && f.publish != s.auxiliary
                    && s.module == config.module)
            ),
        "GO_SOURCE_MANIFEST"
    );
    let mut context = BuildContext::new(
        &d.unit,
        BackendContext::Go {
            toolchain: go::TOOLCHAIN.into(),
            adapter: adapter.into(),
        },
    );
    context.source_languages = langs;
    context.producer = go::PRODUCER.into();
    context.modules = vec![config.module.clone()];
    context.worlds = BuildContext::worlds_for(&manifest, AnalysisBackend::Go);
    context.capabilities = ["declarations", "references", "calls", "comments"]
        .map(String::from)
        .to_vec();
    context.seal();
    Ok((
        Selected {
            manifest,
            config,
            bytes,
            output: path.with_file_name("go.rows"),
        },
        context,
    ))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args = Args::parse();
    ensure!(args.fd >= 3, "DEDICATED_FD_REQUIRED");
    // SAFETY: supervisor exclusively transfers the worker IPC and diagnostic descriptors.
    let _diagnostics = unsafe { codeana_worker_runtime::diagnostics::start(args.diagnostics_fd) };
    let socket = unsafe { std::os::unix::net::UnixStream::from_raw_fd(args.fd) };
    socket.set_nonblocking(true)?;
    let sdk = args.sdk.canonicalize()?;
    let adapter = BundleManifest::go_sdk(&sdk)?;
    let native = native::Native::load(&sdk)?;
    let (mut input, mut output) = UnixStream::from_std(socket)?.into_split();
    let mut frames = FrameReader::default();
    let mut state = Session::new(ReusePolicy::FreshProcess);
    let mut selected = None;
    loop {
        let frame = if state.phase() == Phase::Idle {
            frames.next_bootstrap(&mut input).await?
        } else {
            frames.next(&mut input).await?
        };
        state.admit(&frame)?;
        let attempt = frame.attempt;
        let result: Result<bool> = async {
            let reply = match frame.body {
                Some(Body::Hello(h)) => {
                    ensure!(
                        h.protocol == WORKER_PROTOCOL_VERSION && h.fact_ir == VERSION,
                        "UNSUPPORTED_PROTOCOL"
                    );
                    Body::Hello(w::Hello {
                        protocol: WORKER_PROTOCOL_VERSION,
                        fact_ir: VERSION,
                        producer: go::PRODUCER.into(),
                        ..Default::default()
                    })
                }
                Some(Body::Discover(d)) => {
                    let (s, c) = discover(d, &adapter)?;
                    selected = Some(s);
                    state.discovered()?;
                    Body::Context(map(&c)?)
                }
                Some(Body::Analyze(a)) => {
                    let selected = selected.take().context("DISCOVER_REQUIRED")?;
                    let response = analyze(
                        a,
                        selected,
                        &native,
                        &attempt,
                        &mut frames,
                        &mut input,
                        &mut output,
                    )
                    .await?;
                    state.completed()?;
                    response
                }
                Some(Body::Ack(a)) => {
                    state.acked()?;
                    Body::Acked(w::Acked {
                        revision: a.revision,
                    })
                }
                Some(Body::Reuse(_)) => {
                    state.reused()?;
                    selected = None;
                    Body::Reused(w::Reused {})
                }
                Some(Body::Cancel(_)) => return Ok(true),
                _ => bail!("GO_UNEXPECTED_MESSAGE"),
            };
            let done = matches!(reply, Body::Acked(_));
            write_frame(&mut output, &envelope(&attempt, reply)).await?;
            Ok(done)
        }
        .await;
        match result {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(e) => {
                let _ = write_frame(
                    &mut output,
                    &envelope(
                        &attempt,
                        Body::Failure(analysis::failure(&e, "GO_ANALYSIS_FAILED")),
                    ),
                )
                .await;
                return Err(e);
            }
        }
    }
}

async fn analyze(
    a: w::Analyze,
    s: Selected,
    native: &std::sync::Arc<native::Native>,
    attempt: &str,
    frames: &mut FrameReader,
    input: &mut tokio::net::unix::OwnedReadHalf,
    output: &mut tokio::net::unix::OwnedWriteHalf,
) -> Result<Body> {
    let deadline = analysis::task_deadline(a.deadline_ms)?;
    let manifest: Manifest = map(a.manifest.as_ref().context("GO_MANIFEST")?)?;
    ensure!(
        a.full && manifest.id() == s.manifest.id() && !a.profile.is_empty(),
        "GO_INPUT_DRIFT"
    );
    let task = native.start(analysis::remaining_ms(deadline)?);
    let (sender, mut records) = GraphStream::channel();
    let job = task.clone();
    let profile = a.profile.clone();
    let worker = tokio::task::spawn_blocking(move || {
        let descriptor = job.analyze(&s.bytes, &s.output)?;
        let check = || analysis::remaining_ms(deadline).map(|_| ());
        let limits = codeana_contracts::graph_delivery::OutputLimits::UNBOUNDED;
        codeana_graph_io::producer::produce(&sender, limits.bytes, limits.facts, &check, |push| {
            projection::emit(&s, &descriptor, &profile, push, &check)
        })
    });
    let deliver = async {
        write_frame(
            output,
            &envelope(
                attempt,
                Body::Begin(w::Begin {
                    mode: "full".into(),
                    baseline: a.baseline,
                    manifest: manifest.id(),
                    profile: a.profile,
                    producer: go::PRODUCER.into(),
                    replacements: vec![],
                }),
            ),
        )
        .await?;
        let mut seq = 0;
        while let Some(batch) = records.recv().await {
            match batch.event {
                GraphStreamEvent::Batch(rows) => {
                    write_frame(
                        output,
                        &envelope(attempt, Body::Chunk(w::Chunk { seq, rows })),
                    )
                    .await?;
                    seq += 1
                }
                GraphStreamEvent::VerifiedEnd(_) => break,
                _ => bail!("UNEXPECTED_GRAPH_BEGIN"),
            }
        }
        let (count, checksum) = worker.await??;
        Ok::<_, anyhow::Error>(Body::End(w::End {
            chunks: seq,
            count,
            checksum,
        }))
    };
    let response = tokio::select! {
        result = deliver => result?,
        cancel = frames.next_cancel(input) => {
            task.cancel();
            analysis::expect_cancel(cancel?, attempt)?;
            return Err(DomainError::new(ErrorCode::Cancelled, "").into());
        }
    };
    Ok(response)
}
