//! Fresh-process worker IPC over authenticated frozen inputs and the native owner.
mod timings;

use crate::{frozen, native::Native};
use anyhow::{Context, Result, bail, ensure};
use codeana_contracts::performance::{Capture, Metric, Report, Timer, measure};
use codeana_contracts::{
    envelope, map, protobuf::typescript::v1 as p, worker as w, worker::envelope::Body,
};
use codeana_graph_io::stream::{GraphStream, GraphStreamEvent};
use codeana_model::{
    AnalysisBackend, AnalysisUnitId, BackendContext, BuildContext, DomainError, ErrorCode,
    Manifest, SourceLanguage, hash, typescript,
};
use codeana_worker_runtime::{
    FrameReader, analysis,
    ffi::{Notification, Owner},
    session::{ReusePolicy, Session},
    write_frame,
};
use prost::Message;
use std::{
    io::Read,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::OpenOptionsExt,
    },
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::net::{
    UnixStream,
    unix::{OwnedReadHalf, OwnedWriteHalf},
};

struct Selected {
    config: typescript::AnalysisConfig,
    manifest: Manifest,
    unit: AnalysisUnitId,
}

pub async fn run(fd: i32, owner: &Owner<Native>) -> Result<()> {
    ensure!(fd >= 3, "DEDICATED_FD_REQUIRED");
    // SAFETY: the supervisor transfers this descriptor exclusively to the worker.
    let socket = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
    socket.set_nonblocking(true)?;
    session(UnixStream::from_std(socket)?, owner).await
}

async fn descriptor(value: w::TypeScriptConfig) -> Result<typescript::AnalysisConfig> {
    ensure!(
        value.bytes > 0 && value.bytes <= 32 << 20,
        "TYPESCRIPT_INPUT_BUDGET"
    );
    tokio::task::spawn_blocking(move || -> Result<_> {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&value.input)?;
        ensure!(
            file.metadata()?.is_file() && file.metadata()?.len() == value.bytes,
            "TYPESCRIPT_INPUT_CHANGED"
        );
        let mut bytes = Vec::with_capacity(value.bytes as usize);
        (&mut file).take(value.bytes + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == value.bytes && hash(&bytes) == value.sha256,
            "TYPESCRIPT_INPUT_CHANGED"
        );
        let config: typescript::AnalysisConfig = serde_json::from_slice(&bytes)?;
        config.snapshot.validate().map_err(anyhow::Error::msg)?;
        ensure!(
            config.scratch.is_absolute()
                && config.scratch.parent() == Path::new(&value.input).parent(),
            "TYPESCRIPT_SCRATCH_OWNER"
        );
        Ok(config)
    })
    .await?
}

fn verify_manifest(config: &typescript::AnalysisConfig, manifest: &Manifest) -> Result<()> {
    let context = &config.snapshot.inputs.contexts[0];
    let mut originals = std::collections::BTreeMap::new();
    for file in &context.files {
        originals.entry(&file.path).or_insert(file);
    }
    let mut published = std::collections::BTreeMap::new();
    for file in &manifest.files {
        if !file.auxiliary {
            published
                .entry(file.path.as_str())
                .or_insert_with(Vec::new)
                .push(file);
        }
    }
    for reference in &config.snapshot.files {
        if !reference.publish {
            continue;
        }
        let original = originals
            .get(&reference.source)
            .context("TYPESCRIPT_PUBLISH_FILE")?;
        let relative = Path::new(&reference.source)
            .strip_prefix(&config.snapshot.publication_root)?
            .to_str()
            .context("TYPESCRIPT_PATH_UTF8")?;
        ensure!(
            published
                .get(relative)
                .into_iter()
                .flatten()
                .any(|s| s.hash == original.sha256
                    && s.size == original.bytes
                    && Some(s.module.as_str()) == original.module.as_deref()
                    && Some(s.scope.as_str()) == original.scope.as_deref()
                    && original
                        .world
                        .as_ref()
                        .is_some_and(|w| w.as_str() == s.world)
                    && original.language.is_some_and(|l| l.as_str() == s.language)),
            "TYPESCRIPT_PUBLISH_MANIFEST_MISMATCH"
        );
    }
    ensure!(
        manifest
            .files
            .iter()
            .filter(|s| !s.auxiliary
                && SourceLanguage::lookup(&s.language)
                    .is_some_and(|l| AnalysisBackend::TypeScript.supports(l)))
            .count()
            == config.snapshot.files.iter().filter(|f| f.publish).count(),
        "TYPESCRIPT_PUBLISH_MANIFEST_COVERAGE"
    );
    Ok(())
}

