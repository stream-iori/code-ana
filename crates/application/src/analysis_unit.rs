//! Common worker terminal transitions. Inputs remain owned by the caller until workers stop.
use crate::worker::Worker;
use anyhow::{Context, Result, ensure};
use codeana_config::{Capture, CaptureScope};
use codeana_model::{AnalysisBackend, AnalysisUnitId, DomainError, ErrorCode, Manifest};
use tokio_util::sync::CancellationToken;
pub(super) fn publication<'a>(
    capture: &Capture,
    backend: AnalysisBackend,
    previous: &'a [codeana_model::SourceUnit],
) -> crate::worker::Publication<'a> {
    let modules = capture
        .effective
        .config
        .modules
        .iter()
        .filter(|m| crate::index_plan::language(&m.language) == Some(backend))
        .map(|m| m.id.clone())
        .chain(
            capture
                .manifest
                .files
                .iter()
                .filter(|s| {
                    !s.auxiliary
                        && codeana_model::SourceLanguage::lookup(&s.language)
                            .is_some_and(|l| l.backend() == backend)
                })
                .map(|s| s.module.clone()),
        )
        .chain(
            capture
                .effective
                .python_inputs()
                .into_iter()
                .filter(|_| backend == AnalysisBackend::Python)
                .flat_map(|i| i.contexts.iter().map(|c| c.module.clone())),
        )
        .filter(|m| !m.is_empty())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    crate::worker::Publication { previous, modules }
}

/// Attempt every owned unit even when one cleanup reports an error.
pub(super) async fn shutdown(units: Vec<&mut Worker>) -> Option<String> {
    let mut warning = None;
    for worker in units {
        if let Err(error) = worker.shutdown().await {
            warning = Some(error.to_string());
        }
    }
    warning
}

/// Task inputs are retained by the running collection, including failed/partial execution.
pub(super) enum PreparedInput {
    Fixture(std::path::PathBuf),
    Java(Box<crate::java::PreparedJava>),
    Rust(Box<crate::rust_inputs::RustInput>),
    Go(Box<crate::go_inputs::GoInput>),
    TypeScript(Box<crate::typescript_inputs::TypeScriptInput>),
    Python(
        codeana_contracts::worker::PythonConfig,
        std::sync::Arc<tempfile::TempDir>,
    ),
}
impl PreparedInput {
    fn manifest<'a>(&'a self, capture: &'a Capture) -> &'a Manifest {
        match self {
            Self::Rust(input) => &input.manifest,
            _ => &capture.manifest,
        }
    }
    pub fn backend(&self) -> AnalysisBackend {
        match self {
            Self::Fixture(_) | Self::Java(_) => AnalysisBackend::Java,
            Self::Rust(_) => AnalysisBackend::Rust,
            Self::TypeScript(_) => AnalysisBackend::TypeScript,
            Self::Go(_) => AnalysisBackend::Go,
            Self::Python(..) => AnalysisBackend::Python,
        }
    }
    pub fn language(&self) -> crate::worker::Language<'_> {
        match self {
            Self::Fixture(_) => crate::worker::Language::Java(None),
            Self::Java(input) => crate::worker::Language::Java(Some(input)),
            Self::Rust(input) => crate::worker::Language::Rust(&input.descriptor),
            Self::TypeScript(input) => crate::worker::Language::TypeScript(input),
            Self::Go(input) => crate::worker::Language::Go(input),
            Self::Python(input, _) => crate::worker::Language::Python(input),
        }
    }
    pub fn java(&self) -> Option<&crate::java::PreparedJava> {
        match self {
            Self::Java(input) => Some(input),
            _ => None,
        }
    }
    pub fn directories(&self) -> Vec<std::sync::Arc<tempfile::TempDir>> {
        match self {
            Self::Fixture(_) => vec![],
            Self::Java(input) => vec![input.scratch.clone()],
            Self::Rust(input) => vec![input.scratch.clone()],
            Self::TypeScript(input) => vec![input.scratch.clone()],
            Self::Go(input) => vec![input.scratch.clone()],
            Self::Python(_, scratch) => vec![scratch.clone()],
        }
    }
    pub fn fixtures(&self) -> Option<&std::path::Path> {
        match self {
            Self::Fixture(path) => Some(path),
            _ => None,
        }
    }
    pub async fn verify(&self) -> Result<Option<u64>> {
        match self {
            Self::Java(input) => Ok(Some(input.verify().await?)),
            _ => Ok(None),
        }
    }
}

