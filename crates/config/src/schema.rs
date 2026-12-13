//! Strict, explicit project and user configuration schemas.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectConfig {
    #[serde(flatten)]
    pub task: Arc<TaskConfig>,
    pub discovery: Discovery,
    pub languages: Languages,
    pub modules: Vec<Module>,
    pub inputs: Option<crate::inputs::InputPreparation>,
}
/// Shared task policy. Per-native-context settings stay outside this object.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TaskConfig {
    pub schema_version: u32,
    pub kind: String,
    pub project: Project,
    pub scan: Scan,
    pub build: Build,
    pub index: Index,
    pub resources: Resources,
    pub query: Query,
    pub observability: Observability,
    pub versions: Versions,
    pub search: Search,
}
impl std::ops::Deref for ProjectConfig {
    type Target = TaskConfig;
    fn deref(&self) -> &TaskConfig {
        &self.task
    }
}
impl std::ops::DerefMut for ProjectConfig {
    fn deref_mut(&mut self) -> &mut TaskConfig {
        Arc::make_mut(&mut self.task)
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Project {
    pub name: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Discovery {
    pub mode: String,
    pub build_system: String,
    pub inputs_manifest: Option<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Scan {
    pub scopes: Vec<String>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub text_only: Vec<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Build {
    pub suggestions: Option<bool>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Index {
    pub mode: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Resources {
    pub index: IndexResources,
    pub query: QueryResources,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IndexResources {
    pub java_compiler_heap_bytes: Option<u64>,
    pub java_parallelism: Option<u32>,
    pub java_compiler_timeout_seconds: Option<u32>,
    pub java_native_heap_bytes: Option<u64>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QueryResources {
    pub max_work: Option<u64>,
    pub max_payload_bytes: Option<u64>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Query {
    pub scopes: Vec<String>,
    pub max_output_bytes: Option<u64>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Observability {
    pub mode: String,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Languages {
    pub java: Option<JavaLanguage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub go: Option<GoLanguage>,
    pub rust: Option<RustLanguage>,
    pub python: Option<PythonLanguage>,
    pub javascript: Option<ScriptLanguage>,
    pub typescript: Option<ScriptLanguage>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GoLanguage {
    pub enabled: Option<bool>,
    pub discovery: GoDiscovery,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GoDiscovery {
    pub inputs_manifest: Option<String>,
}
/// JS and TS are explicit source switches over one compiler backend.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScriptLanguage {
    pub enabled: Option<bool>,
    pub discovery: ScriptDiscovery,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScriptDiscovery {
    pub inputs_manifest: Option<String>,
    /// Ordered, explicit dependency roots; never a global types cache fallback.
    pub dependency_roots: Vec<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PythonLanguage {
    pub enabled: Option<bool>,
    pub discovery: PythonDiscovery,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PythonDiscovery {
    pub inputs_manifest: Option<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JavaLanguage {
    pub enabled: Option<bool>,
    pub mode: String,
    pub discovery: Discovery,
    pub analysis: Analysis,
    pub lombok: Lombok,
    pub extensions: Extensions,
    pub external: External,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RustLanguage {
    pub enabled: Option<bool>,
    pub mode: String,
    pub discovery: Discovery,
    pub analysis: RustAnalysis,
    pub dependencies: Option<RustDependencyScan>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RustAnalysis {
    pub edition: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RustDependencyScan {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Analysis {
    pub source_version: Option<String>,
    pub toolchain: Option<String>,
    pub classpath: Option<String>,
    pub vm_classpath: Option<bool>,
    pub edition: Option<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Lombok {
    pub mode: Option<String>,
    pub strict: Option<bool>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Extensions {
    pub spring: Spring,
    pub sofa: Sofa,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Spring {
    pub enabled: Option<bool>,
    pub xml: Option<bool>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Sofa {
    pub enabled: Option<bool>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct External {
    pub exclude_patterns: Option<Vec<String>>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Module {
    pub id: String,
    pub language: String,
    pub root: String,
    pub manifest: Option<String>,
    pub source_roots: Vec<SourceRoot>,
    pub analysis: Analysis,
    pub lombok: Lombok,
    pub extensions: Extensions,
    pub external: External,
    pub scan: Scan,
    pub worlds: Vec<World>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SourceRoot {
    pub path: String,
    pub scope: String,
    pub label: Option<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct World {
    pub id: String,
    pub target: String,
    pub default_features: Option<bool>,
    pub features: Vec<String>,
    pub cfg: Vec<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Versions {
    pub capture: CapturePolicy,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CapturePolicy {
    pub include_ignored: Vec<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Search {
    pub text: TextSearch,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TextSearch {
    pub backend: String,
    pub include: Vec<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserConfig {
    pub resources: UserResources,
    pub schema_version: u32,
    pub kind: String,
    pub daemon: DaemonPolicy,
    pub storage: UserStorage,
    pub limits: Limits,
    pub toolchains: BTreeMap<String, Toolchain>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserStorage {
    pub blob_compression: BlobCompression,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlobCompression {
    #[default]
    Auto,
    Off,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DaemonPolicy {
    pub idle_timeout_seconds: Option<u64>,
    pub index_refresh: Vec<IndexRefresh>,
    pub java_warm_workers: Option<bool>,
    pub java_signature_cache: Option<bool>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexRefresh {
    pub project: String,
    pub interval_seconds: u64,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    pub max_workers: Option<usize>,
    pub max_worker_processes: Option<usize>,
    pub max_task_rss_bytes: Option<u64>,
    pub max_parallel_units: Option<usize>,
    pub max_query_tasks: Option<usize>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Toolchain {
    pub language: String,
    pub home: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UserResources {
    pub query: QueryResources,
}
