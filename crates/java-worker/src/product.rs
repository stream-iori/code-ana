use crate::backend::{Backend, ProductEngine, verify_bundle};
use anyhow::{Context, Result, bail, ensure};
use codeana_contracts::performance::{Metric, measure};
use codeana_contracts::{envelope, map, worker as w, worker::envelope::Body};
use codeana_derived_cache::{DerivedCacheLimits, DerivedCacheSession};
use codeana_model::*;
use codeana_worker_runtime::{
    FrameReader,
    session::{ReusePolicy, Session},
    write_frame, write_frame_with_budget,
};

use std::{
    os::fd::FromRawFd,
    path::{Path, PathBuf},
};
use tokio::net::UnixStream;

pub async fn serve(library: &Path, fd: i32, backend: Backend) -> Result<()> {
    ensure!(
        fd >= 3,
        DomainError::new(ErrorCode::DedicatedFdRequired, "")
    );
    let bridge = {
        let diagnostics = codeana_contracts::performance::Report::new("worker-bootstrap");
        diagnostics
            .capture
            .sync(|| {
                measure(Metric::BundleVerify, 0, false, || {
                    verify_bundle(library, backend)
                })
            })?
            .canonicalize()?
    };
    let socket = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
    socket.set_nonblocking(true)?;
    WorkerSession {
        library,
        backend,
        bridge,
        ipc: UnixStream::from_std(socket)?,
        config: None,
        native: None,
        derived_cache: None,
        task_meter: AnalysisTaskMeter::default(),
        active_phase: "input_decode".into(),
        ffi_usage_known: true,
        active_analysis: None,
        control_state: Session::new(ReusePolicy::HealthyReuse),
        frame_reader: FrameReader::default(),
    }
    .run()
    .await
}

enum FrameAction {
    Continue,
    Cancelled,
}

struct WorkerSession<'a> {
    frame_reader: FrameReader,
    control_state: Session,
    active_analysis: Option<(Option<AnalysisGrant>, AnalysisContext)>,
    ffi_usage_known: bool,
    active_phase: String,
    task_meter: AnalysisTaskMeter,
    // Drop the task cache and engine before releasing the IPC connection.
    derived_cache: Option<DerivedCacheSession>,
    native: Option<ProductEngine>,
    config: Option<w::JavaConfig>,
    ipc: UnixStream,
    bridge: PathBuf,
    backend: Backend,
    library: &'a Path,
}