enum Session {
    Prepared,
    Running(Box<crate::worker_service::StartedUnit>),
    Released,
}

/// One unit owns its process, descriptor/scratch guard, manifest and frozen input lease.
/// Prepared units retain those guards even when starting a later unit fails.
pub(super) struct RunningUnit {
    session: Session,
    pub unit: AnalysisUnitId,
    pub input: PreparedInput,
    capture: Capture,
}
impl RunningUnit {
    #[cfg(test)]
    pub(super) fn test_session(worker: Worker, input: PreparedInput) -> Self {
        Self {
            session: Session::Running(Box::new(crate::worker_service::StartedUnit {
                worker,
                pool_key: None,
            })),
            unit: "java".into(),
            input,
            capture: crate::index_plan::tests::capture(),
        }
    }
    pub async fn prepare(
        workers: &crate::worker_service::WorkerService,
        capture: Capture,
        directory: &std::path::Path,
        scratch: std::sync::Arc<tempfile::TempDir>,
        home: &std::path::Path,
        toolchains: crate::java::Toolchains,
    ) -> Result<Self> {
        let backend = capture
            .effective
            .inputs
            .first()
            .context("CAPTURE_UNIT_REQUIRED")?
            .backend();
        let input = match backend {
            AnalysisBackend::Java => PreparedInput::Java(Box::new(
                workers.prepare_java(capture.clone(), toolchains).await?,
            )),
            AnalysisBackend::Rust => {
                PreparedInput::Rust(Box::new(crate::rust_inputs::prepare(&capture, home).await?))
            }
            AnalysisBackend::Python | AnalysisBackend::TypeScript | AnalysisBackend::Go => {
                let captured = capture.clone();
                let directory = directory.to_owned();
                tokio::task::spawn_blocking(move || -> Result<PreparedInput> {
                    Ok(match backend {
                        AnalysisBackend::Python => PreparedInput::Python(
                            crate::python_inputs::prepare_inputs(&captured, &directory)?,
                            scratch,
                        ),
                        AnalysisBackend::Go => PreparedInput::Go(Box::new(
                            crate::go_inputs::prepare(&captured, &directory, scratch)?,
                        )),
                        AnalysisBackend::TypeScript => PreparedInput::TypeScript(Box::new(
                            crate::typescript_inputs::prepare_inputs(
                                &captured, &directory, scratch,
                            )?,
                        )),
                        _ => unreachable!("script language"),
                    })
                })
                .await??
            }
        };
        Self::prepared(input, capture)
    }

