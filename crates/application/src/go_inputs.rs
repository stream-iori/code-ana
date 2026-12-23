//! Resolve the Go SDK and hand the worker only content captured for this unit.
use anyhow::{Context, Result, ensure};
use codeana_config::Capture;
use codeana_contracts::{bundle::BundleManifest, worker::GoConfig};
use codeana_model::{go, hash};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
pub(super) struct GoInput {
    pub descriptor: GoConfig,
    pub sdk: PathBuf,
    pub adapter: String,
    pub scratch: Arc<tempfile::TempDir>,
}
pub(super) fn sdk_root() -> Result<PathBuf> {
    let path = std::env::var_os("CODEANA_GO_SDK")
        .map(PathBuf::from)
        .unwrap_or(
            std::env::current_exe()?
                .parent()
                .context("GO_EXECUTABLE_DIRECTORY")?
                .join("../lib/go/current"),
        );
    ensure!(
        path.is_absolute() && path.is_dir(),
        "GO_SDK_REQUIRED: install the Go SDK or set CODEANA_GO_SDK"
    );
    Ok(path.canonicalize()?)
}
pub(super) fn sdk() -> Result<(PathBuf, String)> {
    let path = sdk_root()?;
    let adapter = BundleManifest::go_sdk(&path)?;
    Ok((path, adapter))
}
pub(super) fn prepare(
    capture: &Capture,
    directory: &Path,
    scratch: Arc<tempfile::TempDir>,
) -> Result<GoInput> {
    let inputs = capture
        .effective
        .go_inputs()
        .context("GO_INPUTS_REQUIRED")?;
    let (sdk, adapter) = sdk()?;
    ensure!(
        adapter == inputs.adapter,
        "GO_SDK_CHANGED: run index build --prepare"
    );
    let mut files = std::collections::BTreeMap::new();
    for s in capture.manifest.files.iter().filter(|s| s.language == "go") {
        files.insert(
            s.path.clone(),
            go::FrozenFile {
                blob: capture
                    .blobs
                    .get(&s.hash)
                    .context("GO_BLOB")?
                    .as_ref()
                    .to_path_buf(),
                hash: s.hash.clone(),
                publish: !s.auxiliary,
                world: s.world.clone(),
            },
        );
    }
    let config = go::FrozenInputs {
        version: go::FROZEN_INPUT_SCHEMA,
        files,
        adapter: adapter.clone(),
        graph: capture
            .blobs
            .get(&inputs.graph_hash)
            .context("GO_GRAPH")?
            .as_ref()
            .to_path_buf(),
        hash: inputs.graph_hash.clone(),
        module: inputs.module.clone(),
    };
    let bytes = serde_json::to_vec(&config)?;
    ensure!(bytes.len() <= 32 << 20, "GO_DESCRIPTOR_BUDGET");
    let path = directory.canonicalize()?.join("go.json");
    std::fs::write(&path, &bytes)?;
    let descriptor = GoConfig {
        input: path.to_str().context("GO_PATH_UTF8")?.into(),
        sha256: hash(&bytes),
        bytes: bytes.len() as u64,
    };
    Ok(GoInput {
        descriptor,
        sdk,
        adapter,
        scratch,
    })
}
