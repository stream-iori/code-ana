use crate::backend::{Backend, ProductEngine, verify_bundle};
use anyhow::{Context, Result, bail, ensure};
use codeana_contracts::performance::{Metric, measure};
use codeana_contracts::{envelope, map, worker as w, worker::envelope::Body};
use codeana_derived_cache::{DerivedCacheLimits, DerivedCacheSession};
use codeana_model::{
    AnalysisBackend, AnalysisHeader, AnalysisMode, DomainError, ErrorCode, Manifest,
    publication_language,
};
use codeana_worker_runtime::{
    FrameReader,
    session::{ReusePolicy, Session},
    write_frame,
};

use std::{
    collections::BTreeSet,
    os::fd::FromRawFd,
    path::{Path, PathBuf},
};
use tokio::net::UnixStream;

fn retain_graph_replacements(
    config: &w::JavaConfig,
    manifest: &Manifest,
    header: &mut AnalysisHeader,
) {
    if header.mode != AnalysisMode::Delta {
        return;
    }
    let resource_keys = config
        .contexts
        .iter()
        .flat_map(|context| {
            context.resources.iter().chain(
                context
                    .resource_indices
                    .iter()
                    .map(|&slot| &config.input_table[slot as usize]),
            )
        })
        .filter_map(|row| row.unit.as_ref())
        .map(|source| (source.path.as_str(), source.world.as_str()))
        .collect::<BTreeSet<_>>();
    let controls = manifest
        .files
        .iter()
        .filter(|source| publication_language(source).is_none())
        .map(|source| (source.path.as_str(), source.world.as_str()))
        .filter(|key| resource_keys.contains(key))
        .collect::<BTreeSet<_>>();
    // The Javac engine visits captured resources along with Lombok controls.
    // Only graph-owned sources can be replaced by the shared delta publisher.
    header.replacements.retain(|owner| {
        !(owner.kind == "source"
            && owner.producer == header.producer
            && controls.contains(&(owner.id.as_str(), owner.world.as_str())))
    });
}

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
    // SAFETY: the supervisor transfers this dedicated IPC socket once, separately from
    // diagnostics.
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
            let was_awaiting_ack = self.control_state.awaiting_ack();
            let frame = self
                .control_state
                .receive(&mut self.frame_reader, &mut self.ipc)
                .await?;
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
            Body::ExtractDeclarations(batch) => return self.extract(attempt, batch).await,
            Body::Discover(discover) => self.discover(attempt, discover).await?,
            Body::Analyze(analyze) => return self.analyze(attempt, analyze).await,
            Body::Ack(ack) => self.acknowledge(ack).await?,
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
            self.config.is_none(),
            DomainError::new(ErrorCode::WorkerVersionMismatch, "")
        );
        write_frame(
            &mut self.ipc,
            &envelope(
                attempt,
                codeana_worker_runtime::session::hello_reply(&h, "javac-v3")?,
            ),
        )
        .await?;
        Ok(())
    }

    async fn extract(
        &mut self,
        attempt: &str,
        batch: w::ExtractDeclarations,
    ) -> Result<FrameAction> {
        let deadline = codeana_worker_runtime::analysis::task_deadline(batch.deadline_ms)?
            .context("DECLARATION_DEADLINE")?;
        let (mut input, mut output) = tokio::io::split(&mut self.ipc);
        let work = async {
            if self.native.is_none() {
                self.native = Some(
                    ProductEngine::load(self.library, 256 << 20, self.backend, Default::default())
                        .await?,
                );
            }
            let engine = self.native.as_mut().context("DECLARATION_ENGINE")?;
            let results = crate::declarations::extract(engine, &self.bridge, batch).await?;
            for result in results {
                write_frame(
                    &mut output,
                    &envelope(attempt, Body::DeclarationResult(result)),
                )
                .await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            frame = self.frame_reader.next_cancel(&mut input) => {
                codeana_worker_runtime::analysis::expect_cancel(frame?, attempt)?;
                return Ok(FrameAction::Cancelled);
            }
            result = tokio::time::timeout_at(deadline.into(), work) => result??,
        }
        self.control_state.extracted()?;
        Ok(FrameAction::Continue)
    }

    async fn discover(&mut self, attempt: &str, d: w::Discover) -> Result<()> {
        codeana_worker_runtime::analysis::task_deadline(d.deadline_ms)?;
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
                "declarations".into(),
                "calls".into(),
                "references".into(),
                "relations".into(),
            ],
        };
        if has_resumable_batches(&c.contexts) {
            context.capabilities.push("batch-checkpoints-v1".into());
        }
        context.seal();
        self.config = Some(c);
        write_frame(
            &mut self.ipc,
            &envelope(attempt, Body::Context(map(&context)?)),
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
        let deadline = codeana_worker_runtime::analysis::task_deadline(a.deadline_ms)?;
        let limits = codeana_contracts::graph_delivery::OutputLimits::UNBOUNDED;
        self.derived_cache = if c.signature_cache {
            let root = Path::new(&c.cache_root).with_extension("managed-v1");
            match DerivedCacheSession::open(
                &root,
                Path::new(&c.scratch),
                &["anatomist-signatures-v50-reloc3"],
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
            .map(|cache| cache.namespace_path("anatomist-signatures-v50-reloc3"))
            .transpose()?;
        let mut request = crate::engine_request::EngineRequest::new(c, &a, cache_root)?;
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
            let computation = async {
                ensure!(
                    lib.heap_bytes().await? == heap,
                    DomainError::new(ErrorCode::WarmNativeHeapMismatch, "")
                );
                request.deadline_ms = codeana_worker_runtime::analysis::remaining_ms(deadline)?;
                evidence = crate::diagnostics::ReplayEvidence::start(
                    &request,
                    Path::new(&c.scratch),
                    self.library,
                )?;
                let encoded_request = serde_json::to_vec(&request)?;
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
                    .result_file(crate::result::MAX_DESCRIPTOR_BYTES, Path::new(&c.scratch))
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
            if let Some(e) = evidence.as_ref() {
                e.sealed_descriptor(output.path())?;
            }
            let (tx, mut rx) = codeana_graph_io::stream::GraphStream::channel();
            let root = PathBuf::from(&c.scratch);
            let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let reader_cancel = cancelled.clone();
            let capture_reader = capture.clone();
            let reader = tokio::task::spawn_blocking(move || {
                capture_reader.sync(|| {
                    let mut encoder =
                        codeana_graph_io::delivery::Encoder::new(tx.clone(), limits, None);
                    crate::result::read_owned_stream(
                        std::io::BufReader::new(
                            output
                                .reopen()
                                .context(DomainError::new(ErrorCode::JavaDescriptorReopen, ""))?,
                        ),
                        limits,
                        &root,
                        |mode, replacements| {
                            tx.blocking_send(codeana_graph_io::stream::GraphStreamEvent::Begin {
                                mode: mode.into(),
                                replacements: replacements.to_vec(),
                            })
                            .context(DomainError::new(ErrorCode::DeliveryCancelled, ""))
                        },
                        |fact| encoder.push(fact),
                        || {
                            codeana_worker_runtime::analysis::remaining_ms(deadline)?;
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
                            let mut r = AnalysisHeader { mode:mode.parse()?, baseline: a.baseline.clone(), manifest: manifest.id(),
                                profile: a.profile.clone(), producer: "javac-v3".into(), replacements };
                            r.validate(&manifest).map_err(anyhow::Error::msg)?;
                            retain_graph_replacements(c, &manifest, &mut r);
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
                        written = write_frame(&mut outgoing, &frame) => written?,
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

    async fn acknowledge(&mut self, ack: w::Ack) -> Result<()> {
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
        self.control_state.acknowledge(&mut self.ipc, ack).await
    }

    async fn reuse(&mut self, attempt: &str) -> Result<()> {
        self.config = None;
        self.control_state.reused()?;
        write_frame(
            &mut self.ipc,
            &envelope(attempt, Body::Reused(w::Reused {})),
        )
        .await?;
        Ok(())
    }

    async fn send_failure(&mut self, attempt: &str, error: &anyhow::Error) {
        let failure = codeana_worker_runtime::analysis::failure(error, "JAVA_WORKER_FAILED");
        let _ = write_frame(&mut self.ipc, &envelope(attempt, Body::Failure(failure))).await;
    }

    async fn send_cancelled(&mut self, attempt: &str) {
        let error = anyhow::Error::new(DomainError::new(ErrorCode::Cancelled, ""));
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            self.send_failure(attempt, &error),
        )
        .await;
    }
}

fn has_resumable_batches(contexts: &[w::JavaContext]) -> bool {
    contexts
        .iter()
        .filter(|context| {
            !context.prerequisite
                && (!context.publish_indices.is_empty()
                    || context.sources.iter().any(|source| source.publish))
        })
        .nth(1)
        .is_some()
}

#[test]
fn resumable_batches_require_two_contexts_with_published_sources() {
    let inline = w::JavaContext {
        sources: vec![w::JavaSource {
            publish: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    let indexed = w::JavaContext {
        publish_indices: vec![0],
        ..Default::default()
    };
    assert!(has_resumable_batches(&[inline.clone(), indexed.clone()]));
    let prerequisite = w::JavaContext {
        prerequisite: true,
        ..indexed
    };
    assert!(!has_resumable_batches(&[
        inline,
        prerequisite,
        w::JavaContext::default()
    ]));
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::{Owner, SourceUnit, hash};

    #[test]
    fn delta_replacements_keep_graph_sources_and_filter_only_declared_controls() -> Result<()> {
        let source = |path: &str, scope: &str| SourceUnit {
            path: path.into(),
            hash: hash(path),
            size: 8,
            module: "app".into(),
            world: "world".into(),
            scope: scope.into(),
            language: String::new(),
            auxiliary: false,
        };
        let manifest = Manifest {
            files: vec![
                source("lombok.config", "JAVA_CONFIG"),
                source("control.properties", "RESOURCE"),
                source("beans.xml", "RESOURCE"),
                source("unregistered.json", "RESOURCE"),
            ],
        };
        let wire = |slot: usize| -> Result<w::JavaSource> {
            Ok(w::JavaSource {
                unit: Some(map(&manifest.files[slot])?),
                input: format!("/fixture/{}", manifest.files[slot].path),
                ..Default::default()
            })
        };
        let inline = w::JavaConfig {
            target_java: 8,
            dependency_mode: w::JavaDependencyMode::Resolved.into(),
            contexts: vec![w::JavaContext {
                resources: vec![wire(0)?, wire(1)?, wire(2)?],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut compact = inline.clone();
        codeana_contracts::java::compact(&mut compact)?;
        let mut header = AnalysisHeader {
            mode: AnalysisMode::Delta,
            baseline: "baseline".into(),
            manifest: manifest.id(),
            profile: "profile".into(),
            producer: "javac-v3".into(),
            replacements: manifest
                .files
                .iter()
                .map(|source| Owner {
                    world: source.world.clone().into(),
                    producer: "javac-v3".into(),
                    kind: "source".into(),
                    id: source.path.clone(),
                })
                .collect(),
        };
        let mut other_world = header.replacements[0].clone();
        other_world.world = "other".into();
        header.replacements.push(other_world.clone());
        for config in [inline, compact] {
            let mut result = header.clone();
            retain_graph_replacements(&config, &manifest, &mut result);
            assert_eq!(
                result
                    .replacements
                    .iter()
                    .map(|owner| owner.id.as_str())
                    .collect::<Vec<_>>(),
                ["beans.xml", "unregistered.json", "lombok.config"]
            );
            assert_eq!(result.replacements.last(), Some(&other_world));
        }
        Ok(())
    }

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
            control_state: Session::new(ReusePolicy::HealthyReuse),
            frame_reader: FrameReader::default(),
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