impl WorkerSession<'_> {
    async fn run(mut self) -> Result<()> {
        loop {
            let read = if let Some((_, budget)) = self.task_meter.active() {
                self.frame_reader
                    .next_with_budget(&mut self.ipc, &budget)
                    .await
            } else {
                self.frame_reader.next_bootstrap(&mut self.ipc).await
            };
            let frame = match read {
                Ok(frame) => frame,
                Err(error) => {
                    if let Some((grant, budget)) = self.task_meter.active() {
                        let failure = codeana_worker_runtime::analysis::failure_receipt(
                            &error,
                            &grant,
                            &budget,
                            "input_decode",
                        );
                        let _ = write_frame(
                            &mut self.ipc,
                            &envelope(
                                self.frame_reader
                                    .pending_attempt()
                                    .as_deref()
                                    .or(self.control_state.attempt())
                                    .unwrap_or("invalid"),
                                Body::Failure(failure),
                            ),
                        )
                        .await;
                    }
                    return Err(error);
                }
            };
            let was_awaiting_ack = self.control_state.awaiting_ack();
            self.control_state.admit(&frame)?;
            let attempt = frame.attempt;
            let result = self.handle(&attempt, frame.body, was_awaiting_ack).await;
            let result = match result {
                Ok(FrameAction::Continue) => continue,
                Ok(FrameAction::Cancelled) => {
                    self.send_cancelled(&attempt).await;
                    Ok(())
                }
                Err(error) => {
                    self.send_failure(&attempt, &error).await;
                    Err(error)
                }
            };
            if let Some(engine) = &mut self.native {
                let _ = engine.shutdown().await;
            }
            return result;
        }
    }

    async fn handle(
        &mut self,
        attempt: &str,
        body: Option<Body>,
        was_awaiting_ack: bool,
    ) -> Result<FrameAction> {
        match body.context(DomainError::new(ErrorCode::EmptyFrame, ""))? {
            Body::Hello(hello) => self.hello(attempt, hello).await?,
            Body::Discover(discover) => self.discover(attempt, discover).await?,
            Body::Analyze(analyze) => return self.analyze(attempt, analyze).await,
            Body::Ack(ack) => self.acknowledge(attempt, ack).await?,
            Body::Reuse(_) => self.reuse(attempt).await?,
            Body::Cancel(_) => {
                if was_awaiting_ack && let Some(engine) = &self.native {
                    engine.cancel()?;
                }
                return Ok(FrameAction::Cancelled);
            }
            _ => bail!(DomainError::new(ErrorCode::UnexpectedWorkerMessage, "")),
        }
        Ok(FrameAction::Continue)
    }

    async fn hello(&mut self, attempt: &str, h: w::Hello) -> Result<()> {
        ensure!(
            self.task_meter.active().is_none()
                && self.config.is_none()
                && h.protocol == WORKER_PROTOCOL_VERSION
                && h.fact_ir == VERSION,
            DomainError::new(ErrorCode::WorkerVersionMismatch, "")
        );
        let initialized = codeana_worker_runtime::analysis::begin_hello(
            &mut self.task_meter,
            &h,
            AnalysisBackend::Java,
        );
        self.active_analysis = self.task_meter.active();
        self.active_phase = "discover".into();
        self.ffi_usage_known = true;
        let (grant, budget) = initialized?;
        write_frame(
            &mut self.ipc,
            &envelope(
                attempt,
                Body::Hello(w::Hello {
                    protocol: WORKER_PROTOCOL_VERSION,
                    fact_ir: VERSION,
                    producer: "javac-v3".into(),
                    analysis_usage: grant.as_ref().map(|g| {
                        codeana_contracts::analysis_budget::receipt(g, &budget.usage(), "discover")
                    }),
                    ..Default::default()
                }),
            ),
        )
        .await?;
        Ok(())
    }

    async fn discover(&mut self, attempt: &str, d: w::Discover) -> Result<()> {
        let initialized = codeana_worker_runtime::analysis::begin_discovery(
            &mut self.task_meter,
            &d,
            AnalysisBackend::Java,
        );
        self.active_analysis = self.task_meter.active();
        self.active_phase = "discover".into();
        let (grant, budget) = initialized?;

        let context_languages =
            codeana_contracts::build_context::discovery(&d, AnalysisBackend::Java)?;
        let Some(w::discover::Config::Java(c)) = d.config else {
            bail!("JAVA_DISCOVERY_CONFIG");
        };
        let c = *c;
        codeana_contracts::java::validate(&c)?;
        let bridge_name =
            codeana_model::java_compiler_bridge(c.target_java).context("JAVA_TARGET_REQUIRED")?;
        let expected_bridge = self.bridge.with_file_name(bridge_name);
        ensure!(
            Path::new(&c.bridge).canonicalize()? == expected_bridge,
            DomainError::new(ErrorCode::BridgeBundleMismatch, "")
        );
        if c.compact_inputs {
            let manifest = d
                .manifest
                .as_ref()
                .context(codeana_model::DomainError::new(
                    codeana_model::ErrorCode::ManifestRequired,
                    "",
                ))?;
            let units: std::collections::BTreeMap<_, _> = manifest
                .files
                .iter()
                .map(|u| (u.path.as_str(), u))
                .collect();
            for input in &c.input_table {
                let unit = input
                    .unit
                    .as_ref()
                    .context(codeana_model::DomainError::new(
                        codeana_model::ErrorCode::JavaInputUnit,
                        "",
                    ))?;
                ensure!(
                    units
                        .get(unit.path.as_str())
                        .is_some_and(|captured| *captured == unit),
                    codeana_model::DomainError::new(
                        codeana_model::ErrorCode::JavaUncapturedInputTable,
                        ""
                    )
                );
            }
        }
        let manifest: Manifest = map(d.manifest.as_ref().context("MANIFEST_REQUIRED")?)?;
        let mut context = codeana_model::BuildContext {
            unit: d.unit.into(),
            source_languages: context_languages,
            worlds: codeana_model::BuildContext::worlds_for(&manifest, AnalysisBackend::Java),
            modules: c.contexts.iter().map(|m| m.id.clone()).collect(),
            semantic_digest: String::new(),
            producer: "javac-v3".into(),
            details: codeana_model::BackendContext::Java {
                source_version: c.target_java.to_string(),
                classpath: vec![],
                toolchain: codeana_model::JavaToolchainContext {
                    digest: c.toolchain_digest.clone(),
                    home: c.java_home.clone(),
                    version: c.actual_java_version.clone(),
                    aliases: c.toolchain_aliases.clone(),
                    compiler_bridge: codeana_model::hash_file(Path::new(&c.bridge))?,
                    adapter: c.semantic_identity.clone(),
                },
            },
            capabilities: vec![
                "analysis-resources-v1".into(),
                "declarations".into(),
                "calls".into(),
                "references".into(),
                "relations".into(),
            ],
        };
        context.seal();
        let mut context: w::BuildContext = map(&context)?;
        context.analysis_usage = grant
            .as_ref()
            .map(|g| codeana_contracts::analysis_budget::receipt(g, &budget.usage(), "discover"));
        codeana_contracts::java::output_limits(&c)?;
        self.config = Some(c);
        write_frame_with_budget(
            &mut self.ipc,
            &envelope(attempt, Body::Context(context)),
            Some(&budget),
        )
        .await?;
        self.control_state.discovered()?;
        Ok(())
    }

    async fn analyze(&mut self, attempt: &str, a: w::Analyze) -> Result<FrameAction> {
        let c = self
            .config
            .as_ref()
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::DiscoverRequired,
                "",
            ))?;
        let manifest: Manifest =
            map(a
                .manifest
                .as_ref()
                .context(codeana_model::DomainError::new(
                    codeana_model::ErrorCode::ManifestRequired,
                    "",
                ))?)?;
        let limits = codeana_contracts::java::output_limits(c)?;
        let grant = Some(codeana_contracts::analysis_budget::required_grant(
            a.analysis_grant.as_ref(),
            AnalysisBackend::Java,
        )?);
        let budget = self
            .task_meter
            .resume(&grant, a.deadline_ms.ok_or(AnalysisFailure::InvalidUsage)?)
            .map_err(DomainError::analysis)?;
        self.active_analysis = Some((grant.clone(), budget.clone()));
        self.ffi_usage_known = true;
        self.active_phase = "backend".into();
        self.derived_cache = if c.signature_cache {
            let root = Path::new(&c.cache_root).with_extension("managed-v1");
            match DerivedCacheSession::open(
                &root,
                Path::new(&c.scratch),
                &["anatomist-signatures-v50-reloc2"],
                DerivedCacheLimits::default(),
            ) {
                Ok(cache) => Some(cache),
                Err(error) => {
                    eprintln!("DERIVED_CACHE_UNAVAILABLE: {error}");
                    None
                }
            }
        } else {
            None
        };
        let cache_root = self
            .derived_cache
            .as_ref()
            .map(|cache| cache.namespace_path("anatomist-signatures-v50-reloc2"))
            .transpose()?;
        // Admit DTO clones and JSON baseline projection before constructing them.
        let dto_bytes =
            prost::Message::encoded_len(c).saturating_add(prost::Message::encoded_len(&a)) as u64;
        budget
            .charge(1, 0, dto_bytes.saturating_mul(32).saturating_add(8192))
            .map_err(DomainError::analysis)?;
        codeana_contracts::json_budget::admit_owned_copy(c, &budget)?;
        let mut request = crate::engine_request::EngineRequest::new(c, &a, cache_root, &budget)?;
        let heap = if c.native_heap_bytes == 0 {
            256 * 1024 * 1024
        } else {
            c.native_heap_bytes
        };
        let mut timings = crate::timings::PerformanceTimings::start(Path::new(&c.scratch))?;
        let capture = timings
            .as_ref()
            .map(|t| t.capture.clone())
            .unwrap_or_default();
        let analysis = async {
            let mut evidence = None;
            let (mut incoming, mut outgoing) = tokio::io::split(&mut self.ipc);
            let control = self.frame_reader.next_cancel(&mut incoming);
            tokio::pin!(control);
            if self.native.is_none() {
                let loaded = tokio::select! {
                    biased;
                    frame = &mut control => {
                        codeana_worker_runtime::analysis::expect_cancel(frame?, attempt)?;
                        return Ok(FrameAction::Cancelled);
                    },
                    loaded=ProductEngine::load(self.library,heap,self.backend,capture.clone()) => loaded?,
                };
                self.native = Some(loaded);
            }
            let lib = self
                .native
                .as_mut()
                .context(DomainError::new(ErrorCode::NativeRequired, ""))?;
            lib.set_capture(capture.clone());
            let mut handoff = None;
            let mut receipt_nodes = 0;
            let computation = async {
                ensure!(
                    lib.heap_bytes().await? == heap,
                    DomainError::new(ErrorCode::WarmNativeHeapMismatch, "")
                );
                // Reserve serialization before allocating the request buffer. The seed
                // resumes this same worker account inside the Java implementation.
                let mut counter = ByteCounter(0);
                serde_json::to_writer(&mut counter, &request)?;
                // Prepay the Rust/FFI request copies, Java request tree and fixed
                // cancellation/receipt-probe lane before forwarding the seed.
                // No Rust task debit may race Java's cumulative account.
                budget
                    .charge(1, 0, counter.0.saturating_mul(32).saturating_add(64 * 1024))
                    .map_err(DomainError::analysis)?;
                let request_nodes = codeana_contracts::json_budget::admit_serialization(
                    &request, &budget, 16, 1000000,
                )?;
                receipt_nodes = request_nodes.saturating_mul(16).saturating_add(1024);
                budget
                    .charge(receipt_nodes, 128, 256 * 1024)
                    .map_err(DomainError::analysis)?;
                request.analysis_usage = Some(budget.usage());
                request.deadline_ms = budget
                    .remaining_millis()
                    .map_err(DomainError::analysis)?
                    .unwrap_or(0);
                evidence = crate::diagnostics::ReplayEvidence::start(
                    &request,
                    Path::new(&c.scratch),
                    self.library,
                )?;
                budget.checkpoint().map_err(DomainError::analysis)?;
                let encoded_request = serde_json::to_vec(&request)?;
                handoff = Some(codeana_worker_runtime::ffi::BudgetHandoff::begin(
                    &budget,
                    request
                        .analysis_usage
                        .as_ref()
                        .context("ANALYSIS_SEED_REQUIRED")?,
                )?);
                self.ffi_usage_known = false;
                lib.start(encoded_request)
                    .await
                    .context(DomainError::new(ErrorCode::JavaEngineStart, ""))?;
                if let Some(e) = evidence.as_mut() {
                    e.phase(self.backend.started_phase());
                }
                if let Some(t) = timings.as_mut() {
                    t.phase(self.backend.started_phase());
                }
                let state = lib.ready().await?;
                let output = lib
                    .result_file(limits.bytes.min(64 << 20), Path::new(&c.scratch))
                    .await
                    .context(DomainError::new(ErrorCode::JavaDescriptorRead, ""))?;
                Ok::<_, anyhow::Error>((state, output))
            };
            enum Wake {
                Control(Box<Result<w::Envelope>>),
                Finished(Result<(crate::state::RunState, tempfile::NamedTempFile)>),
            }
            let completed = tokio::select! {
                biased;
                frame=&mut control => Wake::Control(Box::new(frame)),
                result=computation => Wake::Finished(result),
            };
            let (state, output) = match completed {
                Wake::Control(frame) => {
                    codeana_worker_runtime::analysis::expect_cancel((*frame)?, attempt)?;
                    lib.cancel()?;
                    return Ok(FrameAction::Cancelled);
                }
                Wake::Finished(result) => result?,
            };
            measure(
                Metric::DescriptorBytes,
                output.as_file().metadata()?.len(),
                true,
                || (),
            );
            if let Some(e) = evidence.as_mut() {
                e.phase(self.backend.finished_phase());
            }
            if let Some(t) = timings.as_mut() {
                t.phase(self.backend.finished_phase());
            }
            if let Some(grant) = &grant {
                if let Some(receipt) = crate::result::analysis_receipt(
                    std::io::BufReader::new(output.reopen()?),
                    receipt_nodes,
                )? {
                    self.active_phase = receipt.phase.clone();
                    receipt.reconcile(grant, handoff.as_mut().context("FFI_HANDOFF_REQUIRED")?)?;
                    self.ffi_usage_known = true;
                    if let Some(failure) = budget.usage().failure {
                        return Err(DomainError::analysis(failure).into());
                    }
                } else {
                    ensure!(
                        state != crate::state::RunState::Complete,
                        "ANALYSIS_USAGE_REQUIRED"
                    );
                }
            }
            if state != crate::state::RunState::Complete {
                ensure!(
                    output.as_file().metadata()?.len() <= 64 * 1024,
                    DomainError::new(ErrorCode::NativeFailureBudget, "")
                );
                let error = std::fs::read(output.path())?;
                bail!(DomainError::new(
                    ErrorCode::JavaAnalysis,
                    format!("{}", String::from_utf8_lossy(&error))
                ));
            }
            self.active_phase = "archive".into();
            if let Some(e) = evidence.as_ref() {
                e.sealed_descriptor(output.path())?;
            }
            let (tx, mut rx) = codeana_graph_io::stream::GraphStream::channel();
            let root = PathBuf::from(&c.scratch);
            let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let reader_cancel = cancelled.clone();
            let capture_reader = capture.clone();
            let reader_budget = budget.clone();
            let reader = tokio::task::spawn_blocking(move || {
                capture_reader.sync(|| {
                    let mut encoder = codeana_graph_io::delivery::Encoder::new(
                        tx.clone(),
                        limits,
                        Some(reader_budget.clone()),
                    );
                    reader_budget
                        .charge(1, 0, output.as_file().metadata()?.len().saturating_mul(2))
                        .map_err(DomainError::analysis)?;
                    crate::result::read_owned_stream_with_budget(
                        std::io::BufReader::new(
                            output
                                .reopen()
                                .context(DomainError::new(ErrorCode::JavaDescriptorReopen, ""))?,
                        ),
                        limits,
                        &root,
                        &reader_budget,
                        |mode, replacements| {
                            tx.blocking_send(codeana_graph_io::stream::GraphStreamEvent::Begin {
                                mode: mode.into(),
                                replacements: replacements.to_vec(),
                            })
                            .context(DomainError::new(ErrorCode::DeliveryCancelled, ""))
                        },
                        |fact| encoder.push(fact),
                        || {
                            reader_budget.checkpoint().map_err(DomainError::analysis)?;
                            ensure!(
                                !reader_cancel.load(std::sync::atomic::Ordering::Relaxed),
                                DomainError::new(ErrorCode::Cancelled, "")
                            );
                            Ok(())
                        },
                    )?;
                    encoder.finish().map(|_| ())
                })
            });
            let mut delivery_seq = 0u64;
            let mut begun = false;
            let mut verified = false;
            let outcome: Result<()> = async {
                loop {
                    let event = tokio::select! {
                        biased;
                        frame = &mut control => {
                            codeana_worker_runtime::analysis::expect_cancel(frame?,attempt)?;
                            lib.cancel()?; cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                            anyhow::bail!(DomainError::new(ErrorCode::Cancelled, ""));
                        },
                        event = rx.recv() => match event { Some(event) => event, None => break },
                    };
                    let body = match event.event {
                        codeana_graph_io::stream::GraphStreamEvent::Begin { mode, replacements } => {
                            ensure!(!begun, DomainError::new(ErrorCode::DuplicateResultBegin, "")); begun = true;
                            let r = AnalysisHeader { mode:mode.parse()?, baseline: a.baseline.clone(), manifest: manifest.id(),
                                profile: a.profile.clone(), producer: "javac-v3".into(), replacements };
                            r.validate(&manifest).map_err(anyhow::Error::msg)?;
                            Body::Begin(w::Begin { mode:r.mode.to_string(), baseline:r.baseline, manifest:r.manifest,
                                profile:r.profile, producer:r.producer,
                                replacements:r.replacements.iter().map(map).collect::<Result<_>>()? })
                        },
                        codeana_graph_io::stream::GraphStreamEvent::Batch(facts) => {
                            ensure!(begun && !verified, DomainError::new(ErrorCode::DeliveryState, ""));
                            // Sequence is counted here as messages are sent.
                            Body::Chunk(w::Chunk { seq: delivery_seq,  rows:facts })
                        },
                        codeana_graph_io::stream::GraphStreamEvent::VerifiedEnd(end) => {
                            let (chunks,count,checksum)=end.into_parts();
                            ensure!(begun && !verified && chunks == delivery_seq, DomainError::new(ErrorCode::DeliveryState, ""));
                            verified = true;
                            if let Some(e)=evidence.as_mut() {e.phase("archive_validated_and_deduplicated");}
                            if let Some(t)=timings.as_mut() {t.phase("archive_validated_and_deduplicated");}
                            Body::End(w::End {
                            analysis_usage: grant.as_ref().map(|g| {
                                codeana_contracts::analysis_budget::receipt(g, &budget.usage(), "archive")
                            }),
                            chunks,
                            count,
                            checksum,
                        })
                        },
                    };
                    let is_chunk = matches!(body, Body::Chunk(_));
                    let frame = envelope(attempt, body);
                    tokio::select! {
                        biased;
                        request = &mut control => {
                            codeana_worker_runtime::analysis::expect_cancel(request?,attempt)?;
                            lib.cancel()?; anyhow::bail!(DomainError::new(ErrorCode::Cancelled, ""));
                        },
                        written = write_frame_with_budget(&mut outgoing, &frame, Some(&budget)) => written?,
                    }
                    if is_chunk { delivery_seq += 1; }
                    if verified { break; }
                }
                ensure!(verified, DomainError::new(ErrorCode::UnverifiedNativeDelivery, ""));
                Ok(())
            }.await;
            cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
            drop(rx);
            drop(outgoing);
            let read_result = reader.await?;
            read_result?;
            outcome?;
            self.control_state.completed()?;
            if let Some(e) = evidence.as_mut() {
                e.phase("result_end_sent");
            }
            if let Some(t) = timings.as_mut() {
                t.phase("result_end_sent");
            }
            Ok(FrameAction::Continue)
        };
        capture.scope(analysis).await
    }

    async fn acknowledge(&mut self, attempt: &str, ack: w::Ack) -> Result<()> {
        ensure!(
            !ack.revision.is_empty(),
            DomainError::new(ErrorCode::PublishAckState, "")
        );
        let lib = self
            .native
            .as_mut()
            .context(codeana_model::DomainError::new(
                codeana_model::ErrorCode::NativeRequired,
                "",
            ))?;
        lib.ack().await?;
        lib.finish().await?;
        if let Some(mut cache) = self.derived_cache.take() {
            match cache.commit() {
                Ok(stats) => eprintln!("DERIVED_CACHE: {}", serde_json::to_string(&stats)?),
                Err(error) => eprintln!("DERIVED_CACHE_WRITE_UNAVAILABLE: {error}"),
            }
        }
        self.config = None;
        self.task_meter = AnalysisTaskMeter::default();
        self.active_analysis = None;
        self.control_state.acked()?;
        write_frame(
            &mut self.ipc,
            &envelope(
                attempt,
                Body::Acked(w::Acked {
                    revision: ack.revision,
                }),
            ),
        )
        .await?;
        Ok(())
    }

    async fn reuse(&mut self, attempt: &str) -> Result<()> {
        let (grant, budget) = self.active_analysis.as_ref().context("DISCOVER_REQUIRED")?;
        budget.checkpoint()?;
        let reused = w::Reused {
            analysis_usage: grant
                .as_ref()
                .map(|g| codeana_contracts::analysis_budget::receipt(g, &budget.usage(), "reused")),
        };
        self.config = None;
        self.task_meter = AnalysisTaskMeter::default();
        self.active_analysis = None;
        self.control_state.reused()?;
        write_frame(&mut self.ipc, &envelope(attempt, Body::Reused(reused))).await?;
        Ok(())
    }

    async fn send_failure(&mut self, attempt: &str, error: &anyhow::Error) {
        let _ = write_frame(
            &mut self.ipc,
            &envelope(
                attempt,
                Body::Failure(w::Failure {
                    analysis_usage: self.active_analysis.as_ref().and_then(|(grant, budget)| {
                        grant.as_ref().map(|g| {
                            let mut receipt = codeana_contracts::analysis_budget::receipt(
                                g,
                                &budget.usage(),
                                &self.active_phase,
                            );
                            receipt.usage_known = Some(self.ffi_usage_known);
                            receipt
                        })
                    }),
                    code: self
                        .active_analysis
                        .as_ref()
                        .and_then(|(_, budget)| budget.usage().failure)
                        .map(|f| DomainError::analysis(f).code.to_string())
                        .unwrap_or_else(|| "JAVA_WORKER_FAILED".into()),
                    message: codeana_contracts::analysis_budget::bounded_error(error),
                }),
            ),
        )
        .await;
    }

    async fn send_cancelled(&mut self, attempt: &str) {
        if let Some((grant, budget)) = &self.active_analysis {
            let failure = codeana_worker_runtime::analysis::cancelled_receipt(
                grant,
                budget,
                &self.active_phase,
                self.ffi_usage_known,
            );
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(50),
                write_frame(&mut self.ipc, &envelope(attempt, Body::Failure(failure))),
            )
            .await;
        }
    }
}