    pub fn prepared(input: PreparedInput, capture: Capture) -> Result<Self> {
        let CaptureScope::Unit(unit) = &capture.scope else {
            anyhow::bail!("CAPTURE_UNIT_REQUIRED");
        };
        ensure!(
            capture.effective.inputs.len() == 1
                && capture.effective.inputs[0].backend() == input.backend(),
            "CAPTURE_UNIT_BACKEND_MISMATCH"
        );
        if let PreparedInput::Rust(rust) = &input {
            validate_derived_manifest(&capture.manifest.files, &rust.manifest.files)?;
        }
        Ok(Self {
            session: Session::Prepared,
            unit: unit.clone(),
            input,
            capture,
        })
    }
    pub fn manifest(&self) -> &Manifest {
        self.input.manifest(&self.capture)
    }
    pub fn backend(&self) -> AnalysisBackend {
        self.input.backend()
    }
    pub async fn start(
        &mut self,
        service: &crate::worker_service::WorkerService,
        cancel: &CancellationToken,

        deadline: Option<std::time::Instant>,
        previous: &[codeana_model::SourceUnit],
        baseline: &str,
    ) -> Result<()> {
        ensure!(
            matches!(self.session, Session::Prepared),
            "ANALYSIS_UNIT_ALREADY_STARTED"
        );
        let started = service
            .launch(crate::worker_service::UnitLaunch {
                capture: &self.capture,
                manifest: self.manifest(),
                input: &self.input,
                cancel,

                unit: &self.unit,
                deadline,
                previous,
                baseline,
            })
            .await?;
        self.session = Session::Running(Box::new(started));
        Ok(())
    }
    pub fn capture(&self) -> &Capture {
        &self.capture
    }
    pub async fn shutdown(&mut self) -> Result<()> {
        if let Session::Running(started) = &mut self.session {
            started.worker.shutdown().await?;
        }
        Ok(())
    }
    /// Only the publication caller may park an acknowledged or certified reused unit.
    pub fn park(&mut self, service: &crate::worker_service::WorkerService, revision: &str) {
        let eligible = service.can_keep_java()
            && match &mut self.session {
                Session::Running(started) => {
                    started.pool_key.is_some()
                        && started.worker.reusable()
                        && started.worker.alive().unwrap_or(false)
                }
                Session::Prepared | Session::Released => false,
            };
        if eligible
            && let Session::Running(started) =
                std::mem::replace(&mut self.session, Session::Released)
        {
            let started = *started;
            service.keep_java(
                started.pool_key.expect("checked pool key"),
                revision.to_owned(),
                started.worker,
            );
        }
    }
    pub fn worker(&self) -> Result<&Worker> {
        match &self.session {
            Session::Running(started) => Ok(&started.worker),
            Session::Prepared | Session::Released => {
                Err(anyhow::anyhow!("ANALYSIS_UNIT_NOT_STARTED"))
            }
        }
    }
    pub fn analysis(&mut self) -> Result<(&mut Worker, &Manifest, &PreparedInput, &Capture)> {
        match &mut self.session {
            Session::Running(started) => Ok((
                &mut started.worker,
                self.input.manifest(&self.capture),
                &self.input,
                &self.capture,
            )),
            Session::Prepared | Session::Released => {
                Err(anyhow::anyhow!("ANALYSIS_UNIT_NOT_STARTED"))
            }
        }
    }
    pub fn stream(&mut self) -> Result<(&mut Worker, &Manifest)> {
        self.analysis()
            .map(|(worker, manifest, _, _)| (worker, manifest))
    }
}

/// Workers may select a subset, but every selected row must match the frozen bytes and ownership.
fn validate_derived_manifest<'a>(
    captured: impl IntoIterator<Item = &'a codeana_model::SourceUnit>,
    selected: impl IntoIterator<Item = &'a codeana_model::SourceUnit>,
) -> Result<()> {
    let frozen: std::collections::HashMap<_, _> = captured
        .into_iter()
        .map(|file| ((file.path.as_str(), file.world.as_str()), file))
        .collect();
    for file in selected {
        ensure!(
            frozen.get(&(file.path.as_str(), file.world.as_str())) == Some(&file),
            "CAPTURE_UNIT_MANIFEST_MISMATCH"
        );
    }
    Ok(())
}

pub(super) struct RunningUnits {
    // Drop each owned session and its guards before the shared task scratch.
    pub units: Vec<RunningUnit>,
    pub scratch: std::sync::Arc<tempfile::TempDir>,
}
impl RunningUnits {
    pub fn workers_mut(&mut self) -> Vec<&mut Worker> {
        fn running(u: &mut RunningUnit) -> Option<&mut Worker> {
            match &mut u.session {
                Session::Running(started) => Some(&mut started.worker),
                Session::Prepared | Session::Released => None,
            }
        }
        self.units.iter_mut().filter_map(running).collect()
    }
    pub fn contexts(&self) -> Result<Vec<codeana_model::BuildContext>> {
        self.units
            .iter()
            .map(|u| Ok(u.worker()?.context.clone()))
            .collect()
    }
}

