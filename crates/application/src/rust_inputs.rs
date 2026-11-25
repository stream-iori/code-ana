//! Rust-only frozen input preparation; host execution owns language fan-out.
use crate::indexing::IndexTask;
use anyhow::{Context, Result};
use codeana_config::Capture;
use codeana_contracts::worker::RustConfig;
use codeana_model::rust::{AnalysisConfig, FrozenFile};
use codeana_model::{AnalysisBackend, Manifest, hash};
use std::{collections::BTreeMap, sync::Arc};
#[derive(serde::Serialize)]
struct InputSummary {
    crates: usize,
    published_crates: usize,
    files: usize,
    file_instances: usize,
    source_bytes: u64,
    source_instance_bytes: u64,
    selection: codeana_model::rust::SelectionSummary,
}

pub(super) struct RustInput {
    pub(super) scratch: Arc<tempfile::TempDir>,
    pub(super) descriptor: RustConfig,
    pub(super) manifest: Manifest,
}
impl IndexTask {
    pub(super) async fn prepare_rust_inputs(&self, capture: &Capture) -> Result<RustInput> {
        let selected = capture.backend_capture(AnalysisBackend::Rust)?;
        let capture = &selected;
        let scratch = tempfile::Builder::new()
            .prefix("rust-index-")
            .tempdir_in(self.index.home())?;
        let inputs = capture
            .effective
            .rust_inputs()
            .cloned()
            .context("RUST_INPUTS_REQUIRED")?;
        let mut files = BTreeMap::<String, FrozenFile>::new();
        for source in capture
            .manifest
            .files
            .iter()
            .filter(|s| s.language == "rust")
        {
            let file = files
                .entry(source.path.clone())
                .or_insert_with(|| FrozenFile {
                    path: source.path.clone(),
                    hash: source.hash.clone(),
                    input: capture.blobs[&source.hash].as_ref().to_path_buf(),
                    crates: vec![],
                });
            file.crates.extend(
                inputs
                    .crates
                    .iter()
                    .filter(|c| c.world == source.world)
                    .map(|c| c.id.clone()),
            );
        }
        let excluded = capture
            .manifest
            .files
            .iter()
            .filter(|s| s.language == "rust" && s.auxiliary)
            .map(|s| (s.path.clone(), s.world.clone()))
            .collect();
        let config = AnalysisConfig {
            baseline: None,
            excluded,
            inputs,
            files: files.into_values().collect(),
            mode: capture
                .effective
                .config
                .languages
                .rust
                .as_ref()
                .unwrap()
                .mode
                .parse()?,
            scratch: scratch.path().into(),
        };
        let config_io = config;
        let input = scratch.path().join("inputs.json");
        let (descriptor, summary) = tokio::task::spawn_blocking(move || -> Result<_> {
            let config = config_io;
            let bytes = serde_json::to_vec(&config)?;
            let mut summary = InputSummary {
                crates: config.inputs.crates.len(),
                published_crates: config.inputs.crates.iter().filter(|c| c.publish).count(),
                files: config.files.len(),
                file_instances: 0,
                source_bytes: 0,
                source_instance_bytes: 0,
                selection: config.inputs.selection.clone(),
            };
            for file in &config.files {
                let size = std::fs::metadata(&file.input)?.len();
                summary.file_instances += file.crates.len();
                summary.source_bytes += size;
                summary.source_instance_bytes += size * file.crates.len() as u64;
            }
            std::fs::write(&input, &bytes)?;
            Ok((
                RustConfig {
                    input: input.to_string_lossy().into_owned(),
                    sha256: hash(&bytes),
                    bytes: bytes.len() as u64,
                },
                summary,
            ))
        })
        .await??;
        self.task
            .diagnostic("rust_input_summary", serde_json::json!(summary));
        let manifest = Manifest {
            files: capture
                .manifest
                .files
                .iter()
                .filter(|s| s.language == "rust" || s.scope == "CONTROL")
                .cloned()
                .collect(),
        };
        Ok(RustInput {
            scratch: Arc::new(scratch),
            descriptor,
            manifest,
        })
    }
}
