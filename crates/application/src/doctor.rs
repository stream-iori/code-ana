//! Read-only product readiness projection from typed configuration and bundle metadata.
pub(crate) mod verification;
use super::{go, java, python, typescript, worker, worker_service};
use anyhow::{Context, Result, ensure};
use codeana_model::{
    AnalysisBackend, BuildOverrides, DAEMON_PROTOCOL_VERSION, Evidence, GraphIssue, Output, Record,
    WORKER_PROTOCOL_VERSION,
};
use serde::Serialize;
use std::path::Path;
use std::sync::Arc;

#[derive(Serialize)]
pub struct DoctorRuntime {
    pub graph_issues: Vec<GraphIssue>,
    pub state: String,
    pub generation: Option<String>,
    pub mock: bool,
    pub pid: Option<u32>,
    pub executable: Option<String>,
    pub build_commit: Option<String>,
    pub build_profile: Option<String>,
    pub daemon_protocol: Option<u32>,
    pub error: Option<String>,
}

impl DoctorRuntime {
    pub fn new(state: &str) -> Self {
        Self {
            graph_issues: Vec::new(),
            state: state.into(),
            generation: None,
            mock: false,
            pid: None,
            executable: None,
            build_commit: None,
            build_profile: None,
            daemon_protocol: None,
            error: None,
        }
    }
}

#[derive(Serialize)]
struct Capabilities<'a> {
    search_text: &'a str,
    java_index: &'a str,
    auto_discovery: &'a str,
    rust_source_analysis: &'a str,
    python_source_analysis: &'a str,
    typescript_source_analysis: &'a str,
}
#[derive(Serialize)]
struct ModuleSummary<'a> {
    id: &'a str,
    language: &'a str,
    worlds: &'a [codeana_config::World],
}
#[derive(Serialize)]
struct DoctorRecord<'a> {
    runtime: &'a DoctorRuntime,
    inspected_executable: &'a Path,
    effective: &'a codeana_config::Effective,
    modules: Vec<ModuleSummary<'a>>,
    capabilities: Capabilities<'a>,
    java_adapter: &'a str,
    java_backend: Option<&'a str>,
    java_supported_versions: &'a [u32],
    java_bundle: &'a Option<codeana_contracts::bundle::BundleManifest>,
    java_sdk_state: SdkMetadataState,
    java_sdk_error: Option<String>,
    java_toolchain: Option<java::ToolchainEvidence>,
    java_toolchain_error: Option<String>,
    python_worker: serde_json::Value,
    go_worker: serde_json::Value,
    typescript_worker: serde_json::Value,
    preparation: Option<PreparationReadiness<'a>>,
}
#[derive(Serialize)]
struct PreparationReadiness<'a> {
    entries: &'a [codeana_config::inputs::InputEntry],
    manifest: &'a str,
    catalog_state: &'a str,
    native_expansion: &'a str,
    execution: &'a str,
    readiness: &'a str,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum SdkMetadataState {
    Missing,
    Invalid,
    PresentUnverified,
}

struct SdkInspection {
    bundle: Option<codeana_contracts::bundle::BundleManifest>,
    state: SdkMetadataState,
    error: Option<String>,
}

fn inspect_java_sdk(
    library: Option<&Path>,
    runtime: Option<&str>,
    locator_error: Option<String>,
) -> SdkInspection {
    let Some(path) = library else {
        return SdkInspection {
            bundle: None,
            state: SdkMetadataState::Missing,
            error: locator_error,
        };
    };
    let parsed = (|| -> Result<codeana_contracts::bundle::BundleManifest> {
        let parent = path.parent().context("SDK_MANIFEST_PATH")?;
        let bytes = codeana_config::bounded_read(&parent.join("manifest.json"), 1 << 20)?;
        let manifest = codeana_contracts::bundle::BundleManifest::parse(&bytes)?;
        codeana_contracts::java::sdk::validate_identity(
            &manifest,
            runtime.context("SDK_BACKEND_REQUIRED")?,
        )?;
        ensure!(manifest.platform_matches(), "SDK_PLATFORM_MISMATCH");
        Ok(manifest)
    })();
    match parsed {
        Ok(bundle) => SdkInspection {
            bundle: Some(bundle),
            state: SdkMetadataState::PresentUnverified,
            error: None,
        },
        Err(error) => SdkInspection {
            bundle: None,
            state: SdkMetadataState::Invalid,
            error: Some(format!("{error:#}")),
        },
    }
}
#[derive(Clone)]
pub(super) struct DoctorService {
    generation: String,
    workers: Arc<worker_service::WorkerService>,
}
impl DoctorService {
    pub(super) fn new(generation: String, workers: Arc<worker_service::WorkerService>) -> Self {
        Self {
            generation,
            workers,
        }
    }

