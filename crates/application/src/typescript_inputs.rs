//! TypeScript descriptors retain the captured content and authenticated SDK identity.
use super::hash;
use anyhow::{Context, Result, ensure};
use codeana_config::Capture;
use codeana_contracts::worker::TypeScriptConfig;
use codeana_model::SourceLanguage;
use codeana_model::typescript::{AnalysisConfig, CompilerIdentity};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) struct TypeScriptInput {
    pub descriptor: TypeScriptConfig,
    pub sdk: PathBuf,
    pub compiler: CompilerIdentity,
    pub languages: Vec<SourceLanguage>,
    pub scratch: Arc<tempfile::TempDir>,
}

pub(super) fn installed_sdk() -> Result<PathBuf> {
    let binary = std::env::current_exe()?;
    let sdk = std::env::var_os("CODEANA_TYPESCRIPT_SDK")
        .map(PathBuf::from)
        .unwrap_or_else(|| binary.parent().unwrap().join("../lib/typescript/current"));
    ensure!(
        sdk.is_absolute() && sdk.is_dir(),
        "TYPESCRIPT_SDK_REQUIRED: install the TypeScript SDK or set CODEANA_TYPESCRIPT_SDK"
    );
    Ok(sdk.canonicalize()?)
}

pub(super) fn prepare_inputs(
    capture: &Capture,
    directory: &Path,
    guard: Arc<tempfile::TempDir>,
) -> Result<TypeScriptInput> {
    let sdk = installed_sdk()?;
    let snapshot = codeana_config::typescript_inputs::frozen_inputs(capture)?;
    let directory = directory.canonicalize()?;
    let config = AnalysisConfig {
        snapshot,
        scratch: directory.join("engine"),
    };
    let bytes = serde_json::to_vec(&config)?;
    ensure!(bytes.len() <= 32 << 20, "TYPESCRIPT_INPUT_BUDGET");
    let input = directory.join("inputs.json");
    let descriptor = TypeScriptConfig {
        input: input.to_str().context("INPUT_PATH_UTF8")?.into(),
        sha256: hash(&bytes),
        bytes: bytes.len() as u64,
    };
    std::fs::create_dir(&config.scratch)?;
    std::fs::write(&input, bytes)?;
    Ok(TypeScriptInput {
        descriptor,
        sdk,
        compiler: config.snapshot.inputs.compiler.clone(),
        languages: config.snapshot.inputs.contexts[0].publish_languages.clone(),
        scratch: guard,
    })
}
