//! Short-lived, non-publishing worker operations share the index supervisor and handshake.
use super::{Worker, backend_spec};
use anyhow::{Context, Result, ensure};
use codeana_contracts::bundle::BundleManifest;
use codeana_contracts::{worker as w, worker::envelope::Body};
use codeana_model::{AnalysisBackend, DomainError, ErrorCode};
use prost::Message;
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

pub(super) struct Connection<'a> {
    pub budget: Option<Arc<crate::worker_budget::Budget>>,
    pub slot: tokio::sync::OwnedSemaphorePermit,
    pub inputs: crate::supervisor::InputLease,
    pub fixtures: Option<&'a Path>,
    pub backend: AnalysisBackend,
    pub arguments: Vec<OsString>,
    pub diagnostics: Option<&'a crate::worker_diagnostics::Incoming>,
    pub declarations: bool,
}

fn check_sdk(root: &Path, backend: AnalysisBackend) -> Result<()> {
    let data = codeana_config::bounded_read(&root.join("manifest.json"), 1 << 20)
        .context("sdk_missing")?;
    let manifest = BundleManifest::parse(&data).context("sdk_incompatible")?;
    manifest
        .validate_protocol(backend)
        .context("sdk_incompatible")?;
    ensure!(manifest.platform_matches(), "sdk_incompatible");
    Ok(())
}

impl Worker {
    pub(crate) async fn declarations(
        service: &crate::worker_service::WorkerService,
        backend: AnalysisBackend,
        mut batch: w::ExtractDeclarations,
        alias: &str,
        cancel: &CancellationToken,
        deadline: Instant,
    ) -> Result<Vec<w::DeclarationResult>> {
        let program = std::env::current_exe()?.with_file_name(backend_spec(backend).executable);
        ensure!(program.is_file(), "worker_missing");
        let arguments: Vec<OsString> = match backend {
            AnalysisBackend::Java => {
                let lib = crate::java::installed_library().context("sdk_missing")?;
                check_sdk(lib.parent().context("sdk_missing")?, backend)?;
                let mode = if lib.extension().is_some_and(|s| s == "jar") {
                    "jvm"
                } else {
                    "native"
                };
                ensure!(
                    batch
                        .version
                        .parse()
                        .ok()
                        .and_then(codeana_model::java_compiler_bridge)
                        .is_some(),
                    "unsupported_version"
                );
                batch.java_home = service
                    .declaration_jdk(&batch.version, alias)
                    .context("jdk_missing")?
                    .to_string_lossy()
                    .into_owned();
                vec![lib.into_os_string(), "--backend".into(), mode.into()]
            }
            AnalysisBackend::Go => {
                let sdk = crate::go_inputs::sdk_root().context("sdk_missing")?;
                check_sdk(&sdk, backend)?;
                vec!["--sdk".into(), sdk.into_os_string()]
            }
            AnalysisBackend::TypeScript => {
                let sdk = crate::typescript_inputs::installed_sdk().context("sdk_missing")?;
                check_sdk(&sdk, backend)?;
                vec!["--sdk".into(), sdk.into_os_string()]
            }
            _ => Vec::new(),
        };
        service
            .run_historical(cancel, deadline, async |session| {
                let scratch = Arc::new(
                    tempfile::Builder::new()
                        .prefix("compare-declarations-")
                        .tempdir()?,
                );
                batch.scratch = scratch.path().to_str().context("SCRATCH_UTF8")?.into();
                let connection = Connection {
                    budget: session.declaration_budget(),
                    slot: session.slot()?,
                    inputs: crate::supervisor::InputLease::directory(scratch),
                    fixtures: None,
                    backend,
                    arguments,
                    diagnostics: service.diagnostics.as_ref(),
                    declarations: true,
                };
                let token = session.token();
                let mut worker =
                    Self::connect(connection, &token, &"declarations".into(), Some(deadline))
                        .await
                        .context("worker_incompatible")?;
                let result = tokio::time::timeout_at(deadline.into(), async {
                    batch.deadline_ms = worker.remaining_ms();
                    let count = batch.files.len();
                    worker.send(Body::ExtractDeclarations(batch)).await?;
                    let mut results = Vec::new();
                    let mut bytes = 0;
                    loop {
                        let Body::DeclarationResult(result) = worker.receive(&token).await? else {
                            anyhow::bail!("DECLARATION_RESULT_REQUIRED");
                        };
                        bytes += result.encoded_len();
                        ensure!(
                            bytes <= codeana_model::MAX_RESULT,
                            "DECLARATION_BATCH_LIMIT"
                        );
                        let last = result.last;
                        results.push(result);
                        ensure!(
                            results.len() <= count && last == (results.len() == count),
                            "DECLARATION_RESULT_COUNT"
                        );
                        if last {
                            break;
                        }
                    }
                    Ok::<_, anyhow::Error>(results)
                })
                .await;
                worker.shutdown().await?;
                result.map_err(|_| DomainError::new(ErrorCode::Timeout, "declarations"))?
            })
            .await
    }
}
