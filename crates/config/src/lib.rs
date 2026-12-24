//! Strict project configuration and bounded, immutable source capture.
mod capture;
mod discovery;
mod execution;
pub mod git;
mod input_reader;
pub mod inputs;
pub mod java_inputs;
mod lombok;
use input_reader::{InputReader, LiveInputs};
mod go_inputs;
pub mod python_inputs;
mod resolution;
pub mod rust_inputs;
mod schema;
mod selection;
mod semantic;
pub mod typescript_inputs;
use anyhow::{Context, Result, ensure};
#[cfg(test)]
use capture::source_ownership;
pub use capture::{
    CaptureCancellation, CapturedBlob, DeclaredLink, EntryKind, FileIdentity, FrozenUnitView,
    ObservationSet, ResolutionObservation, capture, capture_controlled, capture_index,
    capture_worktree_file, check_witness, identity, inputs_changed, python_inventory_changed,
    require_java,
};
use capture::{CaptureManifest, register_captured};
pub use capture::{CaptureReader as InputCaptureReader, SealedCapture as SealedInputs};
use codeana_model::{
    AnalysisBackend, AnalysisUnitId, BuildOverrides, Manifest, SourceLanguage, digest, hash,
    safe_path,
};

/// The application selects a purpose after binding the command. Capture never
/// inspects a CLI command, a query stage or a transport request.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum CapturePurpose {
    #[default]
    Analysis,
    Index,
    WorktreeText,
}

#[derive(Debug, Default, Clone)]
pub struct CaptureOptions {
    pub purpose: CapturePurpose,
    pub overrides: BuildOverrides,
    pub deadline_seconds: u64,
}

#[derive(Debug)]
pub struct PreparationRequired {
    code: &'static str,
    path: Option<PathBuf>,
}

impl PreparationRequired {
    pub(crate) fn new(code: &'static str) -> Self {
        Self { code, path: None }
    }

    pub(crate) fn at(code: &'static str, path: &Path) -> Self {
        Self {
            code,
            path: Some(path.into()),
        }
    }

    pub fn code(&self) -> &'static str {
        self.code
    }
}

impl std::fmt::Display for PreparationRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: run index build --prepare", self.code)?;
        if let Some(path) = &self.path {
            write!(f, " ({})", path.display())?;
        }
        Ok(())
    }
}
impl std::error::Error for PreparationRequired {}

pub use execution::{query_limits, user_query_limits};
use java_inputs::JavaInputs;
pub use resolution::{load_user, resolve, resolve_files};
pub use schema::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
/// Parse a single pinned configuration blob without discovery or filesystem access.
pub fn parse_project(text: &str) -> Result<ProjectConfig> {
    toml::from_str(text).map_err(|error: toml::de::Error| {
        let message = error.to_string();
        if message.contains("unknown field `comments`") {
            anyhow::anyhow!("Remove retired [query.comments] configuration; use source with the declaration symbol: {message}")
        } else { error.into() }
    })
}
const MAX_ARTIFACT_BYTES: usize = 256 * 1024 * 1024;
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Effective {
    #[serde(flatten)]
    pub context: ResolvedContext,
    pub input_units: Vec<inputs::ResolvedUnit>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedContext {
    pub config: ProjectConfig,
    pub origins: BTreeMap<String, String>,
    pub config_digest: String,
    pub input_hash: String,
    pub semantic_digest: String,
    pub capture_digest: String,
    pub inputs: Vec<UnitInput>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "lowercase")]