struct ByteCounter(u64);
impl std::io::Write for ByteCounter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len() as u64);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn java25_discovery_rejects_a_different_bridge_from_the_verified_bundle() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let bridge8 = temp.path().join("compiler-bridge.jar");
        std::fs::write(&bridge8, b"java 8 bridge")?;
        let (ipc, _client) = UnixStream::pair()?;
        let mut worker = WorkerSession {
            library: temp.path(),
            backend: Backend::Native,
            bridge: bridge8.canonicalize()?,
            ipc,
            config: None,
            native: None,
            derived_cache: None,
            task_meter: AnalysisTaskMeter::default(),
            active_phase: "discover".into(),
            ffi_usage_known: true,
            active_analysis: None,
            control_state: Session::new(ReusePolicy::HealthyReuse),
            frame_reader: FrameReader::default(),
        };
        let grant = AnalysisGrant {
            id: "fixture/java/worker".into(),
            language: AnalysisBackend::Java,
            limits: Default::default(),
        };
        let request = w::Discover {
            unit: "java".into(),
            source_languages: vec!["java".into()],
            config: Some(w::discover::Config::Java(Box::new(w::JavaConfig {
                target_java: 25,
                bridge: bridge8.to_str().unwrap().into(),
                ..Default::default()
            }))),
            deadline_ms: Some(0),
            analysis_grant: Some(Box::new(codeana_contracts::analysis_budget::encode_grant(
                &grant,
            ))),
            ..Default::default()
        };
        let error = worker.discover("fixture", request).await.unwrap_err();
        assert_eq!(
            error.downcast_ref::<DomainError>().unwrap().code,
            ErrorCode::BridgeBundleMismatch
        );
        assert!(worker.config.is_none());
        Ok(())
    }
}
