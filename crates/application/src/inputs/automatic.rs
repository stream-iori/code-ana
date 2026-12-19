//! Task-private input preparation for periodic indexing.
use super::{
    ArtifactPaths, InputCatalog, PrivateInputs, checked_path, generate, hash_file, typescript,
    write_json,
};
use anyhow::{Result, bail};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) fn capture_static(
    root: &Path,
    home: &Path,
    request: &codeana_config::CaptureOptions,
    cancel: &tokio_util::sync::CancellationToken,
    deadline: std::time::Instant,
) -> Result<Option<codeana_config::Capture>> {
    let config_path = checked_path(root, ".code-ana/config.toml")?;
    let config_sha256 = hash_file(&config_path)?;
    let effective = codeana_config::resolve_files(root, request)?;
    let config = &effective.config;
    let Some(preparation) = &config.inputs else {
        return Ok(None);
    };
    if !preparation
        .entries
        .iter()
        .any(|entry| entry.language == "python" || typescript::is_script(&entry.language))
    {
        return Ok(None);
    }

    let temp = tempfile::tempdir()?;
    let directory = temp.path().canonicalize()?;
    let private = PrivateInputs {
        directory,
        prefix: Path::new(".code-ana/inputs").join(codeana_model::new_id("private")),
        manifest: preparation.manifest.clone(),
    };
    let paths = ArtifactPaths {
        directory: &private.directory,
        prefix: &private.prefix,
    };
    let mut catalog = InputCatalog {
        schema_version: 3,
        config_sha256,
        units: vec![],
    };
    let stopping = AtomicBool::new(cancel.is_cancelled() || std::time::Instant::now() >= deadline);
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let status = std::thread::scope(|scope| {
        let stopping = &stopping;
        scope.spawn(move || {
            loop {
                if cancel.is_cancelled() || std::time::Instant::now() >= deadline {
                    stopping.store(true, Ordering::Release);
                    break;
                }
                match finished.recv_timeout(std::time::Duration::from_millis(25)) {
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    _ => break,
                }
            }
        });
        let result = generate(
            root,
            config,
            &private.directory,
            &paths,
            Some(&private),
            &mut catalog,
            stopping,
        );
        drop(done);
        result
    });
    if cancel.is_cancelled() {
        bail!(codeana_model::DomainError::new(
            codeana_model::ErrorCode::Cancelled,
            ""
        ));
    }
    if std::time::Instant::now() >= deadline {
        bail!(codeana_model::DomainError::new(
            codeana_model::ErrorCode::Timeout,
            ""
        ));
    }
    status.map_err(|error| {
        if error.downcast_ref::<codeana_model::DomainError>().is_some() {
            error
        } else {
            codeana_model::DomainError::new(
                codeana_model::ErrorCode::BuildInputRequired,
                format!("static preparation: {error:#}"),
            )
            .into()
        }
    })?;
    write_json(&private.directory.join("catalog.json"), &catalog)?;
    codeana_config::capture_index(
        root,
        request,
        home,
        Some(&private),
        cancellation(cancel, deadline),
    )
    .map(Some)
    .map_err(preparation_error)
}

pub(crate) fn cancellation(
    cancel: &tokio_util::sync::CancellationToken,
    deadline: std::time::Instant,
) -> codeana_config::CaptureCancellation {
    let cancel = cancel.clone();
    std::sync::Arc::new(move || cancel.is_cancelled() || std::time::Instant::now() >= deadline)
}

pub(crate) fn preparation_error(error: anyhow::Error) -> anyhow::Error {
    if let Some(issue) = error.downcast_ref::<codeana_config::PreparationRequired>() {
        codeana_model::DomainError::new(
            codeana_model::ErrorCode::BuildInputRequired,
            issue.to_string(),
        )
        .into()
    } else {
        error
    }
}