pub enum UnitInput {
    Java {
        metadata: Option<std::sync::Arc<JavaInputs>>,
        #[serde(skip)]
        manifest_sha256: Option<String>,
    },
    Go {
        metadata: std::sync::Arc<codeana_model::go::Inputs>,
    },
    Rust {
        metadata: std::sync::Arc<codeana_model::rust::Inputs>,
    },
    Python {
        metadata: std::sync::Arc<codeana_model::python::Inputs>,
    },
    TypeScript {
        metadata: std::sync::Arc<codeana_model::typescript::Inputs>,
    },
}
impl UnitInput {
    pub const fn backend(&self) -> AnalysisBackend {
        match self {
            Self::Java { .. } => AnalysisBackend::Java,
            Self::Go { .. } => AnalysisBackend::Go,
            Self::Rust { .. } => AnalysisBackend::Rust,
            Self::Python { .. } => AnalysisBackend::Python,
            Self::TypeScript { .. } => AnalysisBackend::TypeScript,
        }
    }
}
impl ResolvedContext {
    pub(crate) fn for_backend(&self, backend: AnalysisBackend, root: &Path) -> Result<Self> {
        let input = self
            .inputs
            .iter()
            .find(|i| i.backend() == backend)
            .context("CAPTURE_UNIT_BACKEND_MISSING")?;
        let mut languages = Languages::default();
        match input {
            UnitInput::Java { .. } => languages.java = self.config.languages.java.clone(),
            UnitInput::Go { .. } => languages.go = self.config.languages.go.clone(),
            UnitInput::Rust { .. } => languages.rust = self.config.languages.rust.clone(),
            UnitInput::Python { .. } => languages.python = self.config.languages.python.clone(),
            UnitInput::TypeScript { .. } => {
                languages.javascript = self.config.languages.javascript.clone();
                languages.typescript = self.config.languages.typescript.clone();
            }
        }
        let mut context = Self {
            config: ProjectConfig {
                task: self.config.task.clone(),
                discovery: self.config.discovery.clone(),
                languages,
                modules: self
                    .config
                    .modules
                    .iter()
                    .filter(|m| {
                        SourceLanguage::lookup(&m.language).is_some_and(|l| l.backend() == backend)
                    })
                    .cloned()
                    .collect(),
                inputs: None,
            },
            origins: self.origins.clone(),
            config_digest: String::new(),
            input_hash: self.input_hash.clone(),
            semantic_digest: String::new(),
            capture_digest: self.capture_digest.clone(),
            inputs: vec![input.clone()],
        };
        context.config_digest = digest(&context.config);
        context.semantic_digest = semantic::context(root, &context.config, &context.inputs);
        Ok(context)
    }
    pub fn typescript_inputs(&self) -> Option<&codeana_model::typescript::Inputs> {
        self.inputs.iter().find_map(|input| match input {
            UnitInput::TypeScript { metadata } => Some(metadata.as_ref()),
            _ => None,
        })
    }
    pub fn java_inputs(&self) -> Option<&JavaInputs> {
        self.inputs.iter().find_map(|i| match i {
            UnitInput::Java { metadata, .. } => metadata.as_deref(),
            _ => None,
        })
    }
    pub(crate) fn java_manifest_sha256(&self) -> Option<&str> {
        self.inputs.iter().find_map(|input| match input {
            UnitInput::Java {
                manifest_sha256, ..
            } => manifest_sha256.as_deref(),
            _ => None,
        })
    }
    pub fn go_inputs(&self) -> Option<&codeana_model::go::Inputs> {
        self.inputs.iter().find_map(|i| match i {
            UnitInput::Go { metadata } => Some(metadata.as_ref()),
            _ => None,
        })
    }
    pub fn rust_inputs(&self) -> Option<&codeana_model::rust::Inputs> {
        self.inputs.iter().find_map(|i| match i {
            UnitInput::Rust { metadata } => Some(metadata.as_ref()),
            _ => None,
        })
    }
    pub fn python_inputs(&self) -> Option<&codeana_model::python::Inputs> {
        self.inputs.iter().find_map(|i| match i {
            UnitInput::Python { metadata } => Some(metadata.as_ref()),
            _ => None,
        })
    }
}
impl Effective {
    pub fn from_context(context: ResolvedContext) -> Self {
        Self {
            context,
            input_units: vec![],
        }
    }
}
impl std::ops::Deref for Effective {
    type Target = ResolvedContext;
    fn deref(&self) -> &ResolvedContext {
        &self.context
    }
}
impl std::ops::DerefMut for Effective {
    fn deref_mut(&mut self) -> &mut ResolvedContext {
        &mut self.context
    }
}
#[derive(Debug, Clone)]
pub struct Capture {
    pub text_bytes: BTreeMap<String, std::sync::Arc<[u8]>>,
    pub automatically_prepared: bool,
    pub index_source: codeana_model::IndexSource,
    pub scope: CaptureScope,
    pub root: PathBuf,
    pub project: String,
    pub checkout: String,
    pub target: String,
    pub effective: Effective,
    pub manifest: Manifest,
    pub archive: codeana_model::SourceArchive,
    pub blobs: BTreeMap<String, CapturedBlob>,
    pub observations: ObservationSet,
    pub unit_views: BTreeMap<AnalysisUnitId, FrozenUnitView>,
}
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CaptureScope {
    #[default]
    Task,
    Unit(AnalysisUnitId),
}
fn glob(patterns: &[String]) -> Result<globset::GlobSet> {
    let mut b = globset::GlobSetBuilder::new();
    for p in patterns {
        b.add(globset::Glob::new(p)?);
    }
    Ok(b.build()?)
}
fn relative(p: &str) -> bool {
    p == "." || safe_path(p)
}
pub fn bounded_read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    ensure!(
        !std::fs::symlink_metadata(path)?.file_type().is_symlink(),
        codeana_model::DomainError::new(codeana_model::ErrorCode::SymlinkInputUnsupported, "")
    );
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let before = file.metadata()?;
    ensure!(before.is_file(), "INPUT_NOT_REGULAR_FILE");
    ensure!(
        before.len() <= limit as u64,
        codeana_model::DomainError::new(codeana_model::ErrorCode::InputByteBudget, "")
    );
    let mut bytes = Vec::new();
    (&file).take(before.len() + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    ensure!(
        bytes.len() <= limit,
        codeana_model::DomainError::new(codeana_model::ErrorCode::InputByteBudget, "")
    );
    let identity = |m: &std::fs::Metadata| {
        (
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    };
    ensure!(
        bytes.len() as u64 == before.len() && identity(&before) == identity(&after),
        "INPUT_CHANGED_DURING_READ"
    );
    Ok(bytes)
}
#[cfg(test)]
mod tests {
    use codeana_model::hash_file;
    use codeana_model::{MAX_FRAME, key};
    #[test]
    fn diagnostic_reads_reject_special_files_links_and_oversize_inputs() -> anyhow::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let root = tempfile::tempdir()?;
        let regular = root.path().join("regular");
        std::fs::write(&regular, b"bounded")?;
        assert_eq!(super::bounded_read(&regular, 7)?, b"bounded");
        assert!(
            super::bounded_read(&regular, 6)
                .unwrap_err()
                .to_string()
                .contains("INPUT_BYTE_BUDGET")
        );
        assert!(
            super::bounded_read(root.path(), 100)
                .unwrap_err()
                .to_string()
                .contains("INPUT_NOT_REGULAR_FILE")
        );
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&regular, &link)?;
        assert!(super::bounded_read(&link, 100).is_err());
        let fifo = root.path().join("fifo");
        let name = std::ffi::CString::new(fifo.as_os_str().as_bytes())?;
        // SAFETY: the path is NUL-terminated and remains live through mkfifo.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        // There is deliberately no writer: a blocking open would hang this test.
        assert!(
            super::bounded_read(&fifo, 100)
                .unwrap_err()
                .to_string()
                .contains("INPUT_NOT_REGULAR_FILE")
        );
        Ok(())
    }
    #[test]
    fn external_exclusions_inherit_and_explicit_empty_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join(".code-ana")).unwrap();
        let base = include_str!("../../../tests/fixtures/java/base/.code-ana/config.toml");
        let path = root.join(".code-ana/config.toml");
        let text =
            format!("{base}\n[languages.java.external]\nexclude_patterns=[\"java.util.*\"]\n");
        std::fs::write(&path, &text).unwrap();
        let inherited = resolve(&root, &CaptureOptions::default()).unwrap();
        assert_eq!(
            serde_json::to_value(&inherited.config.modules[0].external).unwrap()["exclude_patterns"],
            serde_json::json!(["java.util.*"])
        );
        std::fs::write(
            &path,
            format!("{text}\n[modules.external]\nexclude_patterns=[]\n"),
        )
        .unwrap();
        let empty = resolve(&root, &CaptureOptions::default()).unwrap();
        assert_eq!(
            serde_json::to_value(&empty.config.modules[0].external).unwrap()["exclude_patterns"],
            serde_json::json!([])
        );
        assert_ne!(inherited.semantic_digest, empty.semantic_digest);
    }
    use super::*;
    #[test]
    fn invalid_semantic_encoding_preserves_captured_bytes_and_publication_role() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::create_dir(root.join(".code-ana")).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        let bytes = b"class A {} // \xb5\xa5\xd4\xaa";
        std::fs::write(root.join("src/A.java"), bytes).unwrap();
        std::fs::write(root.join(".code-ana/config.toml"),"schema_version=1\nkind=\"project\"\n[discovery]\nmode=\"explicit\"\n[languages.java]\nenabled=true\n[[modules]]\nid=\"app\"\nroot=\".\"\nlanguage=\"java\"\nsource_roots=[{path=\"src\",scope=\"MAIN\"}]\n").unwrap();
        let semantic = capture(
            root,
            &CaptureOptions {
                purpose: CapturePurpose::Index,
                ..Default::default()
            },
        )
        .unwrap();
        let source = semantic
            .manifest
            .files
            .iter()
            .find(|s| s.path == "src/A.java")
            .unwrap();
        assert_eq!(source.hash, hash(bytes));
        assert_eq!(source.language, "java");
        assert!(!source.auxiliary);
        assert_eq!(
            semantic.blobs[&source.hash].read(32 * 1024 * 1024).unwrap(),
            bytes
        );
        assert_eq!(std::fs::read(root.join("src/A.java")).unwrap(), bytes);
        let files = capture(
            root,
            &CaptureOptions {
                purpose: CapturePurpose::WorktreeText,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(files.text_bytes[&hash(bytes)].as_ref(), bytes);
        assert!(!files.blobs.contains_key(&hash(bytes)));
        assert!(
            files
                .manifest
                .files
                .iter()
                .any(|s| s.path == "src/A.java" && s.hash == hash(bytes))
        );
    }
    #[test]
    fn test_only_capture_retains_main_as_explicit_auxiliary_input() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        for path in [".code-ana", "src", "tests", "lib/src"] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        std::fs::write(root.join("src/App.java"), "class App {}").unwrap();
        std::fs::write(root.join("tests/Check.java"), "class Check { App app; }").unwrap();
        std::fs::write(root.join("lib/src/Api.java"), "class Api {}").unwrap();
        std::fs::write(root.join("pom.xml"), "<project/>").unwrap();
        let metadata = serde_json::json!({"schema_version":5,"resolved_classpath":true,"dependency_mode":"resolved","controls":{"pom.xml":hash(b"<project/>")},
            "effective_model_sha256":hash(b"model"),"active_profiles_sha256":hash(b"profiles"),"scopes":["TEST"],
            "modules":[{"id":"app","root":".","source_version":"8","source_roots":[{"path":"src","scope":"MAIN"},{"path":"tests","scope":"TEST"}],"dependencies":{"MAIN":["lib"],"TEST":["lib"]}},
              {"id":"lib","root":"lib","source_version":"8","selected":false,"source_roots":[{"path":"src","scope":"MAIN"}]}]});
        std::fs::write(
            root.join(".code-ana/inputs.json"),
            serde_json::to_vec(&metadata).unwrap(),
        )
        .unwrap();
        std::fs::write(root.join(".code-ana/config.toml"),"schema_version=1\nkind=\"project\"\n[scan]\nscopes=[\"TEST\"]\n[languages.java]\nenabled=true\n[languages.java.discovery]\nbuild_system=\"maven\"\ninputs_manifest=\".code-ana/inputs.json\"\n").unwrap();
        let captured = capture(
            root,
            &CaptureOptions {
                purpose: CapturePurpose::Index,
                ..Default::default()
            },
        )
        .unwrap();
        for path in ["src/App.java", "lib/src/Api.java"] {
            let source = captured
                .manifest
                .files
                .iter()
                .find(|s| s.path == path)
                .unwrap();
            assert!(source.auxiliary);
            assert_eq!(source.language, "java");
            assert_eq!(source.scope, "MAIN");
            assert_eq!(source.hash, hash(std::fs::read(root.join(path)).unwrap()));
        }
        assert!(
            !captured
                .manifest
                .files
                .iter()
                .find(|s| s.path == "tests/Check.java")
                .unwrap()
                .auxiliary
        );
    }
    #[test]
    fn dependency_capture_exceeds_frame_budget_and_pins_immutable_spool() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::create_dir(root.join(".code-ana")).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/A.java"), "class A {}").unwrap();
        std::fs::write(root.join("pom.xml"), "<project/>").unwrap();
        std::fs::create_dir(root.join("resources")).unwrap();
        std::fs::write(
            root.join("resources/app.properties"),
            "feature.enabled=true",
        )
        .unwrap();
        let archive = root.join(".code-ana/external.jar");
        let bytes = vec![7u8; MAX_FRAME + 1024];
        std::fs::write(&archive, &bytes).unwrap();
        let expected = hash(&bytes);
        let metadata = serde_json::json!({"schema_version":5,"resolved_classpath":true,"dependency_mode":"resolved",
            "controls":{"pom.xml":hash(b"<project/>")},
            "effective_model_sha256":hash(b"model"), "active_profiles_sha256":hash(b"profiles"),
            "modules":[{"id":"app","root":".","source_version":"8",
                "source_roots":[{"path":"src","scope":"MAIN"}],
                "resource_roots":[{"path":"resources","scope":"MAIN"}],
                "classpath":{"MAIN":[{"path":archive,"sha256":expected}]}}]});
        std::fs::write(
            root.join(".code-ana/inputs.json"),
            serde_json::to_vec(&metadata).unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join(".code-ana/config.toml"),
            r#"schema_version=1
kind="project"
[discovery]
mode="auto"
[scan]
scopes=["MAIN"]
[languages.java]
enabled=true
[languages.java.analysis]
source_version="8"
classpath="explicit"
[languages.java.discovery]
build_system="maven"
inputs_manifest=".code-ana/inputs.json"
"#,
        )
        .unwrap();
        let capture = capture(root, &CaptureOptions::default()).unwrap();
        let resource = capture
            .manifest
            .files
            .iter()
            .find(|s| s.path == "resources/app.properties")
            .unwrap();
        assert_eq!(
            (&*resource.module, &*resource.scope, &*resource.language),
            ("app", "MAIN", "")
        );
        assert_eq!(resource.world, key("world", &["app", "MAIN"]));
        let blob = capture.blobs[&expected].clone();
        let path = blob.as_ref().to_path_buf();
        assert_eq!(hash_file(&path).unwrap(), expected);
        std::fs::write(archive, b"changed after capture").unwrap();
        drop(capture);
        assert_eq!(blob.read(bytes.len()).unwrap(), bytes);
        assert!(blob.read(MAX_FRAME).is_err());
        drop(blob);
        assert!(!path.exists());
    }

    #[test]
    fn dependency_capture_verifies_each_path_and_registers_shared_content_once() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::create_dir_all(root.join(".code-ana/jars")).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/A.java"), "class A {}").unwrap();
        std::fs::write(root.join("pom.xml"), "<project/>").unwrap();
        let first = root.join(".code-ana/jars/first.jar");
        let alias = root.join(".code-ana/jars/alias.jar");
        for path in [&first, &alias] {
            std::fs::write(path, b"archive bytes").unwrap();
        }
        let expected = hash(b"archive bytes");
        let mut metadata = serde_json::json!({
            "schema_version":5,"resolved_classpath":true,"dependency_mode":"resolved",
            "controls":{"pom.xml":hash(b"<project/>")},
            "effective_model_sha256":hash(b"model"),"active_profiles_sha256":hash(b"profiles"),
            "modules":[{"id":"app","root":".","source_version":"8",
                "source_roots":[{"path":"src","scope":"MAIN"}],
                "classpath":{
                    "MAIN":[{"path":first,"sha256":expected},{"path":alias,"sha256":expected}],
                    "TEST":[{"path":first,"sha256":expected}]
                }}]
        });
        let manifest = root.join(".code-ana/java-inputs.json");
        let write_inputs = |metadata: &serde_json::Value| {
            std::fs::write(&manifest, serde_json::to_vec(metadata).unwrap()).unwrap();
        };
        write_inputs(&metadata);
        std::fs::write(
            root.join(".code-ana/config.toml"),
            r#"schema_version=1
kind="project"
[discovery]
mode="auto"
[scan]
scopes=["MAIN", "TEST"]
[languages.java]
enabled=true
[languages.java.analysis]
source_version="8"
classpath="explicit"
[languages.java.discovery]
build_system="maven"
inputs_manifest=".code-ana/java-inputs.json"
"#,
        )
        .unwrap();
        let captured = capture(root, &CaptureOptions::default()).unwrap();
        let artifacts: Vec<_> = captured
            .manifest
            .files
            .iter()
            .filter(|source| source.scope == "DEPENDENCY")
            .map(|source| source.hash.as_str())
            .collect();
        assert_eq!(artifacts, [&expected]);
        assert_eq!(
            captured.effective.java_inputs().unwrap().modules[0].classpath["MAIN"][1].path,
            alias.to_str().unwrap()
        );

        let assert_stale = || {
            let error = capture(root, &CaptureOptions::default()).unwrap_err();
            assert!(
                error.to_string().contains("JAVA_ARTIFACT_STALE"),
                "{error:#}"
            );
        };
        std::fs::write(&alias, b"changed archive").unwrap();
        assert_stale();
        std::fs::write(&alias, b"archive bytes").unwrap();
        metadata["modules"][0]["classpath"]["TEST"][0]["sha256"] = hash(b"different").into();
        write_inputs(&metadata);
        assert_stale();
    }

    #[test]
    fn source_labels_keep_physical_worlds_and_reject_ambiguous_roots() {
        let mut module = Module {
            id: "physical".into(),
            language: "java".into(),
            root: ".".into(),
            source_roots: vec![
                SourceRoot {
                    path: "src".into(),
                    scope: "MAIN".into(),
                    label: Some("api".into()),
                },
                SourceRoot {
                    path: "src/bridge".into(),
                    scope: "MAIN".into(),
                    label: Some("bridge".into()),
                },
                SourceRoot {
                    path: "tests".into(),
                    scope: "TEST".into(),
                    label: Some("tests".into()),
                },
            ],
            ..Default::default()
        };
        for (path, label, scope) in [
            ("src/A.java", "api", "MAIN"),
            ("src/bridge/B.java", "bridge", "MAIN"),
            ("tests/T.java", "tests", "TEST"),
        ] {
            assert_eq!(
                source_ownership(std::slice::from_ref(&module), path).unwrap(),
                Some((label.into(), scope.into(), "java".into(), "physical".into()))
            );
        }
        assert!(
            source_ownership(std::slice::from_ref(&module), "outside/A.java")
                .unwrap()
                .is_none()
        );
        module.source_roots.push(SourceRoot {
            path: "src".into(),
            scope: "MAIN".into(),
            label: Some("other".into()),
        });
        assert!(
            source_ownership(std::slice::from_ref(&module), "src/A.java")
                .unwrap_err()
                .to_string()
                .contains("AMBIGUOUS_SOURCE_OWNER")
        );
        let mut second = module.clone();
        module.source_roots.pop();
        second.source_roots.pop();
        second.id = "another-physical".into();
        assert!(source_ownership(&[module, second], "src/A.java").is_err());
    }

    #[test]
    fn maven_capture_preserves_labels_through_metadata_recapture() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::create_dir(root.join(".code-ana")).unwrap();
        for path in ["src/A.java", "bridge/B.java", "tests/T.java"] {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "class Fixture {}").unwrap();
        }
        std::fs::write(root.join("pom.xml"), "<project/>").unwrap();
        let metadata = serde_json::json!({"schema_version":5,"resolved_classpath":true,"dependency_mode":"resolved",
            "controls":{"pom.xml":hash(b"<project/>")},
            "effective_model_sha256":hash(b"model"), "active_profiles_sha256":hash(b"profiles"),
            "modules":[{"id":"physical","root":".","source_version":"8",
                "source_roots":[{"path":"src","scope":"MAIN"}, {"path":"bridge","scope":"MAIN"}, {"path":"tests","scope":"TEST"}]}]});
        std::fs::write(
            root.join(".code-ana/inputs.json"),
            serde_json::to_vec(&metadata).unwrap(),
        )
        .unwrap();
        let text = r#"schema_version=1