pub(super) fn validate_java_context(unit: &RunningUnit, fixture: bool) -> Result<()> {
    if unit.backend() != AnalysisBackend::Java {
        return Ok(());
    }
    let worker = unit.worker()?;
    for module in &unit.capture().effective.config.modules {
        if module.language != "java" {
            continue;
        }
        let source = worker
            .context
            .java_source_version()
            .context("JAVA_CONTEXT_REQUIRED")?;
        if let Some(version) = &module.analysis.source_version {
            ensure!(
                version == "auto" || version == source,
                DomainError::new(ErrorCode::SourceVersionUnsupported, "")
            );
        }
        if fixture && let Some(toolchain) = &module.analysis.toolchain {
            ensure!(
                toolchain == "auto" || toolchain == &format!("mock-jdk{source}"),
                DomainError::new(ErrorCode::MockToolchainUnsupported, "")
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn descriptor() -> PreparedInput {
        PreparedInput::Python(
            Default::default(),
            std::sync::Arc::new(tempfile::tempdir().unwrap()),
        )
    }

    #[test]
    fn an_unstarted_unit_cannot_stream_and_retains_its_frozen_inputs() -> Result<()> {
        let (project, task) = crate::python_inputs::tests::capture();
        let capture = task.backend_capture(AnalysisBackend::Python)?;
        let mut unit = RunningUnit::prepared(descriptor(), capture)?;
        assert!(std::ptr::eq(unit.manifest(), &unit.capture().manifest));
        drop(task);
        drop(project);
        assert!(unit.worker().is_err());
        assert!(unit.stream().is_err());
        let source = unit
            .capture
            .manifest
            .files
            .iter()
            .find(|s| s.language == "python")
            .unwrap();
        assert_eq!(
            unit.capture.blobs[&source.hash].read(1024)?,
            b"def stock():\n    return 1\n"
        );
        Ok(())
    }
    #[test]
    fn runtime_ownership_rejects_a_task_capture_or_foreign_manifest() -> Result<()> {
        let (_project, task) = crate::python_inputs::tests::capture();
        assert!(
            RunningUnit::prepared(descriptor(), task.clone())
                .err()
                .unwrap()
                .to_string()
                .contains("CAPTURE_UNIT_REQUIRED")
        );
        let capture = task.backend_capture(AnalysisBackend::Python)?;
        let mut foreign = capture.manifest.clone();
        foreign.files[0].path = "other-unit/source.py".into();
        assert!(
            validate_derived_manifest(&capture.manifest.files, &foreign.files)
                .err()
                .unwrap()
                .to_string()
                .contains("CAPTURE_UNIT_MANIFEST_MISMATCH")
        );
        Ok(())
    }
    #[test]
    fn derived_manifest_indexes_once_and_checks_each_selected_row() -> Result<()> {
        let (_root, capture) = crate::python_inputs::tests::capture();
        let template = &capture.manifest.files[0];
        let mut sources = Vec::new();
        for i in 0..10_000 {
            let mut source = template.clone();
            source.path = format!("file{}", i / 2);
            source.world = format!("world{}", i % 2);
            sources.push(source);
        }
        let (mut indexed, mut selected) = (0, 0);
        validate_derived_manifest(
            sources.iter().inspect(|_| indexed += 1),
            sources.iter().rev().inspect(|_| selected += 1),
        )?;
        assert_eq!((indexed, selected), (10_000, 10_000));
        validate_derived_manifest(&sources, [])?;
        validate_derived_manifest(&sources, sources.iter().step_by(3))?;
        let mut changed = sources[5].clone();
        changed.hash.push('x');
        assert!(validate_derived_manifest(&sources, [&changed]).is_err());
        Ok(())
    }
}
