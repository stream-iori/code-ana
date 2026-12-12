use anyhow::Result;
use std::path::Path;

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum Backend {
    Native,
    Jvm,
}
impl Backend {
    pub fn started_phase(self) -> &'static str {
        match self {
            Self::Native => "native_started",
            Self::Jvm => "jvm_started",
        }
    }
    pub fn finished_phase(self) -> &'static str {
        match self {
            Self::Native => "native_finished",
            Self::Jvm => "jvm_finished",
        }
    }
    pub fn timeout_code(self) -> &'static str {
        match self {
            Self::Native => "NATIVE_TIMEOUT",
            Self::Jvm => "JVM_TIMEOUT",
        }
    }
    pub fn analysis_code(self) -> &'static str {
        match self {
            Self::Native => "NATIVE_ANALYSIS",
            Self::Jvm => "JVM_ANALYSIS",
        }
    }
}

pub fn verify_bundle(path: &Path, backend: Backend) -> Result<std::path::PathBuf> {
    match backend {
        Backend::Native => crate::native::verify_bundle(path),
        Backend::Jvm => crate::jvm::verify_bundle(path),
    }
}

pub enum Engine {
    Native(crate::native::Native),
    Jvm(crate::jvm::Jvm),
}

/// Product ownership is asynchronous; direct Engine remains for bounded ABI probes.
pub enum ProductEngine {
    Native(crate::actor::NativeActor),
    Jvm(crate::jvm::Jvm),
}
impl ProductEngine {
    pub async fn load(
        path: &Path,
        heap: u64,
        backend: Backend,
        capture: codeana_contracts::performance::Capture,
    ) -> Result<Self> {
        Ok(match backend {
            Backend::Native => {
                Self::Native(crate::actor::NativeActor::load(path, heap, capture).await?)
            }
            Backend::Jvm => Self::Jvm(codeana_contracts::performance::measure(
                codeana_contracts::performance::Metric::EngineLoad,
                0,
                false,
                || crate::jvm::Jvm::load(path, heap),
            )?),
        })
    }
    pub fn set_capture(&mut self, capture: codeana_contracts::performance::Capture) {
        if let Self::Native(native) = self {
            native.set_capture(capture);
        }
    }
    pub async fn heap_bytes(&self) -> Result<u64> {
        match self {
            Self::Native(n) => n.heap_bytes().await,
            Self::Jvm(j) => j.heap_bytes(),
        }
    }
    pub async fn start(&mut self, bytes: Vec<u8>) -> Result<()> {
        match self {
            Self::Native(n) => n.start(bytes).await,
            Self::Jvm(j) => codeana_contracts::performance::measure(
                codeana_contracts::performance::Metric::EngineStart,
                bytes.len() as u64,
                false,
                || j.start(&bytes),
            ),
        }
    }
    pub async fn ready(&mut self) -> Result<crate::state::RunState> {
        match self {
            Self::Native(n) => n.ready().await,
            Self::Jvm(j) => loop {
                let state = codeana_contracts::performance::measure(
                    codeana_contracts::performance::Metric::EnginePoll,
                    0,
                    false,
                    || j.poll(),
                )?;
                if state != crate::state::RunState::Running {
                    break Ok(state);
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            },
        }
    }
    pub async fn result_file(&self, max: u64, directory: &Path) -> Result<tempfile::NamedTempFile> {
        match self {
            Self::Native(n) => n.result_file(max, directory.to_owned()).await,
            Self::Jvm(j) => codeana_contracts::performance::measure(
                codeana_contracts::performance::Metric::DescriptorRead,
                0,
                false,
                || j.result_file_with_limit(max, Some(directory)),
            ),
        }
    }
    pub fn cancel(&self) -> Result<()> {
        match self {
            Self::Native(n) => {
                n.cancel();
                Ok(())
            }
            Self::Jvm(j) => j.cancel(),
        }
    }
    pub async fn ack(&self) -> Result<()> {
        match self {
            Self::Native(n) => n.ack().await,
            Self::Jvm(j) => j.ack(),
        }
    }
    pub async fn finish(&mut self) -> Result<()> {
        match self {
            Self::Native(n) => n.finish().await,
            Self::Jvm(j) => j.finish(),
        }
    }
    pub async fn shutdown(&mut self) -> Result<()> {
        if let Self::Native(n) = self {
            n.shutdown().await?;
        }
        Ok(())
    }
}
impl Engine {
    pub fn heap_bytes(&self) -> Result<u64> {
        match self {
            Self::Native(x) => x.heap_bytes(),
            Self::Jvm(x) => x.heap_bytes(),
        }
    }
    pub fn start(&mut self, bytes: &[u8]) -> Result<()> {
        match self {
            Self::Native(x) => x.start(bytes),
            Self::Jvm(x) => x.start(bytes),
        }
    }
    pub fn poll(&self) -> Result<crate::state::RunState> {
        match self {
            Self::Native(x) => x.poll(),
            Self::Jvm(x) => x.poll(),
        }
    }
    pub fn cancel(&self) -> Result<()> {
        match self {
            Self::Native(x) => x.cancel(),
            Self::Jvm(x) => x.cancel(),
        }
    }
    pub fn result(&self) -> Result<Vec<u8>> {
        match self {
            Self::Native(x) => x.result(),
            Self::Jvm(x) => x.result(),
        }
    }
    pub fn ack(&self) -> Result<()> {
        match self {
            Self::Native(x) => x.ack(),
            Self::Jvm(x) => x.ack(),
        }
    }
}

#[cfg(test)]
mod bundle_tests {
    use super::*;
    use codeana_contracts::{
        bundle::{BackendIdentity, BundleManifest, SCHEMA_VERSION},
        java::sdk::{ADAPTER, Identity, NativeGc, Runtime},
    };
    use codeana_model::{
        GRAPH_MODEL_VERSION, GRAPH_SCHEMA_VERSION, JAVA_ANALYSIS_VERSION, JAVA_COMPILER_BRIDGES,
        WORKER_PROTOCOL_VERSION, hash,
    };
    use std::collections::BTreeMap;