kind="project"
[discovery]
mode="auto"
[scan]
scopes=["MAIN","TEST"]
[languages.java]
enabled=true
[languages.java.analysis]
source_version="8"
[languages.java.discovery]
build_system="maven"
inputs_manifest=".code-ana/inputs.json"
[[modules]]
id="physical"
root="."
language="java"
source_roots=[{path="src",scope="MAIN",label="api"},{path="bridge",scope="MAIN",label="bridge"},{path="tests",scope="TEST",label="tests"}]
"#;
        let config = root.join(".code-ana/config.toml");
        std::fs::write(&config, text).unwrap();
        let captured = capture(root, &CaptureOptions::default()).unwrap();
        for (path, label, scope) in [
            ("src/A.java", "api", "MAIN"),
            ("bridge/B.java", "bridge", "MAIN"),
            ("tests/T.java", "tests", "TEST"),
        ] {
            let unit = captured
                .manifest
                .files
                .iter()
                .find(|s| s.path == path)
                .unwrap();
            assert_eq!(unit.module, label);
            assert_eq!(unit.world, key("world", &["physical", scope]));
        }
        std::fs::write(
            &config,
            text.replace(",label=\"api\"", "")
                .replace(",label=\"bridge\"", "")
                .replace(",label=\"tests\"", ""),
        )
        .unwrap();
        let defaulted = capture(root, &CaptureOptions::default()).unwrap();
        for unit in defaulted
            .manifest
            .files
            .iter()
            .filter(|s| s.language == "java")
        {
            assert_eq!(unit.module, "physical");
        }
        std::fs::write(&config, text.replace(r#"label="api""#, r#"label=" ""#)).unwrap();
        assert!(
            capture(root, &CaptureOptions::default())
                .unwrap_err()
                .to_string()
                .contains("INVALID_SOURCE_LABEL")
        );
    }

    #[test]
    fn dependency_spool_rejects_oversize_before_copy() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("oversize.jar");
        std::fs::File::create(&source)
            .unwrap()
            .set_len(MAX_ARTIFACT_BYTES as u64 + 1)
            .unwrap();
        let spool = std::sync::Arc::new(tempfile::tempdir().unwrap());
        let mut reader = capture::CaptureReader::new(
            root.path(),
            spool.clone(),
            std::time::Instant::now(),
            std::time::Duration::from_secs(10),
            None,
            None,
        )
        .unwrap();
        assert!(reader.file(&source, MAX_ARTIFACT_BYTES).is_err());
        assert_eq!(std::fs::read_dir(spool.path()).unwrap().count(), 0);
    }
    #[test]
    fn config_examples_parse() {
        for s in [
            include_str!("../../../docs/config.toml"),
            include_str!("../../../docs/examples/java-fixture-config.toml"),
        ] {
            let _: ProjectConfig = toml::from_str(s).unwrap();
        }
        let _: UserConfig =
            toml::from_str(include_str!("../../../docs/examples/user-config.toml")).unwrap();
    }
    #[test]
    fn java_heap_and_context_timeout_are_explicit_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join(".code-ana")).unwrap();
        let text = include_str!("../../../tests/fixtures/java/base/.code-ana/config.toml");
        let path = root.join(".code-ana/config.toml");
        for (field, good, bad, reason) in [
            (
                "java_native_heap_bytes",
                vec![8388608u64, 268435456, 1073741824, 2147483648],
                vec![0u64, 8388609, 2147483649],
                "JAVA_NATIVE_HEAP_RANGE",
            ),
            (
                "java_compiler_timeout_seconds",
                vec![1, 120, 3600],
                vec![0, 3601],
                "COMPILER_TIMEOUT_BUDGET",
            ),
        ] {
            for value in good {
                std::fs::write(
                    &path,
                    format!("{text}\n[resources.index]\n{field}={value}\n"),
                )
                .unwrap();
                assert!(resolve(&root, &CaptureOptions::default()).is_ok());
            }
            for value in bad {
                std::fs::write(
                    &path,
                    format!("{text}\n[resources.index]\n{field}={value}\n"),
                )
                .unwrap();
                assert!(
                    resolve(&root, &CaptureOptions::default())
                        .unwrap_err()
                        .to_string()
                        .contains(reason)
                );
            }
        }
    }
    #[test]
    fn explicit_false_and_semantic_digest_ignore_comments() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join(".code-ana")).unwrap();
        let text = include_str!("../../../tests/fixtures/java/base/.code-ana/config.toml");
        let path = root.join(".code-ana/config.toml");
        std::fs::write(&path, text).unwrap();
        let a = resolve(&root, &CaptureOptions::default()).unwrap();
        std::fs::write(&path, format!("# changed comment\n{text}")).unwrap();
        let b = resolve(
            &root,
            &CaptureOptions {
                overrides: codeana_model::BuildOverrides {
                    suggestions: Some(false),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(a.semantic_digest, b.semantic_digest);
        assert_ne!(a.input_hash, b.input_hash);
        assert_eq!(b.config.build.suggestions, Some(false));
        assert_eq!(
            b.config.modules[0].analysis.source_version.as_deref(),
            Some("17")
        );
    }
    #[test]
    fn unknown_and_false() {
        assert!(toml::from_str::<ProjectConfig>("javaparser = true").is_err());
        let l: JavaLanguage = toml::from_str("enabled=false").unwrap();
        assert_eq!(l.enabled, Some(false));
    }
    #[test]
    fn cli_overrides_are_frozen_and_invalid_project_values_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join(".code-ana")).unwrap();
        let path = root.join(".code-ana/config.toml");
        let source = include_str!("../../../tests/fixtures/java/base/.code-ana/config.toml");
        std::fs::write(&path, source).unwrap();
        let original = resolve(&root, &CaptureOptions::default()).unwrap();
        let overridden = resolve(
            &root,
            &CaptureOptions {
                overrides: codeana_model::BuildOverrides {
                    source_version: Some("21".into()),
                    toolchain: Some("cli-jdk".into()),
                    suggestions: Some(false),
                },
                ..Default::default()
            },
        )
        .unwrap();
        let java = overridden.config.languages.java.as_ref().unwrap();
        assert_eq!(java.analysis.source_version.as_deref(), Some("21"));
        assert_eq!(java.analysis.toolchain.as_deref(), Some("cli-jdk"));
        assert_eq!(
            overridden.config.modules[0]
                .analysis
                .source_version
                .as_deref(),
            Some("21")
        );
        assert_eq!(
            overridden.config.modules[0].analysis.toolchain.as_deref(),
            Some("cli-jdk")
        );
        assert_eq!(overridden.config.build.suggestions, Some(false));
        assert_eq!(
            overridden.origins["languages.java.analysis.source_version"],
            "CLI"
        );
        assert_ne!(overridden.semantic_digest, original.semantic_digest);
        for (old, new, code) in [
            ("scopes = [\"MAIN\"]", "scopes = [\"BAD\"]", "INVALID_SCOPE"),
            ("enabled = true", "enabled = false", "NO_ENABLED_LANGUAGE"),
            (
                "vm_classpath = true",
                "vm_classpath = false",
                "VM_CLASSPATH_REQUIRED",
            ),
        ] {
            assert!(source.contains(old));
            std::fs::write(&path, source.replace(old, new)).unwrap();
            assert!(
                resolve(&root, &CaptureOptions::default())
                    .unwrap_err()
                    .to_string()
                    .contains(code)
            );
        }
    }
    #[test]
    fn worker_process_and_rss_limits() {
        let dir = tempfile::tempdir().unwrap();
        let limits = load_user(dir.path()).unwrap().limits;
        assert_eq!(limits.max_worker_processes, Some(16));
        assert_eq!(limits.max_task_rss_bytes, None);
        for (n, bytes, valid) in [
            (0, 1, false),
            (257, 1, false),
            (1, 0, false),
            (1, 1, true),
            (256, 1000000, true),
        ] {
            std::fs::write(dir.path().join("config.toml"),format!("schema_version=1\nkind=\"user\"\n[limits]\nmax_worker_processes={n}\nmax_task_rss_bytes={bytes}\n")).unwrap();
            assert_eq!(load_user(dir.path()).is_ok(), valid);
        }
    }
    #[test]
    fn parallel_units_are_opt_in_and_independent() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            load_user(dir.path()).unwrap().limits.max_parallel_units,
            Some(1)
        );
        for n in 0..=3 {
            std::fs::write(dir.path().join("config.toml"), format!("schema_version=1\nkind=\"user\"\n[limits]\nmax_workers=4\nmax_parallel_units={n}\n")).unwrap();
            let result = load_user(dir.path());
            assert_eq!(result.is_ok(), matches!(n, 1 | 2));
            if let Ok(config) = result {
                assert_eq!(config.limits.max_parallel_units, Some(n));
                assert_eq!(config.limits.max_workers, Some(4));
            }
        }
    }
    #[test]
    fn user_worker_limit_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        for (workers, accepted) in [(0, false), (1, true), (8, true), (9, false)] {
            std::fs::write(
                dir.path().join("config.toml"),
                format!("schema_version=1\nkind=\"user\"\n[limits]\nmax_workers={workers}\n"),
            )
            .unwrap();
            assert_eq!(
                load_user(dir.path()).is_ok(),
                accepted,
                "max_workers={workers}"
            );
        }
    }
}