async fn session(socket: UnixStream, owner: &Owner<Native>) -> Result<()> {
    let (mut input, mut output) = socket.into_split();
    let mut frames = FrameReader::default();
    let mut state = Session::new(ReusePolicy::FreshProcess);
    let mut selected = None;
    loop {
        let frame = state.receive(&mut frames, &mut input).await?;
        let attempt = frame.attempt;
        let result: Result<bool> = async {
            match frame.body {
                Some(Body::Hello(h)) => {
                    write_frame(
                        &mut output,
                        &envelope(
                            &attempt,
                            codeana_worker_runtime::session::hello_reply(&h, typescript::PRODUCER)?,
                        ),
                    )
                    .await?;
                }
                Some(Body::ExtractDeclarations(request)) => {
                    let results = owner.call(move |n| n.declarations(request)).await?;
                    codeana_worker_runtime::declarations::deliver(&mut output, &attempt, results)
                        .await?;
                    state.extracted()?;
                    return Ok(true);
                }
                Some(Body::Discover(d)) => {
                    analysis::task_deadline(d.deadline_ms)?;
                    let languages = codeana_contracts::build_context::discovery(
                        &d,
                        AnalysisBackend::TypeScript,
                    )?;
                    let Some(w::discover::Config::Typescript(value)) = d.config else {
                        bail!("TYPESCRIPT_DISCOVERY_CONFIG")
                    };
                    eprintln!("codeana-typescript-phase=inputs");
                    let config = descriptor(*value).await?;
                    let unit: AnalysisUnitId = d.unit.into();
                    let context = &config.snapshot.inputs.contexts[0];
                    ensure!(
                        context.unit == unit && context.publish_languages == languages,
                        "TYPESCRIPT_DISCOVER_CONTEXT"
                    );
                    let compiler = owner.call(|n| Ok(n.compiler.clone())).await?;
                    ensure!(
                        config.snapshot.inputs.compiler == compiler,
                        "TYPESCRIPT_COMPILER_IDENTITY_MISMATCH"
                    );
                    let manifest: Manifest =
                        map(d.manifest.as_ref().context("MANIFEST_REQUIRED")?)?;
                    verify_manifest(&config, &manifest)?;
                    let mut context = BuildContext {
                        unit: unit.clone(),
                        source_languages: languages,
                        modules: manifest
                            .files
                            .iter()
                            .filter(|s| !s.auxiliary)
                            .map(|s| s.module.clone())
                            .collect::<std::collections::BTreeSet<_>>()
                            .into_iter()
                            .collect(),
                        worlds: BuildContext::worlds_for(&manifest, AnalysisBackend::TypeScript),
                        semantic_digest: String::new(),
                        producer: typescript::PRODUCER.into(),
                        capabilities: vec![
                            "declarations".into(),
                            "references".into(),
                            "calls".into(),
                            "comments".into(),
                        ],
                        details: BackendContext::TypeScript {
                            compiler_version: compiler.compiler_version.clone(),
                            upstream_commit: compiler.upstream_commit.clone(),
                            adapter: compiler.semantic_adapter(),
                        },
                    };
                    if manifest
                        .files
                        .iter()
                        .filter(|source| {
                            !source.auxiliary
                                && matches!(source.language.as_str(), "javascript" | "typescript")
                        })
                        .nth(1)
                        .is_some()
                    {
                        context
                            .capabilities
                            .push(codeana_worker_runtime::checkpoint::CAPABILITY.into());
                    }
                    context.seal();
                    write_frame(
                        &mut output,
                        &envelope(&attempt, Body::Context(map(&context)?)),
                    )
                    .await?;
                    selected = Some(Selected {
                        config,
                        manifest,
                        unit,
                    });
                    state.discovered()?;
                }
                Some(Body::Analyze(a)) => {
                    let selected = selected.as_ref().context("DISCOVER_REQUIRED")?;
                    let manifest: Manifest =
                        map(a.manifest.as_ref().context("MANIFEST_REQUIRED")?)?;
                    ensure!(
                        manifest.id() == selected.manifest.id() && !a.profile.is_empty(),
                        "INPUT_DRIFT"
                    );
                    let deadline = analysis::task_deadline(a.deadline_ms)?;
                    let timings = Report::worker(AnalysisBackend::TypeScript, &attempt);
                    timings
                        .capture
                        .scope(analyze(
                            selected,
                            a,
                            &attempt,
                            owner,
                            deadline,
                            &mut input,
                            &mut output,
                            &mut frames,
                        ))
                        .await?;
                    state.completed()?;
                }
                Some(Body::Ack(a)) => {
                    owner.call(Native::published).await?;
                    owner.call(Native::close).await?;
                    state.acknowledge(&mut output, a).await?;
                    return Ok(true);
                }
                Some(Body::Reuse(_)) => {
                    write_frame(&mut output, &envelope(&attempt, Body::Reused(w::Reused {})))
                        .await?;
                    state.reused()?;
                    selected = None;
                }
                Some(Body::Cancel(_)) => return Ok(true),
                _ => bail!("UNEXPECTED_WORKER_MESSAGE"),
            }
            Ok(false)
        }
        .await;
        match result {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(error) => {
                let failure = analysis::failure(&error, "TYPESCRIPT_ANALYSIS_FAILED");
                let _ = write_frame(&mut output, &envelope(&attempt, Body::Failure(failure))).await;
                let _ = owner.call(Native::cancel).await;
                let _ = owner.call(Native::close).await;
                return Err(error);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn analyze(
    selected: &Selected,
    a: w::Analyze,
    attempt: &str,
    owner: &Owner<Native>,
    deadline: Option<std::time::Instant>,
    input: &mut OwnedReadHalf,
    output: &mut OwnedWriteHalf,
    frames: &mut FrameReader,
) -> Result<()> {
    let compiler = owner.call(|n| Ok(n.compiler.clone())).await?;
    let check = move || analysis::remaining_ms(deadline).map(|_| ());
    let project = measure(Metric::TypeScriptFrozenInputs, 0, false, || {
        frozen::load(&selected.config.snapshot, &selected.unit, &compiler, check)
    })?;
    let runtime = owner.call(|n| Ok(n.runtime.clone())).await?;
    let mut request = p::Request {
        version: typescript::ANALYSIS_VERSION,
        request_id: attempt.into(),
        expected_runtime: Some(runtime.clone()),
        deadline_ms: Some(analysis::remaining_ms(deadline)?),
        operation: Some(p::request::Operation::Analyze(p::Analyze {
            checkpoint_spool: a.checkpoint_spool.clone(),
            project: Some(project),
            publication_root: selected
                .config
                .snapshot
                .publication_root
                .to_str()
                .context("PUBLICATION_ROOT_UTF8")?
                .into(),
            semantic_profile: a.profile.clone(),
            scratch: selected
                .config
                .scratch
                .to_str()
                .context("SCRATCH_UTF8")?
                .into(),
        })),
    };
    let bytes = request.encode_to_vec();
    let (notification, fd) = Notification::pair()?;
    eprintln!("codeana-typescript-phase=backend_run");
    Capture::checkpoint("typescript_native_start", [0, 0]);
    owner
        .call(move |n| {
            n.prepare(bytes, fd.as_raw_fd())?;
            n.run()
        })
        .await?;
    let completion = notification.wait_eof();
    tokio::pin!(completion);
    let cancelled = tokio::select! {
        result=&mut completion=>{result?;false},
        incoming=frames.next_cancel(input)=>{
            analysis::expect_cancel(incoming?,attempt)?;
            owner.call(Native::cancel).await?;
            tokio::time::timeout(Duration::from_secs(2),&mut completion).await??;
            true
        }
    };
    let capture = Capture::current();
    Capture::checkpoint("typescript_native_end", [0, 0]);
    timings::collect(&capture, &selected.config.scratch);
    eprintln!("codeana-typescript-phase=archive");
    let bytes = owner.call(Native::result).await?;
    let result = codeana_contracts::typescript::decode_result(&bytes)?;
    ensure!(
        result.request_id == attempt && result.runtime.as_ref() == Some(&runtime),
        "TYPESCRIPT_RESULT_IDENTITY"
    );
    ensure!(!cancelled, DomainError::new(ErrorCode::Cancelled, ""));
    check()?;
    let value = match result.outcome {
        Some(p::result::Outcome::Analysis(value)) => value,
        Some(p::result::Outcome::Failure(failure)) => {
            let code = p::FailureCode::try_from(failure.code)?;
            bail!(DomainError::adapter(
                format!("TYPESCRIPT_{}", code.as_str_name()),
                failure.message
            ));
        }
        _ => bail!("TYPESCRIPT_ANALYSIS_REQUIRED"),
    };
    let descriptor = value.facts.context("TYPESCRIPT_FACTS_REQUIRED")?;
    let Some(p::request::Operation::Analyze(p::Analyze {
        project: Some(project),
        publication_root,
        semantic_profile,
        ..
    })) = request.operation.take()
    else {
        bail!("TYPESCRIPT_FROZEN_PROJECT_REQUIRED");
    };
    let root = selected.config.scratch.clone();
    let limits = codeana_contracts::graph_delivery::OutputLimits::UNBOUNDED;
    let (sender, mut records) = GraphStream::channel();
    let stopped = Arc::new(AtomicBool::new(false));
    let check_stopped = stopped.clone();
    let produce = move || {
        let _projection = Timer::start(Metric::TypeScriptProjection, 0, false);
        let check = || {
            ensure!(
                !check_stopped.load(Ordering::Relaxed),
                DomainError::new(ErrorCode::Cancelled, "")
            );
            check()
        };
        codeana_graph_io::producer::produce_with_budget(
            &sender,
            limits.bytes,
            limits.facts,
            &check,
            None,
            |push| {
                crate::facts::Input {
                    root: &root,
                    descriptor: &descriptor,
                    project: &project,
                    publication_root: &publication_root,
                    profile: &semantic_profile,
                    compiler_version: &runtime.compiler_version,
                }
                .emit(&check, push)
            },
        )
    };
    let work = tokio::task::spawn_blocking(move || capture.sync(produce));
    eprintln!("codeana-typescript-phase=transport");
    let delivered = async {
        let _delivery = Timer::wall(Metric::WorkerDelivery);
        write_frame(
            output,
            &envelope(
                attempt,
                Body::Begin(w::Begin {
                    mode: "full".into(),
                    baseline: a.baseline,
                    manifest: selected.manifest.id(),
                    profile: a.profile,
                    producer: typescript::PRODUCER.into(),
                    replacements: vec![],
                }),
            ),
        )
        .await?;
        let mut seq = 0;
        while let Some(item) = records.recv().await {
            match item.event {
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
        let (count, checksum) = work.await??;
        write_frame(
            output,
            &envelope(
                attempt,
                Body::End(w::End {
                    chunks: seq,
                    count,
                    checksum,
                }),
            ),
        )
        .await
    };
    let result = tokio::select! {result=delivered=>result,incoming=frames.next_cancel(input)=>{analysis::expect_cancel(incoming?,attempt)?;Err(DomainError::new(ErrorCode::Cancelled, "").into())}};
    stopped.store(true, Ordering::Relaxed);
    result
}