    #[test]
    fn both_java_hosts_require_the_java25_bridge_inventory() -> Result<()> {
        use codeana_model::ErrorCode;
        for (backend, entry, runtime, missing_code) in [
            (
                Backend::Native,
                "native/library.dylib",
                Runtime::Native {
                    abi: 4,
                    gc: NativeGc::G1,
                    build_mode: "build-only".into(),
                },
                ErrorCode::BundleFilesRequired,
            ),
            (
                Backend::Jvm,
                "runner.jar",
                Runtime::Jvm {},
                ErrorCode::JvmBundleFilesRequired,
            ),
        ] {
            let temp = tempfile::tempdir()?;
            let root = temp.path().canonicalize()?;
            let path = root.join(entry);
            let manifest_path = path.parent().unwrap().join("manifest.json");
            std::fs::create_dir_all(path.parent().unwrap())?;
            let mut files = BTreeMap::new();
            for name in JAVA_COMPILER_BRIDGES
                .map(|(_, name)| name)
                .into_iter()
                .chain([entry, "maven-input-worker.jar"])
            {
                std::fs::write(root.join(name), name.as_bytes())?;
                files.insert(name.into(), hash(name.as_bytes()));
            }
            let mut manifest = BundleManifest {
                version: SCHEMA_VERSION,
                worker_protocol: WORKER_PROTOCOL_VERSION,
                graph_model_version: GRAPH_MODEL_VERSION,
                adapter: ADAPTER.into(),
                graph_schema: GRAPH_SCHEMA_VERSION,
                graph_encoding: "GRA1-protobuf-row-v1".into(),
                os: if cfg!(target_os = "macos") {
                    "Darwin"
                } else {
                    "Linux"
                }
                .into(),
                arch: if cfg!(target_arch = "aarch64") {
                    "arm64"
                } else {
                    "x86_64"
                }
                .into(),
                files,
                backend: BackendIdentity::Java(Identity {
                    analysis_request: JAVA_ANALYSIS_VERSION,
                    compiler_batch_protocol: 2,
                    java_model: "javac-model-v51".into(),
                    target_java: vec![8, 17, 25],
                    compiler_bridges: JAVA_COMPILER_BRIDGES
                        .map(|(release, name)| (release.to_string(), name.to_string()))
                        .into(),
                    runtime,
                }),
                producer_metadata: None,
            };
            std::fs::write(&manifest_path, serde_json::to_vec(&manifest)?)?;
            assert_eq!(
                verify_bundle(&path, backend)?,
                root.join("compiler-bridge.jar")
            );
            manifest.files.remove("compiler-bridge25.jar").unwrap();
            std::fs::write(&manifest_path, serde_json::to_vec(&manifest)?)?;
            let error = verify_bundle(&path, backend).unwrap_err();
            assert_eq!(
                error
                    .downcast_ref::<codeana_model::DomainError>()
                    .unwrap()
                    .code,
                missing_code
            );
        }
        Ok(())
    }
}