#[cfg(test)]
mod query_limit_tests {
    #[test]
    fn user_query_capacity_is_bounded_and_defaults_independently_of_workers() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            super::load_user(home.path())
                .unwrap()
                .limits
                .max_query_tasks,
            Some(2)
        );
        for value in [0, 1, 8, 9] {
            std::fs::write(
                home.path().join("config.toml"),
                format!("schema_version=1\nkind=\"user\"\n[limits]\nmax_query_tasks={value}\n"),
            )
            .unwrap();
            assert_eq!(
                super::load_user(home.path()).is_ok(),
                (1..=8).contains(&value)
            );
        }
    }
}

#[cfg(test)]
mod query_resource_tests {
    use super::*;
    use codeana_model::{DomainError, ErrorCode, ResourceLimits};
    #[test]
    fn query_and_startup_agree_on_incomplete_user_headers() {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        for header in [
            "kind='user'",
            "schema_version=1",
            "schema_version=2\nkind='user'",
        ] {
            std::fs::write(home.path().join("config.toml"), header).unwrap();
            for error in [
                load_user(home.path()).unwrap_err(),
                query_limits(project.path(), home.path()).unwrap_err(),
            ] {
                assert_eq!(
                    error.downcast_ref::<DomainError>().map(|cause| &cause.code),
                    Some(&ErrorCode::InvalidUserConfig),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn inherited_limits_hot_reload_and_missing_project() {
        let home = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "schema_version=1\nkind=\"user\"\n[resources.query]\nmax_work=4294967296\nmax_payload_bytes=12345\n").unwrap();
        assert_eq!(
            query_limits(root.path(), home.path()).unwrap().max_work,
            4294967296
        );
        std::fs::create_dir(root.path().join(".code-ana")).unwrap();
        let path = root.path().join(".code-ana/config.toml");
        std::fs::write(
            &path,
            "schema_version=1\nkind=\"project\"\n[resources.query]\nmax_work=7\n",
        )
        .unwrap();
        let limits = query_limits(root.path(), home.path()).unwrap();
        assert_eq!(
            limits,
            ResourceLimits {
                max_work: 7,
                max_payload_bytes: 12345
            }
        );
        std::fs::write(
            &path,
            "schema_version=1\nkind=\"project\"\n[resources.query]\nmax_work=8\n",
        )
        .unwrap();
        assert_eq!(query_limits(root.path(), home.path()).unwrap().max_work, 8);
        assert_eq!(
            query_limits(&root.path().join("deleted"), home.path())
                .unwrap()
                .max_work,
            4294967296
        );
        for value in [
            "0",
            "-1",
            "\"100\"",
            "9223372036854775808",
            "18446744073709551616",
        ] {
            std::fs::write(
                &path,
                format!(
                    "schema_version=1\nkind=\"project\"\n[resources.query]\nmax_work={value}\n"
                ),
            )
            .unwrap();
            assert!(query_limits(root.path(), home.path()).is_err(), "{value}");
        }
    }
}