    pub(super) fn doctor(&self, root: &Path, overrides: &BuildOverrides) -> Result<Output> {
        let runtime = DoctorRuntime {
            generation: Some(self.generation.clone()),
            mock: self.workers.is_mock(),
            daemon_protocol: Some(DAEMON_PROTOCOL_VERSION),
            ..DoctorRuntime::new("running")
        };
        inspect(root, overrides, &runtime, |effective| {
            self.workers.java_toolchain(effective)
        })
    }
}

pub fn doctor(
    home: &Path,
    root: &Path,
    overrides: &BuildOverrides,
    runtime: &DoctorRuntime,
) -> Result<Output> {
    let user = codeana_config::load_user(home)?;
    inspect(root, overrides, runtime, |effective| {
        java::toolchain_evidence(&user, effective)
    })
}

fn inspect(
    root: &Path,
    overrides: &BuildOverrides,
    runtime: &DoctorRuntime,
    java_toolchain_evidence: impl FnOnce(&codeana_config::Effective) -> Result<java::ToolchainEvidence>,
) -> Result<Output> {
    let inspected_executable = std::env::current_exe()?;
    let effective = codeana_config::resolve_files(
        root,
        &codeana_config::CaptureOptions {
            overrides: overrides.clone(),
            ..Default::default()
        },
    )?;
    let python_discovery = codeana_config::python_inputs::discover(root, &effective.config, true);
    let python_input_error = python_discovery
        .as_ref()
        .err()
        .map(|error| format!("{error:#}"));
    let python_inputs = python_discovery
        .as_ref()
        .ok()
        .and_then(|inputs| inputs.as_ref());
    let java = effective
        .config
        .languages
        .java
        .as_ref()
        .is_some_and(|l| l.enabled == Some(true));
    let (java_toolchain, java_toolchain_error) = if java && !runtime.mock {
        match java_toolchain_evidence(&effective) {
            Ok(evidence) => (Some(evidence), None),
            Err(error) => (None, Some(format!("{error:#}"))),
        }
    } else {
        (None, None)
    };
    let discovery = effective.config.discovery.mode == "explicit";
    let (library, java_sdk_error) = match java::installed_library() {
        Ok(path) => (Some(path), None),
        Err(error) => (None, Some(format!("{error:#}"))),
    };
    let backend = library.as_ref().map(|path| {
        if path.extension().is_some_and(|s| s == "jar") {
            "jvm"
        } else {
            "native"
        }
    });
    let inspection = inspect_java_sdk(library.as_deref(), backend, java_sdk_error);
    let bundle = inspection.bundle;
    let java_sdk_state = inspection.state;
    let java_sdk_error = inspection.error;
    let java_supported_versions = bundle
        .as_ref()
        .and_then(|bundle| bundle.java().ok())
        .map_or(&[][..], |identity| identity.target_java.as_slice());
    let adapter = bundle
        .as_ref()
        .map(|value| value.adapter.as_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("unavailable");
    let preparation = effective
        .config
        .inputs
        .as_ref()
        .map(|inputs| PreparationReadiness {
            entries: &inputs.entries,
            manifest: &inputs.manifest,
            catalog_state: if root.join(&inputs.manifest).is_file() {
                "present_unverified"
            } else {
                "missing"
            },
            native_expansion: "determined_during_preparation",
            execution: "index build --prepare; external metadata only; no target compilation",
            readiness: "requires_index_validation",
        });
    Ok(Output {
        records: vec![Record::display(&DoctorRecord {
            preparation,
            runtime,
            inspected_executable: &inspected_executable,
            effective: &effective,
            modules: effective
                .config
                .modules
                .iter()
                .map(|m| ModuleSummary {
                    id: &m.id,
                    language: &m.language,
                    worlds: &m.worlds,
                })
                .collect(),
            capabilities: Capabilities {
                search_text: "available",
                java_index: if java && discovery && runtime.mock {
                    "mock_fixture_only"
                } else if java && bundle.is_some() {
                    "requires_index_validation"
                } else {
                    "unavailable"
                },
                auto_discovery: if !runtime.mock && bundle.is_some() {
                    "java_metadata_only"
                } else {
                    "unavailable"
                },
                rust_source_analysis: "rust-analyzer-0.0.349; schema 2 frozen inputs; direct dependencies; no explicit macro expansion",
                typescript_source_analysis: "pinned typescript-go; JS/TS shared frozen Program; full analysis or identical-input reuse; static bindings; no CHA",
                python_source_analysis: "pyrefly-1.4.0; explicit frozen inputs; full analysis or identical-input reuse; static bindings; no CHA",
            },
            go_worker: {
                let enabled = effective
                    .config
                    .languages
                    .go
                    .as_ref()
                    .is_some_and(|l| l.enabled == Some(true));
                let sdk = enabled.then(crate::go_inputs::sdk).transpose();
                serde_json::json!({
                    "enabled":enabled,"binary_present":inspected_executable.with_file_name(worker::backend_spec(AnalysisBackend::Go).executable).is_file(),
                    "sdk_error":sdk.as_ref().err().map(|e|format!("{e:#}")),
                    "readiness":"requires_index_validation","toolchain":go::TOOLCHAIN,"abi":go::ABI,
                    "analysis_request":go::ANALYSIS,"input_schema":go::INPUT_SCHEMA,"frozen_input_schema":go::FROZEN_INPUT_SCHEMA
                })
            },
            typescript_worker: {
                let sdk = crate::typescript_inputs::installed_sdk();
                serde_json::json!({
                    "binary_present": inspected_executable.with_file_name(worker::backend_spec(AnalysisBackend::TypeScript).executable).is_file(),
                    "sdk": sdk.as_ref().ok(),
                    "sdk_error": sdk.as_ref().err().map(|e| format!("{e:#}")),
                    "readiness": "requires_index_validation",
                    "worker_protocol": WORKER_PROTOCOL_VERSION,
                    "abi": typescript::ABI_VERSION,
                    "analysis_request": typescript::ANALYSIS_VERSION,
                    "input_schema": typescript::INPUT_SCHEMA,
                    "frozen_input_schema": typescript::FROZEN_INPUT_SCHEMA,
                    "minimum_adapter_revision": typescript::ADAPTER_REVISION,
                    "javascript_enabled": effective.config.languages.javascript.as_ref().is_some_and(|l| l.enabled == Some(true)),
                    "typescript_enabled": effective.config.languages.typescript.as_ref().is_some_and(|l| l.enabled == Some(true)),



                })
            },
            java_adapter: if runtime.mock {
                "mock-fixture-v1"
            } else {
                adapter
            },
            java_backend: backend,
            java_supported_versions,
            java_bundle: &bundle,
            java_sdk_state,
            java_sdk_error,
            java_toolchain,
            java_toolchain_error,
            python_worker: serde_json::json!({
                "binary_present": inspected_executable.with_file_name(worker::backend_spec(AnalysisBackend::Python).executable).is_file(),
                "adapter_version": python::ADAPTER_VERSION,
                "backend_commit": python::BACKEND_COMMIT,
                "input_schema": python::INPUT_SCHEMA,
                "accepted_input_schemas": [python::INPUT_SCHEMA],
                "project_metadata": python_inputs.and_then(|i| i.metadata.as_ref()),
                "controls": python_inputs.map(|i| &i.controls),
                "input_error": python_input_error,
                "worker_protocol": WORKER_PROTOCOL_VERSION,
                "enabled": effective.config.languages.python.as_ref().is_some_and(|p| p.enabled == Some(true)),
                "inputs_manifest": effective.config.languages.python.as_ref().and_then(|p| p.discovery.inputs_manifest.as_ref()),
                "readiness": "requires_index_validation",



            }),
        })?],
        evidence: Evidence::complete(),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeana_model::{GRAPH_MODEL_VERSION, JAVA_ANALYSIS_VERSION};
    use serde_json::json;

    #[test]
    fn local_and_service_readiness_keep_catalog_presence_distinct_from_validation() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let home = root.join("home");
        let config = root.join(".code-ana");
        std::fs::create_dir(&config)?;
        std::fs::create_dir(root.join("app"))?;
        std::fs::write(
            config.join("config.toml"),
            r#"
schema_version = 1
kind = "project"
[languages.python]
enabled = true
[inputs]
[[inputs.entries]]
id = "app"
language = "python"
root = "app"
"#,
        )?;
        let overrides = BuildOverrides::default();
        let output = doctor(&home, &root, &overrides, &DoctorRuntime::new("stopped"))?;
        let local = output.records[0].wire()?;
        assert_eq!(local["runtime"]["state"], "stopped");
        assert_eq!(local["preparation"]["catalog_state"], "missing");
        assert!(!home.exists());

        std::fs::write(config.join("inputs.json"), "unverified bytes")?;
        let workers = worker_service::WorkerService::new(
            home.clone(),
            None,
            codeana_config::load_user(&home)?,
        );
        let service = DoctorService::new("test-generation".into(), Arc::new(workers));
        let observed = service.doctor(&root, &overrides)?.records[0].wire()?;
        assert_eq!(observed["runtime"]["generation"], "test-generation");
        assert_eq!(
            observed["preparation"]["catalog_state"],
            "present_unverified"
        );
        assert_eq!(
            observed["preparation"]["readiness"],
            "requires_index_validation"
        );
        assert!(!home.exists());
        Ok(())
    }

    #[test]
    fn metadata_inspection_never_certifies_unverified_sdk_file_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library.dylib");
        std::fs::write(&library, "different from the advertised SHA").unwrap();
        let manifest = json!({"version":codeana_contracts::bundle::SCHEMA_VERSION, "worker_protocol":WORKER_PROTOCOL_VERSION,
            "graph_model_version":GRAPH_MODEL_VERSION, "graph_schema":codeana_model::GRAPH_SCHEMA_VERSION, "graph_encoding":"GRA1-protobuf-row-v1",
            "os":if cfg!(target_os="macos") {"Darwin"} else {"Linux"},
            "arch":if cfg!(target_arch="aarch64") {"arm64"} else {"x86_64"},
            "adapter":codeana_contracts::java::sdk::ADAPTER,
            "files":{"native/library.dylib":"0".repeat(64)},
            "backend":{"kind":"java", "analysis_request":JAVA_ANALYSIS_VERSION,
                "compiler_batch_protocol":4, "java_model":"javac-model-v52", "target_java":[8,17,25],
                "compiler_bridges":{"8":"compiler-bridge.jar", "17":"compiler-bridge17.jar",
                                    "25":"compiler-bridge25.jar"},
                "runtime":{"kind":"native", "abi":4, "gc":"G1", "build_mode":"fixture"}}});
        std::fs::write(
            directory.path().join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        let inspected = inspect_java_sdk(Some(&library), Some("native"), None);
        assert_eq!(inspected.state, SdkMetadataState::PresentUnverified);
        assert!(inspected.bundle.is_some());
        assert!(inspected.error.is_none());
        assert_eq!(
            inspect_java_sdk(Some(&library), Some("jvm"), None).state,
            SdkMetadataState::Invalid
        );
    }

    #[test]
    fn missing_and_retired_sdk_metadata_remain_distinct_and_keep_errors() {
        let inspected = inspect_java_sdk(None, None, Some("locator failure".into()));
        assert_eq!(inspected.state, SdkMetadataState::Missing);
        assert_eq!(inspected.error.as_deref(), Some("locator failure"));
        let directory = tempfile::tempdir().unwrap();
        let library = directory.path().join("library.dylib");
        std::fs::write(
            directory.path().join("manifest.json"),
            br#"{"version":3,"backend":"native"}"#,
        )
        .unwrap();
        let inspected = inspect_java_sdk(Some(&library), Some("native"), None);
        assert_eq!(inspected.state, SdkMetadataState::Invalid);
        assert!(inspected.bundle.is_none());
        assert!(inspected.error.unwrap().contains("rebuild SDK"));
    }
}
